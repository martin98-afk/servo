/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::collections::hash_map::Entry;
use std::rc::Rc;
use std::sync::Arc;

use crossbeam_channel::Sender;
use dpi::PhysicalSize;
use embedder_traits::{
    InputEvent, InputEventAndId, InputEventId, InputEventResult, PaintHitTestResult,
    ScreenshotCaptureError, Scroll, TouchAction, ViewportDetails, WebViewPoint, WebViewRect,
};
use euclid::{Point2D, Rect, Scale, Size2D};
use gleam::gl::RENDERER;
use image::RgbaImage;
use log::{debug, error, info, warn};
use media::WindowGLContext;
use paint_api::display_list::{
    PaintDisplayListInfo, PaintTimingInfo, PaintTimingReport, ScrollType,
};
use paint_api::rendering_context::RenderingContext;
use paint_api::viewport_description::ViewportDescription;
use paint_api::{
    ImageUpdate, PipelineExitSource, SendableFrameTree, SerializableDisplayListPayload,
    SerializableImageData, WebRenderExternalImageHandlers, WebRenderImageHandlerType, WebViewTrait,
};
use profile_traits::time::{ProfilerCategory, ProfilerChan};
use profile_traits::time_profile;
use rustc_hash::{FxHashMap, FxHashSet};
use servo_base::Epoch;
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::generic_channel::{GenericReceiver, GenericSharedMemory};
use servo_base::id::{PainterId, PipelineId, WebViewId};
use servo_base::threadboost::{BoostAffinity, ThreadPriority};
use servo_config::{opts, pref};
use servo_constellation_traits::{EmbedderToConstellationMessage, PaintMetricEvent};
use servo_geometry::DeviceIndependentPixel;
use smallvec::SmallVec;
use style_traits::CSSPixel;
use webrender::{
    MemoryReport, ONE_TIME_USAGE_HINT, RenderApi, RenderBackendHooks, ResourceUpdate,
    SceneBuilderHooks, ShaderPrecacheFlags, Transaction, UploadMethod,
};
use webrender_api::units::{
    DeviceIntRect, DevicePixel, DevicePoint, LayoutPoint, LayoutRect, LayoutSize, LayoutTransform,
    LayoutVector2D, WorldPoint,
};
use webrender_api::{
    self, BuiltDisplayList, BuiltDisplayListDescriptor, ColorF, DirtyRect, DisplayListPayload,
    DocumentId, DynamicProperties, Epoch as WebRenderEpoch, ExternalScrollId, FontInstanceKey,
    FontInstanceOptions, FontInstancePlatformOptions, FontKey, FontVariation, ImageData, ImageKey,
    NativeFontHandle, PipelineId as WebRenderPipelineId, PropertyBinding, PropertyBindingKey,
    PropertyValue, ReferenceFrameKind, RenderReasons, SampledScrollOffset, SpaceAndClipInfo,
    SpatialId, TransformStyle,
};
use wr_malloc_size_of::MallocSizeOfOps;

use crate::paint::{RepaintReason, WebRenderDebugOption};
use crate::refresh_driver::{AnimationRefreshDriverObserver, BaseRefreshDriver, PaintTimers};
use crate::render_notifier::RenderNotifier;
use crate::retained::{Layer, Retained};
use crate::screenshot::ScreenshotTaker;
use crate::web_content_animation::WebContentAnimator;
#[cfg(feature = "webgl")]
use crate::webrender_external_images::WebGLExternalImages;
use crate::webview_renderer::{
    PinchZoomResult, ScrollResult, UnknownWebView, ViewportMode, WebViewRenderer,
};
use crate::{Paint, SharedViewportError};

// 活跃页退到一个很小的分区时，不能等整块画布停放才能回收空闲瓦片。
// 以一次扩张到收缩为周期。只对多页同步显隐的事务启用，避免流式逐行调整反复清缓存。
#[derive(Default)]
struct CanvasOccupancy {
    peak_area: u64,
    peak_members: usize,
}

impl CanvasOccupancy {
    fn update(&mut self, area: u64, members: usize) -> bool {
        let collapsed = self.peak_members >= 4 &&
            members == 1 &&
            self.peak_area >= 1024 * 1024 &&
            area <= self.peak_area / 8;
        // 多批首帧合成后仍保留一屏可见页。成员数和面积同时回落才归还旧图块，
        // 避免单页流式逐行变高、普通滚动互换同一批槽位反复淘汰纹理。
        let drained = members > 0 &&
            self.peak_members >= 8 &&
            members <= self.peak_members / 3 &&
            self.peak_area >= 2 * 1024 * 1024 &&
            area <= self.peak_area / 2;
        if collapsed || drained || should_trim_canvas(self.peak_area, area) {
            self.peak_area = area;
            self.peak_members = members;
            return true;
        }
        self.peak_area = self.peak_area.max(area);
        self.peak_members = self.peak_members.max(members);
        false
    }
}

#[test]
fn retained_pressure_follows_occupancy_cycles() {
    let mut usage = CanvasOccupancy::default();
    assert!(!usage.update(2_000_000, 4));
    assert!(!usage.update(800_000, 2));
    assert!(usage.update(80_000, 1));
    assert!(!usage.update(80_000, 1));
    assert!(!usage.update(1_600_000, 1));
    assert!(!usage.update(60_000, 1));
    assert!(!usage.update(2_000_000, 4));
    assert!(!usage.update(700_000, 1));
    assert!(usage.update(120_000, 1));
}

#[test]
fn retained_pressure_requires_both_area_and_slot_release() {
    let mut usage = CanvasOccupancy::default();
    assert!(!usage.update(5_000_000, 24));
    assert!(!usage.update(4_000_000, 4));
    assert!(!usage.update(2_000_000, 12));
    assert!(usage.update(2_000_000, 4));
    assert!(!usage.update(2_000_000, 4));
    assert!(!usage.update(1_000_000, 3));
    assert!(!usage.update(6_000_000, 1));
    assert!(!usage.update(2_000_000, 1));
}

fn should_trim_canvas(peak: u64, area: u64) -> bool {
    peak >= 8 * 1024 * 1024 && area <= peak / 3
}

#[test]
fn retained_surface_trim_requires_large_contraction() {
    assert!(!should_trim_canvas(1024 * 1024, 1));
    assert!(!should_trim_canvas(12_000_000, 6_000_000));
    assert!(should_trim_canvas(12_000_000, 4_000_000));
    assert!(!should_trim_canvas(4_000_000, 4_000_000));
}

/// A [`Painter`] is responsible for all of the painting to a particular [`RenderingContext`].
/// This holds all of the WebRender specific data structures and state necessary for painting
/// and handling events that happen to `WebView`s that use a particular [`RenderingContext`].
/// Notable is that a [`Painter`] might be responsible for painting more than a single
/// [`WebView`] as long as they share the same [`RenderingContext`].
///
/// Each [`Painter`] also has its own [`RefreshDriver`] as well, which may be shared with
/// other [`Painter`]s. It's up to the embedder to decide which [`RefreshDriver`]s are associated
/// with a particular [`RenderingContext`].
pub(crate) struct Painter {
    /// 分区时每个页面拥有独立视口，共享同一份根显示列表。
    pub(crate) partitioned: bool,
    /// 新分配或重新排布画布后，第一帧不能沿用旧像素。
    invalidate_canvas: bool,
    /// 上次归还离屏资源后，物理画布曾经覆盖的最大像素数。
    occupancy: CanvasOccupancy,
    // 半停放画布仍有可见页。只在一次缩容之后接收一次资源清理回执。
    drain_on_release: bool,
    pub(crate) retained: Retained,
    shared_bytes: Rc<crate::resources::Resources>,
    /// WebRender 脏区只针对上一帧，积压多帧时必须完整合成。
    unpainted_frames: Cell<usize>,
    // 普通脚本更新在同一物理画布至多排一个后续帧，不覆盖图像同步事务。
    script_frame_queued: bool,
    paced: bool,
    pub(crate) pacing_stats: [u64; 3],
    /// The [`RenderingContext`] instance that webrender targets, which is the viewport.
    pub(crate) rendering_context: Rc<dyn RenderingContext>,

    /// The ID of this painter.
    pub(crate) painter_id: PainterId,

    /// Our [`WebViewRenderer`]s, one for every `WebView`.
    pub(crate) webview_renderers: FxHashMap<WebViewId, WebViewRenderer>,

    /// Tracks whether or not the view needs to be repainted.
    pub(crate) needs_repaint: Cell<RepaintReason>,

    /// The number of frames pending to receive from WebRender.
    pub(crate) pending_frames: Cell<usize>,

    /// The [`BaseRefreshDriver`] which manages the painting of `WebView`s during animations.
    pub(crate) refresh_driver: Rc<BaseRefreshDriver>,

    /// A [`RefreshDriverObserver`] for WebView content animations.
    animation_refresh_driver_observer: Rc<AnimationRefreshDriverObserver>,

    /// The WebRender [`RenderApi`] interface used to communicate with WebRender.
    pub(crate) webrender_api: RenderApi,

    /// The active webrender document.
    pub(crate) webrender_document: DocumentId,

    /// The webrender renderer.
    pub(crate) webrender_renderer: Option<webrender::Renderer>,

    /// The GL bindings for webrender
    webrender_gl: Rc<dyn gleam::gl::Gl>,

    /// The last position in the rendered view that the mouse moved over. This becomes `None`
    /// when the mouse leaves the rendered view.
    pub(crate) last_mouse_move_position: Option<(WebViewId, DevicePoint)>,

    /// A [`ScreenshotTaker`] responsible for handling all screenshot requests.
    pub(crate) screenshot_taker: ScreenshotTaker,

    /// A [`FrameRequestDelayer`] which is used to wait for canvas image updates to
    /// arrive before requesting a new frame, as these happen asynchronously with
    /// `ScriptThread` display list construction.
    pub(crate) frame_delayer: FrameDelayer,

    /// The channel on which messages can be sent to the constellation.
    embedder_to_constellation_sender: Sender<EmbedderToConstellationMessage>,

    /// A cache that stores data for all animating images uploaded to WebRender. This is used
    /// for animated images, which only need to update their offset in the data.
    animation_image_cache: FxHashMap<ImageKey, Arc<Vec<u8>>>,

