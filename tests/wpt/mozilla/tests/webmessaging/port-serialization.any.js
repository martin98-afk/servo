// META: global=window,dedicatedworker
// https://html.spec.whatwg.org/multipage/web-messaging.html#message-port-post-message-steps

test(() => {
    const {port1, port2} = new MessageChannel();
    port1.close();
    assert_throws_dom("DataCloneError", () => port1.postMessage(() => {}));
    assert_throws_dom("DataCloneError", () => port1.postMessage(null, [port1]));
    port2.close();
}, "端口关闭后仍须检查不可克隆的消息和转移列表");

test(() => {
    const {port1, port2} = new MessageChannel();
    const listener = () => {};
    port1.onmessage = listener;
    port1.close();
    assert_equals(port1.onmessage, listener);
    port1.onmessage = null;
    assert_equals(port1.onmessage, null);
    port2.close();
}, "关闭端口不会清空或禁用事件处理器属性");

promise_test(async t => {
    const {port1, port2} = new MessageChannel();
    t.add_cleanup(() => { port1.close(); port2.close(); });
    const event = new Promise(resolve => { port2.onmessage = resolve; });
    port1.postMessage("ping");
    const e = await event;
    assert_equals(e.data, "ping");
    assert_equals(e.origin, "");
    assert_equals(e.source, null);
    assert_equals(e.lastEventId, "");
}, "端口消息不继承窗口消息的来源信息");
