// META: global=window,dedicatedworker
// https://html.spec.whatwg.org/multipage/web-messaging.html#message-ports

promise_test(async t => {
    const {port1, port2} = new MessageChannel();
    const moved = structuredClone(port1, {transfer: [port1]});
    t.add_cleanup(() => { moved.close(); port2.close(); });
    port1.close();
    const next = new Promise(resolve => { port2.onmessage = resolve; });
    port1.postMessage("old");
    moved.postMessage("new");
    assert_equals((await next).data, "new");
}, "转移后关闭旧对象不应断开新端口");

test(() => {
    const {port1, port2} = new MessageChannel();
    const buf = new ArrayBuffer(16);
    port1.postMessage({get value() { port1.close(); return 1; }}, [buf]);
    assert_equals(buf.byteLength, 0);
    port2.close();
}, "消息访问器关闭发送端后仍须完成缓冲区转移");

promise_test(async t => {
    const {port1, port2} = new MessageChannel();
    t.add_cleanup(() => { port1.close(); port2.close(); });
    const first = new Promise(resolve => {
        port2.addEventListener("message", e => resolve(e.data));
        t.step_timeout(() => resolve("timeout"), 500);
    });
    port2.onmessage = null;
    port1.postMessage("ok");
    assert_equals(await first, "ok");
}, "首次设置 onmessage 为 null 时也会启用队列");

test(() => {
    const {port1, port2} = new MessageChannel();
    const moved = structuredClone(port1, {transfer: [port1]});
    port1.postMessage(0, [moved]);
    assert_throws_dom("DataCloneError", () => structuredClone(moved, {transfer: [moved]}));
    port2.close();
}, "旧对象和转移后的新端口属于不同的 JavaScript 对象");