    /// A [`WebContentAnimator`] used to manage web content-derived animations. Currently this only
    /// manages blinking caret animations.
    web_content_animator: WebContentAnimator,

    /// A counter used to generate new property binding keys for [`WebView`]s.
    property_binding_key_counter: Cell<u64>,
}

fn shared_pool<T>(
    slot: &std::cell::RefCell<std::sync::Weak<T>>,
    create: impl FnOnce() -> T,
) -> Arc<T> {
    let mut slot = slot.borrow_mut();
    if let Some(pool) = slot.upgrade() {
        return pool;
    }
    let pool = Arc::new(create());
    *slot = Arc::downgrade(&pool);
    pool
}

impl Drop for Painter {
    fn drop(&mut self) {
        if let Err(error) = self.rendering_context.make_current() {
            error!("Failed to make the rendering context current: {error:?}");
        }

        self.webrender_api.stop_render_backend();
        self.webrender_api.shut_down(true);

        if let Some(renderer) = self.webrender_renderer.take() {
            renderer.deinit();
        }
    }
}

impl Painter {
    pub(crate) fn new(rendering_context: Rc<dyn RenderingContext>, paint: &Paint) -> Self {
        let webrender_gl = rendering_context.gleam_gl_api();

        // Make sure the gl context is made current.
        if let Err(err) = rendering_context.make_current() {
            warn!("Failed to make the rendering context current: {:?}", err);
        }
        debug_assert_eq!(webrender_gl.get_error(), gleam::gl::NO_ERROR,);

        let id_manager = paint.webrender_external_image_id_manager();
        let mut external_image_handlers = Box::new(WebRenderExternalImageHandlers::new(id_manager));

        // Set WebRender external image handler for WebGL textures.
        #[cfg(feature = "webgl")]
        {
            let image_handler = Box::new(WebGLExternalImages::new(
                paint.webgl_threads(),
                rendering_context.clone(),
                paint.webgl_paint.swap_chains.clone(),
                paint.webgl_paint.busy_webgl_contexts_map.clone(),
            ));
            external_image_handlers.set_handler(image_handler, WebRenderImageHandlerType::WebGl);
        }

        #[cfg(feature = "webgpu")]
        external_image_handlers.set_handler(
            Box::new(webgpu::WebGpuExternalImages::new(paint.webgpu_image_map())),
            WebRenderImageHandlerType::WebGpu,
        );

        WindowGLContext::initialize_image_handler(&mut external_image_handlers);

        let embedder_to_constellation_sender = paint.embedder_to_constellation_sender.clone();
        let timers = shared_pool(&paint.timers, PaintTimers::default);
        let refresh_driver = Rc::new(BaseRefreshDriver::new(
            paint.event_loop_waker.clone_box(),
            rendering_context.refresh_driver(),
            timers.clone(),
        ));
        let animation_refresh_driver_observer = Rc::new(AnimationRefreshDriverObserver::new(
            embedder_to_constellation_sender.clone(),
        ));

        rendering_context.prepare_for_rendering();
        let clear_color = servo_config::pref!(shell_background_color_rgba);
        let clear_color = ColorF::new(
            clear_color[0] as f32,
            clear_color[1] as f32,
            clear_color[2] as f32,
            clear_color[3] as f32,
        );

        // Use same texture upload method as Gecko with ANGLE:
        // https://searchfox.org/mozilla-central/source/gfx/webrender_bindings/src/bindings.rs#1215-1219
        let backend = webrender_gl.get_string(RENDERER);
        // 软件后端直接写 CPU 纹理，避免为每次上传额外经过 PBO。
        let software = backend.starts_with("Software WebRender");
        let upload_method = if software || backend.starts_with("ANGLE") {
            UploadMethod::Immediate
        } else {
            UploadMethod::PixelBuffer(ONE_TIME_USAGE_HINT)
        };
        let workers = shared_pool(&paint.workers, || {
            let worker_threads = std::thread::available_parallelism()
                .map(|i| i.get())
                .unwrap_or(pref!(thread_pool_fallback_workers) as usize)
                .min(pref!(thread_pool_webrender_workers_max).max(1) as usize);
            rayon::ThreadPoolBuilder::new()
                .num_threads(worker_threads)
                .thread_name(|idx| format!("WRWorker#{}", idx))
                .start_handler(|_| {
                    servo_base::threadboost::boost_thread(
                        ThreadPriority::Elevated,
                        BoostAffinity::Boost,
                    )
                })
                .build()
                .expect("Unable to initialize WebRender worker pool.")
        });
        let chunk_pool = shared_pool(&paint.chunk_pool, webrender::ChunkPool::new);

        let mut options = webrender::WebRenderOptions::default();
        if software {
            // SWGL 支持延迟清屏，使用清屏指令让后端按实际访问的行兑现。
            options.clear_caches_with_quads = false;
            options.gpu_supports_fast_clears = true;
        }
        if rendering_context.retains_back_buffer() {
            options.compositor_config = webrender::CompositorConfig::Draw {
                max_partial_present_rects: 1,
                draw_previous_partial_present_regions: false,
                partial_present: None,
            };
        }
        if rendering_context.use_compact_texture_cache() {
            // 单张 2048² 彩色字形图集占用 16 MiB。按 512² 分配，内容增多时由
            // WebRender 增加图集或使用独立纹理，保持原有分辨率和抗锯齿。
            options.texture_cache_config = webrender::TextureCacheConfig {
                color8_linear_texture_size: 512,
                color8_glyph_texture_size: 512,
                alpha8_glyph_texture_size: 512,
                alpha8_texture_size: 512,
                ..webrender::TextureCacheConfig::DEFAULT
            };
            options.upload_pbo_default_size = 64 * 1024;
            // macOS 持久画布大多只更新一小段文字。保持单块像素上限，
            // 将脏区的纵向粒度减半，其它表面仍沿用原有的正方形图块。
            let tile = if cfg!(target_os = "macos") && rendering_context.retains_back_buffer() {
                Size2D::new(512, 128)
            } else {
                Size2D::new(256, 256)
            };
            options.picture_tile_size = Some(tile);
        }

        let painter_id = PainterId::next();
        let (mut webrender_renderer, webrender_api_sender) = webrender::create_webrender_instance(
            webrender_gl.clone(),
            Box::new(RenderNotifier::new(painter_id, paint.paint_proxy.clone())),
            webrender::WebRenderOptions {
                // We force the use of optimized shaders here because rendering is broken
                // on Android emulators with unoptimized shaders. This is due to a known
                // issue in the emulator's OpenGL emulation layer.
                // See: https://github.com/servo/servo/issues/31726
                use_optimized_shaders: true,
                resource_override_path: opts::get().shaders_path.clone(),
                debug_flags: webrender::DebugFlags::empty(),
                precache_flags: if pref!(gfx_precache_shaders) {
                    ShaderPrecacheFlags::FULL_COMPILE
                } else {
                    ShaderPrecacheFlags::empty()
                },
                enable_aa: pref!(gfx_text_antialiasing_enabled),
                enable_subpixel_aa: pref!(gfx_subpixel_text_antialiasing_enabled),
                allow_texture_swizzling: pref!(gfx_texture_swizzling_enabled),
                enable_dithering: true,
                clear_color,
                upload_method,
                workers: Some(workers),
                chunk_pool: Some(chunk_pool),
                size_of_op: Some(servo_allocator::usable_size),
                // This ensures that we can use the `PainterId` as the `IdNamespace`, which allows mapping
                // from `FontKey`, `FontInstanceKey`, and `ImageKey` back to `PainterId`.
                namespace_alloc_by_client: true,
                render_backend_hooks: Some(Box::new(BoostWebRenderThread)),
                scene_builder_hooks: Some(Box::new(BoostWebRenderThread)),
                shared_font_namespace: Some(painter_id.into()),
                ..options
            },
            None,
        )
        .expect("Unable to initialize WebRender.");

        webrender_renderer.set_external_image_handler(external_image_handlers);

        let webrender_api = webrender_api_sender.create_api_by_client(painter_id.into());
        let webrender_document = webrender_api.add_document(rendering_context.size2d().to_i32());

        let gl_renderer = webrender_gl.get_string(gleam::gl::RENDERER);
        let gl_version = webrender_gl.get_string(gleam::gl::VERSION);
        info!("Running on {gl_renderer} with OpenGL version {gl_version}");

        let painter = Painter {
            partitioned: false,
            invalidate_canvas: true,
            occupancy: CanvasOccupancy::default(),
            drain_on_release: false,
            retained: Retained::default(),
            shared_bytes: paint.shared_bytes.clone(),
            unpainted_frames: Cell::new(0),
            script_frame_queued: false,
            paced: false,
            pacing_stats: [0; 3],
            painter_id,
            embedder_to_constellation_sender,
            webview_renderers: Default::default(),
            rendering_context,
            needs_repaint: Cell::default(),
            pending_frames: Default::default(),
            screenshot_taker: ScreenshotTaker::new(paint.pending_callbacks.clone()),
            refresh_driver,
            animation_refresh_driver_observer,
            webrender_renderer: Some(webrender_renderer),
            webrender_api,
            webrender_document,
            webrender_gl,
            last_mouse_move_position: None,
            frame_delayer: Default::default(),
            animation_image_cache: FxHashMap::default(),
            web_content_animator: WebContentAnimator::new(
                paint.event_loop_waker.clone_box(),
                timers,
            ),
            property_binding_key_counter: Default::default(),
        };
        painter.assert_gl_framebuffer_complete();
        painter.clear_background();
        painter
    }

    fn generate_property_binding_key<T>(&self) -> PropertyBindingKey<T> {
        let value = self.property_binding_key_counter.get();
        self.property_binding_key_counter
            .update(|counter| counter + 1);
        PropertyBindingKey::<T>::new(value)
    }

