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
