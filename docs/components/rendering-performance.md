# 渲染性能、内存和 Chrome 对照

## Windows 本地宿主的脚本更新与画布回收

Windows 脚本线程在一轮消息处理后核对宿主调用 `evaluate_javascript` 和 `run_javascript_batch` 的目标。仅当对应的 `file:` 文档未被节流且需要更新、线程没有运行动画时，才将两次绘制机会的最小目标间隔从 20 ms 调整到 8 ms。计时从上次绘制机会算起。已排队的回调仍合并，正常动画、远程文档和没有变化的查询不因这一分支额外请求绘制。Windows 的实际唤醒可能晚于目标。

配套 DriFox-Servo 宿主中，Windows 本地 ANGLE 软件独立页使用持久表面，按损伤区域读回。有效映射下与画布共用分带暂存区。独立页和共享画布各保留一个可复用的 ANGLE 设备，避免在最后一张画布销毁后重新分配设备。两类视图可能使用不同适配器。仅重编引擎库不会替换客户端正在使用的宿主。

### 本机离屏对照

对照使用 Servo `7c856d5d8` 和 DriFox-Servo `bb6ba5f`。两组均为 Windows x64、Rust 1.99.1 的开发构建，未启用 GStreamer。启动 `--shared --transparent`，使用独立临时目录、Qt ANGLE 和 WARP。每个进程打开三张含中文段落的本地页，在第一页用静默脚本替换尾部文字，收到映射帧并确认后才发送下次更新。预热 60 次，再测 60 次。按旧、新、新、旧、旧、新顺序运行，各取三次中位数。时间从发送命令到收到帧，私有内存在更新结束时采样。

| 场景（每页物理像素） | 更新间隔中位数，旧 → 新 | P95，旧 → 新 | 宿主私有内存，旧 → 新 |
| --- | ---: | ---: | ---: |
| 配对共享画布 1280 × 900 | 31.18 → 15.61 ms | 32.79 → 16.91 ms | 64 → 66 MiB |
| 三张独立页 2400 × 2600 | 21.71 → 15.56 ms | 32.56 → 17.31 ms | 354 → 108 MiB |

独立页每次原本读回 624 万像素，更新后的测量段中位数为 65536 像素。共享画布组中有一次新版 P95 为 23.74 ms。以上数据不含 Qt 呈现时间，也未覆盖真实会话的长时间峰值。

另设 `DRIFOX_SERVO_GRAPHICS=accelerated`，在同一个宿主中保留一张普通页，连续创建、出帧并关闭 24 张 1000 × 800 配对画布。第 4 至第 24 轮，旧版句柄从 664 增至 1127，私有内存从 166 增至 390 MiB。新版句柄从 585 增至 591，私有内存从 130 增至 139 MiB。宿主仓库的 `scripts/test_retained_pixels.py` 另用 WARP 验证画布回收、整帧像素、局部变化、换映射和暂停恢复。

## 如何选择绘图上下文

同一 Servo 实例下，多个 WebView 传入同一个 `Rc<dyn RenderingContext>` 时会共用一个 WebRender 渲染器和交换链。适用于尺寸一致、同时只显示一页的标签页。新建页面后、下一次事件循环前调用 `show_exclusively()`，切换时同样调用一次。它只提交一次根显示列表，保留每个页面的 DOM、Canvas 和脚本状态。同一上下文有可见页时，隐藏页不再重复收到新帧回调。焦点仍由宿主管理。宿主需要等新帧就绪再展示，切换调用本身不会同步替换屏幕像素。

```rust
let first = WebViewBuilder::new(&servo, context.clone()).url(first_url).build();
let second = WebViewBuilder::new(&servo, context.clone()).url(second_url).build();
second.show_exclusively();
// 切回时无需重建文档。
first.show_exclusively();
```

