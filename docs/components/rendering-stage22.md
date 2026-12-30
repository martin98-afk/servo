# 第 22 阶段 · 上游同步与聊天首帧

2026-12-30 在引擎 `6f9a3fc8d` 上按下表顺序移植。上游比较范围为 [0528e6efb 至 752f3bc3a](https://github.com/servo/servo/compare/0528e6efb6c523e692edb155665bdcfe9129213e...752f3bc3a75ca4c0cca113b99af839014d1f196f)。保留本地 WebRender、存储、Stylo 依赖、共享画布与会话行协议。宿主沿用 `drifox-servor` 的 `f4f8148`，需要用相邻目录中的新引擎重新编译。

| 官方变更 | 原提交 | 接入内容 |
| --- | --- | --- |
| [#51142](https://github.com/servo/servo/pull/51142) | [`58bde440f`](https://github.com/servo/servo/commit/58bde440f59ab253e223e893aa9d47e33f69ce4d) | 统一文档来源判定 |
| [#51143](https://github.com/servo/servo/pull/51143) | [`18dbaf64f`](https://github.com/servo/servo/commit/18dbaf64fc584248f8cada76541ee4ede4501bc4) | 补齐导航后同源广播用例 |
| [#50681](https://github.com/servo/servo/pull/50681) | [`a331b497b`](https://github.com/servo/servo/commit/a331b497b268b5ee0015653939eb19f13ed80aa8) | 按管线实际文档来源校验消息 |
| [#51141](https://github.com/servo/servo/pull/51141) | [`5a8ece502`](https://github.com/servo/servo/commit/5a8ece502f9f9b7b7cf3df8784bf2cb5843ca1c1) | 减少整数顶点属性拷贝 |
| [#51158](https://github.com/servo/servo/pull/51158) | [`1de54d6d9`](https://github.com/servo/servo/commit/1de54d6d93c9c832a623aae9402b5b596ff5f85b) | 直接使用类型化数组清空缓冲 |
| [#51188](https://github.com/servo/servo/pull/51188) | [`470b8783f`](https://github.com/servo/servo/commit/470b8783f0a5263c2216b375537c1b6eaf3750f9) | 单进程复用画布读回缓冲 |
| [#51205](https://github.com/servo/servo/pull/51205) | [`88b8d0545`](https://github.com/servo/servo/commit/88b8d0545cc6d646f2f8d90f30875479a6632179) | 直接读回到共享内存 |
| [#51179](https://github.com/servo/servo/pull/51179) | [`86315d2b4`](https://github.com/servo/servo/commit/86315d2b4d1a1a47efcb940666a14239bb7335dc) | 从类型化数组构造 DOMMatrix |
| [#50827](https://github.com/servo/servo/pull/50827) | [`cd0fd94c9`](https://github.com/servo/servo/commit/cd0fd94c96f47876479f0d97f6f9237990d0791c) | 合并重复的观察者查询 |
| [#51193](https://github.com/servo/servo/pull/51193) | [`5e3bb32df`](https://github.com/servo/servo/commit/5e3bb32df57e7f7c51cf43fdc942c016095b5207) | 脚本执行入队 |
| [#39417](https://github.com/servo/servo/pull/39417) | [`7b1272670`](https://github.com/servo/servo/commit/7b127267076b55a55d09ce2742259561bbf45628) | 异步报告模块执行错误 |
| [#51147](https://github.com/servo/servo/pull/51147) | [`528f32f33`](https://github.com/servo/servo/commit/528f32f335c072fea8ea2cdb514cfdadb7397eec) | 拆分行内文字的字体、级别和方向 |
| [#50649](https://github.com/servo/servo/pull/50649) | [`4ffd15e6c`](https://github.com/servo/servo/commit/4ffd15e6c98516a40df7d5962f18a1e20ede9fa6) | 失焦关闭选择器并等宿主确认状态 |
| [#51144](https://github.com/servo/servo/pull/51144) | [`9bfea3fa1`](https://github.com/servo/servo/commit/9bfea3fa12035738994a426292404c1af2b8a814) | 按文字和表情呈现方式区分后备字体 |
| [#50869](https://github.com/servo/servo/pull/50869) | [`e51828488`](https://github.com/servo/servo/commit/e518284884f9760ee86adbaeae022b95650a7950) | 支持字体内置小型大写字母 |
| [#51169](https://github.com/servo/servo/pull/51169) | [`574b25f17`](https://github.com/servo/servo/commit/574b25f17c60b9f58cfc2b2d5a70d01f92a649d6) | 批量查询字形编号与前进量 |

## 分支差异

- 普通行与已封闭行都保留对应片段的字体、双向级别和文字方向。行片段的计数和原有前缀复用不变。批处理路径和紧凑行测试一起改用 Skrifa 的字形编号。
- 后备字体缓存保存合成前的字体。替换后备项时仍使已验证的字符覆盖范围失效，家族匹配和后备缓存都区分文本与表情变体。
- 保留本地 Stylo `f3ebfa4a` 的容器查询单位修改。该版本用同一个静态开关控制 `font-synthesis-small-caps`、`font-synthesis-position` 和 `font-synthesis` 简写，因此一起开放解析。这里没有为上标和下标添加新的排版实现。后续更新 Stylo 时复核开关。
- 下拉框保留本地指针事件过滤，关闭和打开状态由宿主应答确认。删除项是上游同步的 WPT 预期元数据，原测试保留。新增导航后广播与选择器隐藏用例。

## 验证范围

macOS arm64。沿用第 21 阶段的 nextest 命令，在筛选表达式里追加 `test(glyph) | test(font_group)`。128 项通过，407 项未选中。另在增加后备字体变体回归后运行下列命令，4 项通过，含重复选测。

```sh
cargo nextest run --locked --offline -p servo-fonts --lib -E 'test(family_match) | test(compact_simple_line) | test(uniform_run) | test(glyph)' -j 2
```

用重新构建的 macOS release 宿主打开本地 HTML，检查 srcdoc 来源、DOMMatrix、MutationObserver、WebGL2 的整数顶点属性和绿色像素读回、模块执行次序及动态导入成功和异常路径。检查小型大写字母属性识别、排版和选择框失焦后重新聚焦。没有执行完整 WPT、原生选择器弹窗交互或跨平台真机验证。端到端滚动结果与协议在本目录的配套记录中。
