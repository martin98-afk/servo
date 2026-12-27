/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, OnceCell};
use std::cmp::min;
use std::collections::hash_map::Entry::{Occupied, Vacant};
use std::collections::{HashMap, VecDeque};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::{mem, thread_local};

use embedder_traits::resources::ResourceBytes;
use imsz::imsz_from_reader;
use log::{debug, error, warn};
use malloc_size_of::{MallocConditionalSizeOf, MallocSizeOf as MallocSizeOfTrait, MallocSizeOfOps};
use malloc_size_of_derive::MallocSizeOf;
use mime::Mime;
use net_traits::image_cache::{
    FontResolver, Image, ImageCache, ImageCacheFactory, ImageCacheResponseCallback,
    ImageCacheResponseMessage, ImageCacheResult, ImageLoadListener, ImageOrMetadataAvailable,
    ImageResponse, PendingImageId, RasterizationCompleteResponse, RasterizationResult, VectorImage,
};
use net_traits::request::CorsSettings;
use net_traits::{FetchResponseMsg, Metadata, NetworkError};
use paint_api::{CrossProcessPaintApi, ImageUpdate, SerializableImageData};
use parking_lot::Mutex;
use pixels::{
    CorsStatus, DecodedRasterImage, ImageCodec, ImageFrame, ImageMetadata, PixelFormat,
    RasterImage, load_from_memory,
};
use profile_traits::mem::{Report, ReportKind};
use profile_traits::path;
use resvg::{tiny_skia, usvg};
use rustc_hash::{FxHashMap, FxHashSet};
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::id::{PipelineId, WebViewId};
use servo_base::threadpool::ThreadPool;
use servo_url::{ImmutableOrigin, ServoUrl};
use uuid::Uuid;
use webrender_api::ImageKey as WebRenderImageKey;
use webrender_api::units::DeviceIntSize;

use crate::image_cache::KeyCacheState::PipelineClosed;
use crate::svg_image::{RetainedLayer, SvgProgram, Viewport, render_frame};

const MAX_SVG_DEPTH: u32 = 500;

thread_local! {
    pub static SUPPRESS_ABORT_IN_PANIC_HOOK: Cell<bool> = const { Cell::new(false) };
}

/// Returns `true` if embedder's custom panic hook handler should *not* treat the panic
/// as a fatal error that requires termination of the engine.
///
/// This is needed to catch and silence panics in `resvg` crate. `servoshell
/// registers a custom panic hook that aborts the process in `hard_fail` mode
/// even when using `catch_unwind`.
pub fn should_panic_hook_suppress_termination() -> bool {
    SUPPRESS_ABORT_IN_PANIC_HOOK.get()
}

// We bake in rippy.png as a fallback, in case the embedder does not provide a broken
// image icon resource. This version is 229 bytes, so don't exchange it against
// something of higher resolution.
const FALLBACK_RIPPY: &[u8] = include_bytes!("resources/rippy.png");

/// The current SVG stack relies on `resvg` to provide the natural dimensions of
/// the SVG, which it automatically infers from the width/height/viewBox properties
/// of the SVG. Since these can be arbitrarily large, this can cause us to allocate
/// a pixmap with very large dimensions leading to the process being killed due to
/// memory exhaustion. For example, the `/css/css-transforms/perspective-svg-001.html`
/// test uses very large values for viewBox. Hence, we just clamp the maximum
/// width/height of the pixmap allocated for rasterization.
const MAX_SVG_PIXMAP_DIMENSION: u32 = 5000;

//
// TODO(gw): Remaining work on image cache:
//     * Make use of the prefetch support in various parts of the code.
//     * Profile time in GetImageIfAvailable - might be worth caching these
//       results per paint / layout.
//
// MAYBE(Yoric):
//     * For faster lookups, it might be useful to store the LoadKey in the
//       DOM once we have performed a first load.

// ======================================================================
// Helper functions.
// ======================================================================

fn build_usvg_resolvers<'a>(font_resolver: &'a dyn FontResolver) -> usvg::Resolvers<'a> {
    usvg::Resolvers {
        image_href: usvg::ImageHrefResolver {
            resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
            resolve_string: Box::new(move |_: &str, _: &usvg::Options, _: &usvg::Resolvers| {
                // Do not try to load `href` in <image> as local file path.
                None
            }),
        },
        font: font_resolver,
    }
}

fn parse_svg_document_in_memory(
    bytes: &[u8],
    usvg_options: &usvg::Options,
    resolvers: &usvg::Resolvers,
) -> Result<usvg::Tree, &'static str> {
    usvg::Tree::from_data(bytes, usvg_options, resolvers)
        .inspect_err(|error| {
            warn!("Error when parsing SVG data: {error}");
        })
        .map_err(|_| "Not a valid SVG document")
}

// 同一元素的 CSS 或脚本更新会替换整个 SVG 快照，声明式动画仍使用原来的文档时间。
#[derive(Clone, Copy, MallocSizeOf)]
struct InlineClock {
    generation: u64,
    start: f64,
}

fn decode_svg_frame(
    bytes: &[u8],
    cors: CorsStatus,
    usvg_options: &usvg::Options,
    font_resolver: &dyn FontResolver,
    sample: Option<(InlineClock, f64)>,
) -> Option<RasterOrVectorImage> {
    let start_time = sample.map(|(clock, _)| clock.start);
    let elapsed = sample.map_or(0.0, |(clock, now)| (now - clock.start).max(0.0));
    let resolvers = build_usvg_resolvers(font_resolver);
    let mut viewport = Viewport::default();
    let program = SvgProgram::compile(bytes, &mut viewport);
    let initial = program.as_ref().map(|program| program.sample(elapsed));
    let parsed = initial
        .as_ref()
        .and_then(|xml| usvg::Tree::from_str(xml, usvg_options, &resolvers).ok());
    let animation = program
        .filter(|p| parsed.is_some() && p.end_time() > 0.0)
        .map(Arc::new);
    parsed
        .or_else(|| parse_svg_document_in_memory(bytes, usvg_options, &resolvers).ok())
        .map(|svg_tree| {
            RasterOrVectorImage::Vector(VectorImageData {
                svg_tree: Arc::new(svg_tree),
                viewport,
                animation,
                start_time,
                cors_status: cors,
            })
        })
}

fn decode_bytes_sync(
    image_decoder: &dyn ImageCodec,
    key: LoadKey,
    bytes: &[u8],
    cors: CorsStatus,
    content_type: Option<Mime>,
    usvg_options: Arc<usvg::Options>,
    font_resolver: Arc<dyn FontResolver>,
) -> DecoderMsg {
    let is_svg_document = content_type.is_some_and(|content_type| {
        (
            content_type.type_(),
            content_type.subtype(),
            content_type.suffix(),
        ) == (mime::IMAGE, mime::SVG, Some(mime::XML))
    });

    let image = if is_svg_document {
        decode_svg_frame(bytes, cors, &usvg_options, font_resolver.as_ref(), None)
    } else {
        load_from_memory(image_decoder, bytes, cors).map(RasterOrVectorImage::Raster)
    };

    DecoderMsg { key, image }
}

fn set_webrender_image_key(
    paint_api: &CrossProcessPaintApi,
    image: &mut RasterImage,
    image_key: WebRenderImageKey,
) {
    if image.id.is_some() {
        return;
    }

    let (descriptor, ipc_shared_memory, should_be_cached) =
        image.webrender_image_descriptor_and_data_for_frame(0);
    let data = SerializableImageData::Raw(ipc_shared_memory);

    paint_api.add_image(image_key, descriptor, data, should_be_cached);
    image.id = Some(image_key);
}

// ======================================================================
// Aux structs and enums.
// ======================================================================

/// <https://html.spec.whatwg.org/multipage/#list-of-available-images>
type ImageKey = (ServoUrl, ImmutableOrigin, Option<CorsSettings>);

// Represents all the currently pending loads/decodings. For
// performance reasons, loads are indexed by a dedicated load key.
#[derive(Default, MallocSizeOf)]
struct AllPendingLoads {
    // The loads, indexed by a load key. Used during most operations,
    // for performance reasons.
    loads: FxHashMap<LoadKey, PendingLoad>,

    // Get a load key from its url and requesting origin. Used ony when starting and
    // finishing a load or when adding a new listener.
    url_to_load_key: HashMap<ImageKey, LoadKey>,

