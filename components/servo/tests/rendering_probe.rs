/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

mod common;

use servo::{JSValue, Preferences, WebViewBuilder};
use url::Url;

use crate::common::{ServoTest, evaluate_javascript};

fn run_probe(css_enabled: bool) {
    let prefs = Preferences {
        layout_css_anchor_positioning_enabled: css_enabled,
        layout_css_container_queries_enabled: css_enabled,
        ..Preferences::default()
    };
    let test = ServoTest::new_with_builder(|builder| builder.preferences(prefs));
    let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
        .url(Url::parse("data:text/html,<!doctype html><body>").unwrap())
        .build();
    let result = evaluate_javascript(
        &test,
        view,
        include_str!("../../../etc/ci/performance/rendering_probe.js"),
    )
    .unwrap();
    let JSValue::String(json) = result else {
        panic!("渲染探针未返回 JSON");
    };
    println!("SERVO_PROBE={json}");
}

#[test]
#[ignore = "手动运行渲染基准"]
fn default_css() {
    run_probe(false);
}

#[test]
#[ignore = "手动运行渲染基准"]
fn extended_css() {
    run_probe(true);
}

#[test]
fn anchor_name_added_after_first_layout() {
    let prefs = Preferences {
        layout_css_anchor_positioning_enabled: true,
        ..Preferences::default()
    };
    let test = ServoTest::new_with_builder(|builder| builder.preferences(prefs));
    let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
        .url(Url::parse("data:text/html,<!doctype html><body>").unwrap())
        .build();
    let result = evaluate_javascript(
        &test,
        view,
        r#"
        document.body.innerHTML = `<div style="position:relative">
            <div style="width:72px;height:30px"></div>
            <div style="position:absolute;position-anchor:--pin;left:anchor(right,2px);top:anchor(--other bottom,3px)"></div>
        </div>`;
        const [pin, box] = document.body.firstElementChild.children;
        const pos = () => [box.offsetLeft, box.offsetTop];
        const positions = [pos()];
        pin.style.setProperty("anchor-name", "--pin");
        positions.push(pos());
        pin.style.setProperty("anchor-name", "--pin, --other");
        positions.push(pos());
        pin.remove();
        positions.push(pos());
        JSON.stringify(positions)
    "#,
    );
    assert_eq!(
        result,
        Ok(JSValue::String("[[2,3],[72,3],[72,30],[2,3]]".into()))
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "手动测量独立或共享绘图上下文的内存增量"]
fn webview_footprint() {
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use dpi::PhysicalSize;
    use profile::system_reporter::physical_footprint;
    use servo::{RenderingContext, SoftwareRenderingContext};

    #[derive(Default)]
    struct FrameReady(std::cell::Cell<bool>);
    impl servo::WebViewDelegate for FrameReady {
        fn notify_new_frame_ready(&self, _: servo::WebView) {
            self.0.set(true);
        }
    }

    let number =
        |name, default| std::env::var(name).map_or(default, |value| value.parse::<u32>().unwrap());
    let size = PhysicalSize::new(number("VIEW_WIDTH", 800), number("VIEW_HEIGHT", 360));
    let count = number("VIEW_COUNT", 6);
    let rows = number("VIEW_ROWS", 0);
    assert!(count >= 2 && size.width > 0 && size.height > 0);
    let sample = |stage: &str, n: u32| {
        let bytes = physical_footprint().unwrap();
        println!("FOOTPRINT {stage} {n} {bytes}");
        bytes
    };
    sample("start", 0);
    let test = ServoTest::new();
    let settle = || {
        let start = Instant::now();
        test.spin(|| start.elapsed() < Duration::from_millis(100));
    };
    settle();
    sample("engine", 0);
    let tiled = number("VIEW_TILED", 0) == 1;
    let synchronous = number("VIEW_SYNC", 0) == 1;
    if tiled {
        let mode = if synchronous { "tiled_sync" } else { "tiled" };
        println!("VIEW_MODE={mode}");
        assert!(
            size.height
                .checked_mul(count)
                .is_some_and(|height| height <= i32::MAX as u32)
        );
    }
    let shared = tiled || number("VIEW_SHARED", 0) == 1;
    let url = Url::parse(concat!(
        "data:text/html,<!doctype html><body style='margin:0'>",
        "<div style='padding:12px'>Servo 渲染测试</div>"
    ))
    .unwrap();
    let cycles = number("VIEW_CYCLES", 1);
    assert!(cycles > 0);
    // 默认只报告超标，显式设置预算时才作为回归断言。
    let limit = std::env::var("VIEW_MAX_BYTES")
        .ok()
        .map(|value| value.parse::<usize>().unwrap());
    let budget = limit.unwrap_or(10_000_000);
    let mut max_delta = 0;
    for cycle in 1..=cycles {
        let mut active: Vec<(servo::WebView, Rc<SoftwareRenderingContext>)> = Vec::new();
        let mut previous = None;
        for index in 1..=count {
            let context = if shared && let Some((_, context)) = active.last() {
                context.clone()
            } else if tiled {
                Rc::new(
                    SoftwareRenderingContext::new_for_compositing(PhysicalSize::new(1, 1)).unwrap(),
                )
            } else {
                Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(1, 1)).unwrap())
            };
            context.make_current().unwrap();
            sample("context", index);
            let delegate = Rc::new(FrameReady::default());
            let view = WebViewBuilder::new(test.servo(), context.clone())
                .delegate(delegate.clone())
                .url(url.clone())
                .build();
            if tiled {
                let views: Vec<_> = active
                    .iter()
                    .map(|(v, _)| v)
                    .chain(std::iter::once(&view))
                    .enumerate()
                    .map(|(i, v)| {
                        let top = i as i32 * size.height as i32;
                        let rect = servo::DeviceIntRect::from_origin_and_size(
                            servo::DeviceIntPoint::new(0, top),
                            servo::DeviceIntSize::new(size.width as i32, size.height as i32),
                        );
                        (v, rect)
                    })
                    .collect();
                servo::WebView::set_shared_viewports(
                    PhysicalSize::new(size.width, size.height * index),
                    &views,
                )
                .unwrap();
            } else {
                if shared {
                    view.show_exclusively();
                }
                view.resize(size);
            }
            let background = if tiled {
                format!("rgb({},64,32)", index % 255)
            } else {
                "green".to_owned()
            };
            let script = format!(
                "document.body.style.background = '{background}'; \
                 const row = '<section><b>Servo {index}</b> 中文渲染测试</section>'; \
                 document.body.insertAdjacentHTML('beforeend', row.repeat({rows}))"
            );
            evaluate_javascript(&test, view.clone(), script).unwrap();
            let start = Instant::now();
            test.spin(|| !delegate.0.get() && start.elapsed() < Duration::from_secs(5));
            assert!(delegate.0.get());
            settle();
            sample("loaded", index);
            let mut last_surface = None;
            for _ in 0..2 {
                context.make_current().unwrap();
                context.prepare_for_rendering();
                view.paint();
                context.prepare_for_rendering();
                if tiled {
                    // 每次合成确认所有页面都仍然可见，避免把隐藏页计入同屏指标。
                    for page in 1..=index {
                        let y = (index - page) * size.height;
                        let rect = servo::DeviceIntRect::from_origin_and_size(
                            servo::DeviceIntPoint::new(size.width as i32 - 1, y as i32),
                            servo::DeviceIntSize::new(1, 1),
                        );
                        let pixel = context.read_to_image(rect).unwrap();
                        assert_eq!(&pixel.get_pixel(0, 0).0[..3], &[(page % 255) as u8, 64, 32]);
                    }
                }
                if synchronous {
                    context
                        .with_current_iosurface(|surface| {
                            assert_eq!(surface.0.width(), size.width as usize);
                            assert_eq!(
                                surface.0.height(),
                                (size.height * if tiled { index } else { 1 }) as usize
                            );
                            let id = surface.0.id();
                            if let Some(last) = last_surface.replace(id) {
                                assert_eq!(last, id);
                            }
                        })
                        .unwrap();
                } else {
                    context.present_iosurface().unwrap();
                }
            }
            settle();
            let bytes = sample("paint", index);
            if let Some(last) = previous.replace(bytes) {
                let delta = bytes.saturating_sub(last);
                max_delta = max_delta.max(delta);
                if delta > budget {
                    println!(
                        "新增视图超标 轮次={cycle} 页号={index} 增量={delta} 预算={budget} 超出={} 字节",
                        delta - budget
                    );
                }
            }
            active.push((view, context));
        }
        let frames = number("VIEW_COMPOSITES", 0);
        if frames > 0 {
            // 只测已就绪的静态场景。共享画布合成一次，独立画布各合成一次。
            let outputs = if shared {
                &active[active.len() - 1..]
            } else {
                &active[..]
            };
            let mut timings = Vec::new();
            for frame in 0..frames + 8 {
                let start = Instant::now();
                for (view, context) in outputs {
                    view.paint();
                    if synchronous {
                        context.with_current_iosurface(|_| {}).unwrap();
                    } else {
                        context.present_iosurface().unwrap();
                    }
                }
                if frame >= 8 {
                    timings.push(start.elapsed().as_micros());
                }
            }
            timings.sort_unstable();
            let percentile = |p: usize| timings[(timings.len() * p).div_ceil(100) - 1];
            println!(
                "COMPOSITE_US frames={frames} p50={} p95={}",
                percentile(50),
                percentile(95)
            );
        }
        for (view, context) in &active {
            context.make_current().unwrap();
            view.resize(PhysicalSize::new(1, 1));
            view.hide();
        }
        settle();
        sample("idle", count);
        drop(active);
        settle();
        sample("closed", 0);
        if cycles > 1 {
            let start = Instant::now();
            test.spin(|| start.elapsed() < Duration::from_secs(2));
            sample("settled", cycle);
        }
    }
    println!("MAX_ADDITIONAL_VIEW_BYTES={max_delta}");
    if let Some(limit) = limit {
        assert!(max_delta <= limit, "新增视图超过内存预算");
    }
}