    pub(crate) fn perform_updates(&mut self) {
        let mut need_zoom = false;
        let scroll_offset_updates: Vec<_> = self
            .webview_renderers
            .values_mut()
            .filter_map(|webview_renderer| {
                let (zoom, scroll_result) = webview_renderer
                    .process_pending_scroll_and_pinch_zoom_events(&self.webrender_api);
                need_zoom = need_zoom || (zoom == PinchZoomResult::DidPinchZoom);
                scroll_result
            })
            .collect();

        let dynamic_properties_updated =
            self.web_content_animator.update(&self.webview_renderers) || need_zoom;
        self.maybe_send_scroll_and_dynamic_property_updates_transaction(
            dynamic_properties_updated,
            scroll_offset_updates,
        );
    }

    #[track_caller]
    fn assert_no_gl_error(&self) {
        debug_assert_eq!(self.webrender_gl.get_error(), gleam::gl::NO_ERROR);
    }

    #[track_caller]
    fn assert_gl_framebuffer_complete(&self) {
        debug_assert_eq!(
            (
                self.webrender_gl.get_error(),
                self.webrender_gl
                    .check_frame_buffer_status(gleam::gl::FRAMEBUFFER)
            ),
            (gleam::gl::NO_ERROR, gleam::gl::FRAMEBUFFER_COMPLETE)
        );
    }

    pub(crate) fn webview_renderer(&self, webview_id: WebViewId) -> Option<&WebViewRenderer> {
        self.webview_renderers.get(&webview_id)
    }

    pub(crate) fn webview_renderer_mut(
        &mut self,
        webview_id: WebViewId,
    ) -> Option<&mut WebViewRenderer> {
        self.webview_renderers.get_mut(&webview_id)
    }

    /// Whether or not the renderer is waiting on a frame, either because it has been sent
    /// to WebRender and is not ready yet or because the [`FrameDelayer`] is delaying a frame
    /// waiting for asynchronous (canvas) image updates to complete.
    pub(crate) fn has_pending_frames(&self) -> bool {
        self.pending_frames.get() != 0 ||
            self.frame_delayer.pending_frame ||
            self.script_frame_queued
    }

    pub(crate) fn geometry_pending(&self) -> bool {
        (self.pending_frames.get() != 0 || self.frame_delayer.pending_frame) &&
            !self
                .retained
                .geometry
                .as_ref()
                .is_some_and(|f| f.published())
    }

    fn fence_geometry(&mut self, transaction: &mut Transaction) {
        let fence = crate::retained::GeometryFence::default();
        transaction.notify(fence.request());
        self.retained.geometry = Some(fence);
    }

    pub(crate) fn set_needs_repaint(&self, reason: RepaintReason) {
        let mut needs_repaint = self.needs_repaint.get();
        needs_repaint.insert(reason);
        self.needs_repaint.set(needs_repaint);
    }

    // 分区画布在宿主事件循环推进动画。即使某次回调没有追加字符，
    // 下一次时钟也不依赖先生成一张新图。自定义刷新驱动仍由嵌入端控制。
    fn independent_animation_clock(&self) -> bool {
        self.partitioned && self.refresh_driver.uses_timer()
    }

    pub(crate) fn needs_repaint(&self) -> bool {
        let repaint_reason = self.needs_repaint.get();
        if repaint_reason.is_empty() {
            return false;
        }

        self.independent_animation_clock() || !self.refresh_driver.wait_to_paint()
    }

    /// Returns true if any animation callbacks (ie `requestAnimationFrame`) are waiting for a response.
    pub(crate) fn animation_callbacks_running(&self) -> bool {
        self.webview_renderers
            .values()
            .any(WebViewRenderer::animation_callbacks_running)
    }

    pub(crate) fn animating_webviews(&self) -> Vec<WebViewId> {
        self.webview_renderers
            .values()
            .filter_map(|webview_renderer| {
                if webview_renderer.animating() {
                    Some(webview_renderer.id)
                } else {
                    None
                }
            })
            .collect()
    }

    pub(crate) fn send_to_constellation(&self, message: EmbedderToConstellationMessage) {
        if let Err(error) = self.embedder_to_constellation_sender.send(message) {
            warn!("Could not send message to constellation ({error:?})");
        }
    }

    #[servo_tracing::instrument(skip_all)]
    pub(crate) fn render(&mut self, time_profiler_channel: &ProfilerChan) -> Option<DeviceIntRect> {
        let refresh_driver = self.refresh_driver.clone();
        let notified_refresh_driver_observers =
            self.independent_animation_clock() || refresh_driver.notify_will_paint(self);

        if let Err(error) = self.rendering_context.make_current() {
            error!("Failed to make the rendering context current: {error:?}");
        }
        self.assert_no_gl_error();

        self.rendering_context.prepare_for_rendering();
        let retained = self.rendering_context.retains_back_buffer();
        let full = !retained || self.invalidate_canvas || self.unpainted_frames.get() > 1;
        // 布局提交和渲染异步进行，未抵达的新显示列表不能复用旧帧。
        let keep_invalid = self.invalidate_canvas &&
            (self.pending_frames.get() != 0 || self.frame_delayer.pending_frame);
        let size = self.rendering_context.size2d().to_i32();
        let mut damage = None;

        time_profile!(
            ProfilerCategory::Painting,
            None,
            time_profiler_channel.clone(),
            || {
                if let Some(renderer) = self.webrender_renderer.as_mut() {
                    renderer.update();
                }

                if full {
                    self.clear_background();
                }
                if let Some(renderer) = self.webrender_renderer.as_mut() {
                    if retained && full {
                        renderer.force_redraw();
                    }
                    match renderer.render(size, 0) {
                        Ok(results) => {
                            self.invalidate_canvas = keep_invalid;
                            self.unpainted_frames.set(self.pending_frames.get());
                            damage = if full {
                                Some(DeviceIntRect::from_size(size))
                            } else {
                                results.dirty_rects.into_iter().reduce(|a, b| a.union(&b))
                            };
                        },
                        Err(errors) => {
                            self.invalidate_canvas = true;
                            error!("画布合成失败 {errors:?}");
                        },
                    }
                }
            }
        );

        // We've painted the default target, which means that from the embedder's perspective,
        // the scene no longer needs to be repainted.
        self.needs_repaint.set(RepaintReason::empty());

        if !notified_refresh_driver_observers {
            self.set_needs_repaint(RepaintReason::FrameStart);
        }

        self.screenshot_taker.maybe_take_screenshots(self);
        self.send_pending_paint_metrics_messages_after_composite();
        if self.script_frame_queued && self.pending_frames.get() == 0 {
            self.submit_script_frame();
        }
        damage
    }

    fn clear_background(&self) {
        self.assert_gl_framebuffer_complete();

        // Always clear the entire RenderingContext, regardless of how many WebViews there are
        // or where they are positioned. This is so WebView actually clears even before the
        // first WebView is ready.
        let color = servo_config::pref!(shell_background_color_rgba);
        self.webrender_gl.clear_color(
            color[0] as f32,
            color[1] as f32,
            color[2] as f32,
            color[3] as f32,
        );
        self.webrender_gl.clear(gleam::gl::COLOR_BUFFER_BIT);
    }

    /// Send all pending paint metrics messages after a composite operation, which may advance
    /// the epoch for pipelines in the WebRender scene.
    ///
    /// If there are pending paint metrics, we check if any of the painted epochs is one
    /// of the ones that the paint metrics recorder is expecting. In that case, we get the
    /// current time, inform the constellation about it and remove the pending metric from
    /// the list.
    fn send_pending_paint_metrics_messages_after_composite(&mut self) {
        // From: <https://www.w3.org/TR/paint-timing/#mark-paint-timing>
        // Step 12.2. Set paintTimingInfo’s implementation-defined presentation
        // time to the current high resolution time given document’s relevant
        // global object.
        //
        // Note: As per Servo, this is next in line after `Painter::render`,
        // when the frame is presented to the screen. So we append current time
        // to [`PaintTimingInfo`] and send it to constellation.
        let paint_time = CrossProcessInstant::now();
        let mut paint_metric_events = Vec::new();

        for webview_renderer in self.webview_renderers.values_mut() {
            for (pipeline_id, pipeline) in webview_renderer.pipelines.iter_mut() {
                let Some(current_epoch) = self
                    .webrender_renderer
                    .as_ref()
                    .and_then(|wr| wr.current_epoch(self.webrender_document, pipeline_id.into()))
                else {
                    continue;
                };

                match pipeline.first_paint_metric {
                    // We need to check whether the current epoch is later, because
                    // CrossProcessPaintMessage::SendInitialTransaction sends an
                    // empty display list to WebRender which can happen before we receive
                    // the first "real" display list.
                    PaintMetricState::Seen(epoch, first_reflow, paint_timing_info)
                        if epoch <= current_epoch =>
                    {
                        assert!(epoch <= current_epoch);
                        #[cfg(feature = "tracing")]
                        tracing::info!(
                            name: "FirstPaint",
                            servo_profiling = true,
                            epoch = ?epoch,
                            paint_time = ?paint_time,
                            pipeline_id = ?pipeline_id,
                        );

                        paint_metric_events.push((
                            *pipeline_id,
                            PaintMetricEvent::FirstPaint(
                                paint_timing_info.with_presentation_time(paint_time),
                                first_reflow,
                            ),
                        ));

                        pipeline.first_paint_metric = PaintMetricState::Sent;
                    },
                    _ => {},
                }

                match pipeline.first_contentful_paint_metric {
                    PaintMetricState::Seen(epoch, first_reflow, paint_timing_info)
                        if epoch <= current_epoch =>
                    {
                        #[cfg(feature = "tracing")]
                        tracing::info!(
                            name: "FirstContentfulPaint",
                            servo_profiling = true,
                            epoch = ?epoch,
                            paint_time = ?paint_time,
                            pipeline_id = ?pipeline_id,
                        );
                        paint_metric_events.push((
                            *pipeline_id,
                            PaintMetricEvent::FirstContentfulPaint(
                                paint_timing_info.with_presentation_time(paint_time),
                                first_reflow,
                            ),
                        ));
                        pipeline.first_contentful_paint_metric = PaintMetricState::Sent;
                    },
                    _ => {},
                }

                let pending_lcp_candidates = &mut pipeline.lcp_candidates;
                while let Some((epoch, (id, area), paint_timing_info)) =
                    pending_lcp_candidates.pop_front()
                {
                    if epoch > current_epoch {
                        pending_lcp_candidates.push_front((epoch, (id, area), paint_timing_info));
                        break;
                    }
                    #[cfg(feature = "tracing")]
                    tracing::info!(
                        name: "LargestContentfulPaint",
                        servo_profiling = true,
                        paint_time = ?paint_time,
                        area = ?area,
                        pipeline_id = ?pipeline_id,
                    );
                    paint_metric_events.push((
                        *pipeline_id,
                        PaintMetricEvent::LargestContentfulPaint(
                            paint_timing_info.with_presentation_time(paint_time),
                            id,
                        ),
                    ));
                }

                let pending_container_timing = &mut pipeline.container_timing_candidates;
                while let Some((epoch, ids)) = pending_container_timing.pop_front() {
                    if epoch > current_epoch {
                        pending_container_timing.push_front((epoch, ids));
                        break;
                    }
                    #[cfg(feature = "tracing")]
                    tracing::info!(
                        name: "ContainerTiming",
                        servo_profiling = true,
                        paint_time = ?paint_time,
                        count = ids.len(),
                        pipeline_id = ?pipeline_id,
                    );
                    paint_metric_events.push((
                        *pipeline_id,
                        PaintMetricEvent::ContainerTiming(paint_time, ids),
                    ));
                }
            }
        }

        for (pipeline_id, event) in paint_metric_events {
            self.send_to_constellation(EmbedderToConstellationMessage::PaintMetric(
                pipeline_id,
                event,
            ));
        }
    }