    // A counter used to generate instances of LoadKey
    keygen: LoadKeyGenerator,
}

impl AllPendingLoads {
    fn new() -> AllPendingLoads {
        AllPendingLoads {
            loads: FxHashMap::default(),
            url_to_load_key: HashMap::default(),
            keygen: LoadKeyGenerator::new(),
        }
    }

    // get a PendingLoad from its LoadKey.
    fn get_by_key_mut(&mut self, key: &LoadKey) -> Option<&mut PendingLoad> {
        self.loads.get_mut(key)
    }

    fn remove(&mut self, key: &LoadKey) -> Option<PendingLoad> {
        self.loads.remove(key).inspect(|pending_load| {
            self.url_to_load_key
                .remove(&(
                    pending_load.url.clone(),
                    pending_load.load_origin.clone(),
                    pending_load.cors_setting,
                ))
                .unwrap();
        })
    }

    fn get_cached(
        &mut self,
        url: ServoUrl,
        origin: &ImmutableOrigin,
        cors_status: Option<CorsSettings>,
    ) -> CacheResult<'_> {
        match self
            .url_to_load_key
            .entry((url.clone(), origin.clone(), cors_status))
        {
            Occupied(url_entry) => {
                let load_key = url_entry.get();
                CacheResult::Hit(*load_key, self.loads.get_mut(load_key).unwrap())
            },
            Vacant(url_entry) => {
                let load_key = self.keygen.next();
                url_entry.insert(load_key);

                let pending_load = PendingLoad::new(url, origin.clone(), cors_status);
                match self.loads.entry(load_key) {
                    Occupied(_) => unreachable!(),
                    Vacant(load_entry) => {
                        let mut_load = load_entry.insert(pending_load);
                        CacheResult::Miss(Some((load_key, mut_load)))
                    },
                }
            },
        }
    }
}

/// Result of accessing a cache.
enum CacheResult<'a> {
    /// The value was in the cache.
    Hit(LoadKey, &'a mut PendingLoad),
    /// The value was not in the cache and needed to be regenerated.
    Miss(Option<(LoadKey, &'a mut PendingLoad)>),
}

/// Represents an image that has completed loading.
/// Images that fail to load (due to network or decode
/// failure) are still stored here, so that they aren't
/// fetched again.
#[derive(MallocSizeOf)]
struct CompletedLoad {
    image_response: ImageResponse,
    id: PendingImageId,
}

impl CompletedLoad {
    fn new(image_response: ImageResponse, id: PendingImageId) -> CompletedLoad {
        CompletedLoad { image_response, id }
    }
}

#[derive(Clone, MallocSizeOf)]
struct VectorImageData {
    #[conditional_malloc_size_of]
    svg_tree: Arc<usvg::Tree>,
    viewport: Viewport,
    #[conditional_malloc_size_of]
    animation: Option<Arc<SvgProgram>>,
    start_time: Option<f64>,
    cors_status: CorsStatus,
}

impl std::fmt::Debug for VectorImageData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VectorImageData").finish()
    }
}

enum RasterOrVectorImage {
    Raster(RasterImage),
    Vector(VectorImageData),
}

/// Message that the decoder worker threads send to the image cache.
struct DecoderMsg {
    key: LoadKey,
    image: Option<RasterOrVectorImage>,
}

#[derive(MallocSizeOf)]
enum ImageBytes {
    InProgress(Vec<u8>),
    Complete(#[conditional_malloc_size_of] Arc<Vec<u8>>),
}

impl ImageBytes {
    fn extend_from_slice(&mut self, data: &[u8]) {
        match *self {
            ImageBytes::InProgress(ref mut bytes) => bytes.extend_from_slice(data),
            ImageBytes::Complete(_) => panic!("attempted modification of complete image bytes"),
        }
    }

    fn mark_complete(&mut self) -> Arc<Vec<u8>> {
        let mut bytes = {
            let own_bytes = match *self {
                ImageBytes::InProgress(ref mut bytes) => bytes,
                ImageBytes::Complete(_) => panic!("attempted modification of complete image bytes"),
            };
            mem::take(own_bytes)
        };
        bytes.shrink_to_fit();
        let bytes = Arc::new(bytes);
        *self = ImageBytes::Complete(bytes.clone());
        bytes
    }

    fn as_slice(&self) -> &[u8] {
        match *self {
            ImageBytes::InProgress(ref bytes) => bytes,
            ImageBytes::Complete(ref bytes) => bytes,
        }
    }

    fn set_capacity(&mut self, size: usize) {
        match self {
            ImageBytes::InProgress(items) => items.reserve(size.saturating_sub(items.len())),
            ImageBytes::Complete(_) => error!("Want to set capacity on already completed image."),
        }
    }
}

// A key used to communicate during loading.
type LoadKey = PendingImageId;

#[derive(Default, MallocSizeOf)]
struct LoadKeyGenerator {
    counter: u64,
}

impl LoadKeyGenerator {
    fn new() -> LoadKeyGenerator {
        LoadKeyGenerator { counter: 0 }
    }
    fn next(&mut self) -> PendingImageId {
        self.counter += 1;
        PendingImageId(self.counter)
    }
}

#[derive(Debug)]
enum LoadResult {
    LoadedRasterImage(RasterImage),
    LoadedVectorImage(VectorImageData),
    FailedToLoadOrDecode,
}

/// Represents an image that is either being loaded
/// by the resource thread, or decoded by a worker thread.
#[derive(MallocSizeOf)]
struct PendingLoad {
    /// 仅由内联 SVG 的预解码路径设置。节点移除时必须能取消尚未完成的任务。
    inline_svg: bool,
    /// The bytes loaded so far. Reset to an empty vector once loading
    /// is complete and the buffer has been transmitted to the decoder.
    bytes: ImageBytes,

    /// Image metadata, if available.
    metadata: Option<ImageMetadata>,

    /// The length of `bytes` when metadata parsing was last attempted. Used to avoid
    /// re-parsing the metadata for every chunk of the response.
    metadata_attempt_len: usize,

    /// Once loading is complete, the result of the operation.
    result: Option<Result<(), NetworkError>>,

    /// The time when the response finished loading.
    response_end: Option<CrossProcessInstant>,

    /// The listeners that are waiting for this response to complete.
    listeners: Vec<ImageLoadListener>,

    /// The url being loaded. Do not forget that this may be several Mb
    /// if we are loading a data: url.
    url: ServoUrl,

    /// The origin that requested this load.
    load_origin: ImmutableOrigin,

    /// The CORS attribute setting for the requesting
    cors_setting: Option<CorsSettings>,

    /// The CORS status of this image response.
    cors_status: CorsStatus,

    /// The URL of the final response that contains a body.
    final_url: Option<ServoUrl>,

    /// The MIME type from the `Content-type` header of the HTTP response, if any.
    content_type: Option<Mime>,
}

impl PendingLoad {
    fn new(
        url: ServoUrl,
        load_origin: ImmutableOrigin,
        cors_setting: Option<CorsSettings>,
    ) -> PendingLoad {
        PendingLoad {
            inline_svg: false,
            bytes: ImageBytes::InProgress(vec![]),
            metadata: None,
            metadata_attempt_len: 0,
            result: None,
            response_end: None,
            listeners: vec![],
            url,
            load_origin,
            final_url: None,
            cors_setting,
            cors_status: CorsStatus::Unsafe,
            content_type: None,
        }
    }

    /// Try to parse the image metadata from the bytes loaded so far and notify all listeners
    /// if it is now available. Does nothing if the metadata is already known.
    fn try_parse_metadata(&mut self) {
        if self.metadata.is_some() {
            return;
        }

        let mut reader = std::io::Cursor::new(self.bytes.as_slice());
        let Ok(info) = imsz_from_reader(&mut reader) else {
            return;
        };

        let img_metadata = ImageMetadata {
            width: info.width as u32,
            height: info.height as u32,
        };
        for listener in &self.listeners {
            listener.respond(ImageResponse::MetadataLoaded(img_metadata));
        }
        self.metadata = Some(img_metadata);
    }

