/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

mod common;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use common::{ServoTest, WebViewDelegateImpl, click_at_point, evaluate_javascript};
use dpi::PhysicalSize;
use servo::{
    DeviceIntPoint, DeviceIntRect, DeviceIntSize, DevicePoint, JSValue, MouseButton,
    RenderingContext, RgbaImage, Scroll, SharedViewportError, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewPoint, WebViewRect, WebViewVector,
};
use url::Url;

fn region(x: i32, y: i32, w: i32, h: i32) -> DeviceIntRect {
    DeviceIntRect::from_origin_and_size(DeviceIntPoint::new(x, y), DeviceIntSize::new(w, h))
}

fn open(test: &ServoTest, context: &Rc<dyn RenderingContext>, color: &str, scale: f32) -> WebView {
    let html = format!(
        "data:text/html,<!doctype html><body style='margin:0;height:100vh;background:{color}'>\
         <script>window.clicks=[];window.onclick=function(e){{clicks.push([e.clientX,e.clientY])}}</script>"
    );
    WebViewBuilder::new(test.servo(), context.clone())
        .delegate(Rc::new(WebViewDelegateImpl::default()))
        .hidpi_scale_factor(euclid::Scale::new(scale))
        .url(Url::parse(&html).unwrap())
        .build()
}

fn capture(test: &ServoTest, view: &WebView, rect: Option<DeviceIntRect>) -> RgbaImage {
    let image = Rc::new(RefCell::new(None));
    let out = image.clone();
    view.take_screenshot(
        rect.map(|r| WebViewRect::Device(r.to_f32())),
        move |result| *out.borrow_mut() = Some(result),
    );
    let start = Instant::now();
    test.spin(|| image.borrow().is_none() && start.elapsed() < Duration::from_secs(8));
    image.take().expect("截图超时").expect("截图失败")
}

fn check_pixels(image: &RgbaImage, w: u32, h: u32, rgb: [u8; 3]) {
    assert_eq!(image.dimensions(), (w, h));
    for (x, y) in [
        (0, 0),
        (w - 1, 0),
        (0, h - 1),
        (w - 1, h - 1),
        (w / 2, h / 2),
    ] {
        assert_eq!(&image.get_pixel(x, y).0[..3], &rgb, "像素 ({x},{y})");
    }
}

fn read(test: &ServoTest, view: &WebView, js: &str) -> String {
    let JSValue::String(value) = evaluate_javascript(test, view.clone(), js).unwrap() else {
        panic!("结果不是字符串")
    };
    value
}

#[test]
fn shared_regions_paint_resize_and_route_input() {
    let test = ServoTest::new();
    let context: Rc<dyn RenderingContext> =
        Rc::new(SoftwareRenderingContext::new_for_compositing(PhysicalSize::new(1, 1)).unwrap());
    context.make_current().unwrap();
    let a = open(&test, &context, "red", 1.);
    let b = open(&test, &context, "blue", 2.);
    let surface = PhysicalSize::new(640, 480);
    let ra = region(8, 12, 240, 150);
    let rb = region(280, 192, 320, 240);
    WebView::set_shared_viewports(surface, &[(&a, ra), (&b, rb)]).unwrap();
    let dimensions = "JSON.stringify([innerWidth,innerHeight])";
    assert_eq!(read(&test, &a, dimensions), "[240,150]");
    assert_eq!(read(&test, &b, dimensions), "[160,120]");
    assert_eq!(b.viewport_rect(), rb);
    assert_eq!(b.size(), rb.size().to_f32());
    check_pixels(&capture(&test, &a, None), 240, 150, [255, 0, 0]);
    check_pixels(&capture(&test, &b, None), 320, 240, [0, 0, 255]);
    check_pixels(
        &capture(&test, &b, Some(region(300, 210, 120, 80))),
        20,
        30,
        [0, 0, 255],
    );
    check_pixels(
        &capture(&test, &b, Some(region(-280, -192, 300, 240))),
        20,
        48,
        [0, 0, 255],
    );
    click_at_point(&b, DevicePoint::new(60., 80.), MouseButton::Primary);
    click_at_point(&a, DevicePoint::new(320., 250.), MouseButton::Primary);
    let clicks = "JSON.stringify(clicks)";
    let start = Instant::now();
    while read(&test, &b, clicks) == "[]" && start.elapsed() < Duration::from_secs(2) {}
    assert_eq!(read(&test, &b, clicks), "[[30,40]]");
    assert_eq!(read(&test, &a, clicks), "[]");
    let next = region(0, 0, 320, 240);
    WebView::set_shared_viewports(surface, &[(&a, region(340, 200, 290, 240)), (&b, next)])
        .unwrap();
    check_pixels(&capture(&test, &a, None), 290, 240, [255, 0, 0]);
    check_pixels(&capture(&test, &b, None), 320, 240, [0, 0, 255]);
    assert_eq!(read(&test, &a, dimensions), "[290,240]");
    assert_eq!(read(&test, &b, clicks), "[[30,40]]");
    b.set_page_zoom(2.);
    check_pixels(&capture(&test, &b, None), 320, 240, [0, 0, 255]);
    assert_eq!(read(&test, &b, dimensions), "[80,60]");
    drop(b);
    a.resize(surface);
    assert_eq!(a.viewport_rect(), region(0, 0, 640, 480));
    check_pixels(&capture(&test, &a, None), 640, 480, [255, 0, 0]);
}

