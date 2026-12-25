# Servo 上游同步记录

## 2026-12-26

本轮以 `91b6a6432` 为共同基点，在本地 `e9dca6eff` 上合入官方 `957ca1b71`，随后同步至 `0528e6efb`。其中 8 个补丁此前已经单独引入。后续同步可从合并提交的第二父提交核对上游进度。

### 本地行为与回归用例

| 范围 | 合并时保留的行为 | 验证入口 |
| --- | --- | --- |
| 导航 | 跨线程写入 `Location.href` 继续通过 `NavigateBrowsingContext` 转发。发送前检查发起文档的沙箱权限，并传递短暂用户激活状态。 | `test_cross_origin_location_obeys_sandbox` |
| Service Worker | 支持 `updatefound` 和 `InstallEvent`。工作线程执行脚本后只派发一次安装事件，等待 `waitUntil` 完成后再通知管理器。保留本地 FetchEvent 处理和网络回退。 | `test_service_worker_install_once` 在测试内开启 Service Worker 和 IndexedDB |
| 图像 | 保留本地 XML 属性转义、SVG 动画采样与中文字体回退。 | [外部 SVG 图片](components/svg-images.md) |
| WebGL | 交换缓冲区后恢复读写帧缓冲绑定，保留矩阵属性与阴影采样器校验。 | `test_webgl2_matrix_attribute_and_shadow_sampler` |
| Canvas | vello_cpu 的 `clearRect` 仅应用当前变换，避免上一次绘制的变换导致局部清除错位。 | WPT 的 `2d.clearRect.transform.partial`，覆盖普通画布、离屏画布和 Worker |
| 布局与输入 | 保留本地 Stylo 版本、容器查询长度单位、沙箱内指针锁定和滑块默认动作。 | `container_query`、`pointer_lock`、`input_range` |

### 构建

上游将 SQLite 适配层纳入 `third_party/sea-query-rusqlite`，并将 rusqlite 升级到 0.44。通过 mach 构建 servoshell 时，非生产构建启用 `storage-sql-conformance`，生产构建默认不启用。直接使用 Cargo 验证无 GStreamer 的配置时，显式传入该特性。

```sh
cargo check --locked -p servoshell --no-default-features --features default_base,storage-sql-conformance
cargo nextest run --locked -p servo -p servo-net -p servo-url -p servo-xpath -p servo-pixels --features servo/default_web_features,servo/storage-sql-conformance
PYTHONPATH=python:python/mach:third_party/mozdebug .venv/bin/python -m unittest servo.command_base_tests
```
