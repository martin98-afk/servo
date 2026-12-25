/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Container query length unit integration tests.

mod common;

use std::rc::Rc;

use servo::{JSValue, WebViewBuilder};
use servo_config::prefs::Preferences;
use url::Url;

use crate::common::{
    ServoTest, WebViewDelegateImpl, evaluate_javascript,
    show_webview_and_wait_for_rendering_to_be_ready,
};

#[test]
fn container_query_length_units_resolve_against_container() {
    let mut preferences = Preferences::default();
    preferences.layout_css_container_queries_enabled = true;
    let servo_test = ServoTest::new_with_builder(|builder| builder.preferences(preferences));
    let delegate = Rc::new(WebViewDelegateImpl::default());
    let webview = WebViewBuilder::new(servo_test.servo(), servo_test.rendering_context.clone())
        .delegate(delegate.clone())
        .url(
            Url::parse(
                "data:text/html,<!DOCTYPE html><style>\
                 body { margin: 0 }\
                 [id=container] { container-type: inline-size; width: 300px }\
                 [id=child] { width: 10cqw; height: 5cqw }\
                 [id=border-box] { container-type: inline-size; box-sizing: border-box; width: 300px; padding: 10px; border: 5px solid }\
                 [id=inner] { width: 50cqw }\
                 </style>\
                 <div id=container><div id=child></div></div>\
                 <div id=border-box><div id=inner></div></div>",
            )
            .unwrap(),
        )
        .build();

    show_webview_and_wait_for_rendering_to_be_ready(&servo_test, &webview, &delegate);
    let result = evaluate_javascript(
        &servo_test,
        webview.clone(),
        "getComputedStyle(document.getElementById('child')).width + ',' + \
         getComputedStyle(document.getElementById('inner')).width",
    );
    assert_eq!(result, Ok(JSValue::String("30px,135px".into())));

    let resized = evaluate_javascript(
        &servo_test,
        webview,
        "document.getElementById('container').style.width = '400px'; \
         document.getElementById('border-box').style.width = '400px'; \
         getComputedStyle(document.getElementById('child')).width + ',' + \
         getComputedStyle(document.getElementById('inner')).width",
    );
    assert_eq!(resized, Ok(JSValue::String("40px,185px".into())));
}