    fn add_listener(&mut self, listener: ImageLoadListener) {
        self.listeners.push(listener);
    }
}

#[derive(Default, MallocSizeOf)]
struct RasterizationTask {
    #[ignore_malloc_size_of = "Fn is difficult to measure"]
    listeners: Vec<(PipelineId, ImageCacheResponseCallback)>,
    result: Option<RasterImage>,
    inline: bool,
    sampling: bool,
    finished: bool,
}

/// Used for storing images that do not have a `WebRenderImageKey` yet.
#[derive(Debug, MallocSizeOf)]
enum PendingKey {
    RasterImage((LoadKey, RasterImage)),
    Svg((LoadKey, RasterImage, DeviceIntSize)),
}

/// The state of the `WebRenderImageKey`` cache
#[derive(Debug, Default, MallocSizeOf)]
enum KeyCacheState {
    /// We already requested a batch of keys.
    PendingBatch,
    /// We have some keys in the cache.
    Ready(Vec<WebRenderImageKey>),
    /// Currently filling images from the KeyCache. No new keys will be requested.
    Processing,
    /// We will not process any images anymore because the pipeline is shut down.
    #[default]
    PipelineClosed,
}

impl KeyCacheState {
    fn size(&self) -> usize {
        match self {
            KeyCacheState::PendingBatch |
            KeyCacheState::Processing |
            KeyCacheState::PipelineClosed => 0,
            KeyCacheState::Ready(items) => items.len(),
        }
    }
}

/// As getting new keys takes a round trip over the constellation, we keep a small cache of them.
/// Additionally, this cache will store image resources that do not have a key yet because those
/// are needed to complete the load.
#[derive(Default, MallocSizeOf)]
struct KeyCache {
    /// A cache of `WebRenderImageKey`.
    cache: KeyCacheState,
    /// These images are loaded but have no key assigned to yet.
    images_pending_keys: VecDeque<PendingKey>,
}

impl KeyCache {
    fn new() -> Self {
        KeyCache {
            cache: KeyCacheState::Ready(Vec::new()),
            images_pending_keys: VecDeque::new(),
        }
    }
}

#[derive(Debug, Default, MallocSizeOf)]
/// A structure that stores if a current SVG element with a PendingImageId and a DeviceIntSize is already being rasterized.
struct SvgRasterizationTaskStore(FxHashSet<(PendingImageId, DeviceIntSize)>);

impl SvgRasterizationTaskStore {
    /// Returns true if it is already being rasterized, otherwise false and sets it.
    fn is_or_set_being_rasterized(
        &mut self,
        pending_image_id: PendingImageId,
        size: DeviceIntSize,
    ) -> bool {
        !self.0.insert((pending_image_id, size))
    }

    /// Removes the task
    fn remove_being_rasterized(&mut self, pending_image_id: PendingImageId, size: DeviceIntSize) {
        self.0.remove(&(pending_image_id, size));
    }

    fn remove_all_for_id(&mut self, pending_image_id: PendingImageId) {
        self.0.retain(|(id, _size)| *id != pending_image_id);
    }
}

#[derive(MallocSizeOf)]
struct CachedSvgLayer {
    owner: Uuid,
    layer: RetainedLayer,
}

/// ## Image cache implementation.
#[derive(MallocSizeOf)]
struct ImageCacheStore {
    /// Images that are loading over network, or decoding.
    pending_loads: AllPendingLoads,

    /// Images that have finished loading (successful or not)
    completed_loads: HashMap<ImageKey, CompletedLoad>,

    /// Vector (e.g. SVG) images that have been sucessfully loaded and parsed
    /// but are yet to be rasterized. Since the same SVG data can be used for
    /// rasterizing at different sizes, we use this hasmap to share the data.
    vector_images: FxHashMap<PendingImageId, VectorImageData>,
    active_svg: Vec<(PendingImageId, DeviceIntSize)>,
    /// 仅保留当前显示列表中仍在使用的字形蒙版。
    text_masks: FxHashMap<u64, WebRenderImageKey>,

    /// Vector images for which rasterization at a particular size has started
    /// or completed. If completed, the `result` member of `RasterizationTask`
    /// contains the rasterized image.
    rasterized_vector_images: FxHashMap<(PendingImageId, DeviceIntSize), RasterizationTask>,

    /// Maps a pending image id to a set of sizes for which that image was requested
    svg_rasterization_task_store: SvgRasterizationTaskStore,

    /// Last successfully rasterized image for each inline SVG element. It is kept alive
    /// while a mutation is reserialized and rasterized, so painting never drops the SVG.
    svg_fallback_images: FxHashMap<Uuid, RasterImage>,
    svg_layer: Option<CachedSvgLayer>,
    svg_clocks: FxHashMap<Uuid, InlineClock>,
    svg_time: Option<f64>,

    /// The [`RasterImage`] used for the broken image icon, initialized lazily, only when necessary.
    #[conditional_malloc_size_of]
    broken_image_icon_image: OnceCell<Option<Arc<RasterImage>>>,

    /// Cross-process `Paint` API instance.
    paint_api: CrossProcessPaintApi,

    /// The [`WebView`] of the `Webview` associated with this [`ImageCache`].
    webview_id: WebViewId,

    /// The [`PipelineId`] of the `Pipeline` associated with this [`ImageCache`].
    pipeline_id: PipelineId,

    /// Main struct to handle the cache of `WebRenderImageKey` and
    /// images that do not have a key yet.
    key_cache: KeyCache,
}

impl ImageCacheStore {
    #[cfg(feature = "test-util")]
    fn number_of_rasterize_tasks(&self) -> usize {
        self.svg_rasterization_task_store.0.len()
    }

    /// Finishes loading the image by setting the WebRenderImageKey and calling `compete_load` or `complete_load_svg`.
    fn set_key_and_finish_load(&mut self, pending_image: PendingKey, image_key: WebRenderImageKey) {
        match pending_image {
            PendingKey::RasterImage((pending_id, mut raster_image)) => {
                // We can have concurrent sync and async loads for the same image, so if it's
                // not pending anymore we early return since the async result will be ignored in that case.
                if self.pending_loads.get_by_key_mut(&pending_id).is_none() {
                    return;
                }
                set_webrender_image_key(&self.paint_api, &mut raster_image, image_key);
                self.complete_load(pending_id, LoadResult::LoadedRasterImage(raster_image));
            },
            PendingKey::Svg((pending_id, mut raster_image, requested_size)) => {
                // We can have concurrent sync and async loads for the same image, so if it's
                // not pending anymore we early return since the async result will be ignored in that case.
                if !self
                    .rasterized_vector_images
                    .contains_key(&(pending_id, requested_size))
                {
                    return;
                }
                set_webrender_image_key(&self.paint_api, &mut raster_image, image_key);
                self.svg_rasterization_task_store
                    .remove_being_rasterized(pending_id, requested_size);
                self.complete_load_svg(raster_image, pending_id, requested_size);
            },
        }
    }

    /// If a key is available the image will be immediately loaded, otherwise it will load then the next batch of
    /// keys is received. Only call this if the image does not have a `LoadKey` yet.
    fn load_image_with_keycache(&mut self, pending_image: PendingKey) {
        // 已淘汰的任务不再占用待分配队列或 WebRender 图像键。
        if let PendingKey::Svg((id, _, size)) = &pending_image &&
            !self.rasterized_vector_images.contains_key(&(*id, *size))
        {
            return;
        }
        match self.key_cache.cache {
            KeyCacheState::PendingBatch | KeyCacheState::Processing => {
                self.key_cache.images_pending_keys.push_back(pending_image);
            },
            KeyCacheState::Ready(ref mut cache) => match cache.pop() {
                Some(image_key) => {
                    self.set_key_and_finish_load(pending_image, image_key);
                },
                None => {
                    self.key_cache.images_pending_keys.push_back(pending_image);
                    self.fetch_more_image_keys();
                },
            },
            KeyCacheState::PipelineClosed => {},
        }
    }

    fn fetch_more_image_keys(&mut self) {
        self.key_cache.cache = KeyCacheState::PendingBatch;
        self.paint_api
            .generate_image_key_async(self.webview_id, self.pipeline_id);
    }