    /// Queue a new frame in the transaction and increase the pending frames count.
    pub(crate) fn generate_frame(&self, transaction: &mut Transaction, reason: RenderReasons) {
        transaction.generate_frame(0, true /* present */, false /* tracked */, reason);
        self.pending_frames.set(self.pending_frames.get() + 1);
        self.unpainted_frames.set(self.unpainted_frames.get() + 1);
    }

    pub(crate) fn hit_test_at_point_with_api_and_document(
        webrender_api: &RenderApi,
        webrender_document: DocumentId,
        point: DevicePoint,
    ) -> Vec<PaintHitTestResult> {
        // DevicePoint and WorldPoint are the same for us.
        let world_point = WorldPoint::from_untyped(point.to_untyped());
        let results = webrender_api.hit_test(webrender_document, world_point);

        results
            .items
            .iter()
            .map(|item| {
                let pipeline_id = item.pipeline.into();
                let external_scroll_id = ExternalScrollId(item.tag.0, item.pipeline);
                PaintHitTestResult {
                    pipeline_id,
                    point_in_viewport: Point2D::from_untyped(item.point_in_viewport.to_untyped()),
                    external_scroll_id,
                    touch_action: TouchAction::decode(item.tag.1),
                }
            })
            .collect()
    }

    pub(crate) fn send_transaction(&mut self, transaction: Transaction) {
        let _ = self.rendering_context.make_current();
        self.webrender_api
            .send_transaction(self.webrender_document, transaction);
    }

    /// Adds a reset operation that resets all dynamic properties in this WebRender instance,
    /// and then adds all available dynamic properties (with their current values) to the
    /// transaction. This resets the state of all dynamic WebRender properties.
    fn add_dynamic_properties_to_transaction(&self, transaction: &mut Transaction) {
        transaction.reset_dynamic_properties();
        let colors = self.web_content_animator.values(&self.webview_renderers);
        let transforms: Vec<_> = self
            .webview_renderers
            .values()
            .filter_map(|webview_renderer| {
                if webview_renderer.hidden() {
                    return None;
                }
                Some(PropertyValue {
                    key: webview_renderer.pinch_zoom_property_binding_key(),
                    value: webview_renderer.pinch_zoom_transform(),
                })
            })
            .collect();
        transaction.append_dynamic_properties(DynamicProperties {
            transforms,
            floats: Vec::new(),
            colors,
        });
    }

    /// Set the root pipeline for our WebRender scene to a display list that consists of an iframe
    /// for each visible top-level browsing context, applying a transformation on the root for
    /// pinch zoom, page zoom, and HiDPI scaling.
    fn send_root_pipeline_display_list_in_transaction(&mut self, transaction: &mut Transaction) {
        let root_pipeline = WebRenderPipelineId(0, 1);
        let size = LayoutSize::from_untyped(self.rendering_context.size2d().to_f32().to_untyped());
        let layers: Vec<_> = self
            .webview_renderers
            .values()
            .filter(|v| !v.hidden())
            .filter_map(|v| {
                Some(Layer {
                    pipeline: v.root_pipeline_id?.into(),
                    region: LayoutRect::from_untyped(&v.rect.to_untyped()),
                    scale: v
                        .device_pixels_per_page_pixel_not_including_pinch_zoom()
                        .get(),
                    extent: v.band_extent,
                    binding: v.pinch_zoom_property_binding_key(),
                    // 分区的位移由同一事务中的动态绑定提供，不能把每个滚动位置都作为新场景缓存。
                    transform: if self.partitioned {
                        LayoutTransform::identity()
                    } else {
                        v.pinch_zoom_transform()
                    },
                })
            })
            .collect();

        let list = if self.partitioned {
            self.retained.compose(size, layers, |layers| {
                Self::compose_root(size, layers, true)
            })
        } else {
            self.retained.reset();
            Some(Self::compose_root(size, &layers, false))
        };
        if let Some(list) = list {
            transaction.set_root_pipeline(root_pipeline);
            transaction.set_display_list(WebRenderEpoch(0), (root_pipeline, list));
        }
        self.update_transaction_with_all_scroll_offsets(transaction);
        self.add_dynamic_properties_to_transaction(transaction);
    }

    fn compose_root(size: LayoutSize, layers: &[Layer], partitioned: bool) -> BuiltDisplayList {
        let root_pipeline = WebRenderPipelineId(0, 1);
        let mut builder = webrender_api::DisplayListBuilder::new(root_pipeline);
        builder.begin();
        let root_reference_frame = SpatialId::root_reference_frame(root_pipeline);
        let viewport_rect = LayoutRect::from_size(size);
        let root_clip_id = builder.define_clip_rect(root_reference_frame, viewport_rect);
        let clip_chain_id = builder.define_clip_chain(None, [root_clip_id]);
        for layer in layers {
            let region = layer.region;
            let hidpi_scale = layer.scale;
            let clip_chain_id = if partitioned {
                let clip = builder.define_clip_rect(root_reference_frame, region);
                builder.define_clip_chain(Some(clip_chain_id), [clip])
            } else {
                clip_chain_id
            };
            let hidpi_scale_reference_frame = builder.push_reference_frame(
                region.min,
                root_reference_frame,
                TransformStyle::Flat,
                PropertyBinding::Value(LayoutTransform::scale(hidpi_scale, hidpi_scale, 1.0)),
                ReferenceFrameKind::Transform {
                    is_2d_scale_translation: true,
                    should_snap: true,
                    paired_with_perspective: false,
                },
            );

            let property_binding = PropertyBinding::Binding(layer.binding, layer.transform);
            let webview_reference_frame = builder.push_reference_frame(
                LayoutPoint::zero(),
                hidpi_scale_reference_frame,
                TransformStyle::Flat,
                property_binding,
                ReferenceFrameKind::Transform {
                    is_2d_scale_translation: true,
                    should_snap: true,
                    paired_with_perspective: false,
                },
            );

            // 裁剪仍使用分区矩形，扩展的只是内层 iframe 的逻辑绘制范围。
            let mut plane = region.size();
            plane.height = plane.height.max(layer.extent as f32);
            let scaled_webview_rect = LayoutRect::from_size(plane / hidpi_scale);
            builder.push_iframe(
                scaled_webview_rect,
                scaled_webview_rect,
                &SpaceAndClipInfo {
                    spatial_id: webview_reference_frame,
                    clip_chain_id,
                },
                layer.pipeline,
                true,
            );
        }

        builder.end().1
    }

    /// Set the root pipeline for our WebRender scene to a display list that consists of an iframe
    /// for each visible top-level browsing context, applying a transformation on the root for
    /// pinch zoom, page zoom, and HiDPI scaling.
    fn send_root_pipeline_display_list(&mut self) {
        self.invalidate_canvas = true;
        let mut transaction = Transaction::new();
        self.send_root_pipeline_display_list_in_transaction(&mut transaction);
        self.generate_frame(&mut transaction, RenderReasons::SCENE);
        self.send_transaction(transaction);
    }

    /// Update the given transaction with the scroll offsets of all active scroll nodes in
    /// the WebRender scene. This is necessary because WebRender does not preserve scroll
    /// offsets between scroll tree modifications. If a display list could potentially
    /// modify a scroll tree branch, WebRender needs to have scroll offsets for that
    /// branch.
    ///
    /// TODO(mrobinson): Could we only send offsets for the branch being modified
    /// and not the entire scene?
    fn update_transaction_with_all_scroll_offsets(&self, transaction: &mut Transaction) {
        for webview_renderer in self.webview_renderers.values() {
            // 停放分区不在根场景中。恢复会先接回管线，再发送其全部偏移。
            if self.partitioned && webview_renderer.hidden() {
                continue;
            }
            for details in webview_renderer.pipelines.values() {
                append_scroll_offsets_for_scroll_tree(details, transaction, false);
            }
        }
    }

    pub(crate) fn set_shared_band(&mut self, id: WebViewId, offset: u32, extent: u32) -> bool {
        if !self.partitioned || extent > (1 << 24) || (offset != 0 && offset >= extent) {
            return false;
        }
        let Some(view) = self.webview_renderers.get_mut(&id) else {
            return false;
        };
        let resized = view.band_extent != extent;
        if !resized && view.band_offset == offset {
            return true;
        }
        view.band_offset = offset;
        view.band_extent = extent;
        if !view.hidden() {
            let mut transaction = Transaction::new();
            if resized {
                self.invalidate_canvas = true;
                self.send_root_pipeline_display_list_in_transaction(&mut transaction);
            } else {
                self.add_dynamic_properties_to_transaction(&mut transaction);
            }
            self.fence_geometry(&mut transaction);
            self.generate_frame(&mut transaction, RenderReasons::SCENE);
            self.send_transaction(transaction);
        }
        true
    }

