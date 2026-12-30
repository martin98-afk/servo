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

另用本地 HTTP 服务加载上游 testharness 和页面脚本，把结果收集器换成宿主查询的完成回调。首次执行脚本顺序页 1 超时。增大本地 HTTP 监听队列后重跑三轮，每轮 8 页、12 条断言通过，包括 4 种导航后的 BroadcastChannel、小型大写属性值和 evaluation-order 的第 1、2、4 页。未用官方全套 wptrunner。客户端离屏选测 564 项通过、3 项跳过，另有选区、复制、链接、主题及菜单等 30 项通过，主窗口滚动和拖动 10 项、字体和缩放 2 项、流式与预塑形 22 项通过。

## 客户端交接和复测

客户端提交 `d93b29b8f`，详见该仓库 `docs/perf/perf-ledger.md` 中的「Servo 快滚正文与流式文字」。只为启用了原图交接的页面提前提交快滚正文，沿用原配额和按代次的验收。普通流式文字临时提高共享画布的调度频率。宿主沿用原协议，本机用新引擎重新编译，未发布。

[逐次测量](rendering-stage22.json) 内的 `base1–3` 和 `fin1–3` 为原版与 90 Hz 候选交错计时，底版客户端均为 `12881a76e`，原宿主和新宿主的 SHA-256 见文件开头。定稿对低于 50 Hz 的屏幕保留原始频率，测试屏幕报告 60 Hz。后续客户端接入了新的下拉框回归测试。不能由两组结果分离引擎、客户端各自的贡献。

主窗口启动真实 Servo 子进程，Qt offscreen 2×，50 对非等高问答，首屏放行后不额外等待。滚轮每步 640 逻辑像素，上行 120 步再返回 135 步。步间隔包括 16 ms 驱动等待，首程按实际移动统计。之后每 35 ms 追加四个汉字，共 80 次。关闭历史预压缩。每项分别取三次中位，CPU 是测试区间内进程消耗的毫秒数，Qt 包括测试驱动。内存口径为两进程物理占用在同一采样点的和，未连续采样，可能漏掉瞬时峰值。

| 观测 | 原版 | 90 Hz 候选 | 挑战值 |
| --- | ---: | ---: | ---: |
| 首屏准备耗时 | 487.25 ms | 435.30 ms | — |
| 首程步间 P95 | 26.34 ms | 22.96 ms | ≤ 20 ms |
| 返程步间 P95 | 18.07 ms | 18.09 ms | 靠近驱动等待时间 |
| 全程步间 P95 | 23.66 ms | 22.10 ms | — |
| 首程最后一次网页绘制返回 P95 | 16.83 ms | 19.59 ms | — |
| 滚动 Qt CPU | 2,055 ms | 1,898 ms | ≤ 1,200 ms |
| 滚动 Servo CPU | 411 ms | 395 ms | ≤ 250 ms |
| 滚动双进程采样峰值 | 582.91 MiB | 588.63 MiB | ≤ 450 MiB |
| 流式收帧间隔 P95 | 20.49 ms | 14.04 ms | ≤ 17 ms |
| 流式 Qt / Servo CPU | 491 / 414 ms | 536 / 543 ms | — |
| 短流收帧数 | 175 | 256 | — |
| 结束等待 300 ms 后再空闲 3 s | 395.38 MiB | 400.89 MiB | — |

首程最后一次绘制只覆盖当步实际发生的网页绘制，不能判断正文是否齐备。流式收帧按客户端回调计时，不代表显示器刷新率。90 Hz 组分别为 14.70、13.95、14.04 ms。另一次 80 Hz 对照为 `finala1–3` 和 `finalb1–3`，帧间隔从 19.78 到 16.77 ms，其中一次为 17.13 ms。80 Hz 的流式 Qt / Servo CPU 为 515 / 506 ms。选择前者以保留时间余量，代价是流式 CPU 增加。

### 快滚完整性

抓图严格组与纯计时分开，每次重新启动。160 档在固定步数内覆盖的路程较短。四轮往返每轮上行和下行各 35 步。分子为异常采样数量。正文与占位可能在同一卡片上重复检查。

