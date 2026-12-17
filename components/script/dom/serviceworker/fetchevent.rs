/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use http::StatusCode;
use js::context::JSContext;
use js::conversions::{ConversionResult, FromJSValConvertible};
use js::realm::CurrentRealm;
use js::rust::{HandleObject, HandleValue};
use js::typedarray::Uint8Array;
use net_traits::{CustomResponse, CustomResponseResult};
use script_bindings::cell::DomRefCell;
use script_bindings::domstring::TracedDOMString;
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_base::generic_channel::GenericCallback;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::FetchEventBinding::{
    FetchEventInit, FetchEventMethods,
};
use crate::dom::bindings::codegen::Bindings::ResponseBinding::ResponseMethods;
use crate::dom::bindings::conversions::{ConversionBehavior, root_from_handlevalue};
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::extendableevent::ExtendableEvent;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::promisenativehandler::{Callback, PromiseNativeHandler};
use crate::dom::request::Request;
use crate::dom::response::Response;
use crate::dom::serviceworkerglobalscope::ServiceWorkerGlobalScope;
use crate::fetch::body::{BodyType, consume_body};

/// The fulfillment handler for the promise passed to
/// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-respondwith>.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct RespondWithFulfilled {
    event: Trusted<FetchEvent>,
}

impl js::gc::Rootable for RespondWithFulfilled {}

impl Callback for RespondWithFulfilled {
    fn callback(&self, cx: &mut CurrentRealm, v: HandleValue) {
        self.event.root().on_respond_with_fulfilled(cx, v);
    }
}

/// The rejection handler for the promise passed to
/// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-respondwith>.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct RespondWithRejected {
    event: Trusted<FetchEvent>,
}

impl js::gc::Rootable for RespondWithRejected {}

impl Callback for RespondWithRejected {
    fn callback(&self, cx: &mut CurrentRealm, _v: HandleValue) {
        self.event.root().on_respond_with_error(cx);
    }
}

/// The fulfillment handler for the promise returned by consuming the
/// Response body.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct RespondWithBodyFulfilled {
    event: Trusted<FetchEvent>,
}

impl js::gc::Rootable for RespondWithBodyFulfilled {}

impl Callback for RespondWithBodyFulfilled {
    fn callback(&self, cx: &mut CurrentRealm, v: HandleValue) {
        self.event.root().on_respond_with_body_fulfilled(cx, v);
    }
}

/// The rejection handler for the promise returned by consuming the
/// Response body.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct RespondWithBodyRejected {
    event: Trusted<FetchEvent>,
}

impl js::gc::Rootable for RespondWithBodyRejected {}

impl Callback for RespondWithBodyRejected {
    fn callback(&self, cx: &mut CurrentRealm, _v: HandleValue) {
        self.event.root().on_respond_with_error(cx);
    }
}

// https://w3c.github.io/ServiceWorker/#fetchevent-interface
#[dom_struct]
pub(crate) struct FetchEvent {
    event: ExtendableEvent,
    request: Dom<Request>,
    client_id: TracedDOMString,
    resulting_client_id: TracedDOMString,
    replaces_client_id: TracedDOMString,
    is_reload: bool,
    /// <https://w3c.github.io/ServiceWorker/#fetchevent-respond-with-entered-flag>
    respond_with_entered: Cell<bool>,
    /// Set once dispatch and its microtask checkpoint have finished.
    /// `respondWith()` called afterwards throws `InvalidStateError`.
    dispatch_finished: Cell<bool>,
    /// <https://w3c.github.io/ServiceWorker/#fetchevent-wait-to-respond-flag>
    wait_to_respond: Cell<bool>,
    /// <https://w3c.github.io/ServiceWorker/#fetchevent-respond-with-error-flag>
    respond_with_error: Cell<bool>,
    /// Guard ensuring the response is only sent once.
    response_sent: Cell<bool>,
    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-handled>
    handled: DomRefCell<Option<TracedPromise>>,
    /// The response returned by the worker, once fully known.
    #[no_trace]
    potential_response: DomRefCell<Option<CustomResponse>>,
    /// Channel back to the network layer. `None` for events created by script.
    #[no_trace]
    response_chan: DomRefCell<Option<GenericCallback<CustomResponseResult>>>,
}