    fn maybe_send_scroll_and_dynamic_property_updates_transaction(
        &mut self,
        dynamic_properties_updated: bool,
        scroll_offset_updates: Vec<ScrollResult>,
    ) {
        if scroll_offset_updates.is_empty() && !dynamic_properties_updated {
            return;
        }

        let mut transaction = Transaction::new();
        if dynamic_properties_updated {
            self.add_dynamic_properties_to_transaction(&mut transaction);
        }

        for update in scroll_offset_updates {
            transaction.set_scroll_offsets(
                update.external_scroll_id,
                vec![SampledScrollOffset {
                    offset: update.offset,
                    generation: 0,
                }],
            );
        }

        self.generate_frame(
            &mut transaction,
            RenderReasons::ANIMATED_PROPERTY | RenderReasons::APZ,
        );
        self.send_transaction(transaction);
    }

    pub(crate) fn toggle_webrender_debug(&mut self, option: WebRenderDebugOption) {
        let Some(renderer) = self.webrender_renderer.as_mut() else {
            return;
        };
        let mut flags = renderer.get_debug_flags();
        let flag = match option {
            WebRenderDebugOption::Profiler => {
                webrender::DebugFlags::PROFILER_DBG |
                    webrender::DebugFlags::GPU_TIME_QUERIES |
                    webrender::DebugFlags::GPU_SAMPLE_QUERIES
            },
            WebRenderDebugOption::TextureCacheDebug => webrender::DebugFlags::TEXTURE_CACHE_DBG,
            WebRenderDebugOption::RenderTargetDebug => webrender::DebugFlags::RENDER_TARGET_DBG,
        };
        flags.toggle(flag);
        renderer.set_debug_flags(flags);

        let mut txn = Transaction::new();
        self.generate_frame(&mut txn, RenderReasons::TESTING);
        self.send_transaction(txn);
    }

    pub(crate) fn decrement_pending_frames(&self) {
        self.pending_frames.set(self.pending_frames.get() - 1);
    }

    pub(crate) fn report_memory(&self) -> MemoryReport {
        self.webrender_api
            .report_memory(MallocSizeOfOps::new(servo_allocator::usable_size, None))
    }

    pub(crate) fn change_running_animations_state(
        &mut self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        animation_state: embedder_traits::AnimationState,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return;
        };
        if !webview_renderer.change_pipeline_running_animations_state(pipeline_id, animation_state)
        {
            return;
        }
        if !self
            .animation_refresh_driver_observer
            .notify_animation_state_changed(webview_renderer)
        {
            return;
        }