需要同时显示多个不同尺寸页面时，可以将它们放到[同一画布的不同区域](#多页同屏)。若每页须独立导出 IOSurface、消费者回执相互独立，或彼此不受信任，请继续使用独立绘图上下文。

同一引擎中的 WebRender 实例复用工作线程池和临时内存块池。最后一个渲染器退出后，弱引用不会阻止池回收。`SoftwareRenderingContext` 采用 512×512 纹理图集、256×256 缓存瓦片和 64 KiB 默认上传缓冲，按需增加纹理或单独分配大图。窗口上下文沿用原图集和瓦片设置。较小的瓦片和图集可能使大页面的绘制批次增加，需结合目标负载测量。

暂停独立离屏页面时先 `resize(PhysicalSize::new(1, 1))` 再 `hide()`。当同一上下文的所有页面均已隐藏，WebRender 会回收可重建的纹理缓存。恢复时还原尺寸并调用 `show()` 或 `show_exclusively()`，首次重绘可能有额外开销。普通标签页切换保留缓存。IOSurface 的所有权和回执规则见 [macOS 离屏共享纹理](iosurface.md)。

## 多页同屏

在同一个 Servo 实例中，把同一份绘图上下文传给多个 WebView。通过 `WebView::set_shared_viewports` 一次提交画布尺寸及每页的矩形。坐标和宽高均为物理像素，原点在左上角。下例两页并排，各自的页面缩放和设备像素比互不影响。

```rust
use std::rc::Rc;
use dpi::PhysicalSize;
use servo::{DeviceIntPoint, DeviceIntRect, DeviceIntSize, SoftwareRenderingContext, WebView, WebViewBuilder};

let size = PhysicalSize::new(960, 480);
let context = Rc::new(SoftwareRenderingContext::new_for_compositing(size).unwrap());
let left = WebViewBuilder::new(&servo, context.clone()).url(first_url).build();
let right = WebViewBuilder::new(&servo, context.clone()).url(second_url).build();
let region = |x, w, h| DeviceIntRect::from_origin_and_size(
    DeviceIntPoint::new(x, 0), DeviceIntSize::new(w, h),
);
WebView::set_shared_viewports(size, &[
    (&left, region(0, 360, 480)),
    (&right, region(360, 600, 400)),
]).unwrap();
```

- 每次提交至少一页，覆盖该上下文中所有未主动隐藏的页面。区域必须非空、互不重叠且全部位于画布内。跨上下文、遗漏页面、重复页面、越界、重叠或超过设备纹理尺寸上限时返回 `SharedViewportError`，校验失败保留旧布局。
- `WebView::viewport_rect()` 返回页面在画布上的区域，`WebView::size()` 返回区域大小，`RenderingContext::size()` 返回画布总尺寸。宿主按矩形选择输入目标，再减去区域原点传入局部物理坐标。使用页面的 `take_screenshot` 时同样传局部坐标，超出的部分会裁掉，完全越界或分区中不可见的页面返回错误。
- 分区后新增页面在分配区域前不会绘制。调用 `hide()` 后即可在下次布局中省略该页并缩小画布，页面保留原有布局、脚本和滚动位置。重新分配区域后再 `show()`。等待分配期间对外报告空矩形。调用任一页的 `resize()` 会退出分区模式，让所有页面占满同一画布，即使总尺寸没有改变也会生效。
- 布局提交和渲染是异步的。将同一上下文的各页新帧通知合并，等事件循环推进后选一个可见页调用一次 `paint()`，并对整幅画布提交一次。切换布局时不要用新矩形解释上一帧。共享纹理包含所有页面，单页截图的裁剪不能隔离纹理访问。
- `new_for_compositing` 仅为离屏最终输出申请颜色附件。WebRender 自己的中间渲染目标不变。宿主若直接在默认帧缓冲上使用深度或模板测试，请用原有的 `new`。两种构造方式都能使用分区布局。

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

同屏对照单独运行。每组 6 页，全部保持可见。分别使用独立上下文、共享画布双缓冲和共享画布同步读取，三组模式名为 `independent`、`tiled`、`tiled_sync`。两种共享模式都参与预算判定，超标时仍完成所有采样并输出 JSON，最后返回退出码 1。

```sh
python3 etc/ci/performance/check_webview_memory.py "$PROBE" --tiled --runs 3 > target/webview-tiled.json
```

`VIEW_TILED=1` 让画布高度随页数增加，每一页都保留给定的像素尺寸。每次合成后读取所有分区的角落像素，核对各自的背景色。`VIEW_SYNC=1` 通过同步回调检查 IOSurface 尺寸以及连续两帧是否复用同一表面，不测外部消费者耗时。异步模式每帧交换一次缓冲。测试结果包含整个进程，不能将两个模式之间的差值完全归因于某个单独组件。

单独测量其他场景时可直接运行测试程序。添加 `VIEW_COMPOSITES=100` 可在全部页面就绪后预热 8 轮，按微秒记录 100 轮强制合成并导出的中位数和第 95 百分位。每轮让全部独立画布各输出一次，共享画布只输出一次。此项仅测静态场景重复合成，不包含 DOM 更新、滚动、消费者读取或屏幕刷新，不能换算成应用帧率。

```sh
VIEW_COUNT=6 VIEW_WIDTH=800 VIEW_HEIGHT=360 "$PROBE" --ignored --nocapture --exact webview_footprint
VIEW_SHARED=1 VIEW_COUNT=6 VIEW_MAX_BYTES=10000000 "$PROBE" --ignored --nocapture --exact webview_footprint
VIEW_SHARED=1 VIEW_ROWS=100 VIEW_WIDTH=1280 VIEW_HEIGHT=720 "$PROBE" --ignored --nocapture --exact webview_footprint
```

每页使用本地中英文文字，可以通过 `VIEW_ROWS` 追加内容行。设置 `VIEW_CYCLES=5` 可在同一引擎内反复开关页面，每轮关闭后再等待 2 秒记录 `settled`。默认每页独立绘图，`VIEW_SHARED=1` 时同一时刻只有一页可见。探针记录启动、创建引擎、建立上下文、加载、两次绘制并导出 IOSurface、暂停和关闭阶段的进程占用。每次采样都是当时值，无法捕捉两个采样点之间的瞬时峰值。测试不包含 Qt 或消费者进程。

`MAX_ADDITIONAL_VIEW_BYTES` 是第 2 页起相邻两次 `paint` 采样增量的最大值。默认逐页报告超出 10,000,000 字节的增量。设置 `VIEW_MAX_BYTES` 可以指定其他预算并对最大增量做断言。第 1 页包含进程级初始化开销，单独看 `paint 1` 和 `engine 0`。增量预算只用于回归检测，无法限制网页的实际分配。单张未压缩 RGBA 帧至少需要宽×高×4 字节，另外还有交换链、文档、脚本和图形资源。使用十进制 MB 时，2560×1440 的单帧就需要 14.75 MB。

## 共享画布实测记录

2026-12-26 在 Apple M5 Pro、macOS 27.2.1 上运行以上探针，使用 Rust 1.99.1 测试构建和独立临时目录。每种场景运行 3 个独立进程。表中内存为十进制 MB，首末页列取进程物理占用的三轮中位数，其他列汇总第 2 页起的全部相邻增量。每轮 6 页，2,000 行对照每轮 3 页。独立上下文使用原有默认附件，同屏共享使用仅颜色附件，所以两者差异包含这两项设计的共同效果。

| 模式 | 单页像素 | 追加行数 | 首页 | 末页 | 新增中位数 | 新增最大值 | 超预算次数 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 独立上下文 | 800×360 | 0 | 185.53 | 287.36 | 20.40 | 20.58 | 15/15 |
| 同屏双缓冲 | 800×360 | 0 | 182.49 | 218.66 | 7.32 | 7.49 | 0/15 |
| 同屏同步读取 | 800×360 | 0 | 181.22 | 211.95 | 6.24 | 6.85 | 0/15 |
| 独立上下文 | 800×360 | 100 | 188.22 | 299.47 | 22.28 | 22.53 | 15/15 |
| 同屏双缓冲 | 800×360 | 100 | 184.76 | 232.90 | 9.21 | 11.65 | 3/15 |
| 同屏同步读取 | 800×360 | 100 | 183.55 | 227.46 | 8.42 | 10.78 | 3/15 |
| 独立上下文 | 1280×720 | 0 | 198.25 | 362.53 | 32.85 | 33.36 | 15/15 |
| 同屏双缓冲 | 1280×720 | 0 | 188.14 | 261.57 | 14.55 | 16.43 | 15/15 |
| 同屏同步读取 | 1280×720 | 0 | 184.34 | 241.37 | 10.72 | 15.02 | 11/15 |
| 共享标签页 | 800×360 | 0 | 185.50 | 205.41 | 4.00 | 4.26 | 0/15 |
| 共享标签页 | 800×360 | 100 | 188.04 | 212.98 | 5.01 | 5.31 | 0/15 |
| 共享标签页 | 1280×720 | 0 | 198.07 | 217.91 | 3.97 | 4.21 | 0/15 |
| 共享标签页 | 800×360 | 2000 | 211.94 | 264.19 | 26.18 | 27.57 | 6/6 |

6 页 800×360 文字场景重复合成并交换 IOSurface，各模式轮流运行 3 轮，每轮 100 次。独立上下文的 P50 和 P95 分别为 1.367 ms 和 1.885 ms，共享双缓冲为 0.803 ms 和 1.242 ms。这里分别取三轮 P50 和三轮 P95 的中位数。单页变化时独立上下文可以只重画变化的页面，该场景需另测。

共享标签页的轻量页预算检查通过。同屏模式整体未通过。800×360 追加 100 行的双缓冲场景，3 轮都在新增第 5 页时超标。1280×720 双缓冲的每次新增均超过 10 MB。以上结果仅覆盖 Servo 离屏进程，DriFox 宿主的异步回执和 Qt 显示尚未接入分区协议。

## 第二阶段的持久画布与局部重绘

DriFox 的 macOS 本地助手卡片现在可以由 `drifox-servo-host` 分组接入上述分区接口。旧表格仍是第一阶段的 Servo 单进程数据，宿主和 Qt 端的对照见 DriFox 仓库的 `docs/perf/perf-ledger.md`。

1. 通过 `SoftwareRenderingContext::new_retained` 创建仅用于合成和同步读回的持久表面。它不交换缓冲区，`present()` 无操作，异步 IOSurface 导出返回错误。原有普通上下文仍整帧绘制。
2. 给同一上下文的所有可见页调用一次 `WebView::set_shared_viewports`。布局变更后继续驱动事件循环，等 `has_pending_frames()` 变为假，再按新坐标分发。位置、大小均为物理像素。
3. 每次合成只需在其中一页调用 `paint_with_damage()`，返回相对整张画布、以左上角为原点的变化矩形。只读与目标视口相交的区域，OpenGL 读回时转换纵坐标。帧之间必须保留画布内容。新表面、布局变化及多帧积压时完整合成，防止只应用最后一次更新的脏区。未返回变化区域时无需发布增量。
4. 单页滚远时先隐藏，再从分区移除。全部隐藏后可以调用 `park_shared_viewports()` 收到 1×1 并通知 WebRender 释放缓存。恢复时重新分区、显示，再同步首帧。页面的原有布局尺寸、滚动状态和脚本实例仍然存在。

运行 `cargo nextest run --locked -p servo --features default_web_features,storage-sql-conformance --test shared_viewports` 可检查异色页面的边界像素、页面更新、收起恢复、脚本状态、输入和非法分区。基准中的 10 MB 预算继续按新增页实际增量报告，不能通过降分辨率或销毁文档来达标。