impl FetchEvent {
    pub(crate) fn new_inherited(
        request: &Request,
        client_id: DOMString,
        resulting_client_id: DOMString,
        replaces_client_id: DOMString,
        is_reload: bool,
        response_chan: Option<GenericCallback<CustomResponseResult>>,
    ) -> FetchEvent {
        FetchEvent {
            event: ExtendableEvent::new_inherited(),
            request: Dom::from_ref(request),
            client_id: client_id.traced(),
            resulting_client_id: resulting_client_id.traced(),
            replaces_client_id: replaces_client_id.traced(),
            is_reload,
            respond_with_entered: Cell::new(false),
            dispatch_finished: Cell::new(false),
            wait_to_respond: Cell::new(false),
            respond_with_error: Cell::new(false),
            response_sent: Cell::new(false),
            handled: DomRefCell::new(None),
            potential_response: DomRefCell::new(None),
            response_chan: DomRefCell::new(response_chan),
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn new_with_proto(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
        request: &Request,
        client_id: DOMString,
        resulting_client_id: DOMString,
        replaces_client_id: DOMString,
        is_reload: bool,
        response_chan: Option<GenericCallback<CustomResponseResult>>,
    ) -> DomRoot<FetchEvent> {
        let ev = reflect_dom_object_with_proto(
            cx,
            Box::new(FetchEvent::new_inherited(
                request,
                client_id,
                resulting_client_id,
                replaces_client_id,
                is_reload,
                response_chan,
            )),
            worker,
            proto,
        );
        {
            let event = ev.upcast::<Event>();
            event.init_event(type_, bubbles, cancelable);
        }
        // `handled` is initialized to a pending promise when the event is
        // created.
        let promise = Promise::new(cx, worker.upcast::<GlobalScope>());
        *ev.handled.borrow_mut() = Some(promise.to_traced());
        ev
    }

    /// Create the trusted `fetch` event dispatched to a service worker.
    pub(crate) fn new(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        request: &Request,
        client_id: DOMString,
        resulting_client_id: DOMString,
        is_reload: bool,
        response_chan: GenericCallback<CustomResponseResult>,
    ) -> DomRoot<FetchEvent> {
        FetchEvent::new_with_proto(
            cx,
            worker,
            None,
            Atom::from("fetch"),
            false,
            // The fetch event is cancelable so that `preventDefault()` works.
            true,
            request,
            client_id,
            resulting_client_id,
            DOMString::new(),
            is_reload,
            Some(response_chan),
        )
    }

    fn send_result(&self, result: CustomResponseResult) {
        if let Some(chan) = self.response_chan.borrow().as_ref() {
            let _ = chan.send(result);
        }
    }

    fn resolve_handled(&self, cx: &mut CurrentRealm) {
        let handled = self
            .handled
            .borrow()
            .as_ref()
            .map(|promise| promise.root(cx));
        if let Some(handled) = handled {
            handled.resolve_native(cx, &());
        }
    }

    fn reject_handled(&self, cx: &mut CurrentRealm) {
        let handled = self
            .handled
            .borrow()
            .as_ref()
            .map(|promise| promise.root(cx));
        if let Some(handled) = handled {
            handled.reject_error(
                cx,
                Error::Network(Some("The fetch event was not handled".into())),
            );
        }
    }

    /// Called by the dispatcher once dispatch and the microtask checkpoint
    /// have finished. `canceled` is true when `preventDefault()` was called.
    pub(crate) fn finish_dispatch(&self, cx: &mut JSContext, canceled: bool) {
        self.dispatch_finished.set(true);
        let mut realm = CurrentRealm::assert(cx);
        let cx = &mut realm;

        if !self.respond_with_entered.get() {
            if canceled {
                self.reject_handled(cx);
                self.send_result(CustomResponseResult::NetworkError);
            } else {
                self.resolve_handled(cx);
                self.send_result(CustomResponseResult::Fallback);
            }
            return;
        }

        // If the respondWith promise has not settled yet, its settlement
        // handlers will finish the response.
        if !self.wait_to_respond.get() {
            self.finish_respond_with(cx);
        }
    }

    fn finish_respond_with(&self, cx: &mut CurrentRealm) {
        if self.response_sent.get() {
            return;
        }
        self.response_sent.set(true);
        if self.respond_with_error.get() {
            self.reject_handled(cx);
            self.send_result(CustomResponseResult::NetworkError);
        } else {
            self.resolve_handled(cx);
            match self.potential_response.borrow_mut().take() {
                Some(response) => self.send_result(CustomResponseResult::Response(response)),
                None => self.send_result(CustomResponseResult::NetworkError),
            }
        }
    }

    fn on_respond_with_fulfilled(&self, cx: &mut CurrentRealm, v: HandleValue) {
        // If the value is not a Response object, the respond-with error flag
        // is set and Fetch receives a network error.
        let Ok(response) = root_from_handlevalue::<Response>(cx, v) else {
            self.on_respond_with_error(cx);
            return;
        };

        // A Response with status 0 is a network error response; status codes
        // must be convertible to `StatusCode`.
        let Ok(status_code) = StatusCode::from_u16(response.Status()) else {
            self.on_respond_with_error(cx);
            return;
        };
        let status_text = String::from_utf8_lossy(&response.StatusText()).into_owned();
        let headers = response.Headers(cx).get_headers_list();
        *self.potential_response.borrow_mut() = Some(CustomResponse::new(
            headers,
            (status_code, status_text),
            vec![],
        ));

        let global = self.global();
        let body_promise = consume_body(cx, &*response, BodyType::Bytes);
        let handler = PromiseNativeHandler::new(
            cx,
            &global,
            Some(Box::new(RespondWithBodyFulfilled {
                event: Trusted::new(self),
            }) as Box<dyn Callback>),
            Some(Box::new(RespondWithBodyRejected {
                event: Trusted::new(self),
            }) as Box<dyn Callback>),
        );
        body_promise.append_native_handler(cx, &handler);
    }

    fn on_respond_with_body_fulfilled(&self, cx: &mut CurrentRealm, v: HandleValue) {
        let bytes = match Uint8Array::from_jsval(cx, v, ()) {
            Ok(ConversionResult::Success(array)) => {
                if array.is_shared() {
                    match Vec::<u8>::from_jsval(cx, v, ConversionBehavior::EnforceRange) {
                        Ok(ConversionResult::Success(bytes)) => bytes,
                        _ => {
                            self.on_respond_with_error(cx);
                            return;
                        },
                    }
                } else {
                    array
                        .as_slice_safe(cx.no_gc())
                        .map(|bytes| bytes.to_vec())
                        .unwrap_or_default()
                }
            },
            _ => {
                self.on_respond_with_error(cx);
                return;
            },
        };
        if let Some(response) = self.potential_response.borrow_mut().as_mut() {
            response.body = bytes;
        }
        self.wait_to_respond.set(false);
        if self.dispatch_finished.get() {
            self.finish_respond_with(cx);
        }
    }

    fn on_respond_with_error(&self, cx: &mut CurrentRealm) {
        self.respond_with_error.set(true);
        self.wait_to_respond.set(false);
        if self.dispatch_finished.get() {
            self.finish_respond_with(cx);
        }
    }
}

impl FetchEventMethods<crate::DomTypeHolder> for FetchEvent {
    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-fetchevent>
    fn Constructor(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &FetchEventInit,
    ) -> Fallible<DomRoot<FetchEvent>> {
        // Events constructed from script are not trusted, so calling
        // respondWith() or waitUntil() on them throws InvalidStateError.
        Ok(FetchEvent::new_with_proto(
            cx,
            worker,
            proto,
            Atom::from(type_),
            init.parent.parent.bubbles,
            init.parent.parent.cancelable,
            &init.request,
            init.clientId.clone(),
            init.resultingClientId.clone(),
            init.replacesClientId.clone(),
            false,
            None,
        ))
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-request>
    fn Request(&self) -> DomRoot<Request> {
        DomRoot::from_ref(&*self.request)
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-clientid>
    fn ClientId(&self) -> DOMString {
        self.client_id.clone().root()
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-resultingclientid>
    fn ResultingClientId(&self) -> DOMString {
        // TODO: This is currently always the empty string (see the TODO on
        // `CustomResponseMediator::resulting_client_id`): the reserved client id is not
        // plumbed from the constellation to the network layer yet.
        self.resulting_client_id.clone().root()
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-replacesclientid>
    fn ReplacesClientId(&self) -> DOMString {
        self.replaces_client_id.clone().root()
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.upcast::<Event>().IsTrusted()
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-isreload>
    fn IsReload(&self) -> bool {
        self.is_reload
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-handled>
    fn Handled(&self, cx: &JSContext) -> RootedPromise {
        self.handled
            .borrow()
            .as_ref()
            .expect("handled promise should be initialized")
            .root(cx)
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-respondwith>
    fn RespondWith(&self, cx: &mut JSContext, r: &Promise) -> ErrorResult {
        // Step 1. If event's isTrusted attribute is false, then throw an
        // "InvalidStateError" DOMException.
        if !self.upcast::<Event>().IsTrusted() {
            return Err(Error::InvalidState(Some("The event is not trusted".into())));
        }

        // Step 2. If event's dispatch flag is unset, then throw an
        // "InvalidStateError" DOMException.
        // Note: Servo unsets the dispatch flag when Event::fire returns, before
        // the fetch listener's microtask checkpoint runs, so track the end of
        // dispatch separately.
        if self.dispatch_finished.get() {
            return Err(Error::InvalidState(Some(
                "respondWith was called after dispatch finished".into(),
            )));
        }

        // Step 3. If event's respond-with entered flag is set, then throw an
        // "InvalidStateError" DOMException.
        if self.respond_with_entered.get() {
            return Err(Error::InvalidState(Some(
                "respondWith was already called".into(),
            )));
        }

        // Step 4. Add lifetime promise r to event.
        let lifetime_promise = r.duplicate(cx);
        self.event.add_lifetime_promise(&lifetime_promise);

        // Step 5. Set event's stop propagation flag and stop immediate
        // propagation flag.
        let event = self.upcast::<Event>();
        event.StopPropagation();
        event.StopImmediatePropagation();

        // Step 6. Set event's respond-with entered flag.
        self.respond_with_entered.set(true);

        // Step 7. Set event's wait to respond flag.
        self.wait_to_respond.set(true);

        // Step 8. React to the promise settling.
        let global = self.global();
        let handler = PromiseNativeHandler::new(
            cx,
            &global,
            Some(Box::new(RespondWithFulfilled {
                event: Trusted::new(self),
            }) as Box<dyn Callback>),
            Some(Box::new(RespondWithRejected {
                event: Trusted::new(self),
            }) as Box<dyn Callback>),
        );
        let mut realm = CurrentRealm::assert(cx);
        r.append_native_handler(&mut realm, &handler);
        Ok(())
    }
}
