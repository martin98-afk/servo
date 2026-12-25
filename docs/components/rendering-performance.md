# 渲染性能、内存和 Chrome 对照

## 如何选择绘图上下文

同一 Servo 实例下，多个 WebView 传入同一个 `Rc<dyn RenderingContext>` 时会共用一个 WebRender 渲染器和交换链。适用于尺寸一致、同时只显示一页的标签页。新建页面后、下一次事件循环前调用 `show_exclusively()`，切换时同样调用一次。它只提交一次根显示列表，保留每个页面的 DOM、Canvas 和脚本状态。同一上下文有可见页时，隐藏页不再重复收到新帧回调。焦点仍由宿主管理。宿主需要等新帧就绪再展示，切换调用本身不会同步替换屏幕像素。

```rust
let first = WebViewBuilder::new(&servo, context.clone()).url(first_url).build();
let second = WebViewBuilder::new(&servo, context.clone()).url(second_url).build();
second.show_exclusively();
// 切回时无需重建文档。
first.show_exclusively();
```

同一上下文的 `resize` 会影响其中全部页面。独立尺寸、同时可见或需要分别导出 IOSurface 的页面应保留独立上下文。共享上下文的显示内容、截图和输入目标需由宿主协调，不能用作跨信任域的隔离机制。

同一引擎中的 WebRender 实例复用工作线程池和临时内存块池。最后一个渲染器退出后，弱引用不会阻止池回收。`SoftwareRenderingContext` 采用 512×512 纹理图集、256×256 缓存瓦片和 64 KiB 默认上传缓冲，按需增加纹理或单独分配大图。窗口上下文沿用原图集和瓦片设置。较小的瓦片和图集可能使大页面的绘制批次增加，需结合目标负载测量。

暂停独立离屏页面时先 `resize(PhysicalSize::new(1, 1))` 再 `hide()`。当同一上下文的所有页面均已隐藏，WebRender 会回收可重建的纹理缓存。恢复时还原尺寸并调用 `show()` 或 `show_exclusively()`，首次重绘可能有额外开销。普通标签页切换保留缓存。IOSurface 的所有权和回执规则见 [macOS 离屏共享纹理](iosurface.md)。

## 复测

在仓库根目录构建测试程序，把 Cargo 输出的 `Executable tests/rendering_probe.rs (...)` 括号内的路径赋给 `PROBE`。比较两个版本时，使用相同编译配置和探针代码，重新构建前先备份旧程序，然后将两份程序分别命名并复制到同一个独立目录运行。本机实测可执行文件所在目录会影响启动开销和进程总内存。

```sh
cargo test --locked --offline -p servo --features default_web_features,storage-sql-conformance --test rendering_probe --no-run
python3 etc/ci/performance/compare_rendering.py "$PROBE" --runs 7 > target/rendering-report.json
```

可传入 `--baseline 旧程序路径` 交替运行，`--chrome` 指定 Chrome 可执行文件，默认使用 macOS 的 Google Chrome。脚本使用临时用户目录加载本地 HTML。每轮 Servo 使用新进程，记录 2,000 行 DOM 下 60 次强制布局读取和 100 次容器属性写入的耗时，预热各 6 次。macOS 另记整个进程的 CPU 时间和峰值内存。Chrome 只提供行为对照，不比较不同构建和进程模型的运行速度。

`checks` 是 Chrome 的原始结果，`differences` 列出 Servo 不同项及其实际值。对照包括布局宽度之和、最后一次属性值、动态添加、变更与移除锚点、显式和隐式引用、容器单位和 Canvas 清除。两项 CSS 首选项关闭时仅记录差异。开启时若与 Chrome 有差异，脚本退出码为 1。多轮结果不稳定也会失败。这些检查不代表完整网站兼容性或 WPT 通过率。

锚点定位关闭或样式遍历尚未发现命名锚点时跳过额外的全树扫描。首次发现后保留原有重建流程，避免局部重排遗漏其他分支。省略名称的 `anchor()` 使用 `position-anchor`。尺寸容器自身重算样式时会重算后代，覆盖明确宽度和边框盒的动态变化。尚未覆盖所有自动尺寸、多轮布局和跨包含块定位情形。

## macOS 内存测量

`about:memory` 的 `phys-footprint` 和下列探针使用系统返回的进程物理内存压力，单位为字节。该指标与 RSS 不同，不应把多个进程的共享图形资源简单相加。

在 macOS 上按 10,000,000 字节的新增轻量页预算复测，建议关闭同时进行的编译和其他重负载。以下命令使用独立进程重复每组场景 3 轮，输出各轮每一页绘制后的进程占用、相邻增量及超标清单。

```sh
python3 etc/ci/performance/check_webview_memory.py "$PROBE" --runs 3 > target/webview-shared.json
```

判定范围为共用一个绘图上下文的 6 个轻量标签页，分别测试 800×360 文字、800×360 追加 100 行和 1280×720 文字。每轮从第 2 页起，任一页超出预算即返回退出码 1。独立上下文和 2,000 行大页面作为对照，超标仍写入 `over_budget`，包含页号、增量和超出字节数。该检查不改变分辨率、卸载页面或中止绘制。

单独测量其他场景时可直接运行测试程序。

```sh
VIEW_COUNT=6 VIEW_WIDTH=800 VIEW_HEIGHT=360 "$PROBE" --ignored --nocapture --exact webview_footprint
VIEW_SHARED=1 VIEW_COUNT=6 VIEW_MAX_BYTES=10000000 "$PROBE" --ignored --nocapture --exact webview_footprint
VIEW_SHARED=1 VIEW_ROWS=100 VIEW_WIDTH=1280 VIEW_HEIGHT=720 "$PROBE" --ignored --nocapture --exact webview_footprint
```

每页使用本地中英文文字，可以通过 `VIEW_ROWS` 追加内容行。设置 `VIEW_CYCLES=5` 可在同一引擎内反复开关页面，每轮关闭后再等待 2 秒记录 `settled`。默认每页独立绘图，`VIEW_SHARED=1` 时同一时刻只有一页可见。探针记录启动、创建引擎、建立上下文、加载、两次绘制并交换 IOSurface、暂停和关闭阶段的进程占用。每次采样都是当时值，无法捕捉两个采样点之间的瞬时峰值。测试不包含 Qt 或消费者进程。

`MAX_ADDITIONAL_VIEW_BYTES` 是第 2 页起相邻两次 `paint` 采样增量的最大值。默认逐页报告超出 10,000,000 字节的增量。设置 `VIEW_MAX_BYTES` 可以指定其他预算并对最大增量做断言。第 1 页包含进程级初始化开销，单独看 `paint 1` 和 `engine 0`。增量预算只用于回归检测，无法限制网页的实际分配。单张未压缩 RGBA 帧至少需要宽×高×4 字节，另外还有交换链、文档、脚本和图形资源。使用十进制 MB 时，2560×1440 的单帧就需要 14.75 MB。
