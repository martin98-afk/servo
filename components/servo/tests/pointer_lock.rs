/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Pointer lock integration tests for sandboxed iframes.

mod common;

use std::rc::Rc;
use std::time::{Duration, Instant};

use servo::{JSValue, MouseButton, WebView, WebViewBuilder};
use url::Url;
use webrender_api::units::DevicePoint;

use crate::common::{
    ServoTest, WebViewDelegateImpl, click_at_point, evaluate_javascript,
    show_webview_and_wait_for_rendering_to_be_ready, wait_for_webview_scene_to_be_up_to_date,
};

fn percent_encode(input: &str) -> String {
    let mut encoded = String::with_capacity(input.len() * 3);
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char)
            },
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

fn data_url(html: &str) -> Url {
    Url::parse(&format!("data:text/html,{}", percent_encode(html))).unwrap()
}

fn escape_attribute(input: &str) -> String {
    input.replace('&', "&amp;").replace('"', "&quot;")
}

const CHILD_HTML: &str = r#"
<!DOCTYPE html>
<style>
  html, body { margin: 0; width: 100%; height: 100%; overflow: hidden; }
  canvas { position: fixed; inset: 0; display: block; width: 100%; height: 100%; }
  button { position: fixed; left: 0; top: 0; width: 100px; height: 100px; }
</style>
<canvas id="glcanvas"></canvas>
<button id="startBtn">start</button>
<script>
  const canvas = document.getElementById('glcanvas');
  const send = (value) => parent.postMessage({ channel: 'pointer-lock-test', value }, '*');
  let attacks = 0;
  document.addEventListener('pointerlockchange', () => {
    send('change:' + (document.pointerLockElement === canvas));
  });
  document.addEventListener('pointerlockerror', () => send('error'));
  document.getElementById('startBtn').addEventListener('click', () => {
    canvas.requestPointerLock().then(
      () => send('resolved'),
      (error) => send('rejected:' + error.name)
    );
  });
  canvas.addEventListener('mousedown', (event) => {
    if (event.button !== 0) return;
    if (document.pointerLockElement !== canvas) {
      send('mousedown:unlocked');
      return;
    }
    attacks += 1;
    send('attack:' + attacks);
  });
  document.addEventListener('mousemove', (event) => {
    if (document.pointerLockElement === canvas) {
      send('move:' + event.movementX + ',' + event.movementY);
    }
  });
  send('loaded');
</script>
"#;

fn page_with_iframe(sandbox: &str) -> String {
    format!(
        r#"<!DOCTYPE html>
<style>
  html, body {{ margin: 0; width: 100%; height: 100%; overflow: hidden; }}
  iframe {{ display: block; width: 100%; height: 100%; border: 0; }}
</style>
<script>
  window.results = [];
  addEventListener('message', (event) => {{
    if (event.data && event.data.channel === 'pointer-lock-test') {{
      window.results.push(event.data.value);
    }}
  }});
</script>
<iframe sandbox="{sandbox}" srcdoc="{}"></iframe>"#,
        escape_attribute(CHILD_HTML)
    )
}

fn read_results(servo_test: &ServoTest, webview: &WebView) -> String {
    match evaluate_javascript(servo_test, webview.clone(), "window.results.join('|')") {
        Ok(JSValue::String(value)) => value.to_string(),
        other => panic!("expected a string from window.results.join('|'), got {other:?}"),
    }
}

fn wait_for_results(
    servo_test: &ServoTest,
    webview: &WebView,
    predicate: impl Fn(&str) -> bool,
) -> String {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let results = read_results(servo_test, webview);
        if predicate(&results) {
            return results;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for results, got {results:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn open_page(sandbox: &str) -> (ServoTest, Rc<WebViewDelegateImpl>, WebView) {
    let servo_test = ServoTest::new();
    let delegate = Rc::new(WebViewDelegateImpl::default());
    let webview = WebViewBuilder::new(servo_test.servo(), servo_test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(data_url(&page_with_iframe(sandbox)))
        .build();

    show_webview_and_wait_for_rendering_to_be_ready(&servo_test, &webview, &delegate);
    wait_for_results(&servo_test, &webview, |results| {
        results.split('|').any(|entry| entry == "loaded")
    });
    wait_for_webview_scene_to_be_up_to_date(&servo_test, &webview);
    (servo_test, delegate, webview)
}

fn click_start_and_wait_for_lock_outcome(
    servo_test: &ServoTest,
    webview: &WebView,
) -> String {
    click_at_point(webview, DevicePoint::new(50.0, 50.0), MouseButton::Primary);
    wait_for_results(servo_test, webview, |results| {
        results.split('|').any(|entry| {
            entry == "change:true" || entry == "error" || entry.starts_with("rejected:")
        })
    })
}

#[test]
fn pointer_lock_works_inside_sandboxed_iframe() {
    let (servo_test, _delegate, webview) = open_page("allow-scripts allow-pointer-lock");

    // Clicking the start button in the sandboxed iframe requests pointer lock.
    let results = click_start_and_wait_for_lock_outcome(&servo_test, &webview);
    assert!(
        results.split('|').any(|entry| entry == "change:true"),
        "requestPointerLock should succeed inside a sandboxed iframe with allow-pointer-lock, got {results:?}"
    );
    assert!(
        results.split('|').any(|entry| entry == "resolved"),
        "requestPointerLock promise should resolve, got {results:?}"
    );

    // While locked, relative mouse motion is delivered to the locked element.
    let mut motion = servo::MouseMoveEvent::new(DevicePoint::new(50.0, 50.0).into());
    motion.movement = Some((10, 5));
    webview.notify_input_event(servo::InputEvent::MouseMove(motion));
    let results = wait_for_results(&servo_test, &webview, |results| {
        results.split('|').any(|entry| entry == "move:10,5")
    });
    assert!(
        results.split('|').any(|entry| entry == "move:10,5"),
        "mousemove movementX/movementY should be delivered while locked, got {results:?}"
    );

    // While locked, clicks reach the locked canvas and trigger an attack.
    click_at_point(
        &webview,
        DevicePoint::new(200.0, 200.0),
        MouseButton::Primary,
    );
    let results = wait_for_results(&servo_test, &webview, |results| {
        results.split('|').any(|entry| entry == "attack:1")
    });
    assert!(
        results.split('|').any(|entry| entry == "attack:1"),
        "mousedown while locked should target the locked element, got {results:?}"
    );
}

#[test]
fn pointer_lock_rejected_inside_sandboxed_iframe_without_allow_pointer_lock() {
    let (servo_test, _delegate, webview) = open_page("allow-scripts");

    let results = click_start_and_wait_for_lock_outcome(&servo_test, &webview);
    assert!(
        results.split('|').any(|entry| entry.starts_with("rejected:")),
        "requestPointerLock should be rejected without allow-pointer-lock, got {results:?}"
    );
    assert!(
        !results.split('|').any(|entry| entry == "change:true"),
        "pointer lock should not change without allow-pointer-lock, got {results:?}"
    );
}
