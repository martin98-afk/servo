/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::rc::Rc;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::conversions::ToJSValConvertible;
use js::jsapi::JSObject;
use js::jsval::UndefinedValue;
use js::rust::{CustomAutoRooterGuard, HandleValue};
use rustc_hash::FxHashMap;
use script_bindings::callback::RootedCallback;
use script_bindings::js::JS_NewObject;
use script_bindings::reflector::reflect_weak_referenceable_dom_object;
use script_bindings::structuredclone::StructuredData;
use servo_base::id::{MessagePortId, MessagePortIndex};
use servo_constellation_traits::{MessagePortImpl, PortMessageTask};

use crate::dom::bindings::codegen::Bindings::EventHandlerBinding::EventHandlerNonNull;
use crate::dom::bindings::codegen::Bindings::MessagePortBinding::{
    MessagePortMethods, StructuredSerializeOptions,
};
use crate::dom::bindings::conversions::root_from_object;
use crate::dom::bindings::error::{Error, ErrorResult, ErrorToJsval, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::structuredclone;
use crate::dom::bindings::transferable::Transferable;
use crate::dom::bindings::utils::set_dictionary_property;
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;

#[dom_struct]
/// The MessagePort used in the DOM.
pub(crate) struct MessagePort {
    eventtarget: EventTarget,
    #[no_trace]
    message_port_id: MessagePortId,
    #[no_trace]
    entangled_port: Cell<Option<MessagePortId>>,
    detached: Cell<bool>,
}

impl MessagePort {
    fn new_inherited(message_port_id: MessagePortId) -> MessagePort {
        MessagePort {
            eventtarget: EventTarget::new_inherited(),
            entangled_port: Cell::new(None),
            detached: Cell::new(false),
            message_port_id,
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#create-a-new-messageport-object>
    pub(crate) fn new(cx: &mut JSContext, owner: &GlobalScope) -> DomRoot<MessagePort> {
        let port_id = MessagePortId::new();
        reflect_weak_referenceable_dom_object(
            cx,
            Rc::new(MessagePort::new_inherited(port_id)),
            owner,
        )
    }

    /// Create a new port for an incoming transfer-received one.
    pub(crate) fn new_transferred(
        cx: &mut JSContext,
        owner: &GlobalScope,
        transferred_port: MessagePortId,
        entangled_port: Option<MessagePortId>,
    ) -> DomRoot<MessagePort> {
        reflect_weak_referenceable_dom_object(
            cx,
            Rc::new(MessagePort {
                message_port_id: transferred_port,
                eventtarget: EventTarget::new_inherited(),
                detached: Cell::new(false),
                entangled_port: Cell::new(entangled_port),
            }),
            owner,
        )
    }

    /// <https://html.spec.whatwg.org/multipage/#entangle>
    pub(crate) fn entangle(&self, other_id: MessagePortId) {
        self.entangled_port.set(Some(other_id));
    }

    /// <https://html.spec.whatwg.org/multipage/#disentangle>
    pub(crate) fn disentangle(&self) -> Option<MessagePortId> {
        // Disentangle initiatorPort and otherPort, so that they are no longer entangled or associated with each other.
        // Note: called from `disentangle_port` in the global, where the rest happens.
        self.entangled_port.take()
    }

    /// 端口转移期间也可能解除关联。
    pub(crate) fn disentangled(&self) -> bool {
        self.entangled_port.get().is_none()
    }

    pub(crate) fn message_port_id(&self) -> &MessagePortId {
        &self.message_port_id
    }

    /// <https://html.spec.whatwg.org/multipage/#handler-messageport-onmessage>
    fn set_onmessage(
        &self,
        cx: &mut JSContext,
        listener: Option<RootedCallback<EventHandlerNonNull>>,
    ) {
        let eventtarget = self.upcast::<EventTarget>();
        eventtarget.set_event_handler_common(cx, "message", listener);
    }

    /// <https://html.spec.whatwg.org/multipage/#message-port-post-message-steps>
    #[expect(unsafe_code)]
    fn post_message_impl(
        &self,
        cx: &mut JSContext,
        message: HandleValue,
        transfer: CustomAutoRooterGuard<Vec<*mut JSObject>>,
    ) -> ErrorResult {
        // 序列化可执行网页的 getter，期间源端口可能关闭或转移。
        // 在调用网页代码之前保存目标标识，不能跨越此调用持有借用。
        let target_port = self.entangled_port.get();

        // Step 3
        let mut doomed = false;

        let ports = transfer
            .iter()
            .filter_map(|&obj| unsafe { root_from_object::<MessagePort>(cx, obj).ok() });
        for port in ports {
            // 步骤 2 检查对象自身。转移后的新对象会复用端口标识。
            if std::ptr::eq(&*port, self) {
                return Err(Error::DataClone(None));
            }

            // Step 4
            if let Some(target_id) = target_port.as_ref() &&
                port.message_port_id() == target_id
            {
                doomed = true;
            }
        }

        // Step 5
        let data = structuredclone::write(cx, message, Some(transfer))?;

        // 步骤 6 和 7。即使没有接收端，也必须先完成序列化和转移。
        if let Some(target_id) = target_port.filter(|_| !doomed) {
            self.global()
                .post_messageport_msg(target_id, PortMessageTask { data });
        }
        Ok(())
    }

    /// <https://streams.spec.whatwg.org/#abstract-opdef-crossrealmtransformsenderror>
    pub(crate) fn cross_realm_transform_send_error(&self, cx: &mut JSContext, error: HandleValue) {
        // Perform PackAndPostMessage(port, "error", error),
        // discarding the result.
        let _ = self.pack_and_post_message(cx, "error", error);
    }

    /// <https://streams.spec.whatwg.org/#abstract-opdef-packandpostmessagehandlingerror>
    pub(crate) fn pack_and_post_message_handling_error(
        &self,
        cx: &mut JSContext,
        type_: &str,
        value: HandleValue,
    ) -> ErrorResult {
        // Let result be PackAndPostMessage(port, type, value).
        let result = self.pack_and_post_message(cx, type_, value);

        // If result is an abrupt completion,
        if let Err(error) = result.as_ref() {
            // Perform ! CrossRealmTransformSendError(port, result.[[Value]]).
            rooted!(&in(cx) let mut rooted_error = UndefinedValue());
            error
                .clone()
                .to_jsval(cx, &self.global(), rooted_error.handle_mut());
            self.cross_realm_transform_send_error(cx, rooted_error.handle());
        }

        result
    }

    /// <https://streams.spec.whatwg.org/#abstract-opdef-packandpostmessage>
    pub(crate) fn pack_and_post_message(
        &self,
        cx: &mut JSContext,
        type_: &str,
        value: HandleValue,
    ) -> ErrorResult {
        // Let message be OrdinaryObjectCreate(null).
        rooted!(&in(cx) let mut message = JS_NewObject(cx, None));
        rooted!(&in(cx) let mut type_string = UndefinedValue());
        type_.to_jsval(cx, type_string.handle_mut());

        // Perform ! CreateDataProperty(message, "type", type).
        set_dictionary_property(cx, message.handle(), c"type", type_string.handle())
            .expect("Setting the message type should not fail.");

        // Perform ! CreateDataProperty(message, "value", value).
        set_dictionary_property(cx, message.handle(), c"value", value)
            .expect("Setting the message value should not fail.");

        // Let targetPort be the port with which port is entangled, if any; otherwise let it be null.
        // 由 post_message_impl 在序列化前保存目标。

        // Let options be «[ "transfer" → « » ]».
        auto_root!(&in(cx) let transfer = Vec::<*mut JSObject>::new());

        // Run the message port post message steps providing targetPort, message, and options.
        rooted!(&in(cx) let mut message_val = UndefinedValue());
        message.to_jsval(cx, message_val.handle_mut());
        self.post_message_impl(cx, message_val.handle(), transfer)
    }
}

impl Transferable for MessagePort {
    type Index = MessagePortIndex;
    type Data = MessagePortImpl;

    /// <https://html.spec.whatwg.org/multipage/#message-ports:transfer-steps>
    fn transfer(
        &self,
        _cx: &mut js::context::JSContext,
    ) -> Fallible<(MessagePortId, MessagePortImpl)> {
        // <https://html.spec.whatwg.org/multipage/#structuredserializewithtransfer>
        // Step 5.2. If transferable has a [[Detached]] internal slot and
        // transferable.[[Detached]] is true, then throw a "DataCloneError"
        // DOMException.
        if self.detached.get() {
            return Err(Error::DataClone(None));
        }

        self.detached.set(true);
        // 连接由转移后的端口接管，旧包装对象不再拥有它。
        self.disentangle();
        let id = self.message_port_id();

        // 1. Run local transfer logic, and return the object to be transferred.
        let transferred_port = self.global().mark_port_as_transferred(id);

        Ok((*id, transferred_port))
    }

    /// <https://html.spec.whatwg.org/multipage/#message-ports:transfer-receiving-steps>
    fn transfer_receive(
        cx: &mut js::context::JSContext,
        owner: &GlobalScope,
        id: MessagePortId,
        port_impl: MessagePortImpl,
    ) -> Result<DomRoot<Self>, ()> {
        let transferred_port =
            MessagePort::new_transferred(cx, owner, id, port_impl.entangled_port_id());
        owner.track_message_port(&transferred_port, Some(port_impl));
        Ok(transferred_port)
    }

    fn serialized_storage<'a>(
        data: StructuredData<'a, '_>,
    ) -> &'a mut Option<FxHashMap<MessagePortId, Self::Data>> {
        match data {
            StructuredData::Reader(r) => &mut r.port_impls,
            StructuredData::Writer(w) => &mut w.ports,
        }
    }
}

impl MessagePortMethods<crate::DomTypeHolder> for MessagePort {
    /// <https://html.spec.whatwg.org/multipage/#dom-messageport-postmessage>
    fn PostMessage(
        &self,
        cx: &mut JSContext,
        message: HandleValue,
        transfer: CustomAutoRooterGuard<Vec<*mut JSObject>>,
    ) -> ErrorResult {
        self.post_message_impl(cx, message, transfer)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-messageport-postmessage>
    fn PostMessage_(
        &self,
        cx: &mut JSContext,
        message: HandleValue,
        options: &StructuredSerializeOptions,
    ) -> ErrorResult {
        auto_root!(&in(cx) let guard =
            options
                .transfer
                .iter()
                .map(|js| js.get())
                .collect::<Vec<_>>());
        self.post_message_impl(cx, message, guard)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-messageport-start>
    fn Start(&self, cx: &mut JSContext) {
        if self.detached.get() {
            return;
        }
        self.global().start_message_port(cx, self.message_port_id());
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-messageport-close>
    fn Close(&self, cx: &mut JSContext) {
        // Set this's [[Detached]] internal slot value to true.
        if self.detached.replace(true) {
            return;
        }

        let global = self.global();
        global.close_message_port(self.message_port_id());

        // If this is entangled, disentangle it.
        global.disentangle_port(cx, self);
    }

    /// <https://html.spec.whatwg.org/multipage/#handler-messageport-onmessage>
    fn GetOnmessage(&self, cx: &mut JSContext) -> Option<RootedCallback<EventHandlerNonNull>> {
        let eventtarget = self.upcast::<EventTarget>();
        eventtarget.get_event_handler_common(cx, "message")
    }

    /// <https://html.spec.whatwg.org/multipage/#handler-messageport-onmessage>
    fn SetOnmessage(
        &self,
        cx: &mut JSContext,
        listener: Option<RootedCallback<EventHandlerNonNull>>,
    ) {
        self.set_onmessage(cx, listener);
        // 即使首次赋值为 null 也会启动队列，已关闭的端口由 Start 忽略。
        self.Start(cx);
    }

    // <https://html.spec.whatwg.org/multipage/#handler-messageport-onmessageerror>
    event_handler!(messageerror, GetOnmessageerror, SetOnmessageerror);
}