        self.refresh_driver
            .add_observer(self.animation_refresh_driver_observer.clone());
    }

    pub(crate) fn set_frame_tree_for_webview(&mut self, frame_tree: &SendableFrameTree) {
        debug!("{}: Setting frame tree for webview", frame_tree.pipeline.id);

        let webview_id = frame_tree.pipeline.webview_id;
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            warn!(
                "Attempted to set frame tree on unknown WebView (perhaps closed?): {webview_id:?}"
            );
            return;
        };

        webview_renderer.set_frame_tree(frame_tree);
        // 等待分区的文档仅更新自己的树。显示时由分区事务一次接入根场景。
        if !self.partitioned || !webview_renderer.hidden() {
            self.send_root_pipeline_display_list();
        }
    }

    pub(crate) fn set_throttled(
        &mut self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        throttled: bool,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return;
        };
        if !webview_renderer.set_throttled(pipeline_id, throttled) {
            return;
        }

        if self
            .animation_refresh_driver_observer
            .notify_animation_state_changed(webview_renderer)
        {
            self.refresh_driver
                .add_observer(self.animation_refresh_driver_observer.clone());
        }
    }

    pub(crate) fn notify_pipeline_exited(
        &mut self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        pipeline_exit_source: PipelineExitSource,
    ) {
        debug!("Paint got pipeline exited: {webview_id:?} {pipeline_id:?}",);
        let fully_exited =
            self.webview_renderers
                .get_mut(&webview_id)
                .is_some_and(|webview_renderer| {
                    webview_renderer.pipeline_exited(pipeline_id, pipeline_exit_source)
                });

        // Once every part of Servo has finished with this `Pipeline`, drop its
        // retained scene state (built display list, spatial/clip data) from
        // WebRender as well. Without this, `Scene.pipelines` accumulates one
        // entry per navigation for the lifetime of the process.
        if fully_exited {
            self.retained.forget(pipeline_id.into());
            let mut transaction = Transaction::new();
            transaction.remove_pipeline(pipeline_id.into());
            self.send_transaction(transaction);
        }
    }

    pub(crate) fn send_initial_pipeline_transaction(
        &mut self,
        webview_id: WebViewId,
        pipeline_id: WebRenderPipelineId,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return warn!("Could not find WebView for incoming display list");
        };

        self.retained.forget(pipeline_id);
        let starting_epoch = Epoch(0);
        let details = webview_renderer.ensure_pipeline_details(pipeline_id.into());
        details.display_list_epoch = Some(starting_epoch);

        let mut txn = Transaction::new();
        txn.set_display_list(starting_epoch.into(), (pipeline_id, Default::default()));
        if !self.partitioned || !webview_renderer.hidden() {
            self.generate_frame(&mut txn, RenderReasons::SCENE);
        } else {
            // 空管线也可能使 WebRender 重建空间树，保留其余页面的滚动位置。
            self.update_transaction_with_all_scroll_offsets(&mut txn);
        }
        self.send_transaction(txn);
    }

    pub(crate) fn scroll_node_by_delta(
        &mut self,
        webview_id: WebViewId,
        pipeline_id: WebRenderPipelineId,
        offset: LayoutVector2D,
        external_scroll_id: webrender_api::ExternalScrollId,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return;
        };

        let pipeline_id = pipeline_id.into();
        let Some(pipeline_details) = webview_renderer.pipelines.get_mut(&pipeline_id) else {
            return;
        };

        let Some(offset) = pipeline_details
            .scroll_tree
            .set_scroll_offset_for_node_with_external_scroll_id(
                external_scroll_id,
                offset,
                ScrollType::Script,
            )
        else {
            // The renderer should be fully up-to-date with script at this point and script
            // should never try to scroll to an invalid location.
            warn!("Could not scroll node with id: {external_scroll_id:?}");
            return;
        };

        let mut transaction = Transaction::new();
        transaction.set_scroll_offsets(
            external_scroll_id,
            vec![SampledScrollOffset {
                offset,
                generation: 0,
            }],
        );

        self.generate_frame(&mut transaction, RenderReasons::APZ);
        self.send_transaction(transaction);
    }

    pub(crate) fn scroll_viewport_by_delta(
        &mut self,
        webview_id: WebViewId,
        delta: LayoutVector2D,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return;
        };
        let (pinch_zoom_result, scroll_results) = webview_renderer.scroll_viewport_by_delta(delta);
        let did_pinch_zoom = pinch_zoom_result == PinchZoomResult::DidPinchZoom;
        self.maybe_send_scroll_and_dynamic_property_updates_transaction(
            did_pinch_zoom,
            scroll_results,
        );
    }

    pub(crate) fn update_epoch(
        &mut self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        epoch: Epoch,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return warn!("Could not find WebView for Epoch update.");
        };
        webview_renderer
            .ensure_pipeline_details(pipeline_id)
            .display_list_epoch = Some(Epoch(epoch.0));
    }

    #[servo_tracing::instrument(skip_all)]
    pub(crate) fn handle_new_display_list(
        &mut self,
        webview_id: WebViewId,
        display_list_descriptor: BuiltDisplayListDescriptor,
        display_list_info_receiver: GenericReceiver<PaintDisplayListInfo>,
        display_list_data_receiver: GenericReceiver<SerializableDisplayListPayload>,
    ) {
        let Ok(display_list_info) = display_list_info_receiver.recv() else {
            return log::error!("Could not receive display list info");
        };
        let Ok(display_list_data) = display_list_data_receiver.recv() else {
            return log::error!("Could not receive display list data");
        };

        let items_data = display_list_data.items_data;
        let spatial_tree = display_list_data.spatial_tree;

        let data = DisplayListPayload {
            items_data,
            spatial_tree,
        };
        let _span = profile_traits::trace_span!("PaintMessage::SendDisplayList").entered();
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return warn!("Could not find WebView for incoming display list");
        };

        let old_scale = webview_renderer.device_pixels_per_page_pixel();
        let pipeline_id = display_list_info.pipeline_id;
        let details = webview_renderer.ensure_pipeline_details(pipeline_id.into());

        details.install_new_scroll_tree_and_iframes(
            display_list_info.scroll_tree,
            display_list_info.iframes,
        );
        details.viewport_scale = Some(display_list_info.viewport_details.hidpi_scale_factor);

        let epoch = display_list_info.epoch.into();
        let first_reflow = display_list_info.first_reflow;
        self.invalidate_canvas |= details.display_list_epoch.is_none();
        if details.first_paint_metric == PaintMetricState::Waiting &&
            display_list_info
                .paint_timing_report
                .contains(PaintTimingReport::FirstPaint)
        {
            details.first_paint_metric =
                PaintMetricState::Seen(epoch, first_reflow, display_list_info.paint_timing_info);
        }

        if details.first_contentful_paint_metric == PaintMetricState::Waiting &&
            display_list_info
                .paint_timing_report
                .contains(PaintTimingReport::FirstContentfulPaint)
        {
            details.first_contentful_paint_metric =
                PaintMetricState::Seen(epoch, first_reflow, display_list_info.paint_timing_info);
        }

        if let Some(lcp_candidate) = display_list_info.lcp_candidate {
            details.lcp_candidates.push_back((
                epoch,
                lcp_candidate,
                display_list_info.paint_timing_info,
            ));
        }

        let container_timing_candidates = display_list_info.container_timing_candidates;
        if !container_timing_candidates.is_empty() {
            details
                .container_timing_candidates
                .push_back((epoch, container_timing_candidates));
        }

        details.animations.handle_new_display_list(
            display_list_info.caret_property_binding,
            &self.web_content_animator,
        );

        let mut transaction = Transaction::new();
        let is_root_pipeline = Some(pipeline_id.into()) == webview_renderer.root_pipeline_id;
        let root_changed =
            is_root_pipeline && old_scale != webview_renderer.device_pixels_per_page_pixel();
        let hidden = self.partitioned && webview_renderer.hidden();
        if root_changed && !hidden {
            self.send_root_pipeline_display_list_in_transaction(&mut transaction);
        }

        let list = BuiltDisplayList::from_data(data, display_list_descriptor);
        let nodes = (list.total_clip_nodes(), list.total_spatial_nodes());
        let (data, descriptor) = list.into_data();
        if hidden {
            self.retained.forget(pipeline_id);
        }
        let epoch_only =
            self.partitioned && !hidden && self.retained.unchanged(pipeline_id, &data, nodes);
        if epoch_only {
            transaction.update_epoch(pipeline_id, epoch);
        } else {
            let list = BuiltDisplayList::from_data(data, descriptor);
            transaction.set_display_list(epoch, (pipeline_id, list));
        }
        // Do not limit this to the scroll offsets of the pipeline being updated: WebRender's
        // scene rebuilding resets scroll offsets for the entire spatial tree on every
        // `set_display_list` and Servo does not enable the sampler, so the previous scene's
        // offsets are not preserved. Sending only the updated pipeline's offsets would reset
        // every other pipeline's scroll position (same webview iframes, other webviews) to
        // zero until the next scroll, so all offsets are resent on every transaction.
        // 根列表重建路径已附带所有偏移。仅推进 epoch 不重建空间树。
        if epoch_only && !root_changed {
            // 布局树可独立调整滚动范围，命令相同时也要同步本页，包括回到零点。
            if let Some(view) = self.webview_renderers.get(&webview_id) {
                for details in view.pipelines.values() {
                    append_scroll_offsets_for_scroll_tree(details, &mut transaction, true);
                }
            }
        } else if !root_changed || hidden {
            self.update_transaction_with_all_scroll_offsets(&mut transaction);
        }
        self.send_transaction(transaction);
    }

    pub(crate) fn set_shared_frame_pacing(&mut self, paced: bool) {
        self.paced = paced &&
            self.independent_animation_clock() &&
            self.rendering_context.retains_back_buffer();
        if !self.paced && self.script_frame_queued {
            self.submit_script_frame();
        }
    }

    pub(crate) fn generate_frame_for_script(&mut self) {
        if self.paced &&
            (self.pending_frames.get() != 0 ||
                self.needs_repaint
                    .get()
                    .contains(RepaintReason::NewWebRenderFrame)) &&
            self.frame_delayer.waiting_pipelines.is_empty() &&
            !self.frame_delayer.pending_frame
        {
            // 显示列表、滚动偏移仍按原顺序发送。合并的只有生成帧请求。
            self.pacing_stats[usize::from(self.script_frame_queued)] += 1;
            self.script_frame_queued = true;
            return;
        }
        self.submit_script_frame();
    }

    fn submit_script_frame(&mut self) {
        self.script_frame_queued = false;
        self.pacing_stats[2] += 1;
        // If canvas images for this rendering update are still in flight,
        // return and let `update_images` generate the frame.
        self.frame_delayer.set_pending_frame(true);

        if !self.frame_delayer.ready_to_generate_frame() {
            return;
        }

        let mut transaction = Transaction::new();
        self.generate_frame(&mut transaction, RenderReasons::SCENE);
        self.send_transaction(transaction);

        self.release_waiting_pipelines();

        self.frame_delayer.set_pending_frame(false);
        self.screenshot_taker
            .prepare_screenshot_requests_for_render(self)
    }

    fn release_waiting_pipelines(&mut self) {
        if !self.frame_delayer.waiting_pipelines.is_empty() {
            let pipelines = self.frame_delayer.take_waiting_pipelines();
            self.send_to_constellation(
                EmbedderToConstellationMessage::NoLongerWaitingOnAsynchronousImageUpdates(
                    pipelines,
                ),
            );
        }
    }

    fn serializable_image_data_to_image_data_maybe_caching(
        &mut self,
        key: ImageKey,
        data: SerializableImageData,
        is_animated_image: bool,
    ) -> ImageData {
        match data {
            SerializableImageData::Raw(shared_memory) => {
                let mut data = shared_memory.into_arc_vec();
                if self.partitioned && !is_animated_image {
                    data = self.shared_bytes.image(data);
                }
                if is_animated_image {
                    self.animation_image_cache.insert(key, Arc::clone(&data));
                }
                ImageData::Raw(data)
            },
            SerializableImageData::External(image) => ImageData::External(image),
        }
    }

    pub(crate) fn update_images(&mut self, updates: SmallVec<[ImageUpdate; 1]>) {
        let mut txn = Transaction::new();
        for update in updates {
            match update {
                ImageUpdate::AddImage(key, description, data, is_animated_image) => {
                    txn.add_image(
                        key,
                        description,
                        self.serializable_image_data_to_image_data_maybe_caching(
                            key,
                            data,
                            is_animated_image,
                        ),
                        None,
                    );
                },
                ImageUpdate::DeleteImage(key) => {
                    txn.delete_image(key);
                    self.frame_delayer.delete_image(key);
                    self.animation_image_cache.remove(&key);
                },
                ImageUpdate::UpdateImage(key, desc, data, epoch) => {
                    if let Some(epoch) = epoch {
                        self.frame_delayer.update_image(key, epoch);
                    }
                    txn.update_image(key, desc, data.into(), &DirtyRect::All)
                },
                ImageUpdate::UpdateImageForAnimation(image_key, desc) => {
                    let Some(image) = self.animation_image_cache.get(&image_key) else {
                        error!("Could not find image key in image cache.");
                        continue;
                    };
                    txn.update_image(
                        image_key,
                        desc,
                        ImageData::new_shared(image.clone()),
                        &DirtyRect::All,
                    );
                },
            }
        }

        if self.frame_delayer.ready_to_generate_frame() {
            self.frame_delayer.set_pending_frame(false);
            self.generate_frame(&mut txn, RenderReasons::SCENE);
            self.release_waiting_pipelines();

            self.screenshot_taker
                .prepare_screenshot_requests_for_render(&*self);
        }

        self.send_transaction(txn);
    }

    pub(crate) fn delay_new_frames_for_canvas(
        &mut self,
        pipeline_id: PipelineId,
        canvas_epoch: Epoch,
        image_keys: Vec<ImageKey>,
    ) {
        // 新图像依赖属于下一次提交，不能扣住更早的普通帧。
        if self.script_frame_queued {
            self.submit_script_frame();
        }
        self.frame_delayer
            .add_delay(pipeline_id, canvas_epoch, image_keys);
    }

    pub(crate) fn add_font(
        &mut self,
        font_key: FontKey,
        data: Arc<GenericSharedMemory>,
        index: u32,
    ) {
        // In single process mode, this avoids a copy, as it only clones the
        // GenericSharedMemory which has cheap clones.
        let mut data = Arc::unwrap_or_clone(data).into_arc_vec();
        if self.partitioned {
            data = self.shared_bytes.font(data);
        }
        let mut transaction = Transaction::new();
        transaction.update_resources(vec![ResourceUpdate::AddFont(webrender::AddFont::Raw(
            font_key, data, index,
        ))]);
        self.send_transaction(transaction);
    }

    pub(crate) fn add_system_font(&mut self, font_key: FontKey, native_handle: NativeFontHandle) {
        let mut transaction = Transaction::new();
        transaction.add_native_font(font_key, native_handle);
        self.send_transaction(transaction);
    }

    pub(crate) fn add_font_instance(
        &mut self,
        instance_key: FontInstanceKey,
        font_key: FontKey,
        size: f32,
        font_instance_options: FontInstanceOptions,
        font_instance_platform_options: FontInstancePlatformOptions,
        variations: Vec<FontVariation>,
    ) {
        let variations = if pref!(layout_css_font_variations_enabled) {
            variations
        } else {
            vec![]
        };

        let mut transaction = Transaction::new();

        transaction.add_font_instance(
            instance_key,
            font_key,
            size,
            Some(font_instance_options),
            Some(font_instance_platform_options),
            variations,
        );

        self.send_transaction(transaction);
    }

    pub(crate) fn remove_fonts(&mut self, keys: Vec<FontKey>, instance_keys: Vec<FontInstanceKey>) {
        let mut transaction = Transaction::new();

        for instance in instance_keys.into_iter() {
            transaction.delete_font_instance(instance);
        }
        for key in keys.into_iter() {
            transaction.delete_font(key);
        }

        self.send_transaction(transaction);
    }

    pub(crate) fn set_viewport_description(
        &mut self,
        webview_id: WebViewId,
        viewport_description: ViewportDescription,
    ) {
        if let Some(webview) = self.webview_renderers.get_mut(&webview_id) {
            webview.set_viewport_description(viewport_description);
        }
    }

    pub(crate) fn handle_screenshot_readiness_reply(
        &self,
        webview_id: WebViewId,
        expected_epochs: FxHashMap<PipelineId, Epoch>,
    ) {
        self.screenshot_taker
            .handle_screenshot_readiness_reply(webview_id, expected_epochs, self);
    }

    pub(crate) fn add_webview(
        &mut self,
        webview: Box<dyn WebViewTrait>,
        viewport_details: ViewportDetails,
    ) {
        let property_binding_key = self.generate_property_binding_key();
        let renderer = self
            .webview_renderers
            .entry(webview.id())
            .or_insert(WebViewRenderer::new(
                webview,
                viewport_details,
                self.embedder_to_constellation_sender.clone(),
                self.refresh_driver.clone(),
                self.webrender_document,
                property_binding_key,
            ));
        if self.partitioned {
            renderer.set_viewport(ViewportMode::Waiting, renderer.rect);
        }
    }

    pub(crate) fn remove_webview(&mut self, webview_id: WebViewId) {
        self.screenshot_taker
            .fail_requests(webview_id, ScreenshotCaptureError::WebViewDoesNotExist);
        let Some(webview_renderer) = self.webview_renderers.remove(&webview_id) else {
            warn!("Tried removing unknown WebView: {webview_id:?}");
            return;
        };

        let mut transaction = Transaction::new();
        for pipeline_id in webview_renderer.pipelines.keys() {
            self.retained.forget(pipeline_id.into());
            transaction.remove_pipeline(pipeline_id.into());
        }
        // 管线删除与根引用更新一并提交，不暴露引用已删除页面的中间场景。
        if self.partitioned && webview_renderer.hidden() {
            self.update_transaction_with_all_scroll_offsets(&mut transaction);
        } else {
            self.invalidate_canvas = true;
            self.send_root_pipeline_display_list_in_transaction(&mut transaction);
            self.generate_frame(&mut transaction, RenderReasons::SCENE);
        }
        self.send_transaction(transaction);
    }

    pub(crate) fn is_empty(&mut self) -> bool {
        self.webview_renderers.is_empty()
    }

    /// 同一绘图上下文仅保留目标页面可见，整次切换只提交一份根显示列表。
    pub(crate) fn show_webview_exclusively(&mut self, id: WebViewId) {
        assert!(self.webview_renderers.contains_key(&id));
        let mut changed = false;
        for (other, renderer) in &mut self.webview_renderers {
            changed |= renderer.set_hidden(*other != id);
            if self.partitioned && *other != id {
                self.screenshot_taker
                    .fail_requests(*other, ScreenshotCaptureError::CouldNotReadImage);
            }
        }
        if changed {
            self.send_root_pipeline_display_list();
        }
    }

    fn is_parked(&self) -> bool {
        self.rendering_context.use_compact_texture_cache() &&
            self.rendering_context.size() == PhysicalSize::new(1, 1) &&
            self.webview_renderers.values().all(WebViewRenderer::hidden)
    }

    pub(crate) fn set_webview_hidden(
        &mut self,
        webview_id: WebViewId,
        hidden: bool,
    ) -> Result<(), UnknownWebView> {
        debug!("Setting WebView visiblity for {webview_id:?} to hidden={hidden}");
        let Some(webview_renderer) = self.webview_renderer_mut(webview_id) else {
            return Err(UnknownWebView(webview_id));
        };
        if !webview_renderer.set_hidden(hidden) {
            return Ok(());
        }
        if self.partitioned && hidden {
            self.screenshot_taker
                .fail_requests(webview_id, ScreenshotCaptureError::CouldNotReadImage);
        }
        // 宿主已将全部页面隐藏并收缩交换链，恢复时会重新提交显示列表。
        if hidden && self.is_parked() {
            self.retained.park();
            self.webrender_api.notify_memory_pressure();
        }
        self.send_root_pipeline_display_list();
        Ok(())
    }

    pub(crate) fn set_hidpi_scale_factor(
        &mut self,
        webview_id: WebViewId,
        new_scale_factor: Scale<f32, DeviceIndependentPixel, DevicePixel>,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return;
        };
        if !webview_renderer.set_hidpi_scale_factor(new_scale_factor) {
            return;
        }
        webview_renderer.webview.notify_viewport_updated();

        self.send_root_pipeline_display_list();
        self.set_needs_repaint(RepaintReason::Resize);
    }

    pub(crate) fn set_screen_size(
        &mut self,
        webview_id: WebViewId,
        new_size: Size2D<f32, DevicePixel>,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return;
        };
        webview_renderer.set_screen_size(new_size);
    }

    pub(crate) fn set_shared_viewports(
        &mut self,
        size: PhysicalSize<u32>,
        layout: &[(WebViewId, DeviceIntRect)],
        sync_visibility: bool,
    ) -> Result<(), SharedViewportError> {
        let max = self
            .webrender_renderer
            .as_ref()
            .ok_or(SharedViewportError::ContextUnavailable)?
            .get_max_texture_size() as u32;
        if size.width > max || size.height > max {
            return Err(SharedViewportError::SurfaceTooLarge);
        }
        let bounds = DeviceIntRect::from_size(Size2D::new(size.width as i32, size.height as i32));
        let mut regions = FxHashMap::default();
        for &(id, rect) in layout {
            if !self.webview_renderers.contains_key(&id) {
                return Err(SharedViewportError::DifferentContext);
            }
            if rect.is_empty() || !bounds.contains_box(&rect) {
                return Err(SharedViewportError::InvalidBounds);
            }
            if regions.contains_key(&id) {
                return Err(SharedViewportError::DuplicateView);
            }
            if regions.values().any(|other| rect.intersects(other)) {
                return Err(SharedViewportError::Overlap);
            }
            regions.insert(id, rect);
        }
        if !sync_visibility &&
            self.webview_renderers
                .iter()
                .any(|(id, view)| view.needs_viewport() && !regions.contains_key(id))
        {
            return Err(SharedViewportError::MissingView);
        }
        self.apply_viewports(size, Some(&regions), sync_visibility)
    }

    pub(crate) fn resize_rendering_context(&mut self, size: PhysicalSize<u32>) {
        if self.apply_viewports(size, None, false).is_err() {
            error!("无法调整绘图上下文尺寸");
        }
    }

    fn apply_viewports(
        &mut self,
        size: PhysicalSize<u32>,
        regions: Option<&FxHashMap<WebViewId, DeviceIntRect>>,
        sync_visibility: bool,
    ) -> Result<(), SharedViewportError> {
        let resized = self.rendering_context.size() != size;
        if !resized && !self.partitioned && regions.is_none() {
            return Ok(());
        }
        let mut transaction = Transaction::new();
        let bounds = Rect::from(Size2D::new(size.width as f32, size.height as f32)).to_box2d();
        if resized {
            self.rendering_context
                .make_current()
                .map_err(|_| SharedViewportError::ContextUnavailable)?;
            self.rendering_context.resize(size);
            if self.rendering_context.size() != size {
                return Err(SharedViewportError::ContextUnavailable);
            }
            transaction.set_document_view(bounds.to_i32());
        }
        let mut changed = resized || self.partitioned != regions.is_some();
        self.partitioned = regions.is_some();
        for (id, renderer) in &mut self.webview_renderers {
            let (mode, rect) = match regions {
                None => (ViewportMode::Full, bounds),
                Some(layout) => match layout.get(id) {
                    Some(rect) => (ViewportMode::Region, rect.to_f32()),
                    // 隐藏页面可移出画布，保留其布局、滚动位置与脚本状态。
                    None => (ViewportMode::Waiting, renderer.rect),
                },
            };
            // 先校验全部区域并确认表面分配成功，避免部分页面提前进入隐藏状态。
            if sync_visibility && mode == ViewportMode::Waiting {
                if !renderer.hidden() {
                    // 根场景不再引用此分区，释放相等性校验用的副本，保留真实管线。
                    for pipeline in renderer.pipelines.keys() {
                        self.retained.forget((*pipeline).into());
                    }
                }
                changed |= renderer.set_hidden(true);
                self.screenshot_taker
                    .fail_requests(*id, ScreenshotCaptureError::CouldNotReadImage);
            }
            changed |= renderer.set_viewport(mode, rect);
            if sync_visibility && mode == ViewportMode::Region {
                changed |= renderer.set_hidden(false);
            }
        }
        if changed {
            self.invalidate_canvas = true;
            if self.is_parked() {
                self.retained.park();
                self.occupancy = CanvasOccupancy::default();
                self.drain_on_release = false;
                self.webrender_api.notify_memory_pressure();
            } else if resized && self.partitioned && self.rendering_context.retains_back_buffer() {
                // 常驻页退出首批合成时可能始终留有一页可见。大幅缩容后归还旧瓦片，
                // 不丢文档或根列表。以最近高水位计量，分多次缩小也只需回收一次。
                let area = u64::from(size.width) * u64::from(size.height);
                let members = if sync_visibility {
                    regions.map_or(0, |layout| layout.len())
                } else {
                    0
                };
                let pressure = self.occupancy.update(area, members);
                self.drain_on_release = pressure
                    && self.rendering_context.use_compact_texture_cache()
                    && std::env::var("DRIFOX_STAGE20").as_deref() == Ok("1");
                if pressure {
                    self.webrender_api.notify_memory_pressure();
                }
            }
            self.send_root_pipeline_display_list_in_transaction(&mut transaction);
            if self.partitioned {
                self.fence_geometry(&mut transaction);
            }
            self.generate_frame(&mut transaction, RenderReasons::SCENE);
            self.send_transaction(transaction);
            self.set_needs_repaint(RepaintReason::Resize);
        }
        Ok(())
    }

    pub(crate) fn set_page_zoom(&mut self, webview_id: WebViewId, new_zoom: f32) {
        if let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) &&
            webview_renderer.set_page_zoom(Scale::new(new_zoom))
        {
            webview_renderer.webview.notify_viewport_updated();
        }
    }

    pub(crate) fn page_zoom(&self, webview_id: WebViewId) -> f32 {
        self.webview_renderers
            .get(&webview_id)
            .map(|webview_renderer| webview_renderer.page_zoom.get())
            .unwrap_or(1.)
    }

    pub(crate) fn notify_input_event(
        &mut self,
        webview_id: WebViewId,
        event: InputEventAndId,
    ) -> bool {
        self.webview_renderers
            .get_mut(&webview_id)
            .is_some_and(|webview_renderer| {
                match &event.event {
                    InputEvent::MouseMove(event) => {
                        // We only track the last mouse move position for non-touch events.
                        if !event.is_compatibility_event_for_touch {
                            let event_point = event
                                .point
                                .as_device_point(webview_renderer.device_pixels_per_page_pixel());
                            self.last_mouse_move_position = Some((webview_id, event_point));
                        }
                    },
                    InputEvent::MouseLeftViewport(_) => {
                        if self
                            .last_mouse_move_position
                            .is_some_and(|(id, _)| id == webview_id)
                        {
                            self.last_mouse_move_position = None;
                        }
                    },
                    _ => {},
                }

                webview_renderer.notify_input_event(&self.webrender_api, &self.needs_repaint, event)
            })
    }

    pub(crate) fn notify_scroll_event(
        &mut self,
        webview_id: WebViewId,
        scroll: Scroll,
        point: WebViewPoint,
    ) {
        if let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) {
            webview_renderer.notify_scroll_event(scroll, point);
        }
    }

    pub(crate) fn adjust_pinch_zoom(
        &mut self,
        webview_id: WebViewId,
        pinch_zoom_delta: f32,
        center: DevicePoint,
    ) {
        if let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) {
            webview_renderer.adjust_pinch_zoom(pinch_zoom_delta, center);
        }
    }

    pub(crate) fn pinch_zoom(&self, webview_id: WebViewId) -> f32 {
        self.webview_renderers
            .get(&webview_id)
            .map(|webview_renderer| webview_renderer.pinch_zoom().zoom_factor().0)
            .unwrap_or(1.)
    }

    pub(crate) fn device_pixels_per_page_pixel(
        &self,
        webview_id: WebViewId,
    ) -> Scale<f32, CSSPixel, DevicePixel> {
        self.webview_renderers
            .get(&webview_id)
            .map(WebViewRenderer::device_pixels_per_page_pixel)
            .unwrap_or_default()
    }

    pub(crate) fn request_screenshot(
        &self,
        webview_id: WebViewId,
        rect: Option<WebViewRect>,
        callback: Box<dyn FnOnce(Result<RgbaImage, ScreenshotCaptureError>) + 'static>,
    ) {
        let Some(webview) = self.webview_renderers.get(&webview_id) else {
            return;
        };

        let rect = rect.map(|rect| rect.as_device_rect(webview.device_pixels_per_page_pixel()));
        self.screenshot_taker
            .request_screenshot(webview_id, rect, callback);
        if self.partitioned && webview.hidden() {
            self.screenshot_taker
                .fail_requests(webview_id, ScreenshotCaptureError::CouldNotReadImage);
            return;
        }
        self.send_to_constellation(EmbedderToConstellationMessage::RequestScreenshotReadiness(
            webview_id,
        ));
    }

    pub(crate) fn notify_input_event_handled(
        &mut self,
        webview_id: WebViewId,
        input_event_id: InputEventId,
        result: InputEventResult,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            warn!("Handled input event for unknown webview: {webview_id}");
            return;
        };
        webview_renderer.notify_input_event_handled(&self.needs_repaint, input_event_id, result);
    }

    pub(crate) fn refresh_cursor(&self) {
        let Some((id, point)) = self.last_mouse_move_position else {
            return;
        };
        let Some(view) = self.webview_renderer(id) else {
            return;
        };
        let Some(hit_test_result) = view.hit_test(&self.webrender_api, point).into_iter().next()
        else {
            return;
        };

        if let Err(error) = self.embedder_to_constellation_sender.send(
            EmbedderToConstellationMessage::RefreshCursor(hit_test_result.pipeline_id),
        ) {
            warn!("Sending event to constellation failed ({:?}).", error);
        }
    }

    pub(crate) fn drain_parked_resources(&mut self, resources_ready: bool) {
        // 新帧与资源回执可以分开抵达。普通帧不能提前消耗缩容时的清理机会。
        if (self.is_parked() || (resources_ready && self.drain_on_release))
            && self.rendering_context.make_current().is_ok()
            && let Some(renderer) = self.webrender_renderer.as_mut()
        {
            self.drain_on_release = false;
            self.rendering_context.prepare_for_rendering();
            renderer.update();
            self.webrender_gl.flush();
        }
    }

    pub(crate) fn handle_new_webrender_frame_ready(&mut self, repaint_needed: bool) {
        // 即使旧帧无损伤或整组已停放，也不能依赖宿主再次调用 paint。
        if self.script_frame_queued &&
            self.pending_frames.get() == 0 &&
            (!repaint_needed || self.is_parked() || !self.paced)
        {
            self.submit_script_frame();
        }
        self.drain_parked_resources(false);
        if repaint_needed {
            self.refresh_cursor()
        }

        if repaint_needed ||
            (!self.independent_animation_clock() && self.animation_callbacks_running())
        {
            self.set_needs_repaint(RepaintReason::NewWebRenderFrame);
        }

        // If we received a new frame and a repaint isn't necessary, it may be that this
        // is the last frame that was pending. In that case, trigger a manual repaint so
        // that the screenshot can be taken at the end of the repaint procedure.
        if !repaint_needed {
            self.screenshot_taker
                .maybe_trigger_paint_for_screenshot(self);
        }
    }

    pub(crate) fn webviews_needing_repaint(&mut self) -> Vec<WebViewId> {
        if self.independent_animation_clock() && self.refresh_driver.tick_due() {
            // 无需绘制时也推进回调，不会为此产生一次读回。
            self.refresh_driver.clone().notify_will_paint(self);
        }
        if self.needs_repaint() {
            // 一个共享上下文只需通知可见页面。全部隐藏时保留原来的清屏通知。
            let notify_all = self.webview_renderers.len() == 1 ||
                self.webview_renderers.values().all(WebViewRenderer::hidden);
            self.webview_renderers
                .values()
                .filter(|renderer| notify_all || !renderer.hidden())
                .map(|webview_renderer| webview_renderer.id)
                .collect()
        } else {
            Vec::new()
        }
    }

    pub(crate) fn scroll_trees_memory_usage(
        &self,
        ops: &mut malloc_size_of::MallocSizeOfOps,
    ) -> usize {
        self.webview_renderers
            .values()
            .map(|renderer| renderer.scroll_trees_memory_usage(ops))
            .sum::<usize>()
    }
}