#[test]
fn shared_context_restores_pixels_and_state() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use dpi::PhysicalSize;
    use servo::WebView;

    let test = ServoTest::new();
    let open = |color: &str| {
        let delegate = Rc::new(common::WebViewDelegateImpl::default());
        let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
            .delegate(delegate.clone())
            .url(
                Url::parse(
                    "data:text/html,<!doctype html><body style='margin:0'><canvas width='500' height='500'></canvas>",
                )
                .unwrap(),
            )
            .build();
        view.show_exclusively();
        evaluate_javascript(
            &test,
            view.clone(),
            format!(
                "const ctx = document.querySelector('canvas').getContext('2d'); \
                 ctx.fillStyle = '{color}'; ctx.fillRect(0,0,500,500); window.savedColor = '{color}'"
            ),
        )
        .unwrap();
        (view, delegate)
    };
    let check = |view: &WebView, color: &str, rgb: [u8; 3]| {
        let result = Rc::new(RefCell::new(None));
        let out = result.clone();
        view.take_screenshot(None, move |image| *out.borrow_mut() = Some(image.unwrap()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        test.spin(|| result.borrow().is_none() && std::time::Instant::now() < deadline);
        let image = result.take().unwrap();
        for xy in [10, 255, 256, 490] {
            let pixel = image.get_pixel(xy, xy);
            assert_eq!([pixel[0], pixel[1], pixel[2]], rgb);
        }
        assert_eq!(
            evaluate_javascript(&test, view.clone(), "window.savedColor"),
            Ok(JSValue::String(color.into()))
        );
    };
    let (first, first_delegate) = open("red");
    check(&first, "red", [255, 0, 0]);
    first_delegate.reset();
    let (second, second_delegate) = open("blue");
    check(&second, "blue", [0, 0, 255]);
    assert!(!first_delegate.new_frame_ready.get());
    second_delegate.reset();
    first.show_exclusively();
    check(&first, "red", [255, 0, 0]);
    assert!(!second_delegate.new_frame_ready.get());
    first.resize(PhysicalSize::new(1, 1));
    first.hide();
    let start = std::time::Instant::now();
    test.spin(|| start.elapsed() < std::time::Duration::from_millis(100));
    second.resize(PhysicalSize::new(500, 500));
    second.show_exclusively();
    check(&second, "blue", [0, 0, 255]);
    drop(second);
    first.show_exclusively();
    check(&first, "red", [255, 0, 0]);
}