    /// Insert received keys into the cache and complete the loading of images.
    fn insert_keys_and_load_images(&mut self, image_keys: Vec<WebRenderImageKey>) {
        match &mut self.key_cache.cache {
            KeyCacheState::Processing => {
                // We can set this now to ready as we have the exclusive write access.
                self.key_cache.cache = KeyCacheState::Ready(image_keys);
                let len = min(
                    self.key_cache.cache.size(),
                    self.key_cache.images_pending_keys.len(),
                );
                let images = self
                    .key_cache
                    .images_pending_keys
                    .drain(0..len)
                    .collect::<Vec<PendingKey>>();
                for key in images {
                    self.load_image_with_keycache(key);
                }
                // It is important to fetch new image keys as we might have missed previous returns.
                if !self.key_cache.images_pending_keys.is_empty() {
                    self.paint_api
                        .generate_image_key_async(self.webview_id, self.pipeline_id);
                    self.key_cache.cache = KeyCacheState::PendingBatch
                }
            },
            KeyCacheState::PendingBatch | KeyCacheState::Ready(_) => {
                unreachable!("A batch was received while we didn't request one")
            },
            PipelineClosed => {},
        }
    }

    /// Complete the loading the of the rasterized svg image. This needs the `RasterImage` to
    /// already have a `WebRenderImageKey`.
    fn complete_load_svg(
        &mut self,
        rasterized_image: RasterImage,
        pending_image_id: PendingImageId,
        requested_size: DeviceIntSize,
    ) {
        let listeners = {
            self.rasterized_vector_images
                .get_mut(&(pending_image_id, requested_size))
                .map(|task| {
                    task.result = Some(rasterized_image);
                    std::mem::take(&mut task.listeners)
                })
                .unwrap_or_default()
        };

        for (pipeline_id, callback) in listeners {
            callback(ImageCacheResponseMessage::VectorImageRasterizationComplete(
                RasterizationCompleteResponse {
                    pipeline_id,
                    image_id: pending_image_id,
                    requested_size,
                },
            ));
        }
    }

    /// The rest of complete load. This requires that images have a valid `WebRenderImageKey`.
    fn complete_load(&mut self, key: LoadKey, load_result: LoadResult) {
        debug!("Completed decoding for {:?}", load_result);
        let pending_load = match self.pending_loads.remove(&key) {
            Some(load) => load,
            None => return,
        };
        let url = pending_load.final_url;
        let image_response = match load_result {
            LoadResult::LoadedRasterImage(mut raster_image) => {
                assert!(raster_image.id.is_some());
                raster_image.load_time = pending_load.response_end;
                ImageResponse::Loaded(Image::Raster(Arc::new(raster_image)), url.unwrap())
            },
            LoadResult::LoadedVectorImage(vector_image) => {
                self.vector_images.insert(key, vector_image.clone());
                let natural_dimensions = vector_image.svg_tree.size().to_int_size();
                let metadata = ImageMetadata {
                    width: natural_dimensions.width(),
                    height: natural_dimensions.height(),
                };

                let vector_image = VectorImage {
                    id: key,
                    svg_id: None,
                    metadata,
                    cors_status: vector_image.cors_status,
                    load_time: pending_load.response_end,
                };
                ImageResponse::Loaded(Image::Vector(vector_image), url.unwrap())
            },
            LoadResult::FailedToLoadOrDecode => ImageResponse::FailedToLoadOrDecode,
        };

        let completed_load = CompletedLoad::new(image_response.clone(), key);
        self.completed_loads.insert(
            (
                pending_load.url,
                pending_load.load_origin,
                pending_load.cors_setting,
            ),
            completed_load,
        );

        for listener in pending_load.listeners {
            listener.respond(image_response.clone());
        }
    }

    fn remove_loaded_image(
        &mut self,
        url: &ServoUrl,
        origin: &ImmutableOrigin,
        cors_setting: &Option<CorsSettings>,
    ) {
        let Some(loaded_image) =
            self.completed_loads
                .remove(&(url.clone(), origin.clone(), *cors_setting))
        else {
            return;
        };
        match loaded_image.image_response {
            ImageResponse::Loaded(Image::Raster(image), _) => self.delete_raster_image(&image),
            ImageResponse::Loaded(Image::Vector(image), _) => {
                // 首次栅格化前还没有 SVG UUID 映射，需要按解码 ID 释放图形树。
                self.vector_images.remove(&image.id);
            },
            ImageResponse::FailedToLoadOrDecode | ImageResponse::MetadataLoaded(_) => {},
        }
    }

    /// Return a completed image if it exists, or None if there is no complete load
    /// or the complete load is not fully decoded or is unavailable.
    fn get_completed_image_if_available(
        &self,
        url: ServoUrl,
        origin: ImmutableOrigin,
        cors_setting: Option<CorsSettings>,
    ) -> Option<Result<(Image, ServoUrl), ()>> {
        self.completed_loads
            .get(&(url, origin, cors_setting))
            .map(|completed_load| match &completed_load.image_response {
                ImageResponse::Loaded(image, url) => Ok((image.clone(), url.clone())),
                ImageResponse::FailedToLoadOrDecode | ImageResponse::MetadataLoaded(_) => Err(()),
            })
    }

    /// Handle a message from one of the decoder worker threads or from a sync
    /// decoding operation.
    fn handle_decoder(&mut self, msg: DecoderMsg) {
        let image = match msg.image {
            None => LoadResult::FailedToLoadOrDecode,
            Some(RasterOrVectorImage::Raster(raster_image)) => {
                self.load_image_with_keycache(PendingKey::RasterImage((msg.key, raster_image)));
                return;
            },
            Some(RasterOrVectorImage::Vector(vector_image_data)) => {
                LoadResult::LoadedVectorImage(vector_image_data)
            },
        };
        self.complete_load(msg.key, image);
    }
}

pub struct ImageCacheFactoryImpl {
    /// The data to use for the broken image icon used when images cannot load.
    broken_image_icon_data: Arc<ResourceBytes>,
    /// Thread pool for image decoding
    thread_pool: Arc<ThreadPool>,
    /// The image codec to use for image caches created with this factory.
    image_decoder: Arc<dyn ImageCodec>,
}

impl ImageCacheFactoryImpl {
    pub fn new(image_decoder: Arc<dyn ImageCodec>, broken_image_icon_data: ResourceBytes) -> Self {
        debug!("Creating new ImageCacheFactoryImpl");

        Self {
            broken_image_icon_data: Arc::new(broken_image_icon_data),
            thread_pool: ThreadPool::global(),
            image_decoder,
        }
    }

