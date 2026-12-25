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
    let shared = number("VIEW_SHARED", 0) == 1;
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
            if shared {
                view.show_exclusively();
            }
            view.resize(size);
            let script = format!(
                "document.body.style.background = 'green'; \
                 const row = '<section><b>Servo {index}</b> 中文渲染测试</section>'; \
                 document.body.insertAdjacentHTML('beforeend', row.repeat({rows}))"
            );
            evaluate_javascript(&test, view.clone(), script).unwrap();
            let start = Instant::now();
            test.spin(|| !delegate.0.get() && start.elapsed() < Duration::from_secs(5));
            assert!(delegate.0.get());
            settle();
            sample("loaded", index);
            for _ in 0..2 {
                context.make_current().unwrap();
                context.prepare_for_rendering();
                view.paint();
                context.prepare_for_rendering();
                context.present_iosurface().unwrap();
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