/// Send the scroll offsets of all active scroll nodes in the given scroll tree to WebRender.
fn append_scroll_offsets_for_scroll_tree(
    details: &crate::pipeline_details::PipelineDetails,
    transaction: &mut Transaction,
    include_zero: bool,
) {
    for &index in &details.scroll_nodes {
        let node = &details.scroll_tree.nodes[index];
        let (Some(offset), Some(external_id)) = (node.offset(), node.external_id()) else {
            continue;
        };
        // Skip scroll offsets that are zero, as they are the default.
        if !include_zero && offset == LayoutVector2D::zero() {
            continue;
        }
        transaction.set_scroll_offsets(
            external_id,
            vec![SampledScrollOffset {
                offset,
                generation: 0,
            }],
        );
    }
}

/// A struct that is reponsible for delaying frame requests until all new canvas images
/// for a particular "update the rendering" call in the `ScriptThread` have been
/// sent to WebRender.
///
/// These images may be updated in WebRender asynchronously in the canvas task. A frame
/// is then requested if:
///
///  - The renderer has received a GenerateFrame message from a `ScriptThread`.
///  - All pending image updates have finished and have been noted in the [`FrameDelayer`].
#[derive(Default)]
pub(crate) struct FrameDelayer {
    /// The latest [`Epoch`] of canvas images that have been sent to WebRender. Note
    /// that this only records the `Epoch`s for canvases and only ones that are involved
    /// in "update the rendering".
    image_epochs: FxHashMap<ImageKey, Epoch>,
    /// A map of all pending canvas images
    pending_canvas_images: FxHashMap<ImageKey, Epoch>,
    /// Whether or not we have a pending frame.
    pub(crate) pending_frame: bool,
    /// A list of pipelines that should be notified when we are no longer waiting for
    /// canvas images.
    waiting_pipelines: FxHashSet<PipelineId>,
}