    pub fn codec(&self) -> Arc<dyn ImageCodec> {
        self.image_decoder.clone()
    }
}

impl ImageCacheFactory for ImageCacheFactoryImpl {
    fn create(
        &self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        paint_api: &CrossProcessPaintApi,
        font_resolver: Arc<dyn FontResolver>,
    ) -> Arc<dyn ImageCache> {
        let opt = usvg::Options {
            max_depth: MAX_SVG_DEPTH,
            ..usvg::Options::default()
        };

        Arc::new(ImageCacheImpl {
            store: Arc::new(Mutex::new(ImageCacheStore {
                pending_loads: AllPendingLoads::new(),
                completed_loads: HashMap::new(),
                vector_images: FxHashMap::default(),
                active_svg: Vec::new(),
                text_masks: FxHashMap::default(),
                rasterized_vector_images: FxHashMap::default(),
                broken_image_icon_image: OnceCell::new(),
                paint_api: paint_api.clone(),
                pipeline_id,
                webview_id,
                key_cache: KeyCache::new(),
                svg_rasterization_task_store: SvgRasterizationTaskStore::default(),
                svg_fallback_images: FxHashMap::default(),
                svg_layer: None,
                svg_clocks: FxHashMap::default(),
                svg_time: None,
            })),
            svg_id_image_id_map: Arc::new(Mutex::new(FxHashMap::default())),
            broken_image_icon_data: self.broken_image_icon_data.clone(),
            thread_pool: self.thread_pool.clone(),
            usvg_options: Arc::new(opt),
            usvg_font_resolver: font_resolver,
            image_codec: self.image_decoder.clone(),
        })
    }
}

#[derive(Clone)]
pub struct ImageCacheImpl {
    /// Per-[`ImageCache`] data.
    store: Arc<Mutex<ImageCacheStore>>,
    /// Maps an SVGElement uuid to a pending image id in the store
    svg_id_image_id_map: Arc<Mutex<FxHashMap<Uuid, PendingImageId>>>,
    /// The data to use for the broken image icon used when images cannot load.
    broken_image_icon_data: Arc<ResourceBytes>,
    /// Thread pool for image decoding. This is shared with other [`ImageCache`]s in the
    /// same process.
    thread_pool: Arc<ThreadPool>,
    /// The options for usvg. Contains a fontdb::Database and fontresolver.
    usvg_options: Arc<usvg::Options>,
    /// A font resolve used for resolving fonts when rasterizing SVGs.
    ///
    /// This is only used inside `usvg::Options` but is here so we can measure it.
    usvg_font_resolver: Arc<dyn FontResolver>,
    /// The [`ImageCodec`] instance we will use to decode and encode images.
    image_codec: Arc<dyn ImageCodec>,
}

impl ImageCache for ImageCacheImpl {
    fn prepare_inline_svg(
        &self,
        svg_id: Uuid,
        url: ServoUrl,
        origin: &ImmutableOrigin,
        xml: Vec<u8>,
    ) {
        // 仅复用已有帧的像素尺寸。初次绘制、外部 SVG 及真正的网络请求沿用原路径。
        let (key, size, sample) = {
            let mut store = self.store.lock();
            let Some(frame) = store.svg_fallback_images.get(&svg_id) else {
                return;
            };
            let size =
                DeviceIntSize::new(frame.metadata.width as i32, frame.metadata.height as i32);
            if store
                .completed_loads
                .contains_key(&(url.clone(), origin.clone(), None))
            {
                return;
            }
            let CacheResult::Miss(Some((key, load))) =
                store.pending_loads.get_cached(url.clone(), origin, None)
            else {
                return;
            };
            load.inline_svg = true;
            // 快照地址的片段由 SVGSVGElement 写成 UUID-点击序号。同一点击序号
            // 保留起点，再次点击必须重新触发动画，不能沿用已经结束的时间。
            let generation = url
                .fragment()
                .and_then(|s| s.rsplit_once('-'))
                .and_then(|(_, n)| n.parse::<u64>().ok())
                .unwrap_or(0);
            load.final_url = Some(url);
            let sample = store.svg_time.map(|now| {
                let fresh = InlineClock {
                    generation,
                    start: now,
                };
                let clock = store.svg_clocks.entry(svg_id).or_insert(fresh);
                if clock.generation != generation {
                    *clock = fresh;
                }
                (*clock, now)
            });
            (key, size, sample)
        };

        // 快照已经是 XML，无需等下一轮布局再走 data: 获取、解码和第三轮尺寸查询。
        // 布局仍按真实尺寸查缓存，缩放时会另发正确尺寸的请求。
        let cache = self.clone();
        self.thread_pool.spawn(move || {
            let image = decode_svg_frame(
                &xml,
                CorsStatus::Unsafe,
                &cache.usvg_options,
                cache.usvg_font_resolver.as_ref(),
                sample,
            );
            let msg = DecoderMsg { key, image };
            let mut store = cache.store.lock();
            store.handle_decoder(msg);
            if store.vector_images.contains_key(&key) {
                drop(store);
                cache.rasterize_vector_image(key, size, Some(svg_id));
            }
        });
    }

    fn layout_mask(
        &self,
        id: u64,
        size: DeviceIntSize,
        rasterize: &mut dyn FnMut() -> Option<Vec<u8>>,
    ) -> Option<WebRenderImageKey> {
        if let Some(key) = self.store.lock().text_masks.get(&id) {
            return Some(*key);
        }
        let bytes = rasterize()?;
        let width = u32::try_from(size.width).ok()?;
        let height = u32::try_from(size.height).ok()?;
        if bytes.len() != width.checked_mul(height)?.checked_mul(4)? as usize {
            return None;
        }
        let mut image = RasterImage {
            metadata: ImageMetadata { width, height },
            format: PixelFormat::RGBA8,
            frames: vec![ImageFrame {
                delay: None,
                byte_range: 0..bytes.len(),
                width,
                height,
            }],
            bytes: Arc::new(bytes),
            id: None,
            cors_status: CorsStatus::Unsafe,
            load_time: None,
            is_opaque: false,
            loop_count: None,
        };
        let key = self.get_image_key()?;
        let mut store = self.store.lock();
        if let Some(existing) = store.text_masks.get(&id) {
            return Some(*existing);
        }
        set_webrender_image_key(&store.paint_api, &mut image, key);
        store.text_masks.insert(id, key);
        Some(key)
    }

    fn set_displayed_images(&self, keys: &[WebRenderImageKey], now: f64) {
        let mut store = self.store.lock();
        store.svg_time = Some(now);
        if !store.text_masks.is_empty() {
            let displayed: FxHashSet<_> = keys.iter().copied().collect();
            let paint_api = store.paint_api.clone();
            store.text_masks.retain(|_, key| {
                if displayed.contains(key) {
                    return true;
                }
                paint_api.delete_image(*key);
                false
            });
        }
        let ImageCacheStore {
            active_svg,
            vector_images,
            rasterized_vector_images,
            ..
        } = &mut *store;
        active_svg.clear();
        if rasterized_vector_images.is_empty() {
            return;
        }
        let keys: FxHashSet<_> = keys.iter().copied().collect();
        for (&(id, size), task) in rasterized_vector_images.iter() {
            if !task.finished &&
                let Some(key) = task.result.as_ref().and_then(|frame| frame.id) &&
                keys.contains(&key) &&
                let Some(image) = vector_images.get_mut(&id) &&
                image.animation.is_some()
            {
                image.start_time.get_or_insert(now);
                active_svg.push((id, size));
            }
        }
    }

    fn has_svg_animations(&self) -> bool {
        !self.store.lock().active_svg.is_empty()
    }

