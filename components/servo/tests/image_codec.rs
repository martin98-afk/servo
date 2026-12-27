/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

mod common;

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};

use base64::prelude::*;
use servo::{ImageCodec, ImageFrame, ImageMetadata, PixelFormat, Preferences, WebViewBuilder};
use url::Url;

use crate::common::{
    ServoTest, WebViewDelegateImpl, show_webview_and_wait_for_rendering_to_be_ready,
};

const TESTIMAGE: &str = "testimage";
const PNG_START_BYTES: [u8; 8] = [0x89 as u8, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

/// Only test that it gets the correct images
struct DummyImageDecoder {
    decoded_image_count: Arc<AtomicU16>,
    decoded_bytes: Vec<u8>,
}

impl ImageCodec for DummyImageDecoder {
    fn decode_image(&self, buffer: &[u8]) -> Option<servo::DecodedRasterImage> {
        let decoded_image_count = self.decoded_image_count.fetch_add(1, Ordering::SeqCst);
        if decoded_image_count == 0 {
            assert_eq!(buffer, self.decoded_bytes);
        }
        // We need this as otherwise the rendering will fail
        Some(servo::DecodedRasterImage {
            metadata: ImageMetadata {
                width: 1,
                height: 1,
            },
            format: PixelFormat::BGRA8,
            bytes: PNG_START_BYTES.to_vec(),
            frames: vec![ImageFrame {
                delay: None,
                byte_range: 0..PNG_START_BYTES.len(),
                width: 1,
                height: 1,
            }],
            is_opaque: true,
            loop_count: None,
        })
    }
}

#[test]
/// Test if we use the provided image codec for normal webpages.
fn test_use_proper_image_codec() {
    let mut decoded_bytes = PNG_START_BYTES.to_vec();
    decoded_bytes.append(&mut TESTIMAGE.to_owned().into_bytes());

    let decoded_image_count = Arc::new(AtomicU16::new(0));
    let image_codec = Arc::new(DummyImageDecoder {
        decoded_image_count: decoded_image_count.clone(),
        decoded_bytes: decoded_bytes.clone(),
    });
    let base64_encoded = BASE64_STANDARD.encode(decoded_bytes);

    let mut preferences = Preferences::default();
    preferences.dom_canvas_capture_enabled = true;
    preferences.dom_serviceworker_enabled = true;
    preferences.dom_offscreen_canvas_enabled = true;

    let servo_test = ServoTest::new_with_builder(|builder| {
        builder.image_decoder(image_codec).preferences(preferences)
    });
    let delegate = Rc::new(WebViewDelegateImpl::default());
    let webview = WebViewBuilder::new(servo_test.servo(), servo_test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(
            Url::parse(&format!(
                "data:text/html,\
                     <!DOCTYPE html>\
                     <image src=\"data:image/png;base64,{}\"/>",
                base64_encoded,
            ))
            .unwrap(),
        )
        .build();

    show_webview_and_wait_for_rendering_to_be_ready(&servo_test, &webview, &delegate);
    assert_eq!(decoded_image_count.load(Ordering::SeqCst), 1);

    // Testing normal canvas
    let webview = WebViewBuilder::new(servo_test.servo(), servo_test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(
            Url::parse(
                "data:text/html,
                <!DOCTYPE html>
                <canvas id=\"myCanvas\"/>
                <script>
                const canvas = document.getElementById(\"myCanvas\");
                ctx = canvas.getContext(\"2d\");
                image = new Image();
                image.onload = () => {
                  Promise.all([
                    createImageBitmap(image, 0, 0, 32, 32),
                    createImageBitmap(image, 32, 0, 32, 32),
                  ]).then((sprites) => {
                    ctx.drawImage(sprites[0], 0, 0);
                    ctx.drawImage(sprites[1], 32, 32);
                    ctx.drawImage(sprites[2], 64, 64);
                  });
                };

                image.src = \"data:image/png;base64,iVBORw0KGgp0ZXN0aW1hZ2U=\"
                </script>",
            )
            .unwrap(),
        )
        .build();
    show_webview_and_wait_for_rendering_to_be_ready(&servo_test, &webview, &delegate);
    assert_eq!(decoded_image_count.load(Ordering::SeqCst), 2);
}

#[cfg(target_os = "macos")]
#[test]
fn test_svg_fallback_uses_selected_face() {
    let test = ServoTest::new();
    let delegate = Rc::new(WebViewDelegateImpl::default());
    let mut html = "<!doctype html><body style='margin:0'>".to_string();
    for (family, weight) in [
        ("Times", 400),
        ("Times, Arial", 400),
        ("Helvetica", 400),
        ("Helvetica", 700),
    ] {
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="160" height="50">
        <rect width="160" height="50" fill="white"/>
        <text x="0" y="40" font-family="{family}" font-size="38" font-weight="{weight}">中文测试</text></svg>"#
        );
        html.push_str(&format!(
            "<img style='display:block' src='data:image/svg+xml;base64,{}'>",
            BASE64_STANDARD.encode(svg)
        ));
    }
    let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(
            Url::parse(&format!(
                "data:text/html;base64,{}",
                BASE64_STANDARD.encode(html)
            ))
            .unwrap(),
        )
        .build();
    show_webview_and_wait_for_rendering_to_be_ready(&test, &view, &delegate);
    let result = Rc::new(std::cell::RefCell::new(None));
    let out = result.clone();
    view.take_screenshot(None, move |image| *out.borrow_mut() = Some(image.unwrap()));
    test.spin(|| result.borrow().is_none());
    let image = result.take().unwrap();
    let rows =
        [0, 1, 2, 3].map(|i| image::imageops::crop_imm(&image, 0, i * 50, 160, 50).to_image());
    let ink = rows.each_ref().map(|row| {
        row.pixels()
            .filter(|pixel| pixel[0] < 128 && pixel[1] < 128 && pixel[2] < 128)
            .count()
    });
    assert!(ink.iter().all(|count| *count > 0));
    // 未被选中的 Arial 不能改变 Times 的中文回退风格。
    assert!(rows[0] == rows[1]);
    // 常规与粗体不能复用同一字形。
    assert!(rows[2] != rows[3]);
}

#[test]
fn svg_color_after_moving_shadow_host() {
    let test = ServoTest::new();
    let delegate = Rc::new(WebViewDelegateImpl::default());
    let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(Url::parse("data:text/html,<!doctype html><body style='margin:0'><div></div><div style='color:red'></div>").unwrap())
        .build();
    show_webview_and_wait_for_rendering_to_be_ready(&test, &view, &delegate);
    common::evaluate_javascript(&test, view.clone(), r#"
        const [oldParent, wrapper] = document.body.children;
        const svg = '<svg style="display:block" width="20" height="20"><rect width="20" height="20" fill="currentColor"/></svg>';
        const host = document.createElement('div');
        host.attachShadow({mode:'open'}).innerHTML = svg;
        oldParent.append(host);
        wrapper.innerHTML = '<div><span></span></div>' + svg;
        wrapper.prepend(host);
    "#).unwrap();

    // 等待异步栅格化完成，检查移动后的影子树和普通兄弟节点。
    let check_color = |expected: [u8; 3]| {
        let start = std::time::Instant::now();
        loop {
            let result = Rc::new(std::cell::RefCell::new(None));
            let out = result.clone();
            view.take_screenshot(None, move |image| *out.borrow_mut() = Some(image.unwrap()));
            test.spin(|| result.borrow().is_none());
            let image = result.take().unwrap();
            let colors = [10, 30].map(|y| {
                let pixel = image.get_pixel(10, y);
                [pixel[0], pixel[1], pixel[2]]
            });
            if colors == [expected; 2] {
                break;
            }
            if start.elapsed().as_secs() >= 3 {
                assert_eq!(colors, [expected; 2]);
            }
        }
    };
    check_color([255, 0, 0]);
    common::evaluate_javascript(
        &test,
        view.clone(),
        "wrapper.setAttribute('style', 'color:blue')",
    )
    .unwrap();
    check_color([0, 0, 255]);
}

#[test]
fn inline_svg_paints_during_continuous_mutations() {
    use std::time::{Duration, Instant};

    use servo::{DeviceIntPoint, DeviceIntRect, DeviceIntSize};

    let test = ServoTest::new();
    let delegate = Rc::new(WebViewDelegateImpl::default());
    let html = r#"<!doctype html><body style="margin:0">
        <svg width="500" height="500" viewBox="0 0 500 500">
          <rect width="500" height="500" fill="black"/>
        </svg>
        <script>
        const box = document.querySelector('rect');
        let frame = 0, running = true;
        function tick() {
            if (!running) return;
            box.setAttribute('fill', 'rgb(' + (++frame % 200 + 20) + ',0,0)');
            requestAnimationFrame(tick);
        }
        tick();
        </script>"#;
    let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(
            Url::parse(&format!(
                "data:text/html;base64,{}",
                BASE64_STANDARD.encode(html)
            ))
            .unwrap(),
        )
        .build();
    view.show();

    // 直接读回合成结果，避免截图等待资源就绪时改变动画的刷新节奏。
    let sample = || {
        view.paint();
        let rect = DeviceIntRect::from_origin_and_size(
            DeviceIntPoint::new(250, 250),
            DeviceIntSize::new(1, 1),
        );
        test.rendering_context
            .read_to_image(rect)
            .unwrap()
            .get_pixel(0, 0)
            .0
    };
    let mut reds = std::collections::BTreeSet::new();
    let start = Instant::now();
    while reds.len() < 3 && start.elapsed() < Duration::from_secs(5) {
        test.servo().spin_event_loop();
        if delegate.new_frame_ready.replace(false) {
            let [r, g, b, _] = sample();
            if r > 0 && g == 0 && b == 0 {
                reds.insert(r);
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(reds.len() >= 3, "连续更新时只绘制了 {reds:?}");

    // 停止更新后，最后一次写入不能被未完成的旧帧覆盖。
    common::evaluate_javascript(
        &test,
        view.clone(),
        "running=false; box.setAttribute('fill','blue');",
    )
    .unwrap();
    let start = Instant::now();
    loop {
        test.servo().spin_event_loop();
        if delegate.new_frame_ready.replace(false) && sample() == [0, 0, 255, 255] {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "未绘制最后一次更新"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn svg_geometry_uses_live_path_data_and_clamps_distances() {
    let test = ServoTest::new();
    let delegate = Rc::new(WebViewDelegateImpl::default());
    let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(Url::parse("data:text/html,<!doctype html><svg><path/><circle r='10'/><polygon points='0,0 3,0 3,4'/></svg>").unwrap())
        .build();
    show_webview_and_wait_for_rendering_to_be_ready(&test, &view, &delegate);
    let result = common::evaluate_javascript(
        &test,
        view.clone(),
        r#"
        const p = document.querySelector('path');
        let empty = false;
        try { p.getPointAtLength(0) } catch (e) { empty = e.name === 'InvalidStateError' }
        p.setAttribute('d', 'M2 3 L5 7 L8 11');
        const ok = p.getTotalLength() === 10 && p.getPointAtLength(-1).x === 2 &&
            p.getPointAtLength(5).y === 7 && p.getPointAtLength(100).x === 8;
        p.setAttribute('d', 'M0 0 Q10 10 20 0');
        const mid = p.getPointAtLength(p.getTotalLength() / 2);
        p.setAttribute('transform', 'translate(90, 30)');
        const bounds = p.getBBox();
        const root = document.querySelector('svg');
        root.setAttribute('viewBox','0 0 300 400');
        const line = document.createElementNS(root.namespaceURI, 'line');
        root.appendChild(line);
        line.setAttribute('x2', '50%');
        line.setAttribute('y2', '50%');
        const rect = document.createElementNS(root.namespaceURI, 'rect');
        root.appendChild(rect);
        rect.setAttribute('width','80');
        rect.style.cssText = 'width: 20%; font-size: 15px';
        rect.setAttribute('height', '2em');
        const ring = document.createElementNS(root.namespaceURI, 'circle');
        root.appendChild(ring);
        ring.setAttribute('r', '10%');
        empty && ok && line.getTotalLength() === 250 && line.getPointAtLength(125).y === 100 &&
            rect.getTotalLength() === 180 && rect.getBBox().width === 60 &&
            bounds.x === 0 && bounds.width === 20 && bounds.height === 5 &&
            Math.abs(ring.getTotalLength() - Math.PI * 100 / Math.SQRT2) < .01 &&
            Math.abs(mid.y - 5) < 0.001 &&
            Math.abs(document.querySelector('circle').getTotalLength() - Math.PI * 20) < .01 &&
            document.querySelector('polygon').getTotalLength() === 12
    "#,
    )
    .unwrap();
    assert!(
        matches!(result, servo::JSValue::Boolean(true)),
        "{result:?}"
    );
}

#[test]
fn svg_presentation_variables_and_click_timing() {
    let test = ServoTest::new();
    let delegate = Rc::new(WebViewDelegateImpl::default());
    let html = r#"<!doctype html><body style="margin:0;--ink:blue">
        <svg id="stage" width="100" height="100" fill="red">
          <g><g fill="var(--ink)"><rect width="100" height="100"/></g></g>
          <g><rect width="20" height="20" fill="var(--absent, lime)">
            <animate attributeName="x" values="0;30" begin="stage.click" dur="0.15s" fill="freeze"/>
            <animate attributeName="x" values="30;60" begin="stage.click+0.15s" dur="0.15s" fill="freeze"/>
          </rect></g>
        </svg>"#;
    let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(
            Url::parse(&format!(
                "data:text/html;base64,{}",
                BASE64_STANDARD.encode(html)
            ))
            .unwrap(),
        )
        .build();
    view.show();
    show_webview_and_wait_for_rendering_to_be_ready(&test, &view, &delegate);
    let wait = |expected: [[u8; 3]; 2]| {
        let start = std::time::Instant::now();
        loop {
            test.servo().spin_event_loop();
            view.paint();
            let rect = servo::DeviceIntRect::from_origin_and_size(
                servo::DeviceIntPoint::new(0, 0),
                servo::DeviceIntSize::new(500, 500),
            );
            let image = test.rendering_context.read_to_image(rect).unwrap();
            let colors = [10, 70].map(|x| {
                let [r, g, b, _] = image.get_pixel(x, 10).0;
                [r, g, b]
            });
            if colors == expected {
                return;
            }
            if start.elapsed().as_secs() >= 5 {
                assert_eq!(colors, expected);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    let blue = [0, 0, 255];
    let green = [0, 255, 0];
    wait([green, blue]);
    common::evaluate_javascript(
        &test,
        view.clone(),
        "document.getElementById('stage').dispatchEvent(new MouseEvent('click'))",
    )
    .unwrap();
    wait([blue, green]);
    let attr = common::evaluate_javascript(
        &test,
        view.clone(),
        "document.querySelector('animate').getAttribute('begin')",
    )
    .unwrap();
    assert!(matches!(attr, servo::JSValue::String(s) if s == "stage.click"));
    let serialized = common::evaluate_javascript(
        &test,
        view.clone(),
        r#"
        const stage = document.getElementById('stage');
        const xml = new XMLSerializer().serializeToString(stage);
        xml.includes('stage.click+0.15s') && xml.includes('var(--ink)') &&
            stage.outerHTML.includes('var(--absent, lime)') && !xml.includes('style=')
        "#,
    )
    .unwrap();
    assert!(
        matches!(serialized, servo::JSValue::Boolean(true)),
        "{serialized:?}"
    );
}

#[test]
fn inline_svg_transforms_the_root_box_once() {
    let test = ServoTest::new();
    let delegate = Rc::new(WebViewDelegateImpl::default());
    let html = r#"<!doctype html><body style="margin:0">
        <svg width="200" height="100" style="transform-origin:0 0;transform:scale(0.5);fill:blue">
          <g style="transform:translate(100px,0)"><rect width="100" height="100"/></g>
        </svg>"#;
    let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(
            Url::parse(&format!(
                "data:text/html;base64,{}",
                BASE64_STANDARD.encode(html)
            ))
            .unwrap(),
        )
        .build();
    view.show();
    show_webview_and_wait_for_rendering_to_be_ready(&test, &view, &delegate);
    let result = Rc::new(std::cell::RefCell::new(None));
    let out = result.clone();
    view.take_screenshot(None, move |image| *out.borrow_mut() = Some(image.unwrap()));
    test.spin(|| result.borrow().is_none());
    let image = result.take().unwrap();
    // 子元素平移后占据右半边。若根缩放两次，蓝色会落到 x=25..50。
    let blue = |x| image.get_pixel(x, 15).0[..3] == [0, 0, 255];
    assert!(!blue(35) && blue(75) && !blue(125));
    let value = common::evaluate_javascript(
        &test,
        view.clone(),
        "document.querySelector('svg').style.transform",
    )
    .unwrap();
    assert!(matches!(value, servo::JSValue::String(s) if s.starts_with("scale(")));
}

#[test]
fn sandbox_blob_is_readable_only_by_its_creator() {
    use std::time::{Duration, Instant};

    use net::test_util::{make_body, make_server};

    let test = ServoTest::new();
    // localhost 是可信祖先。两个沙箱的源都序列化为 null，但它们不是同一个源。
    let (server, url) = make_server(|request, response| {
        let html = match request.uri().path() {
            "/owner" => {
                r#"<!doctype html><script>
                (async () => {
                    const url = URL.createObjectURL(new Blob(['texture']));
                    if (await (await fetch(url)).text() !== 'texture') throw Error('content');
                    const code = js => URL.createObjectURL(new Blob([js], {type:'text/javascript'}));
                    const mod = code('export default 42');
                    const task = code('postMessage(17)');
                    const values = await Promise.all([import(mod).then(m => m.default),
                        new Promise((resolve, reject) => {
                            const worker = new Worker(task);
                            worker.onmessage = e => { worker.terminate(); resolve(e.data); };
                            worker.onerror = () => reject(Error('worker'));
                        })]);
                    if (values.join() !== '42,17') throw Error('script');
                    URL.revokeObjectURL(mod);
                    URL.revokeObjectURL(task);
                    onmessage = async e => {
                        URL.revokeObjectURL(url);
                        try { await fetch(url); parent.postMessage('revoked-read', '*'); }
                        catch { parent.postMessage('ok', '*'); }
                    };
                    parent.postMessage(url, '*');
                })().catch(e => parent.postMessage('owner-error ' + e, '*'));
            </script>"#
            },
            "/other" => {
                r#"<!doctype html><script>
                onmessage = async e => {
                    try { await fetch(e.data); parent.postMessage('foreign-read', '*'); }
                    catch { parent.postMessage('denied', '*'); }
                };
                parent.postMessage('ready', '*');
            </script>"#
            },
            _ => {
                r#"<!doctype html><script>
                let ready = false, blob;
                onmessage = e => {
                    if (e.data === 'ready') ready = true;
                    else if (e.data.startsWith('blob:null/')) blob = e.data;
                    else if (e.data === 'denied') return frames[0].postMessage('revoke', '*');
                    else { document.title = e.data; return; }
                    if (ready && blob) frames[1].postMessage(blob, '*');
                };
            </script>
            <iframe sandbox="allow-scripts" src="/owner"></iframe>
            <iframe sandbox="allow-scripts" src="/other"></iframe>"#
            },
        };
        response
            .headers_mut()
            .insert("content-type", "text/html".parse().unwrap());
        *response.body_mut() = make_body(html.as_bytes().to_vec());
    });
    let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
        .delegate(Rc::new(WebViewDelegateImpl::default()))
        .url(url.as_url().clone())
        .build();
    view.show();
    let start = Instant::now();
    test.spin(|| {
        start.elapsed() < Duration::from_secs(8) && view.page_title().unwrap_or_default().is_empty()
    });
    let _ = server.close();
    assert_eq!(view.page_title().as_deref(), Some("ok"));
}

#[test]
fn text_background_clips_to_glyphs_and_stroke_keeps_counters_open() {
    let test = ServoTest::new();
    let delegate = Rc::new(WebViewDelegateImpl::default());
    let html = r#"<!doctype html><style>
      body {margin:0;background:white!important;font:80px/100px sans-serif}
      div {width:240px;height:100px;color:transparent}
      #gradient {background:linear-gradient(to right,red,blue);-webkit-background-clip:text}
      #outline {-webkit-text-stroke:2px green}
      #empty {background:red;background-clip:text}
    </style><div id="gradient"><span>HI</span> HI</div><div id="outline">OO</div><div id="empty"></div>"#;
    let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(
            Url::parse(&format!(
                "data:text/html;base64,{}",
                BASE64_STANDARD.encode(html)
            ))
            .unwrap(),
        )
        .build();
    view.show();
    show_webview_and_wait_for_rendering_to_be_ready(&test, &view, &delegate);
    let sample = || {
        let result = Rc::new(std::cell::RefCell::new(None));
        let out = result.clone();
        view.take_screenshot(None, move |image| *out.borrow_mut() = Some(image.unwrap()));
        test.spin(|| result.borrow().is_none());
        let img = result.take().unwrap();
        let mut counts = [0; 5];
        for y in 0..300 {
            for x in 0..240 {
                let [r, g, b, _] = img.get_pixel(x, y).0;
                match y {
                    0..100 => {
                        counts[0] += i32::from(g < 100 && r > b);
                        counts[1] += i32::from(g < 100 && b > r);
                        counts[2] += i32::from(g > 240);
                    },
                    100..200 => counts[3] += i32::from(g > r && g > b && r < 200),
                    _ => counts[4] += i32::from(g < 240),
                }
            }
        }
        counts
    };
    let counts = sample();
    assert!(
        counts[0] > 150 && counts[1] > 150 && counts[2] > 15000,
        "{counts:?}"
    );
    assert!((200..2000).contains(&counts[3]), "{counts:?}");
    assert_eq!(counts[4], 0);
    common::evaluate_javascript(
        &test,
        view.clone(),
        "document.getElementById('gradient').textContent=''",
    )
    .unwrap();
    show_webview_and_wait_for_rendering_to_be_ready(&test, &view, &delegate);
    let changed = sample();
    assert_eq!(changed[0] + changed[1], 0);
    assert_eq!(counts[3], changed[3]);
    common::evaluate_javascript(
        &test,
        view.clone(),
        r#"document.getElementById('gradient').innerHTML =
           '<span style="float:left">HI</span><span style="display:inline-block;margin-left:64px">HI</span>'"#,
    )
    .unwrap();
    show_webview_and_wait_for_rendering_to_be_ready(&test, &view, &delegate);
    let nested = sample();
    assert!(nested[0] > 150 && nested[1] > 150, "{nested:?}");

    // 覆盖表格行背景向多个单元格传播的路径，空单元格仍须透明。
    common::evaluate_javascript(
        &test,
        view.clone(),
        r#"document.body.innerHTML = `<table style="position:relative;border-collapse:collapse;font:80px/100px sans-serif">
             <thead><tr style="background:linear-gradient(to right,red,blue);background-clip:text;color:transparent">
             <td>HI</td><td style="width:40px"></td><td>HI</td></tr></thead></table>`"#,
    )
    .unwrap();
    show_webview_and_wait_for_rendering_to_be_ready(&test, &view, &delegate);
    let table = sample();
    assert!(
        table[0] > 150 && table[1] > 150 && table[2] > 15000,
        "{table:?}"
    );
}

#[test]
fn vertical_flex_item_uses_the_container_cross_axis() {
    let test = ServoTest::new_with_builder(|builder| {
        builder.preferences(Preferences {
            layout_css_writing_mode_enabled: true,
            ..Preferences::default()
        })
    });
    let delegate = Rc::new(WebViewDelegateImpl::default());
    let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(Url::parse("data:text/html,<!doctype html><div style='display:flex;align-items:flex-start;width:60px;height:240px'><span style='writing-mode:vertical-rl;font:24px/1 serif'>云阙飞瀑</span></div>").unwrap())
        .build();
    show_webview_and_wait_for_rendering_to_be_ready(&test, &view, &delegate);
    let result = common::evaluate_javascript(
        &test,
        view.clone(),
        "let box = document.querySelector('span'); [box.offsetWidth, box.offsetHeight].join(',')",
    )
    .unwrap();
    let servo::JSValue::String(size) = result else {
        panic!("{result:?}")
    };
    let (width, height) = size.split_once(',').unwrap();
    assert!(
        width.parse::<u32>().unwrap() <= 26 && height.parse::<u32>().unwrap() >= 90,
        "{size}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_ui_font_aliases_match_system_ui_before_fallback() {
    let test = ServoTest::new();
    let delegate = Rc::new(WebViewDelegateImpl::default());
    let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(Url::parse("data:text/html,<!doctype html><body>").unwrap())
        .build();
    show_webview_and_wait_for_rendering_to_be_ready(&test, &view, &delegate);
    let result = common::evaluate_javascript(
        &test,
        view.clone(),
        r#"(() => {
            const measure = name => {
                const span = document.createElement('span');
                span.textContent = 'MacBook Pro';
                span.style.cssText = 'display:block;width:max-content;font:700 32px/1.05 ' +
                    name + ',monospace;letter-spacing:-.035em';
                document.body.append(span);
                return span.getBoundingClientRect().width;
            };
            const expected = measure('system-ui');
            return expected !== measure('monospace') &&
                ['-apple-system', 'BlinkMacSystemFont', 'blinkmacsystemfont'].every(
                    alias => measure(alias) === expected);
        })()"#,
    )
    .unwrap();
    assert!(
        matches!(result, servo::JSValue::Boolean(true)),
        "{result:?}"
    );
}

#[test]
fn inline_svg_group_css_animation_moves_pixels_without_dom_mutation() {
    use std::time::{Duration, Instant};

    use servo::{DeviceIntPoint, DeviceIntRect, DeviceIntSize};

    let test = ServoTest::new();
    let delegate = Rc::new(WebViewDelegateImpl::default());
    let html = r#"<!doctype html><style>
      body {margin:0}
      @keyframes wave {from {transform:translateY(0)} to {transform:translateY(120px)}}
      .water {animation:wave 0.6s linear infinite alternate}
    </style>
    <svg width="200" height="200" viewBox="0 0 200 200">
      <rect width="200" height="200" fill="white"/>
      <g class="water"><rect width="180" height="60" fill="blue"/></g>
    </svg>"#;
    let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(
            Url::parse(&format!(
                "data:text/html;base64,{}",
                BASE64_STANDARD.encode(html)
            ))
            .unwrap(),
        )
        .build();
    view.show();
    let sample =
        DeviceIntRect::from_origin_and_size(DeviceIntPoint::new(40, 0), DeviceIntSize::new(1, 500));
    let mut blue = false;
    let mut left = false;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        test.servo().spin_event_loop();
        if delegate.new_frame_ready.replace(false) {
            view.paint();
            let column = test.rendering_context.read_to_image(sample).unwrap();
            let pixel = column.get_pixel(0, 100).0;
            if pixel == [0, 0, 255, 255] {
                if left {
                    return;
                }
                blue = true;
            } else if blue && pixel == [255; 4] {
                left = true;
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("水面应两次经过采样点，首次经过 {blue}，离开 {left}");
}

#[test]
fn inline_svg_preserves_paint_order_from_stylesheet_and_attribute() {
    let test = ServoTest::new();
    let delegate = Rc::new(WebViewDelegateImpl::default());
    // 描边宽度足以覆盖填色的一部分。第二个矩形从父组继承，第三个用样式覆盖属性。
    let html = r#"<!doctype html><style>
      body {margin:0} .outlined {paint-order:stroke} .ordinary {paint-order:normal}
      rect {fill:red;stroke:blue;stroke-width:12px}
    </style>
    <svg width="200" height="60">
      <rect x="10" y="10" width="40" height="40" class="outlined"/>
      <g paint-order="stroke"><rect x="70" y="10" width="40" height="40"/></g>
      <rect x="130" y="10" width="40" height="40" paint-order="stroke" class="ordinary"/>
    </svg>"#;
    let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(
            Url::parse(&format!(
                "data:text/html;base64,{}",
                BASE64_STANDARD.encode(html)
            ))
            .unwrap(),
        )
        .build();
    show_webview_and_wait_for_rendering_to_be_ready(&test, &view, &delegate);
    let result = Rc::new(std::cell::RefCell::new(None));
    let out = result.clone();
    view.take_screenshot(None, move |image| *out.borrow_mut() = Some(image.unwrap()));
    test.spin(|| result.borrow().is_none());
    let image = result.take().unwrap();
    let colors = [12, 72, 132].map(|x| image.get_pixel(x, 30).0);
    assert_eq!(
        colors,
        [[255, 0, 0, 255], [255, 0, 0, 255], [0, 0, 255, 255]]
    );
}

#[test]
fn inline_svg_smil_keeps_moving_during_css_and_script_updates() {
    use std::time::{Duration, Instant};

    use servo::{DeviceIntPoint, DeviceIntRect, DeviceIntSize};

    let test = ServoTest::new();
    let delegate = Rc::new(WebViewDelegateImpl::default());
    let html = r#"<!doctype html><style>
      body {margin:0}
      @keyframes fade {from {opacity:0.1} to {opacity:1}}
      .pulse {animation:fade 1s linear infinite alternate}
    </style>
    <svg width="200" height="200">
      <rect width="200" height="200" fill="white"/>
      <g><animateTransform attributeName="transform" type="translate" values="0 0;0 130;0 0"
           dur="1.2s" repeatCount="indefinite"/>
         <rect width="80" height="60" fill="blue"/></g>
      <rect id="sibling" class="pulse" x="130" width="10" height="10" fill="red"/>
    </svg>
    <script>
      requestAnimationFrame(function tick(t) {
        document.querySelector('#sibling').setAttribute('x', 130 + Math.floor(t/16) % 40);
        requestAnimationFrame(tick);
      });
    </script>"#;
    let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(
            Url::parse(&format!(
                "data:text/html;base64,{}",
                BASE64_STANDARD.encode(html)
            ))
            .unwrap(),
        )
        .build();
    view.show();
    let sample =
        DeviceIntRect::from_origin_and_size(DeviceIntPoint::new(40, 0), DeviceIntSize::new(1, 500));
    let mut blue = false;
    let mut left = false;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        test.servo().spin_event_loop();
        if delegate.new_frame_ready.replace(false) {
            view.paint();
            let column = test.rendering_context.read_to_image(sample).unwrap();
            let pixel = column.get_pixel(0, 100).0;
            if pixel == [0, 0, 255, 255] {
                if left {
                    return;
                }
                blue = true;
            } else if blue && pixel == [255; 4] {
                left = true;
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("更新同级元素时，SMIL 图形应两次经过采样点，首次经过 {blue}，离开 {left}");
}

#[test]
fn css_shape_clip_matches_pixels_and_hit_testing() {
    let test = ServoTest::new();
    let delegate = Rc::new(WebViewDelegateImpl::default());
    let html = r#"<!doctype html>
    <style>
    body { margin:0; background:white!important }
    section { width:80px; height:60px; display:inline-block; vertical-align:top }
    div { width:100%; height:100%; background:red }
    #tri { clip-path:polygon(0 0,100% 0,0 100%) }
    #arc { clip-path:path("M0 0H80Q80 60 0 60Z") }
    #ring { clip-path:path(evenodd, "M0 0H80V60H0Z M15 15H65V45H15Z") }
    #group:has(> .child) { clip-path:polygon(0 0,100% 0,0 100%) }
    .child { transform:translateX(4px) }
    </style>
    <section id="tri"><div></div></section><section id="arc"><div></div></section><section id="ring"><div></div></section><section id="group"><div class="child"></div></section>"#;
    let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(
            Url::parse(&format!(
                "data:text/html;base64,{}",
                BASE64_STANDARD.encode(html)
            ))
            .unwrap(),
        )
        .build();
    show_webview_and_wait_for_rendering_to_be_ready(&test, &view, &delegate);
    let result = common::evaluate_javascript(
        &test,
        view.clone(),
        r#"
    (() => {
      const hit = (x,y) => document.elementFromPoint(x,y)?.closest('section')?.id;
      return document.querySelector('section:has(.child)').id === 'group' &&
        hit(8,8)==='tri' && !hit(72,52) && hit(88,8)==='arc' && !hit(156,55) &&
        hit(168,8)==='ring' && !hit(200,30) && hit(250,8)==='group' && !hit(315,55);
    })()"#,
    )
    .unwrap();
    assert!(
        matches!(result, servo::JSValue::Boolean(true)),
        "{result:?}"
    );
    view.paint();
    let image = test
        .rendering_context
        .read_to_image(servo::DeviceIntRect::from_origin_and_size(
            servo::DeviceIntPoint::new(0, 0),
            servo::DeviceIntSize::new(500, 500),
        ))
        .unwrap();
    for x in [8, 88, 168, 250] {
        assert_eq!(image.get_pixel(x, 8).0, [255, 0, 0, 255], "图形内侧 {x}");
    }
    for (x, y) in [(72, 52), (156, 55), (200, 30), (315, 55)] {
        assert_eq!(image.get_pixel(x, y).0, [255; 4], "图形外侧 {x} {y}");
    }
}

#[test]
fn relational_selector_updates_after_descendant_class_change() {
    let test = ServoTest::new();
    let delegate = Rc::new(WebViewDelegateImpl::default());
    let html = "<!doctype html><style>section{width:50px}section:has(> .live){width:100px}</style><section><div></div></section>";
    let view = WebViewBuilder::new(test.servo(), test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(
            Url::parse(&format!(
                "data:text/html;base64,{}",
                BASE64_STANDARD.encode(html)
            ))
            .unwrap(),
        )
        .build();
    show_webview_and_wait_for_rendering_to_be_ready(&test, &view, &delegate);
    let result = common::evaluate_javascript(
        &test,
        view.clone(),
        r#"
       (() => {
        const node=document.querySelector('section'), child=node.firstChild;
        const initial=node.offsetWidth;
        child.className='live';
        const on=node.offsetWidth;
        child.className='';
        return [initial,on,node.offsetWidth].join(',')==='50,100,50';
       })()"#,
    )
    .unwrap();
    assert!(
        matches!(result, servo::JSValue::Boolean(true)),
        "{result:?}"
    );
}
