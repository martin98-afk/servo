# macOS 离屏共享纹理

`SoftwareRenderingContext::present_iosurface()` 供使用 CGL 离屏交换链的嵌入方调用。它会等待绘制完成、交换前后缓冲，并返回当前帧的 `NativeSurface`。同一帧只能选择它和 `RenderingContext::present()` 之一。

嵌入方可通过 `surface.0.create_mach_port()` 获取 IOSurface 的发送权，发送给消费者后释放本地发送权。不要把原始指针或进程内的端口号直接传给其他进程。

返回的引用保证底层对象存活，交换链仍然可以复用表面。嵌入方应等待消费者完成 GPU 读取后再交换下一帧。DriFox 通过每视图一帧的回执控制复用。导出失败时，嵌入方应在下一次绘制时恢复原有读回路径。

离屏页面的缓存回收、共享上下文的切换方式和进程内存测量见[渲染性能、内存和 Chrome 对照](rendering-performance.md)。