    fn advance_svg_animations(&self, now: f64) -> bool {
        let mut guard = self.store.lock();
        guard.svg_time = Some(now);
        let ImageCacheStore {
            active_svg,
            vector_images,
            rasterized_vector_images,
            ..
        } = &mut *guard;
        active_svg.retain(|key| {
            let Some(task) = rasterized_vector_images.get_mut(key) else {
                return false;
            };
            if task.finished {
                return false;
            }
            // 每张纹理最多允许一帧在途，慢帧完成后直接按当前时间采样。
            if task.sampling {
                return true;
            }
            let Some(vector) = vector_images.get(&key.0) else {
                return false;
            };
            let Some(program) = vector.animation.clone() else {
                return false;
            };
            let Some(mut frame) = task.result.clone() else {
                return false;
            };
            let Some(texture) = frame.id else {
                return false;
            };
            let elapsed = (now - vector.start_time.unwrap_or(now)).max(0.0);
            let options = self.usvg_options.clone();
            let font_resolver = self.usvg_font_resolver.clone();
            let store = self.store.clone();
            let key = *key;
            let viewport = if task.inline {
                vector.viewport
            } else {
                Viewport::default()
            };
            task.sampling = true;
            self.thread_pool.spawn(move || {
                SUPPRESS_ABORT_IN_PANIC_HOOK.set(true);
                let rendered = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    let resolvers = build_usvg_resolvers(font_resolver.as_ref());
                    let tree = usvg::Tree::from_str(&program.sample(elapsed), &options, &resolvers)
                        .ok()?;
                    let mut pixmap =
                        tiny_skia::Pixmap::new(frame.metadata.width, frame.metadata.height)?;
                    let transform =
                        viewport.transform(tree.size(), pixmap.width(), pixmap.height());
                    render_frame(&tree, transform, &mut pixmap, false, None);
                    Some(pixmap.take())
                }));
                SUPPRESS_ABORT_IN_PANIC_HOOK.set(false);
                let mut store = store.lock();
                let Some(task) = store.rasterized_vector_images.get_mut(&key) else {
                    return;
                };
                if task.result.as_ref().and_then(|frame| frame.id) != Some(texture) {
                    return;
                }
                task.sampling = false;
                task.finished = elapsed >= program.end_time();
                let Ok(Some(bytes)) = rendered else {
                    task.finished = true;
                    warn!("SVG 动画采样失败，保留上一帧");
                    return;
                };
                if *frame.bytes == bytes {
                    return;
                }
                frame.bytes = Arc::new(bytes);
                let (desc, data, _) = frame.webrender_image_descriptor_and_data_for_frame(0);
                task.result = Some(frame);
                store
                    .paint_api
                    .update_image(texture, desc, SerializableImageData::Raw(data), None);
            });
            true
        });
        !active_svg.is_empty()
    }

    fn memory_reports(&self, prefix: &str, ops: &mut MallocSizeOfOps) -> Vec<Report> {
        let store_size = self.store.lock().size_of(ops);
        let fontdb_size = self.usvg_options.conditional_size_of(ops);
        let broken_image_size = self.broken_image_icon_data.conditional_size_of(ops);
        let svg_id_map = self.svg_id_image_id_map.conditional_size_of(ops);
        let svg_font_resolver = self.usvg_font_resolver.size_of(ops);
        vec![
            Report {
                path: path![prefix, "image-cache", "cache"],
                kind: ReportKind::ExplicitSystemHeapSize,
                size: store_size,
            },
            Report {
                path: path![prefix, "image-cache", "svg_id_map"],
                kind: ReportKind::ExplicitSystemHeapSize,
                size: svg_id_map,
            },
            Report {
                path: path![prefix, "image-cache", "broken_image_icon"],
                kind: ReportKind::ExplicitSystemHeapSize,
                size: broken_image_size,
            },
            Report {
                path: path![prefix, "image-cache", "svg_font_resolver"],
                kind: ReportKind::ExplicitSystemHeapSize,
                size: svg_font_resolver,
            },
            Report {
                path: path![prefix, "image-cache", "usvg_options"],
                kind: ReportKind::ExplicitSystemHeapSize,
                size: fontdb_size,
            },
        ]
    }

    #[cfg(feature = "test-util")]
    fn number_of_rasterize_tasks(&self) -> usize {
        self.store.lock().number_of_rasterize_tasks()
    }

    fn get_image_key(&self) -> Option<WebRenderImageKey> {
        let mut store = self.store.lock();
        if let KeyCacheState::Ready(ref mut cache) = store.key_cache.cache {
            if let Some(image_key) = cache.pop() {
                return Some(image_key);
            }

            store.fetch_more_image_keys();
        }

        store
            .paint_api
            .generate_image_key_blocking(store.webview_id)
    }

    fn get_image(
        &self,
        url: ServoUrl,
        origin: ImmutableOrigin,
        cors_setting: Option<CorsSettings>,
    ) -> Option<Image> {
        let store = self.store.lock();
        let result = store.get_completed_image_if_available(url, origin, cors_setting);
        match result {
            Some(Ok((img, _))) => Some(img),
            _ => None,
        }
    }

    fn get_cached_image_status(
        &self,
        url: ServoUrl,
        origin: &ImmutableOrigin,
        cors_setting: Option<CorsSettings>,
    ) -> ImageCacheResult {
        let mut store = self.store.lock();
        if let Some(result) =
            store.get_completed_image_if_available(url.clone(), origin.clone(), cors_setting)
        {
            match result {
                Ok((image, image_url)) => {
                    debug!("{} is available", url);
                    return ImageCacheResult::Available(ImageOrMetadataAvailable::ImageAvailable {
                        image,
                        url: image_url,
                    });
                },
                Err(()) => {
                    debug!("{} is not available", url);
                    return ImageCacheResult::FailedToLoadOrDecode;
                },
            }
        }

        let result = store
            .pending_loads
            .get_cached(url.clone(), origin, cors_setting);
        match result {
            CacheResult::Hit(key, pl) => match (&pl.result, &pl.metadata) {
                (&Some(Ok(_)), _) => ImageCacheResult::Pending(key),
                (&None, Some(meta)) => {
                    debug!("Metadata available for {} ({:?})", url, key);
                    ImageCacheResult::Available(ImageOrMetadataAvailable::MetadataAvailable(
                        *meta, key,
                    ))
                },
                (&Some(Err(_)), _) | (&None, &None) => {
                    debug!("{} ({:?}) is still pending", url, key);
                    ImageCacheResult::Pending(key)
                },
            },
            CacheResult::Miss(Some((key, _pl))) => {
                debug!("Should be requesting {} ({:?})", url, key);
                ImageCacheResult::ReadyForRequest(key)
            },
            CacheResult::Miss(None) => {
                debug!("Couldn't find an entry for {}", url);
                ImageCacheResult::FailedToLoadOrDecode
            },
        }
    }

    fn add_rasterization_complete_listener(
        &self,
        pipeline_id: PipelineId,
        image_id: PendingImageId,
        requested_size: DeviceIntSize,
        callback: ImageCacheResponseCallback,
    ) {
        {
            let mut store = self.store.lock();
            let key = (image_id, requested_size);
            // 任务可能在布局返回与脚本注册之间已被淘汰。此时也要结束等待。
            if let Some(task) = store.rasterized_vector_images.get_mut(&key) &&
                task.result.is_none()
            {
                task.listeners.push((pipeline_id, callback));
                return;
            }
        }

        callback(ImageCacheResponseMessage::VectorImageRasterizationComplete(
            RasterizationCompleteResponse {
                pipeline_id,
                image_id,
                requested_size,
            },
        ));
    }

    fn rasterize_vector_image(
        &self,
        image_id: PendingImageId,
        requested_size: DeviceIntSize,
        svg_id: Option<Uuid>,
    ) -> RasterizationResult {
        let mut store = self.store.lock();
        let Some(vector_image) = store.vector_images.get(&image_id).cloned() else {
            if let Some(svg_id) = svg_id &&
                let Some(fallback) = store.svg_fallback_images.get(&svg_id)
            {
                return RasterizationResult::Image(fallback.clone());
            }
            warn!("Unknown image id {image_id:?} requested for rasterization");
            return RasterizationResult::InvalidSvgParameters;
        };

        // This early return relies on the fact that the result of image rasterization cannot
        // ever be `None`. If that were the case we would need to check whether the entry
        // in the `HashMap` was `Occupied` or not.
        let task = store
            .rasterized_vector_images
            .entry((image_id, requested_size))
            .or_default();
        task.inline = svg_id.is_some();
        let completed = task.result.clone();
        if let Some(result) = completed {
            if let Some(svg_id) = svg_id {
                store.remove_svg_fallback(&svg_id);
            }
            return RasterizationResult::Image(result);
        }

        let natural_size = vector_image.svg_tree.size().to_int_size();
        let natural_tinyskia_size = {
            let width = natural_size.width().min(MAX_SVG_PIXMAP_DIMENSION);
            let height = natural_size.height().min(MAX_SVG_PIXMAP_DIMENSION);
            tiny_skia::IntSize::from_wh(width, height)
        };
        let tinyskia_requested_size = {
            let width = requested_size
                .width
                .try_into()
                .unwrap_or(0)
                .min(MAX_SVG_PIXMAP_DIMENSION);
            let height = requested_size
                .height
                .try_into()
                .unwrap_or(0)
                .min(MAX_SVG_PIXMAP_DIMENSION);
            tiny_skia::IntSize::from_wh(width, height).or(natural_tinyskia_size)
        };
        let Some(tinyskia_requested_size) = tinyskia_requested_size else {
            debug!(
                "Asked for requested size {:?} which has zero size, and natural size {:?} has zero dimension. Not returning image",
                requested_size, natural_size
            );
            return RasterizationResult::InvalidSvgParameters;
        };

        if natural_tinyskia_size.is_none() {
            debug!("SVG natural size has zero dimension. Not returning image");
            return RasterizationResult::InvalidSvgParameters;
        }

        let mut retired = Vec::new();
        if let Some(svg_id) = svg_id &&
            let Some(old_id) = self.svg_id_image_id_map.lock().insert(svg_id, image_id) &&
            old_id != image_id
        {
            retired = store.retire_svg(old_id, Some(&svg_id));
        }
        if let Some(id) = svg_id {
            if vector_image.animation.is_none() {
                store.svg_clocks.remove(&id);
            } else if let Some(start) = store.svg_time {
                store.svg_clocks.entry(id).or_insert(InlineClock {
                    generation: 0,
                    start,
                });
            }
        }
        // 有上一帧时才为动态内联 SVG 保留一个图层，静态图不驻留额外位图。
        let owner = svg_id.filter(|id| store.svg_fallback_images.contains_key(id));
        let previous_layer = store
            .svg_layer
            .as_ref()
            .filter(|entry| Some(entry.owner) == owner)
            .map(|entry| entry.layer.clone());
        let pending = store
            .svg_rasterization_task_store
            .is_or_set_being_rasterized(image_id, requested_size);
        drop(store);
        notify_retired_svg(retired);
        if pending {
            return RasterizationResult::PendingRasterization;
        }

        let store = self.store.clone();
        self.thread_pool.spawn(move || {
            let transform = if svg_id.is_some() {
                vector_image.viewport.transform(
                    vector_image.svg_tree.size(),
                    tinyskia_requested_size.width(),
                    tinyskia_requested_size.height(),
                )
            } else {
                tiny_skia::Transform::from_scale(
                    tinyskia_requested_size.width() as f32 / natural_size.width() as f32,
                    tinyskia_requested_size.height() as f32 / natural_size.height() as f32,
                )
            };
            let mut pixmap = tiny_skia::Pixmap::new(
                tinyskia_requested_size.width(),
                tinyskia_requested_size.height(),
            )
            .unwrap();

            // Some SVG documents, primarily ones created by fuzzers, can cause resvg to fail
            // assertions and panic. We catch any panics in `resvg::render` here so that we don't
            // crash the whole engine for such cases.
            //
            // We also need to set `SUPPRESS_ABORT_IN_PANIC_HOOK` for the duration of the call
            // because servoshell registers a custom hook that intercepts the panic and crashes
            // the process when run in hard_fail mode.
            //
            // `AssertUnwindSafe` should be safe here since we will remove the `vector_image`
            // from `store.vector_images` and won't use it again. This assumes `resvg::render`
            // doesn't use internal global state that could become invalid after the panic.
            SUPPRESS_ABORT_IN_PANIC_HOOK.set(true);
            let resvg_result = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let tree = &vector_image.svg_tree;
                let retained = if svg_id.is_some() || vector_image.animation.is_some() {
                    render_frame(tree, transform, &mut pixmap, owner.is_some(), previous_layer)
                } else {
                    resvg::render(tree, transform, &mut pixmap.as_mut());
                    None
                };
                let cached = owner.zip(retained).map(|(owner, layer)| CachedSvgLayer { owner, layer });

                let bytes = pixmap.take();
                let frame = ImageFrame {
                    delay: None,
                    byte_range: 0..bytes.len(),
                    width: tinyskia_requested_size.width(),
                    height: tinyskia_requested_size.height(),
                };

                let image = RasterImage {
                    metadata: ImageMetadata {
                        width: tinyskia_requested_size.width(),
                        height: tinyskia_requested_size.height(),
                    },
                    format: PixelFormat::RGBA8,
                    frames: vec![frame],
                    bytes: Arc::new(bytes),
                    id: None,
                    cors_status: vector_image.cors_status,
                    load_time: None,
                    is_opaque: false,
                    loop_count: None,
                };
                (image, cached)
            }));
            SUPPRESS_ABORT_IN_PANIC_HOOK.set(false);

            match resvg_result {
                Ok((rasterized_image, cached)) => {
                    let mut store = store.lock();
                    if store.vector_images.contains_key(&image_id) &&
                        (cached.is_some() || store.svg_layer.as_ref().is_some_and(|n| Some(n.owner) == owner))
                    {
                        store.svg_layer = cached;
                    }
                    store.load_image_with_keycache(PendingKey::Svg((
                        image_id,
                        rasterized_image,
                        requested_size,
                    )));
                },
                Err(_) => {
                    warn!("resvg panicked while rasterizing SVG image {image_id:?} at {requested_size:?}");
                    let retired = store.lock().retire_svg(image_id, None);
                    notify_retired_svg(retired);
                },
            }
        });
        RasterizationResult::PendingRasterization
    }

    /// Add a new listener for the given pending image id. If the image is already present,
    /// the responder will still receive the expected response.
    fn add_listener(&self, listener: ImageLoadListener) {
        let mut store = self.store.lock();
        self.add_listener_with_store(&mut store, listener);
    }

    fn evict_completed_image(
        &self,
        url: &ServoUrl,
        origin: &ImmutableOrigin,
        cors_setting: &Option<CorsSettings>,
    ) {
        let mut store = self.store.lock();
        let cache_key = (url.clone(), origin.clone(), *cors_setting);
        if let Some(&id) = store.pending_loads.url_to_load_key.get(&cache_key)
            && store
                .pending_loads
                .loads
                .get(&id)
                .is_some_and(|load| load.inline_svg)
        {
            store.complete_load(id, LoadResult::FailedToLoadOrDecode);
        }
        store.remove_loaded_image(url, origin, cors_setting);
    }

    fn evict_rasterized_image(&self, svg_id: &Uuid) {
        self.evict_rasterized_image_inner(svg_id, true);
    }

    fn remove_rasterized_image(&self, svg_id: &Uuid) {
        self.evict_rasterized_image_inner(svg_id, false);
    }

    fn fallback_rasterized_vector_image(&self, svg_id: &Uuid) -> Option<RasterImage> {
        self.store.lock().svg_fallback_images.get(svg_id).cloned()
    }

    /// Inform the image cache about a response for a pending request.
    fn notify_pending_response(&self, id: PendingImageId, action: FetchResponseMsg) {
        match (action, id) {
            (FetchResponseMsg::ProcessRequestBody(..), _) |
            (FetchResponseMsg::ProcessCspViolations(..), _) => (),
            (FetchResponseMsg::ProcessResponse(_, response), _) => {
                debug!("Received {:?} for {:?}", response.as_ref().map(|_| ()), id);
                let mut store = self.store.lock();
                if let Some(pending_load) = store.pending_loads.get_by_key_mut(&id) {
                    let (cors_status, metadata): (_, Option<Metadata>) = match response {
                        Ok(fetch_metadata) => {
                            (fetch_metadata.cors_status(), Some(fetch_metadata.into()))
                        },
                        Err(_) => (CorsStatus::Unsafe, None),
                    };
                    let (final_url, content_type) = metadata.map_or((None, None), |metadata| {
                        (
                            Some(metadata.final_url),
                            metadata
                                .content_type
                                .map(|content_type| content_type.into_inner().into()),
                        )
                    });
                    pending_load.final_url = final_url;
                    pending_load.content_type = content_type;
                    pending_load.cors_status = cors_status;
                } else {
                    debug!("Pending load for id {:?} already evicted from cache", id);
                }
            },
            (FetchResponseMsg::ProcessResponseChunk(_, data), _) => {
                debug!("Got some data for {:?}", id);
                let mut store = self.store.lock();
                if let Some(pending_load) = store.pending_loads.get_by_key_mut(&id) {
                    pending_load.bytes.extend_from_slice(&data);

                    // Parsing the metadata is expensive and most formats need a large prefix
                    // before they are recognizable, so only retry once the buffered bytes have
                    // grown enough since the last attempt.
                    let current_len = pending_load.bytes.as_slice().len();
                    if pending_load.metadata.is_none() {
                        let threshold = pending_load
                            .metadata_attempt_len
                            .saturating_mul(2)
                            .max(1024);
                        if current_len >= threshold {
                            pending_load.metadata_attempt_len = current_len;
                            pending_load.try_parse_metadata();
                        }
                    }
                } else {
                    debug!("Pending load for id {:?} already evicted from cache", id);
                }
            },
            (FetchResponseMsg::ProcessResponseEOF(_, result, timing), key) => {
                debug!("Received EOF for {:?}", key);
                match result {
                    Ok(_) => {
                        let (bytes, cors_status, content_type) = {
                            let mut store = self.store.lock();
                            if let Some(pending_load) = store.pending_loads.get_by_key_mut(&id) {
                                pending_load.result = Some(Ok(()));
                                pending_load.response_end = Some(
                                    timing.response_end.unwrap_or_else(CrossProcessInstant::now),
                                );
                                // Small responses may never reach the threshold that throttles
                                // metadata parsing while loading, so try once more now that all
                                // of the bytes are available.
                                pending_load.try_parse_metadata();
                                debug!("Async decoding {} ({:?})", pending_load.url, key);
                                (
                                    pending_load.bytes.mark_complete(),
                                    pending_load.cors_status,
                                    pending_load.content_type.clone(),
                                )
                            } else {
                                debug!("Pending load for id {:?} already evicted from cache", id);
                                return;
                            }
                        };

                        let local_store = self.store.clone();
                        let usvg_options = self.usvg_options.clone();
                        let image_decoder = self.image_codec.clone();
                        let font_resolver = self.usvg_font_resolver.clone();
                        self.thread_pool.spawn(move || {
                            let msg = decode_bytes_sync(
                                image_decoder.as_ref(),
                                key,
                                &bytes,
                                cors_status,
                                content_type,
                                usvg_options,
                                font_resolver,
                            );
                            local_store.lock().handle_decoder(msg);
                        });
                    },
                    Err(error) => {
                        debug!("Processing error for {key:?}: {error:?}");
                        let mut store = self.store.lock();
                        store.complete_load(id, LoadResult::FailedToLoadOrDecode)
                    },
                }
            },
            (FetchResponseMsg::ProcessContentLength(_response_id, size), _key) => {
                let mut store = self.store.lock();
                if let Some(pending_load) = store.pending_loads.get_by_key_mut(&id) {
                    pending_load.bytes.set_capacity(size);
                }
            },
        }
    }

    /// This method does not block
    fn dispatch_fill_key_cache_with_batch_of_keys(&self, image_keys: Vec<WebRenderImageKey>) {
        // This is safe to do because of the following reason.
        // The only way this can be in a unwelcome state is the following chain of events
        // dispatch_fill_key -> get_image_key -> fetch_image_keys -> insert_keys_and_load_images.
        // However, we ignore all calls for this when the state is set to processing. Returning
        // the state to anything else enforces that we have the exclusive write access to the KeyCache.
        self.store.lock().key_cache.cache = KeyCacheState::Processing;

        let store = self.store.clone();
        self.thread_pool.spawn(move || {
            store.lock().insert_keys_and_load_images(image_keys);
        });
    }

    fn clear(&self) {
        self.store.lock().clear();
        *self.svg_id_image_id_map.lock() = Default::default();
    }

    fn get_broken_image_icon(&self) -> Option<Arc<RasterImage>> {
        let store = self.store.lock();
        store
            .broken_image_icon_image
            .get_or_init(|| {
                let mut image = load_from_memory(
                    self.image_codec.as_ref(),
                    self.broken_image_icon_data.as_ref().as_ref(),
                    CorsStatus::Unsafe,
                )
                .or_else(|| {
                    load_from_memory(
                        self.image_codec.as_ref(),
                        FALLBACK_RIPPY,
                        CorsStatus::Unsafe,
                    )
                })?;
                let image_key = store
                    .paint_api
                    .generate_image_key_blocking(store.webview_id)
                    .expect("Could not generate image key for broken image icon");
                set_webrender_image_key(&store.paint_api, &mut image, image_key);
                Some(Arc::new(image))
            })
            .clone()
    }

    fn decode_image(&self, buffer: &[u8]) -> Option<DecodedRasterImage> {
        if buffer.is_empty() {
            return None;
        }
        self.image_codec.decode_image(buffer)
    }

    fn codec(&self) -> Arc<dyn ImageCodec> {
        self.image_codec.clone()
    }
}

