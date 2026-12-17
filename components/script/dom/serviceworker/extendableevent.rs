/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use js::rust::{HandleObject, HandleValue};
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

use crate::dom::TracedPromise;
use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::ExtendableEventBinding::{
    ExtendableEventInit, ExtendableEventMethods,
};
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::promisenativehandler::{Callback, PromiseNativeHandler};
use crate::dom::serviceworkerglobalscope::ServiceWorkerGlobalScope;
use crate::realms::enter_auto_realm;

/// The rejection handler for the promise passed to
/// <https://w3c.github.io/ServiceWorker/#dom-extendableevent-waituntil>.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct RejectionReporter;

impl js::gc::Rootable for RejectionReporter {}

impl Callback for RejectionReporter {
    fn callback(&self, cx: &mut CurrentRealm, v: HandleValue) {
        // Report the rejection as an unhandled exception.
        let global = GlobalScope::from_current_realm(cx);
        global.report_an_exception(cx, v);
    }
}

/// The settlement handler for the promise passed to
/// <https://w3c.github.io/ServiceWorker/#dom-extendableevent-waituntil>.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct ExtendedPromiseSettled {
    event: Trusted<ExtendableEvent>,
}

impl js::gc::Rootable for ExtendedPromiseSettled {}

impl Callback for ExtendedPromiseSettled {
    fn callback(&self, _cx: &mut CurrentRealm, _v: HandleValue) {
        self.event.root().on_one_extended_promise_settled();
    }
}

// https://w3c.github.io/ServiceWorker/#extendable-event
#[dom_struct]
pub(crate) struct ExtendableEvent {
    event: Event,
    extensions_allowed: bool,
    extended_promises: DomRefCell<Vec<TracedPromise>>,
    pending_extended_promises: Cell<usize>,
    #[no_trace]
    #[ignore_malloc_size_of = "closure"]
    on_extended_promises_settled: DomRefCell<Option<Box<dyn FnOnce()>>>,
}

impl ExtendableEvent {
    pub(crate) fn new_inherited() -> ExtendableEvent {
        ExtendableEvent {
            event: Event::new_inherited(),
            extensions_allowed: true,
            extended_promises: DomRefCell::new(Vec::new()),
            pending_extended_promises: Cell::new(0),
            on_extended_promises_settled: DomRefCell::new(None),
        }
    }

    /// Register a callback to run once all extended lifetime promises have settled.
    pub(crate) fn on_extended_promises_settled(&self, callback: Box<dyn FnOnce()>) {
        if self.pending_extended_promises.get() == 0 {
            callback();
        } else {
            *self.on_extended_promises_settled.borrow_mut() = Some(callback);
        }
    }

    /// Add a promise to the event's extended lifetime promises without
    /// reporting its rejection as an unhandled exception. Used by
    /// `FetchEvent.respondWith`, whose rejection is handled by the fetch
    /// algorithm itself.
    pub(crate) fn add_lifetime_promise(&self, promise: &RootedPromise) {
        self.extended_promises
            .borrow_mut()
            .push(promise.to_traced());
    }

    /// Reduce the pending extended promise count and invoke the callback if none remain.
    pub(crate) fn on_one_extended_promise_settled(&self) {
        let remaining = self.pending_extended_promises.get().saturating_sub(1);
        self.pending_extended_promises.set(remaining);
        if remaining == 0 {
            if let Some(callback) = self.on_extended_promises_settled.borrow_mut().take() {
                callback();
            }
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
    ) -> DomRoot<ExtendableEvent> {
        Self::new_with_proto(cx, worker, None, type_, bubbles, cancelable)
    }

    fn new_with_proto(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
    ) -> DomRoot<ExtendableEvent> {
        let ev = reflect_dom_object_with_proto(
            cx,
            Box::new(ExtendableEvent::new_inherited()),
            worker,
            proto,
        );
        {
            let event = ev.upcast::<Event>();
            event.init_event(type_, bubbles, cancelable);
        }
        ev
    }
}

impl ExtendableEventMethods<crate::DomTypeHolder> for ExtendableEvent {
    /// <https://w3c.github.io/ServiceWorker/#dom-extendableevent-extendableevent>
    fn Constructor(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &ExtendableEventInit,
    ) -> Fallible<DomRoot<ExtendableEvent>> {
        Ok(ExtendableEvent::new_with_proto(
            cx,
            worker,
            proto,
            Atom::from(type_),
            init.parent.bubbles,
            init.parent.cancelable,
        ))
    }

    /// <https://w3c.github.io/ServiceWorker/#wait-until-method>
    fn WaitUntil(&self, cx: &mut JSContext, f: HandleValue) -> ErrorResult {
        // Step 1: If event's isTrusted attribute is false, then throw an
        // "InvalidStateError" DOMException.
        if !self.event.IsTrusted() {
            return Err(Error::InvalidState(Some("The event is not trusted".into())));
        }

        // Step 2: If event's extensions allowed flag is unset, then throw an
        // "InvalidStateError" DOMException.
        if !self.extensions_allowed {
            return Err(Error::InvalidState(None));
        }

        // Step 3: Let promise be the result of running the extract a promise
        // from a value algorithm given f.
        let global = self.global();
        let promise = Promise::resolve_or_wrap_promise(cx, f, &global);

        // Step 4: Add promise to event's extended lifetime promises.
        self.extended_promises
            .borrow_mut()
            .push(promise.to_traced());
        self.pending_extended_promises
            .set(self.pending_extended_promises.get() + 1);

        // Report rejections of the promise as unhandled exceptions.
        let handler = PromiseNativeHandler::new(
            cx,
            &global,
            None,
            Some(Box::new(RejectionReporter) as Box<dyn Callback>),
        );
        // Decrement the pending count whenever this promise settles.
        let settlement_handler = PromiseNativeHandler::new(
            cx,
            &global,
            Some(Box::new(ExtendedPromiseSettled {
                event: Trusted::new(self),
            }) as Box<dyn Callback>),
            Some(Box::new(ExtendedPromiseSettled {
                event: Trusted::new(self),
            }) as Box<dyn Callback>),
        );
        let mut realm = enter_auto_realm(cx, &*global);
        let cx = &mut realm.current_realm();
        promise.append_native_handler(cx, &handler);
        promise.append_native_handler(cx, &settlement_handler);
        Ok(())
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