impl FrameDelayer {
    pub(crate) fn delete_image(&mut self, image_key: ImageKey) {
        self.image_epochs.remove(&image_key);
        self.pending_canvas_images.remove(&image_key);
    }

    pub(crate) fn update_image(&mut self, image_key: ImageKey, epoch: Epoch) {
        self.image_epochs.insert(image_key, epoch);
        let Entry::Occupied(entry) = self.pending_canvas_images.entry(image_key) else {
            return;
        };
        if *entry.get() <= epoch {
            entry.remove();
        }
    }

    pub(crate) fn add_delay(
        &mut self,
        pipeline_id: PipelineId,
        canvas_epoch: Epoch,
        image_keys: Vec<ImageKey>,
    ) {
        for image_key in image_keys.into_iter() {
            // If we've already seen the necessary epoch for this image, do not
            // start waiting for it.
            if self
                .image_epochs
                .get(&image_key)
                .is_some_and(|epoch_seen| *epoch_seen >= canvas_epoch)
            {
                continue;
            }
            self.pending_canvas_images.insert(image_key, canvas_epoch);
        }
        self.waiting_pipelines.insert(pipeline_id);
    }

    /// Whether it is time to request WebRender to build a frame. This is true
    /// when there is a frame pending to generate and the `Painter` is not waiting on
    /// any pending canvas results.
    pub(crate) fn ready_to_generate_frame(&self) -> bool {
        self.pending_frame && self.pending_canvas_images.is_empty()
    }

    pub(crate) fn set_pending_frame(&mut self, value: bool) {
        self.pending_frame = value;
    }

    pub(crate) fn take_waiting_pipelines(&mut self) -> Vec<PipelineId> {
        self.waiting_pipelines.drain().collect()
    }
}

/// The paint status of a particular pipeline in a [`Painter`]. This is used to trigger metrics
/// in script (via the constellation) when display lists are received.
///
/// See <https://w3c.github.io/paint-timing/#first-contentful-paint>.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum PaintMetricState {
    /// The painter is still waiting to process a display list which triggers this metric.
    Waiting,
    /// The painter has processed the display list which will trigger this event, marked the Servo
    /// instance ready to paint, and is waiting for the given epoch to actually be rendered.
    /// Carries the paint timing info of the display list that triggered this metric.
    Seen(
        WebRenderEpoch,
        bool, /* first_reflow */
        PaintTimingInfo,
    ),
    /// The metric has been sent to the constellation and no more work needs to be done.
    Sent,
}

/// Hook implementation to boost webrender thread priority.
struct BoostWebRenderThread;

impl RenderBackendHooks for BoostWebRenderThread {
    fn init_thread(&self) {
        servo_base::threadboost::boost_thread(ThreadPriority::Elevated, BoostAffinity::Boost);
    }
}

impl SceneBuilderHooks for BoostWebRenderThread {
    fn register(&self) {
        servo_base::threadboost::boost_thread(ThreadPriority::Elevated, BoostAffinity::Boost);
    }

    fn pre_scene_build(&self) {}

    fn pre_scene_swap(&self) {}

    fn post_scene_swap(
        &self,
        _document_id: &Vec<DocumentId>,
        _info: webrender::PipelineInfo,
        _schedule_frame: bool,
    ) {
    }

    fn post_resource_update(&self, _document_ids: &Vec<DocumentId>) {}

    fn post_empty_scene_build(&self) {}

    fn poke(&self) {}

    fn deregister(&self) {}
}
