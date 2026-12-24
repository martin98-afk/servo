/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! `<input type=range>` pointer interaction tests.

mod common;

use std::rc::Rc;
use std::time::{Duration, Instant};

use servo::{
    InputEvent, JSValue, MouseButton, MouseButtonAction, MouseButtonEvent, MouseMoveEvent,
    WebView, WebViewBuilder,
};
use url::Url;
use webrender_api::units::DevicePoint;

use crate::common::{
    ServoTest, WebViewDelegateImpl, evaluate_javascript,
    show_webview_and_wait_for_rendering_to_be_ready,
};

const PAGE: &str = "<!DOCTYPE html><body style=\"margin:0\">\
    <input id=r type=range min=0 max=100 value=50 style=\"position:absolute;left:100px;\
    top:100px;width:200px;height:20px;margin:0;padding:0\">";

struct RangeTest {
    servo_test: ServoTest,
    webview: WebView,
}

impl RangeTest {
    fn new() -> Self {
        let servo_test = ServoTest::new();
        let delegate = Rc::new(WebViewDelegateImpl::default());
        let webview = WebViewBuilder::new(servo_test.servo(), servo_test.rendering_context.clone())
            .delegate(delegate.clone())
            .url(Url::parse(&format!("data:text/html,{PAGE}")).unwrap())
            .build();
        show_webview_and_wait_for_rendering_to_be_ready(&servo_test, &webview, &delegate);
        Self { servo_test, webview }
    }

    fn move_pointer(&self, x: f32, y: f32) {
        self.webview
            .notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(
                DevicePoint::new(x, y).into(),
            )));
    }

    fn button(&self, x: f32, y: f32, action: MouseButtonAction) {
        self.webview
            .notify_input_event(InputEvent::MouseButton(MouseButtonEvent::new(
                action,
                MouseButton::Primary,
                DevicePoint::new(x, y).into(),
            )));
    }

    fn settle(&self) {
        let start = Instant::now();
        self.servo_test
            .spin(|| start.elapsed() < Duration::from_millis(100));
    }

    fn value(&self) -> f64 {
        match evaluate_javascript(
            &self.servo_test,
            self.webview.clone(),
            "document.getElementById('r').valueAsNumber",
        ) {
            Ok(JSValue::Number(number)) => number,
            other => panic!("unexpected value: {other:?}"),
        }
    }
}

#[test]
fn dragging_thumb_over_track_updates_range_value() {
    let test = RangeTest::new();
    // A value of 50 puts the 16px thumb centre at 100 + 8 + 0.5 * (200 - 16) = 200.
    test.move_pointer(200., 110.);
    test.button(200., 110., MouseButtonAction::Down);
    for x in [210., 225., 240., 250.] {
        test.move_pointer(x, 110.);
    }
    test.button(250., 110., MouseButtonAction::Up);
    test.settle();
    // (250 - 108) / 184 * 100 = 77.17, snapping to the nearest step of 1.
    assert_eq!(test.value(), 77.);
}

#[test]
fn clicking_track_updates_range_value() {
    let test = RangeTest::new();
    test.move_pointer(120., 110.);
    test.button(120., 110., MouseButtonAction::Down);
    test.button(120., 110., MouseButtonAction::Up);
    test.settle();
    // (120 - 108) / 184 * 100 = 6.52, snapping to the nearest step of 1.
    assert_eq!(test.value(), 7.);
}