#[test]
fn reject_invalid_regions_before_resizing() {
    let test = ServoTest::new();
    let context = test.rendering_context.clone();
    let a = open(&test, &context, "red", 1.);
    let b = open(&test, &context, "blue", 1.);
    let size = PhysicalSize::new(400, 200);
    let ra = region(0, 0, 200, 200);
    let rb = region(200, 0, 200, 200);
    WebView::set_shared_viewports(size, &[(&a, ra), (&b, rb)]).unwrap();
    let proposed = PhysicalSize::new(480, 240);
    let separate: Rc<dyn RenderingContext> =
        Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(80, 80)).unwrap());
    let c = open(&test, &separate, "green", 1.);
    assert_eq!(
        WebView::set_shared_viewports(proposed, &[]),
        Err(SharedViewportError::Empty)
    );
    assert_eq!(
        WebView::set_shared_viewports(PhysicalSize::new(u32::MAX, 1), &[(&a, ra), (&b, rb)]),
        Err(SharedViewportError::SurfaceTooLarge)
    );
    for (views, expected) in [
        (
            vec![(&a, ra), (&c, rb)],
            SharedViewportError::DifferentContext,
        ),
        (vec![(&a, ra)], SharedViewportError::MissingView),
        (vec![(&a, ra), (&a, rb)], SharedViewportError::DuplicateView),
        (
            vec![(&a, ra), (&b, region(199, 0, 100, 100))],
            SharedViewportError::Overlap,
        ),
        (
            vec![(&a, ra), (&b, region(400, 0, 100, 100))],
            SharedViewportError::InvalidBounds,
        ),
        (
            vec![(&a, ra), (&b, region(200, 0, 0, 100))],
            SharedViewportError::InvalidBounds,
        ),
    ] {
        assert_eq!(
            WebView::set_shared_viewports(proposed, &views),
            Err(expected)
        );
        assert_eq!(a.viewport_rect(), ra);
        assert_eq!(b.viewport_rect(), rb);
        assert_eq!(a.rendering_context().size(), size);
    }
}

#[test]
fn hidden_page_releases_region_and_keeps_scroll() {
    let test = ServoTest::new();
    let context = test.rendering_context.clone();
    let a = open(&test, &context, "red", 1.);
    let small = PhysicalSize::new(200, 150);
    let large = PhysicalSize::new(200, 300);
    let first = region(0, 0, 200, 150);
    let second = region(0, 150, 200, 150);
    WebView::set_shared_viewports(small, &[(&a, first)]).unwrap();
    let b = open(&test, &context, "blue", 1.);
    assert!(b.viewport_rect().is_empty());
    let both = [(&a, first), (&b, second)];
    WebView::set_shared_viewports(large, &both).unwrap();
    for view in [&a, &b] {
        evaluate_javascript(&test, view.clone(), "document.body.style.height='2000px'").unwrap();
    }
    capture(&test, &b, None);
    b.notify_scroll_event(
        Scroll::Delta(WebViewVector::Device(DevicePoint::new(0., 50.).to_vector())),
        WebViewPoint::Device(DevicePoint::new(40., 40.)),
    );
    let scroll = "String(scrollY)";
    let start = Instant::now();
    while read(&test, &b, scroll) == "0" && start.elapsed() < Duration::from_secs(3) {}
    assert_eq!(read(&test, &b, scroll), "50");
    assert_eq!(read(&test, &a, scroll), "0");
    b.hide();
    WebView::set_shared_viewports(small, &[(&a, first)]).unwrap();
    assert!(b.viewport_rect().is_empty());
    let failed = Rc::new(std::cell::Cell::new(false));
    let out = failed.clone();
    b.take_screenshot(None, move |result| out.set(result.is_err()));
    check_pixels(&capture(&test, &a, None), 200, 150, [255, 0, 0]);
    assert!(failed.get());
    WebView::set_shared_viewports(large, &both).unwrap();
    b.show();
    check_pixels(&capture(&test, &b, None), 200, 150, [0, 0, 255]);
    assert_eq!(read(&test, &b, scroll), "50");
}