| 输入 | 对应记录 | 占位或遮罩空白 | 正文近单色 | 会话原图不一致 | 最大稳定锚点位移 |
| --- | --- | ---: | ---: | ---: | ---: |
| 640 原版 | newbaseStrict | 46/129 | 35/450 | 0/45 | 0 |
| 160 | verify160 | 0/275 | 0/313 | 0/42 | 0 |
| 320 | verify320 | 0/152 | 0/399 | 0/44 | 0 |
| 640 | verify、verifyB、verifyC | 0/224 | 0/1360 | 0/129 | 0 |
| 960 | extra1、extra2 | 0/104 | 0/942 | 0/82 | 0 |
| 640 四轮往返 | verifyAlt | 0/476 | 0/169 | 0/43 | 0 |

原版 640 首程有 25 步空白。单次移动超过一屏时，只准备相邻两张的初版在 960 组出现 6 步空白及最大 189 像素位移，见 `s22e`。仅在已经向前推进、待处理队列未满且同一方向输入仍有效时，才追加一个槽位。另一次单独跟踪 `timeline1.json` 中，按视图编号及几何代次匹配的 42 张回复均提前 2 至 4 步提交，其中 34 张提前 3 步。首次可见采样均已有同代验收图像。提交到验收中位 9.646 ms，满足 10 ms 挑战值。探针包含回调时间，不能分离脚本、排版和读回成本。

### 资源限制与未采用的试验

- 同一问答下，交接条带改用无损快速压缩后，去重后条带共 442,565 → 524,534 字节，字节限额不变。
- 独立进程打开 `DRIFOX_CANVAS_GPU_STATS=1` 并抽取 vmmap。宿主报告的图形资源总量最高点中，WebRender 图块为 62.50 MiB、画布按宽高估计为 37.43 MiB。宿主物理占用在第 18 步为 312.8 MiB、第 254 步为 115.6 MiB。系统统计可能已纳入纹理和表面，不能再与这些数字相加。诊断有额外开销，未并入计时结果。
- `cap6strict`、`cap5strict` 减少首批页面后分别出现 2 和 4 步空白。限制活动页及前瞻的 `mem2` 和减小预留行数的 `mem3` 使宿主滚动 CPU 分别达到 661 和 901 ms。均未采用。其余带 cap、mem、tune 的样本为临时实验。
- 首程 20 ms、滚动 CPU 和 450 MiB 峰值仍未通过。应分别测量整窗重绘与边界回弹耗时、首次分配和换页后仍在使用的图块，以及活动网页与实际占用的物理表面。避免以牺牲首程覆盖、降低分辨率或增加首屏等待换取单项数字。

### 本机默认入口核对

在源码版 DriFox 的 `native/bin/drifox-servo-host` 旁备份原文件为 `drifox-servo-host.bak-before-stage22`，校验 SHA-256 和 macOS 签名后同目录替换。同步保存新宿主到宿主仓库的 `target/stage22/drifox-servo-host`。现有进程未重启。回退宿主时可先关闭使用它的源码版应用，再用同目录备份恢复默认文件。客户端改动为独立提交，单换宿主不撤销客户端改动。

实际客户端目录含同步进行的导航改动，测试时文件内容与 `8e2062362` 相同。选测 564 项通过、3 项跳过。默认路径下 640、960 和四轮往返严格组（`installed`、`installed960`、`installedAlt`）均无空白、正文近单色、错图或锚点位移。单独跟踪 `installedTrace.json` 的 42 张回复首次可见均已验收，提交到验收中位 8.90 ms。另起四个进程串行计时，使用相同的 640 输入。没有将以下结果混入前面的交错对照。

| 记录 | 首程 P95 / ms | 返程 P95 / ms | Qt CPU / ms | Servo CPU / ms | 滚动峰值 / MiB | 空闲末 / MiB | 流式间隔 P95 / ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| release1 | 25.03 | 17.97 | 1833 | 392 | 592.05 | 407.05 | 15.83 |
| release2 | 25.82 | 32.10 | 1964 | 434 | 587.49 | 408.10 | 15.53 |
| release3 | 22.23 | 17.87 | 1798 | 369 | 588.35 | 399.20 | 13.82 |
| release4 | 24.66 | 20.05 | 1874 | 385 | 590.66 | 387.65 | 13.59 |
| 中位数 | 24.84 | 19.01 | 1853.5 | 388.5 | 589.50 | 403.12 | 14.68 |

第二次返程出现较长的步间隔，尚未确定原因。四次是分别启动的进程，不能据此推断单次长会话没有累积增长。
