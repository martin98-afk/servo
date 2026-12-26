# DriFox Servo Host v1.0.0 配套引擎

本版向 [DriFox Servo Host](https://github.com/martin98-afk/DriFox-Servo) 提供第二十一阶段接口。复现发布构建时请从宿主的 `v1.0.0` 标签读取 README 中记录的 Servo 提交，将引擎签出到宿主的同级目录 `../servo`。

## 共享绘制与资源回收

本地宿主按视口为不同 WebView 分配物理分区。画布保留有效像素，按损伤范围更新显示列表和可见区域。静态页可暂停出帧，恢复显示时保留原页面状态并复查分区。脚本帧、局部读回与回执按页处理。宿主在画布收缩后的空闲窗口尝试归还分配器中的空闲内存，实际归还量取决于系统。多页共用绘制资源，独立视图仍然可用。

## 正文续排

在已有 `DRIFOX_STREAM_PLAN=1`、`DRIFOX_STAGE17=1`、`DRIFOX_STAGE18=1`、`DRIFOX_STAGE19=1`、`DRIFOX_STAGE20=1` 的客户端中，v1.0.0 默认启用封闭行合并。设置 `DRIFOX_STAGE21=0` 并重启进程可回退。显式启用使用 `DRIFOX_STAGE21=1`。宿主通过共享画布的 `ready.compact_lines` 通知客户端，旧宿主未声明时按既有能力运行。

只有同一排版段内经过校验的独立字形才合并。未封闭尾行继续增量排版。改宽、改字及回删后重新核对前缀，含偏移、复杂塑形、空白及不支持的方向继续使用原分段。预排后缀不参与可见区域、选区和命中测试，逐字揭示时钟由客户端控制。客户端历史原图预压缩需单独选择，发布宿主不强制开启。

## 验证

可运行 `cargo nextest run --locked -p servo --test shared_viewports --test scroll_tree --test refresh_driver` 检查共享视口、滚动树及刷新调度。宿主仓库的 `scripts/frame_ports` 可独立测试帧映射、行带、通知与空闲归还。完整跨平台行为仍应在目标机使用配套客户端检验。
