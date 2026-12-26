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

#[track_caller]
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
fn local_script_peers_isolate_globals_visibility_and_shutdown() {
    let test = ServoTest::new();
    let context = Rc::new(SoftwareRenderingContext::new_retained(PhysicalSize::new(1, 1)).unwrap());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("card.html");
    std::fs::write(&path, "<!doctype html><body>card</body>").unwrap();
    let new_card = || {
        WebViewBuilder::new(test.servo(), context.clone())
            .share_local_script_thread()
            .delegate(Rc::new(WebViewDelegateImpl::default()))
            .url(Url::from_file_path(&path).unwrap())
            .build()
    };
    let a = new_card();
    let b = new_card();
    let size = PhysicalSize::new(200, 200);
    let upper = region(0, 0, 200, 100);
    let lower = region(0, 100, 200, 100);
    a.sync_shared_viewports(size, &[(&a, upper), (&b, lower)])
        .unwrap();
    assert_eq!(read(&test, &a, "document.body.textContent"), "card");
    a.run_javascript_batch(vec![
        "window.batchLog='a';".into(),
        "throw Error('中断当前脚本');".into(),
        "const = ;".into(),
        "window.batchLog += 'b';".into(),
    ]);
    assert_eq!(read(&test, &a, "window.batchLog"), "ab");
    assert_eq!(read(&test, &b, "typeof window.batchLog"), "undefined");
    assert_eq!(read(&test, &a, "window.localName = 'first'"), "first");
    assert_eq!(read(&test, &b, "typeof window.localName"), "undefined");
    assert_eq!(read(&test, &b, "window.localName = 'second'"), "second");
    b.sync_shared_viewports(size, &[(&b, upper)]).unwrap();
    assert_eq!(read(&test, &a, "document.visibilityState"), "hidden");
    assert_eq!(read(&test, &b, "document.visibilityState"), "visible");
    drop(a);
    let c = new_card();
    b.sync_shared_viewports(size, &[(&b, upper), (&c, lower)])
        .unwrap();
    assert_eq!(read(&test, &c, "typeof window.localName"), "undefined");
    assert_eq!(read(&test, &b, "window.localName"), "second");
    let other = WebViewBuilder::new(test.servo(), context.clone())
        .local_script_group(1)
        .delegate(Rc::new(WebViewDelegateImpl::default()))
        .url(Url::from_file_path(&path).unwrap())
        .build();
    other
        .sync_shared_viewports(size, &[(&b, upper), (&other, lower)])
        .unwrap();
    assert_eq!(read(&test, &other, "typeof window.localName"), "undefined");
    drop(b);
    drop(c);
    assert_eq!(read(&test, &other, "document.body.textContent"), "card");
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
    let changes = "window.states = []; document.addEventListener('visibilitychange', () => states.push(document.visibilityState))";
    evaluate_javascript(&test, b.clone(), changes).unwrap();
    b.hide();
    b.hide();
    WebView::set_shared_viewports(small, &[(&a, first)]).unwrap();
    assert!(b.viewport_rect().is_empty());
    let failed = Rc::new(std::cell::Cell::new(false));
    let out = failed.clone();
    b.take_screenshot(None, move |result| out.set(result.is_err()));
    check_pixels(&capture(&test, &a, None), 200, 150, [255, 0, 0]);
    assert!(failed.get());
    assert_eq!(read(&test, &a, "document.visibilityState"), "visible");
    assert_eq!(read(&test, &b, "String(document.hidden)"), "true");
    WebView::set_shared_viewports(large, &both).unwrap();
    b.show();
    check_pixels(&capture(&test, &b, None), 200, 150, [0, 0, 255]);
    assert_eq!(read(&test, &b, scroll), "50");
    assert_eq!(read(&test, &b, "states.join(',')"), "hidden,visible");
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

#[test]
fn sync_visible_set_is_atomic_and_retains_parked_pages() {
    let test = ServoTest::new();
    let output = Rc::new(SoftwareRenderingContext::new_retained(PhysicalSize::new(1, 1)).unwrap());
    let context: Rc<dyn RenderingContext> = output.clone();
    let a = open(&test, &context, "red", 1.);
    let b = open(&test, &context, "blue", 1.);
    let size = PhysicalSize::new(360, 300);
    let first = region(0, 0, 360, 150);
    let second = region(0, 150, 360, 150);
    let both = [(&a, first), (&b, second)];
    a.sync_shared_viewports(size, &both).unwrap();
    assert_eq!(read(&test, &a, "document.body.style.background"), "red");
    assert_eq!(read(&test, &b, "document.body.style.background"), "blue");
    evaluate_javascript(&test, a.clone(), "window.counter=123").unwrap();
    check_pixels(&capture(&test, &a, None), 360, 150, [255, 0, 0]);

    let half = PhysicalSize::new(360, 150);
    assert_eq!(
        a.sync_shared_viewports(half, &[(&b, first), (&a, first)]),
        Err(SharedViewportError::Overlap)
    );
    let other = open(&test, &test.rendering_context, "green", 1.);
    assert_eq!(
        a.sync_shared_viewports(half, &[(&other, first)]),
        Err(SharedViewportError::DifferentContext)
    );
    assert_eq!(output.size(), size);
    assert_eq!(a.viewport_rect(), first);
    assert_eq!(b.viewport_rect(), second);
    check_pixels(&capture(&test, &b, None), 360, 150, [0, 0, 255]);

    a.sync_shared_viewports(half, &[(&b, first)]).unwrap();
    assert!(a.viewport_rect().is_empty());
    assert_eq!(b.viewport_rect(), first);
    check_pixels(&capture(&test, &b, None), 360, 150, [0, 0, 255]);
    b.sync_shared_viewports(PhysicalSize::new(0, 0), &[])
        .unwrap();
    assert_eq!(output.size(), PhysicalSize::new(1, 1));
    assert!(b.viewport_rect().is_empty());
    assert_eq!(
        read(
            &test,
            &a,
            "JSON.stringify([innerWidth,innerHeight,counter])"
        ),
        "[360,150,123]"
    );
    let before = b.retained_scene_stats();
    b.sync_shared_viewports(size, &both).unwrap();
    assert!(b.retained_scene_stats()[1] > before[1]);
    check_pixels(&capture(&test, &a, None), 360, 150, [255, 0, 0]);
    check_pixels(&capture(&test, &b, None), 360, 150, [0, 0, 255]);
}

#[test]
fn compositor_band_keeps_layout_and_moves_hit_testing() {
    let test = ServoTest::new();
    let output = Rc::new(SoftwareRenderingContext::new_retained(PhysicalSize::new(1, 1)).unwrap());
    let context: Rc<dyn RenderingContext> = output.clone();
    let a = open(&test, &context, "red", 2.);
    let b = open(&test, &context, "blue", 1.);
    let size = PhysicalSize::new(360, 300);
    let both = [(&a, region(0, 0, 360, 150)), (&b, region(0, 150, 360, 150))];
    a.sync_shared_viewports(size, &both).unwrap();
    assert_eq!(read(&test, &a, "document.body.style.background"), "red");
    evaluate_javascript(&test, a.clone(), r#"
        document.documentElement.style.background = "white";
        document.body.style.cssText = "position:fixed;left:0;top:0;width:100%;height:900px;margin:0;background:red";
        document.body.innerHTML = "<div id='target' style='margin-top:400px;height:120px;background:lime'></div>";
        target.onclick = () => window.found = true;"#).unwrap();
    check_pixels(&capture(&test, &a, None), 360, 150, [255, 0, 0]);
    assert!(a.set_shared_band(400, 1800));
    check_pixels(&capture(&test, &a, None), 360, 150, [255, 0, 0]);
    let before = a.retained_scene_stats();
    assert!(a.set_shared_band(800, 1800));
    // 仅改变位移时不应构建新根列表。恢复旧分区时必须应用最新位移。
    assert_eq!(a.retained_scene_stats()[2], before[2]);
    check_pixels(&capture(&test, &a, None), 360, 150, [0, 255, 0]);
    assert!(!a.shared_geometry_pending());
    a.sync_shared_viewports(size, &[(&b, both[0].1), (&a, both[1].1)])
        .unwrap();
    check_pixels(&capture(&test, &a, None), 360, 150, [0, 255, 0]);
    assert!(a.set_shared_band(0, 1800));
    assert!(a.set_shared_band(800, 1800));
    a.sync_shared_viewports(size, &both).unwrap();
    check_pixels(&capture(&test, &a, None), 360, 150, [0, 255, 0]);
    assert!(!b.shared_geometry_pending());
    check_pixels(&capture(&test, &b, None), 360, 150, [0, 0, 255]);
    assert_eq!(
        read(
            &test,
            &a,
            "JSON.stringify([innerHeight, target.getBoundingClientRect().top])"
        ),
        "[75,400]"
    );
    click_at_point(&a, DevicePoint::new(60., 80.), MouseButton::Primary);
    let start = Instant::now();
    while read(&test, &a, "String(window.found)") != "true"
        && start.elapsed() < Duration::from_secs(2)
    {}
    assert_eq!(read(&test, &a, "String(window.found)"), "true");
    assert!(!a.set_shared_band(2000, 1800));
    assert!(a.set_shared_band(0, 0));
    check_pixels(&capture(&test, &a, None), 360, 150, [255, 0, 0]);
}

#[test]
fn paced_frames_preserve_final_content_and_release_waiters() {
    let test = ServoTest::new();
    let context: Rc<dyn RenderingContext> =
        Rc::new(SoftwareRenderingContext::new_retained(PhysicalSize::new(1, 1)).unwrap());
    let a = open(&test, &context, "red", 1.);
    let b = open(&test, &context, "blue", 1.);
    let size = PhysicalSize::new(240, 160);
    let regions = [(&a, region(0, 0, 240, 80)), (&b, region(0, 80, 240, 80))];
    a.sync_shared_viewports(size, &regions).unwrap();
    a.set_shared_frame_pacing(true);
    assert_eq!(read(&test, &a, "document.body.style.background"), "red");
    assert_eq!(read(&test, &b, "document.body.style.background"), "blue");
    for color in ["yellow", "pink", "green", "lime"] {
        let js = format!("document.body.style.background='{color}'");
        assert_eq!(read(&test, &a, &js), color);
    }
    check_pixels(&capture(&test, &a, None), 240, 80, [0, 255, 0]);
    check_pixels(&capture(&test, &b, None), 240, 80, [0, 0, 255]);
    assert_eq!(a.shared_frame_stats(), b.shared_frame_stats());
    assert!(a.shared_frame_stats()[2] > 0);
    b.set_shared_frame_pacing(false);
    a.sync_shared_viewports(PhysicalSize::new(1, 1), &[])
        .unwrap();
    a.sync_shared_viewports(size, &regions).unwrap();
    check_pixels(&capture(&test, &a, None), 240, 80, [0, 255, 0]);
}

#[test]
fn uniform_run_append_matches_fresh_layout() {
    let test = ServoTest::new();
    let context: Rc<dyn RenderingContext> =
        Rc::new(SoftwareRenderingContext::new_retained(PhysicalSize::new(1, 1)).unwrap());
    let a = open(&test, &context, "white", 1.);
    let b = open(&test, &context, "white", 1.);
    let size = PhysicalSize::new(360, 480);
    a.sync_shared_viewports(
        size,
        &[(&a, region(0, 0, 360, 240)), (&b, region(0, 240, 360, 240))],
    )
    .unwrap();
    for view in [&a, &b] {
        assert_eq!(read(&test, view, "document.body.style.background"), "white");
        assert_eq!(
            read(
                &test,
                view,
                "document.body.replaceChildren(document.createTextNode('')); 'ok'"
            ),
            "ok"
        );
    }
    let mut full = String::new();
    for suffix in [
        "流式中文正文逐步增长",
        "原始排版逐字追加一行",
        "。",
        "Hi",
        "，Hello 123，混排继续。下一行测量",
        "ABC 中文，中文。 你好。",
        "\u{fe0f}",
        "א",
        "换行",
    ] {
        full.push_str(suffix);
        let append =
            format!("document.body.firstChild.appendData('{suffix}');document.body.textContent");
        let reset = format!("document.body.textContent='{full}'");
        assert_eq!(read(&test, &a, &append), full);
        assert_eq!(read(&test, &b, &reset), full);
        let lhs = capture(&test, &a, None);
        let rhs = capture(&test, &b, None);
        assert!(lhs == rhs, "增量与重新排版的像素不一致 {full}");
    }
    assert_eq!(a.renderer_bytes(), b.renderer_bytes());
}

#[test]
fn stable_lines_match_unbatched_glyphs_and_ranges() {
    let test = ServoTest::new();
    let context: Rc<dyn RenderingContext> =
        Rc::new(SoftwareRenderingContext::new_retained(PhysicalSize::new(1, 1)).unwrap());
    let a = open(&test, &context, "white", 1.);
    let b = open(&test, &context, "white", 1.);
    a.sync_shared_viewports(
        PhysicalSize::new(360, 480),
        &[(&a, region(0, 0, 360, 240)), (&b, region(0, 240, 360, 240))],
    )
    .unwrap();
    // 对照组使用额外的行内盒，强制原排版路径。两者共享同一份字体样式。
    for (view, child) in [
        (&a, "document.body"),
        (
            &b,
            "document.body.appendChild(document.createElement('span'))",
        ),
    ] {
        assert_eq!(
            read(
                &test,
                view,
                &format!(
                    "document.body.replaceChildren();window.n={child}.appendChild(document.createTextNode(''));'ok'"
                )
            ),
            "ok"
        );
    }
    let measure = r#"
        JSON.stringify(Array.from(n.data, (_, i) => {
            const r = document.createRange();
            r.setStart(n, i);r.setEnd(n, i+1);
            const b = r.getBoundingClientRect();
            return [b.x,b.y,b.width,b.height];
        }))
    "#;
    // 仅 A 提前收到正文。B 始终使用原路径，尚未显示的后缀不能影响截图或选区。
    read(
        &test,
        &a,
        "document.body.style.setProperty('--dfx-live-tail','1');document.body.style.setProperty('--dfx-stream-plan','稳定行逐步增加字形'.repeat(7)+'跨越旧行末的变化'+'尚未显示'.repeat(20));'ok'",
    );
    for (width, change) in [
        (293, "n.appendData('稳定行逐步增加字形'.repeat(4))"),
        (293, "n.appendData('稳定行逐步增加字形')"),
        (293, "n.appendData('稳定行逐步增加字形'.repeat(2))"),
        (293, "n.appendData('跨越旧行末的变化')"),
        (293, "n.replaceData(13, 1, '图')"),
        (293, "n.appendData('无预告追加')"),
        (293, "n.appendData('分段绘制'.repeat(10))"),
        (293, "n.appendData('再接一段')"),
        (293, "n.appendData('复用封闭前缀'.repeat(8))"),
        (293, "n.deleteData(64, n.length - 64)"),
        (293, "n.appendData('封')"),
        (293, "n.appendData('边界后补字')"),
        (293, "n.replaceData(0, 1, '换')"),
        (293, "n.appendData('另起一段')"),
        // 复用只覆盖字形位置。颜色和基线变化必须立即生效，也不能揭示计划中的后缀。
        (293, "document.body.style.color='rgb(30,75,210)'"),
        (293, "document.body.style.paddingTop='3px'"),
        (293, "n.replaceData(33,1,'月')"),
        (293, "n.appendData('新的尾行')"),
        (213, "n.appendData('卡片宽度改变')"),
        (213, "n.deleteData(26, 19)"),
        (218, "document.body.style.letterSpacing='0.5px'"),
        (218, "n.appendData('，A 中英混合。')"),
        (193, "n.data='开始。'+'正文'.repeat(15)"),
        (193, "n.appendData('。'+'正文'.repeat(48))"),
        (69, "n.appendData('越过换行处')"),
        (47, "n.appendData('放不下首字')"),
        (193, "n.replaceData(0, 1, '变')"),
        (193, "n.appendData('，在行尾接上标点。')"),
        (193, "n.appendData('换行、测量：字形；位置！'.repeat(4))"),
        (193, "n.appendData('问号？')"),
        (193, "n.replaceData(3, 1, '变')"),
        (164, "n.appendData('字号与行宽')"),
        (164, "n.appendData('。A')"),
        // 两次穿过追加接缝。逐字矩形、可见像素和跨接缝选区都应与普通排版一致。
        (
            269,
            "document.body.style.letterSpacing='normal';n.data='一二三四五六七八九十'.repeat(7)",
        ),
        (269, "n.appendData('江河湖海'.repeat(15))"),
        (269, "n.appendData('正文'.repeat(24))"),
        (269, "getSelection().setBaseAndExtent(n,27,n,66)"),
        (
            211,
            "getSelection().removeAllRanges();n.replaceData(33,1,'图')",
        ),
        (211, "n.deleteData(50,90)"),
    ] {
        let js = format!("document.body.style.width='{width}px';{change};{measure}");
        let geometry = read(&test, &a, &js);
        assert_eq!(geometry, read(&test, &b, &js), "{change}");
        assert!(
            capture(&test, &a, None) == capture(&test, &b, None),
            "稳定行像素差异 {change}"
        );
    }
}