impl ImageCacheStore {
    /// Clear the image cache.
    // Webrender currently does not care about keys that are loaded but do not have an image attached to it.
    fn clear(&mut self) {
        let deletions: smallvec::SmallVec<_> = self
            .completed_loads
            .values()
            .filter_map(|load| match &load.image_response {
                ImageResponse::Loaded(Image::Raster(image), _) => {
                    image.id.map(ImageUpdate::DeleteImage)
                },
                _ => None,
            })
            .chain(
                self.rasterized_vector_images
                    .values()
                    .filter_map(|task| task.result.as_ref()?.id.map(ImageUpdate::DeleteImage)),
            )
            .chain(
                self.svg_fallback_images
                    .values()
                    .filter_map(|image| image.id.map(ImageUpdate::DeleteImage)),
            )
            .chain(
                self.text_masks
                    .values()
                    .copied()
                    .map(ImageUpdate::DeleteImage),
            )
            .chain(
                self.broken_image_icon_image
                    .get()
                    .and_then(|icon| icon.as_ref())
                    .and_then(|icon| icon.id)
                    .map(ImageUpdate::DeleteImage),
            )
            .collect();
        if !deletions.is_empty() {
            self.paint_api
                .update_images(self.webview_id.into(), deletions);
        }
        // Clear these fields, since `clear()` will be called multiple times,
        // explicitly on pipeline close, and again on Drop (as a safeguard,
        // since we could forget to explicitly clear).
        self.text_masks.clear();
        self.completed_loads = Default::default();
        self.vector_images = Default::default();
        self.active_svg.clear();
        self.rasterized_vector_images = Default::default();
        self.svg_rasterization_task_store = Default::default();
        self.svg_fallback_images = Default::default();
        self.svg_layer = None;
        self.svg_clocks.clear();
        self.svg_time = None;
        self.pending_loads = Default::default();
        self.key_cache = Default::default();

        let _ = self.broken_image_icon_image.take();
    }

