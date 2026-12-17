/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::MutableHandleValue;
use js::jsapi::Heap;
use js::jsval::JSVal;
use js::rust::HandleValue;
use script_bindings::codegen::GenericBindings::IDBRecordBinding::IDBRecordMethods;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::root::DomRoot;
use storage_traits::indexeddb::IndexedDBKeyType;

use crate::dom::globalscope::GlobalScope;
use crate::dom::indexeddb::key::key_type_to_jsval;

/// <https://w3c.github.io/IndexedDB/#idbrecord>
#[dom_struct]
pub struct IDBRecord {
    reflector_: Reflector,
    #[no_trace]
    key: IndexedDBKeyType,
    #[no_trace]
    primary_key: IndexedDBKeyType,
    #[ignore_malloc_size_of = "mozjs"]
    value: Heap<JSVal>,
}

impl IDBRecord {
    pub fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        key: IndexedDBKeyType,
        primary_key: IndexedDBKeyType,
        value: HandleValue,
    ) -> DomRoot<Self> {
        let record = Box::new(IDBRecord {
            reflector_: Reflector::new(),
            key,
            primary_key,
            value: Heap::default(),
        });
        record.value.set(value.get());
        reflect_dom_object(cx, record, global)
    }
}

impl IDBRecordMethods<crate::DomTypeHolder> for IDBRecord {
    /// <https://w3c.github.io/IndexedDB/#dom-idbrecord-key>
    fn Key(&self, cx: &mut JSContext, answer: MutableHandleValue) {
        key_type_to_jsval(cx, &self.key, answer);
    }

    /// <https://w3c.github.io/IndexedDB/#dom-idbrecord-primarykey>
    fn PrimaryKey(&self, cx: &mut JSContext, answer: MutableHandleValue) {
        key_type_to_jsval(cx, &self.primary_key, answer);
    }

    /// <https://w3c.github.io/IndexedDB/#dom-idbrecord-value>
    fn Value(&self, mut answer: MutableHandleValue) {
        answer.set(self.value.get());
    }
}
