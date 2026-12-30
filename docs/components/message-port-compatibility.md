# 消息端口与命名空间兼容性

## 消息端口

[HTML 消息端口发送步骤](https://html.spec.whatwg.org/multipage/web-messaging.html#message-port-post-message-steps)要求先确定接收端，再序列化消息。序列化可调用网页的属性访问器，此时源端口可能关闭或转移到其他全局环境。原实现持有端口的动态借用，并在序列化结束后用源标识重新查询端口表，可能遇到重复借用或端口已经移出的情况。

现在按值保存目标标识，完成序列化后直接向该目标排队。接收端转移时仍由原有的路由和缓冲机制处理。旧包装对象不再持有连接，重复关闭不影响新对象。自转移检查比较对象身份，避免把复用同一端口标识的新对象当成发送者。

- 已关闭、已经转移或没有接收端的端口仍执行结构化序列化，保留转移副作用和异常。没有接收端时不投递。
- 关闭不清除 `onmessage`。首次设置该属性时即使值为 `null` 也启动队列，已分离的端口不会被重新启用。移除消息端口上已废弃的 `onclose` 属性和 `close` 事件。
- 端口消息只设置数据和转移端口，`origin` 为空字符串，`source` 为 `null`。窗口消息仍校验目标来源，并携带发送窗口的来源。跨站测试单独验证这两个通道。
- 内部 `PortMessageTask` 不再传输来源字段，通信双方应使用同一构建的组件。

## 命名空间

按 [Web IDL 命名空间](https://webidl.spec.whatwg.org/#es-namespaces)在命名空间对象上直接生成 `Symbol.toStringTag`，使用小写的 `console` 和大写的 `CSS` 等原始标识符。属性只读、不可枚举、可配置。普通命名空间直接继承 `Object.prototype`，[console](https://console.spec.whatwg.org/#console-namespace) 保留中间空原型。

## 回归范围

在 Servo 的 WPT 环境中运行以下测试。新增测试位于 `tests/wpt/mozilla/tests/`，上游测试位于 `tests/wpt/tests/`。

- `console/namespace-prototype.html`、`console/console-namespace-object-class-string.any.js` 和 `css/cssom/CSS-namespace-object-class-string.html` 检查原型、属性描述符及删除后的行为。
- `webmessaging/port-serialization.any.js`、`webmessaging/port-ownership.any.js` 检查错误、消息字段、关闭、转移和处理器赋值。跨站用例为 `webmessaging/port-origin.sub.html`。
- `webmessaging/message-channels/` 下的 `historical.any.js`、`transfer-from-closed-port.any.js` 和 `transfer-source-port-during-serialization.any.js` 检查旧接口、无接收端时的转移以及序列化期间移交端口。
- 同源和跨站 iframe 各传递 100 个端口，另测窗口目标来源不匹配、消息顺序、流转移及取消。

使用本地 HTTP 服务和 WPT 的 testharness.js 对照 Firefox 162.0.2 与 DriFox 远程页面使用的 Servo Release 宿主。跨站使用 127.0.0.1 和 localhost，分别启动隔离配置。该对照只覆盖选定的用例，未运行完整 WebDriver 套件。不能据此推断第三方人机验证的拒绝原因。

## 本轮实测

| 测试范围 | 旧版 Servo | 修复版 Servo | Firefox 162.0.2 |
| --- | ---: | ---: | ---: |
| 81 组共同基线 | 179 / 217 | 217 / 217 | 217 / 217 |
| 4 组端口所有权与序列化期间转移 | 未执行 | 12 / 12 | 12 / 12 |

旧版有序列化期间转移端口的崩溃预期，因此未运行后 4 组。修复版在窗口、专用 Worker 中通过了相应测试。废弃事件的测试还覆盖共享 Worker 和 Service Worker。本轮移除的 5 个预期文件只含上述已通过测试的失败或崩溃标记，测试本身保留。