    fn delete_raster_image(&self, image: &RasterImage) {
        if let Some(id) = image.id {
            self.paint_api.update_images(
                self.webview_id.into(),
                vec![ImageUpdate::DeleteImage(id)].into(),
            );
        }
    }

    /// 一次清理同一版本的所有尺寸。保留可用的旧帧，锁外通知等待布局的文档。
    fn retire_svg(&mut self, id: PendingImageId, fallback: Option<&Uuid>) -> RetiredSvg {
        self.vector_images.remove(&id);
        self.svg_rasterization_task_store.remove_all_for_id(id);
        self.key_cache.images_pending_keys.retain(
            |pending| !matches!(pending, PendingKey::Svg((pending_id, ..)) if *pending_id == id),
        );
        let mut retired = Vec::new();
        let tasks = self
            .rasterized_vector_images
            .extract_if(|(image_id, _), _| *image_id == id)
            .collect::<Vec<_>>();
        for ((image_id, requested_size), task) in tasks {
            if let Some(image) = task.result {
                if let Some(svg_id) = fallback
                    && image.id.is_some()
                {
                    self.store_svg_fallback(svg_id, image);
                } else {
                    self.delete_raster_image(&image);
                }
            }
            for (pipeline_id, callback) in task.listeners {
                retired.push((
                    callback,
                    RasterizationCompleteResponse {
                        pipeline_id,
                        image_id,
                        requested_size,
                    },
                ));
            }
        }
        retired
    }

    fn remove_svg_fallback(&mut self, svg_id: &Uuid) {
        if let Some(image) = self.svg_fallback_images.remove(svg_id) {
            self.delete_raster_image(&image);
        }
    }

    fn store_svg_fallback(&mut self, svg_id: &Uuid, image: RasterImage) {
        let new_id = image.id;
        if let Some(old) = self.svg_fallback_images.insert(*svg_id, image) &&
            old.id.is_some() &&
            old.id != new_id
        {
            self.delete_raster_image(&old);
        }
    }
}

type RetiredSvg = Vec<(ImageCacheResponseCallback, RasterizationCompleteResponse)>;

fn notify_retired_svg(retired: RetiredSvg) {
    for (callback, response) in retired {
        callback(ImageCacheResponseMessage::VectorImageRasterizationComplete(
            response,
        ));
    }
}

impl Drop for ImageCacheStore {
    fn drop(&mut self) {
        self.clear();
    }
}

impl ImageCacheImpl {
    fn evict_rasterized_image_inner(&self, svg_id: &Uuid, keep_fallback: bool) {
        let mut store = self.store.lock();
        if !keep_fallback {
            store.remove_svg_fallback(svg_id);
            store.svg_clocks.remove(svg_id);
            if store.svg_layer.as_ref().is_some_and(|entry| entry.owner == *svg_id) {
                store.svg_layer = None;
            }
        }
        let Some(id) = self.svg_id_image_id_map.lock().remove(svg_id) else {
            return;
        };
        let retired = store.retire_svg(id, keep_fallback.then_some(svg_id));
        drop(store);
        notify_retired_svg(retired);
    }

    /// Require self.store.lock() before calling.
    fn add_listener_with_store(&self, store: &mut ImageCacheStore, listener: ImageLoadListener) {
        let id = listener.id;
        if let Some(load) = store.pending_loads.get_by_key_mut(&id) {
            if let Some(ref metadata) = load.metadata {
                listener.respond(ImageResponse::MetadataLoaded(*metadata));
            }
            load.add_listener(listener);
            return;
        }
        if let Some(load) = store.completed_loads.values().find(|l| l.id == id) {
            listener.respond(load.image_response.clone());
            return;
        }
        warn!("Couldn't find cached entry for listener {:?}", id);
    }
}