#[cfg(target_os = "macos")]
#[test]
fn synchronous_surface_can_be_repainted_and_resized() {
    let test = ServoTest::new();
    let output =
        Rc::new(SoftwareRenderingContext::new_for_compositing(PhysicalSize::new(1, 1)).unwrap());
    let context: Rc<dyn RenderingContext> = output.clone();
    let a = open(&test, &context, "red", 1.);
    let b = open(&test, &context, "blue", 1.);
    for width in [256, 192] {
        let surface = PhysicalSize::new(width, 200);
        let half = width as i32 / 2;
        WebView::set_shared_viewports(
            surface,
            &[
                (&a, region(0, 0, half, 200)),
                (&b, region(half, 0, half, 200)),
            ],
        )
        .unwrap();
        let mut previous = None;
        for color in ["blue", "lime"] {
            evaluate_javascript(
                &test,
                b.clone(),
                format!("document.body.style.background='{color}'"),
            )
            .unwrap();
            let rgb = if color == "blue" {
                [0, 0, 255]
            } else {
                [0, 255, 0]
            };
            check_pixels(&capture(&test, &b, None), width / 2, 200, rgb);
            output
                .with_current_iosurface(|surface| {
                    assert_eq!(
                        (surface.0.width(), surface.0.height()),
                        (width as usize, 200)
                    );
                    let id = surface.0.id();
                    if let Some(old) = previous.replace(id) {
                        assert_eq!(id, old);
                    }
                })
                .unwrap();
        }
        check_pixels(&capture(&test, &a, None), width / 2, 200, [255, 0, 0]);
        output.present_iosurface().unwrap();
    }
}

#[test]
fn retained_canvas_parks_without_changing_layout() {
    let test = ServoTest::new();
    let output = Rc::new(SoftwareRenderingContext::new_retained(PhysicalSize::new(1, 1)).unwrap());
    let context: Rc<dyn RenderingContext> = output.clone();
    let a = open(&test, &context, "red", 1.);
    let b = open(&test, &context, "blue", 1.);
    let size = PhysicalSize::new(360, 300);
    let regions = [(&a, region(0, 0, 360, 150)), (&b, region(0, 150, 360, 150))];
    WebView::set_shared_viewports(size, &regions).unwrap();
    // 初始空文档同样能完成截图，等两页的目标文档都加载完再检查像素。
    assert_eq!(read(&test, &a, "document.body.style.background"), "red");
    assert_eq!(read(&test, &b, "document.body.style.background"), "blue");
    check_pixels(&capture(&test, &a, None), 360, 150, [255, 0, 0]);
    check_pixels(&capture(&test, &b, None), 360, 150, [0, 0, 255]);
    assert_eq!(
        a.park_shared_viewports(),
        Err(SharedViewportError::MissingView)
    );
    // 意外调用 present 也不能换走持久表面。
    output.present();
    #[cfg(target_os = "macos")]
    assert!(output.present_iosurface().is_err());
    evaluate_javascript(
        &test,
        b.clone(),
        "window.counter=123; document.body.style.background='lime'",
    )
    .unwrap();
    check_pixels(&capture(&test, &b, None), 360, 150, [0, 255, 0]);
    check_pixels(&capture(&test, &a, None), 360, 150, [255, 0, 0]);
    a.hide();
    b.hide();
    a.park_shared_viewports().unwrap();
    assert_eq!(output.size(), PhysicalSize::new(1, 1));
    assert!(a.viewport_rect().is_empty());
    assert_eq!(
        read(
            &test,
            &b,
            "JSON.stringify([innerWidth,innerHeight,counter])"
        ),
        "[360,150,123]"
    );
    WebView::set_shared_viewports(size, &regions).unwrap();
    a.show();
    b.show();
    check_pixels(&capture(&test, &b, None), 360, 150, [0, 255, 0]);
    check_pixels(&capture(&test, &a, None), 360, 150, [255, 0, 0]);
}
