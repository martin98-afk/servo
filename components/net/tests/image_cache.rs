/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, unbounded};
use embedder_traits::resources::ResourceBytes;
use malloc_size_of_derive::MallocSizeOf;
use net::image_cache::ImageCacheFactoryImpl;
use net_traits::image_cache::{
    FontResolver, ImageCache, ImageCacheFactory, ImageCacheResponseMessage, ImageCacheResult,
    ImageLoadListener, ImageOrMetadataAvailable, ImageResponse, PendingImageId,
    PendingImageResponse, RasterizationResult,
};
use net_traits::request::RequestId;
use net_traits::{
    FetchMetadata, FetchResponseMsg, FilteredMetadata, Metadata, NetworkError, ResourceFetchTiming,
    ResourceTimingType,
};
use paint_api::{CrossProcessPaintApi, PaintMessage};
use pixels::DefaultImageCodec;
// For dummy Font Resolver
use resvg::usvg::Font;
use servo_base::id::{PipelineId, TEST_PIPELINE_ID, TEST_WEBVIEW_ID};
use servo_url::ServoUrl;
use uuid::Uuid;
use webrender_api::ImageKey;

use crate::mock_origin;

#[derive(MallocSizeOf)]
struct DummyFontResolver(
    #[ignore_malloc_size_of = "Only for tests"] Arc<resvg::usvg::FontdbResolver>,
);

impl DummyFontResolver {
    fn new() -> Self {
        DummyFontResolver(Arc::new(resvg::usvg::FontdbResolver::system()))
    }
}

impl FontResolver for DummyFontResolver {}
impl resvg::usvg::FontResolver for DummyFontResolver {
    fn select_font(&self, font: &Font) -> Option<resvg::usvg::FontKey> {
        self.0.select_font(font)
    }

    fn select_fallback(
        &self,
        c: char,
        font: &Font,
        used: &[resvg::usvg::FontKey],
    ) -> Option<resvg::usvg::FontKey> {
        self.0.select_fallback(c, font, used)
    }

    fn load(&self, key: resvg::usvg::FontKey) -> Option<resvg::usvg::FontData> {
        self.0.load(key)
    }
}

fn create_test_image_cache() -> (Arc<dyn ImageCache>, Receiver<PipelineId>) {
    let (sender, receiver) = unbounded();
    let paint_api = CrossProcessPaintApi::dummy_with_callback(Some(Box::new(move |msg| {
        if let PaintMessage::GenerateImageKeysForPipeline(_, pipeline_id) = msg {
            let _ = sender.send(pipeline_id);
        }
    })));
    let dummy_resolver = Arc::new(DummyFontResolver::new());
    let image_decoder = Arc::new(DefaultImageCodec::default());

    let factory = ImageCacheFactoryImpl::new(image_decoder, ResourceBytes::from_vec(vec![]));
    let cache = factory.create(
        TEST_WEBVIEW_ID,
        TEST_PIPELINE_ID,
        &paint_api,
        dummy_resolver.clone(),
    );
    (cache, receiver)
}

fn handle_pending_key_requests(cache: &Arc<dyn ImageCache>, receiver: &Receiver<PipelineId>) {
    while let Ok(_pipeline_id) = receiver.try_recv() {
        let keys: Vec<_> = (0..10)
            .map(|i| ImageKey::new(webrender_api::IdNamespace(42), i as u32))
            .collect();
        cache.dispatch_fill_key_cache_with_batch_of_keys(keys);
    }
}

fn create_test_listener(id: PendingImageId, sender: Sender<ImageResponse>) -> ImageLoadListener {
    let callback = Box::new(move |msg: ImageCacheResponseMessage| {
        if let ImageCacheResponseMessage::NotifyPendingImageLoadStatus(PendingImageResponse {
            response,
            ..
        }) = msg
        {
            let _ = sender.send(response);
        }
    });
    ImageLoadListener::new(callback, TEST_PIPELINE_ID, id)
}

fn jpeg_image_bytes() -> Vec<u8> {
    include_bytes!("test.jpeg").to_vec()
}

fn svg_image_bytes() -> Vec<u8> {
    br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">
    <circle cx="50" cy="50" r="40" fill="red"/>
</svg>"#
        .to_vec()
}

fn create_test_metadata(mime_type: Option<mime::Mime>) -> FetchMetadata {
    let url = ServoUrl::parse("http://example.com").unwrap();
    let mut metadata = Metadata::default(url);
    metadata.set_content_type(mime_type.as_ref());
    FetchMetadata::Filtered {
        filtered: FilteredMetadata::Opaque,
        unsafe_: metadata,
    }
}

fn create_request_id() -> RequestId {
    RequestId(Uuid::nil())
}

fn create_timing() -> ResourceFetchTiming {
    ResourceFetchTiming::new(ResourceTimingType::Resource)
}

#[test]
fn test_get_cached_image_status_before_request() {
    let (cache, _key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/image.png").unwrap();
    let origin = mock_origin();

    let result = cache.get_cached_image_status(url, &origin, None);

    match result {
        ImageCacheResult::ReadyForRequest(id) => {
            assert!(id.0 > 0);
        },
        _ => panic!("Expected ReadyForRequest"),
    }
}

#[test]
fn test_get_cached_image_status_no_response_data() {
    let (cache, _key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/image.png").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url.clone(), &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    let result = cache.get_cached_image_status(url, &origin, None);

    match result {
        ImageCacheResult::Pending(pending_id) => {
            assert_eq!(id, pending_id);
        },
        _ => panic!("Expected Pending after initial request"),
    }
}

#[test]
fn test_notify_pending_response_with_headers() {
    let (cache, _key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/image.png").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url.clone(), &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(create_request_id(), Ok(create_test_metadata(None))),
    );

    let result = cache.get_cached_image_status(url, &origin, None);

    match result {
        ImageCacheResult::Pending(pending_id) => {
            assert_eq!(id, pending_id);
        },
        _ => panic!("Expected Pending after headers received"),
    }
}

#[test]
fn test_notify_pending_response_with_partial_chunk() {
    let (cache, _key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/image.png").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url.clone(), &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(create_request_id(), Ok(create_test_metadata(None))),
    );

    let small_chunk = vec![0u8; 10];
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseChunk(create_request_id(), small_chunk.into()),
    );

    let result = cache.get_cached_image_status(url, &origin, None);

    match result {
        ImageCacheResult::Pending(pending_id) => {
            assert_eq!(id, pending_id);
        },
        _ => panic!("Expected Pending with insufficient data"),
    }
}

#[test]
fn test_notify_pending_response_with_metadata_chunk() {
    let (cache, _key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/test.jpeg").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url.clone(), &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(create_request_id(), Ok(create_test_metadata(None))),
    );

    let jpeg_bytes = jpeg_image_bytes();
    let metadata_chunk = jpeg_bytes[..200.min(jpeg_bytes.len())].to_vec();
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseChunk(create_request_id(), metadata_chunk.into()),
    );

    let result = cache.get_cached_image_status(url, &origin, None);

    match result {
        ImageCacheResult::Available(ImageOrMetadataAvailable::MetadataAvailable(metadata, _)) => {
            assert!(metadata.width > 0);
            assert!(metadata.height > 0);
        },
        ImageCacheResult::Pending(_) => {},
        _ => panic!("Expected MetadataAvailable or Pending"),
    }
}

#[test]
fn test_notify_pending_response_complete() {
    let (cache, key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/test.jpeg").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url.clone(), &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(create_request_id(), Ok(create_test_metadata(None))),
    );

    let jpeg_bytes = jpeg_image_bytes();
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseChunk(create_request_id(), jpeg_bytes.into()),
    );

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseEOF(create_request_id(), Ok(()), create_timing()),
    );

    loop {
        handle_pending_key_requests(&cache, &key_receiver);
        std::thread::sleep(std::time::Duration::from_millis(10));
        let result = cache.get_cached_image_status(url.clone(), &origin, None);
        if matches!(
            result,
            ImageCacheResult::Available(ImageOrMetadataAvailable::ImageAvailable { .. })
        ) {
            break;
        }
    }

    let image = cache.get_image(url, origin, None);
    assert!(image.is_some());
    assert!(image.unwrap().as_raster_image().is_some());
}

#[test]
fn test_notify_pending_response_network_error() {
    let (cache, _key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/image.png").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url.clone(), &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(create_request_id(), Err(NetworkError::InvalidMethod)),
    );

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseEOF(
            create_request_id(),
            Err(NetworkError::InvalidMethod),
            create_timing(),
        ),
    );

    let result = cache.get_cached_image_status(url, &origin, None);
    assert!(matches!(result, ImageCacheResult::FailedToLoadOrDecode));
}

#[test]
fn test_image_listener_on_complete_response() {
    let (cache, key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/test.jpeg").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url.clone(), &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    let (sender, receiver) = unbounded();
    let listener = create_test_listener(id, sender);

    cache.add_listener(listener);

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(create_request_id(), Ok(create_test_metadata(None))),
    );

    let jpeg_bytes = jpeg_image_bytes();
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseChunk(create_request_id(), jpeg_bytes.into()),
    );

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseEOF(create_request_id(), Ok(()), create_timing()),
    );

    loop {
        handle_pending_key_requests(&cache, &key_receiver);
        match receiver.recv_timeout(Duration::from_millis(10)) {
            Ok(response) => match response {
                ImageResponse::Loaded(..) | ImageResponse::MetadataLoaded(..) => break,
                _ => {},
            },
            Err(_) => {},
        }
    }
}

#[test]
fn test_image_listener_on_network_error() {
    let (cache, _key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/image.png").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url.clone(), &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    let (sender, receiver) = unbounded();
    let listener = create_test_listener(id, sender);

    cache.add_listener(listener);

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(create_request_id(), Err(NetworkError::InvalidMethod)),
    );

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseEOF(
            create_request_id(),
            Err(NetworkError::InvalidMethod),
            create_timing(),
        ),
    );

    match receiver.recv_timeout(std::time::Duration::from_millis(100)) {
        Ok(ImageResponse::FailedToLoadOrDecode) => {},
        Ok(_) => panic!("Expected FailedToLoadOrDecode response"),
        Err(_) => panic!("Expected to receive error response"),
    }
}

#[test]
fn test_image_listener_on_metadata_available() {
    let (cache, _key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/test.jpeg").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url.clone(), &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    let (sender, receiver) = unbounded();
    let listener = create_test_listener(id, sender);

    cache.add_listener(listener);

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(create_request_id(), Ok(create_test_metadata(None))),
    );

    let jpeg_bytes = jpeg_image_bytes();
    let metadata_chunk = jpeg_bytes[..200.min(jpeg_bytes.len())].to_vec();
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseChunk(create_request_id(), metadata_chunk.into()),
    );

    match receiver.recv_timeout(std::time::Duration::from_millis(100)) {
        Ok(ImageResponse::MetadataLoaded(metadata)) => {
            assert!(metadata.width > 0);
            assert!(metadata.height > 0);
        },
        Ok(_) => {},
        Err(_) => {},
    }
}

#[test]
fn test_get_image_returns_none_when_not_loaded() {
    let (cache, _key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/image.png").unwrap();
    let origin = mock_origin();

    let image = cache.get_image(url, origin, None);
    assert!(image.is_none());
}

#[test]
fn test_multiple_listeners_same_image() {
    let (cache, key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/test.jpeg").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url.clone(), &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    let (sender1, receiver1) = unbounded();
    let listener1 = create_test_listener(id, sender1);

    let (sender2, receiver2) = unbounded();
    let listener2 = create_test_listener(id, sender2);

    cache.add_listener(listener1);
    cache.add_listener(listener2);

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(create_request_id(), Ok(create_test_metadata(None))),
    );

    let jpeg_bytes = jpeg_image_bytes();
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseChunk(create_request_id(), jpeg_bytes.into()),
    );

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseEOF(create_request_id(), Ok(()), create_timing()),
    );

    loop {
        handle_pending_key_requests(&cache, &key_receiver);
        match receiver1.recv_timeout(Duration::from_millis(10)) {
            Ok(ImageResponse::Loaded(..) | ImageResponse::MetadataLoaded(..)) => break,
            Ok(_) => {},
            Err(_) => {},
        }
    }

    loop {
        handle_pending_key_requests(&cache, &key_receiver);
        match receiver2.recv_timeout(Duration::from_millis(10)) {
            Ok(ImageResponse::Loaded(..) | ImageResponse::MetadataLoaded(..)) => break,
            Ok(_) => {},
            Err(_) => {},
        }
    }
}

#[test]
fn test_cached_image_reuse() {
    let (cache, key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/test.jpeg").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url.clone(), &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(create_request_id(), Ok(create_test_metadata(None))),
    );

    let jpeg_bytes = jpeg_image_bytes();
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseChunk(create_request_id(), jpeg_bytes.into()),
    );

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseEOF(create_request_id(), Ok(()), create_timing()),
    );

    loop {
        handle_pending_key_requests(&cache, &key_receiver);
        std::thread::sleep(std::time::Duration::from_millis(10));
        let result = cache.get_cached_image_status(url.clone(), &origin, None);
        if matches!(result, ImageCacheResult::Available(_)) {
            break;
        }
    }
}

#[test]
fn test_svg_rasterization() {
    let (cache, key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/image.svg").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url.clone(), &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(
            create_request_id(),
            Ok(create_test_metadata(Some(mime::IMAGE_SVG))),
        ),
    );

    let svg_bytes = svg_image_bytes();
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseChunk(create_request_id(), svg_bytes.into()),
    );

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseEOF(create_request_id(), Ok(()), create_timing()),
    );

    let vec_img = loop {
        handle_pending_key_requests(&cache, &key_receiver);
        std::thread::sleep(std::time::Duration::from_millis(10));
        let result = cache.get_cached_image_status(url.clone(), &origin, None);
        let ImageCacheResult::Available(ImageOrMetadataAvailable::ImageAvailable { image, .. }) =
            result
        else {
            continue;
        };

        let net_traits::image_cache::Image::Vector(vec_img) = image else {
            panic!("Expected vector image");
        };
        break vec_img;
    };

    let size = webrender_api::units::DeviceIntSize::new(100, 100);
    cache.rasterize_vector_image(vec_img.id, size, None);
}

#[test]
fn test_rasterization_listener() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let (cache, key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/image.svg").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url.clone(), &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(
            create_request_id(),
            Ok(create_test_metadata(Some(mime::IMAGE_SVG))),
        ),
    );

    let svg_bytes = svg_image_bytes();
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseChunk(create_request_id(), svg_bytes.into()),
    );

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseEOF(create_request_id(), Ok(()), create_timing()),
    );

    let vec_img = loop {
        handle_pending_key_requests(&cache, &key_receiver);
        std::thread::sleep(std::time::Duration::from_millis(10));
        let result = cache.get_cached_image_status(url.clone(), &origin, None);
        let ImageCacheResult::Available(ImageOrMetadataAvailable::ImageAvailable { image, .. }) =
            result
        else {
            continue;
        };

        let net_traits::image_cache::Image::Vector(vec_img) = image else {
            panic!("Expected vector image");
        };
        break vec_img;
    };

    let size = webrender_api::units::DeviceIntSize::new(100, 100);
    let notified = Arc::new(AtomicBool::new(false));
    let notified_clone = notified.clone();

    let callback = Box::new(move |msg: ImageCacheResponseMessage| {
        if let ImageCacheResponseMessage::VectorImageRasterizationComplete(_) = msg {
            notified_clone.store(true, Ordering::SeqCst);
        }
    });

    cache.rasterize_vector_image(vec_img.id, size, None);

    cache.add_rasterization_complete_listener(TEST_PIPELINE_ID, vec_img.id, size, callback);

    loop {
        handle_pending_key_requests(&cache, &key_receiver);
        if notified.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[test]
/// Test if multiple rasterization requests rasterize the svg only once.
fn test_svg_rasterization_do_not_double_rasterize() {
    let (cache, _key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/image.svg").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url.clone(), &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(
            create_request_id(),
            Ok(create_test_metadata(Some(mime::IMAGE_SVG))),
        ),
    );

    let svg_bytes = svg_image_bytes();
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseChunk(create_request_id(), svg_bytes.into()),
    );

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseEOF(create_request_id(), Ok(()), create_timing()),
    );

    let vec_img = loop {
        std::thread::sleep(std::time::Duration::from_millis(10));
        let result = cache.get_cached_image_status(url.clone(), &origin, None);
        let ImageCacheResult::Available(ImageOrMetadataAvailable::ImageAvailable { image, .. }) =
            result
        else {
            continue;
        };

        let net_traits::image_cache::Image::Vector(vec_img) = image else {
            panic!("Expected vector image");
        };
        break vec_img;
    };

    let size = webrender_api::units::DeviceIntSize::new(100, 100);
    // Because we do not set image keys yet, the rasterization task will never finish, so we know the added tasks will stay in the queue.
    assert!(matches!(
        cache.rasterize_vector_image(vec_img.id, size, None),
        RasterizationResult::PendingRasterization
    ));
    assert!(matches!(
        cache.rasterize_vector_image(vec_img.id, size, None),
        RasterizationResult::PendingRasterization
    ));
    assert_eq!(cache.number_of_rasterize_tasks(), 1);
}

#[test]
fn test_svg_rasterize_zero_size_fallback() {
    let (cache, key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/image.svg").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url.clone(), &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(
            create_request_id(),
            Ok(create_test_metadata(Some(mime::IMAGE_SVG))),
        ),
    );

    let svg_bytes = svg_image_bytes();
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseChunk(create_request_id(), svg_bytes.into()),
    );

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseEOF(create_request_id(), Ok(()), create_timing()),
    );

    let vec_img = loop {
        handle_pending_key_requests(&cache, &key_receiver);
        std::thread::sleep(std::time::Duration::from_millis(10));
        let result = cache.get_cached_image_status(url.clone(), &origin, None);
        let ImageCacheResult::Available(ImageOrMetadataAvailable::ImageAvailable { image, .. }) =
            result
        else {
            continue;
        };

        let net_traits::image_cache::Image::Vector(vec_img) = image else {
            panic!("Expected vector image");
        };
        break vec_img;
    };

    let size = webrender_api::units::DeviceIntSize::new(0, 100);
    assert!(matches!(
        cache.rasterize_vector_image(vec_img.id, size, None),
        RasterizationResult::PendingRasterization
    ));
    let size = webrender_api::units::DeviceIntSize::new(100, 0);
    assert!(matches!(
        cache.rasterize_vector_image(vec_img.id, size, None),
        RasterizationResult::PendingRasterization
    ));
    let size = webrender_api::units::DeviceIntSize::new(0, 0);
    assert!(matches!(
        cache.rasterize_vector_image(vec_img.id, size, None),
        RasterizationResult::PendingRasterization
    ));

    assert!(matches!(
        cache.rasterize_vector_image(net_traits::image_cache::PendingImageId(99999), size, None),
        RasterizationResult::InvalidSvgParameters
    ));
}

/// A PNG header (signature + IHDR chunk) that is enough for the metadata parser to read the
/// dimensions of, but much too small to be a decodable image.
fn png_header(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes
}

/// A JPEG stream whose `SOF0` marker only appears at `first_chunk_len`, so that parsing a
/// prefix of that length fails but parsing the whole stream succeeds.
fn jpeg_bytes_with_late_sof(
    first_chunk_len: usize,
    total_len: usize,
    width: u16,
    height: u16,
) -> Vec<u8> {
    assert!(first_chunk_len + 9 <= total_len);
    let mut bytes = vec![0u8; total_len];
    bytes[0] = 0xff;
    bytes[1] = 0xd8;
    bytes[2] = 0xff;
    bytes[3] = 0xe0;
    // A segment length that makes the parser seek exactly to `first_chunk_len`.
    bytes[4..6].copy_from_slice(&((first_chunk_len - 4) as u16).to_be_bytes());
    bytes[first_chunk_len] = 0xff;
    bytes[first_chunk_len + 1] = 0xc0;
    // The parser skips the segment length and the sample precision before reading these.
    let height_offset = first_chunk_len + 5;
    bytes[height_offset..height_offset + 2].copy_from_slice(&height.to_be_bytes());
    bytes[height_offset + 2..height_offset + 4].copy_from_slice(&width.to_be_bytes());
    bytes
}

/// Drain the listener until the terminal image response or a timeout, returning every
/// reported `MetadataLoaded` dimension in order.
fn recv_metadata_messages(receiver: &Receiver<ImageResponse>) -> Vec<(u32, u32)> {
    let mut metadatas = Vec::new();
    loop {
        match receiver.recv_timeout(Duration::from_millis(500)) {
            Ok(ImageResponse::MetadataLoaded(metadata)) => {
                metadatas.push((metadata.width, metadata.height));
            },
            Ok(_) => break,
            Err(_) => break,
        }
    }
    metadatas
}

#[test]
fn test_metadata_loaded_once_for_response_below_threshold_at_eof() {
    let (cache, _key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/small.png").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url, &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    let (sender, receiver) = unbounded();
    cache.add_listener(create_test_listener(id, sender));

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(create_request_id(), Ok(create_test_metadata(None))),
    );

    // A 24 byte PNG header is enough for the metadata parser, but well below the threshold
    // used while loading, so nothing is reported before EOF.
    let bytes = png_header(7, 5);
    assert!(bytes.len() < 1024);
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseChunk(create_request_id(), bytes.into()),
    );
    assert!(
        receiver.recv_timeout(Duration::from_millis(100)).is_err(),
        "metadata must not be reported for a chunk below the parsing threshold"
    );

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseEOF(create_request_id(), Ok(()), create_timing()),
    );

    assert_eq!(recv_metadata_messages(&receiver), vec![(7, 5)]);
}

#[test]
fn test_metadata_loaded_once_when_chunks_cross_threshold() {
    let (cache, _key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/crossing.png").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url, &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    let (sender, receiver) = unbounded();
    cache.add_listener(create_test_listener(id, sender));

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(create_request_id(), Ok(create_test_metadata(None))),
    );

    let mut bytes = png_header(11, 3);
    bytes.resize(1200, 0);

    // The first chunk stays below the initial threshold of 1024 bytes.
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseChunk(create_request_id(), bytes[..600].to_vec().into()),
    );
    assert!(
        receiver.recv_timeout(Duration::from_millis(100)).is_err(),
        "metadata must not be reported before the buffered length reaches the threshold"
    );

    // The second chunk pushes the buffer over the threshold, triggering exactly one parse.
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseChunk(create_request_id(), bytes[600..].to_vec().into()),
    );
    assert_eq!(recv_metadata_messages(&receiver), vec![(11, 3)]);
}

#[test]
fn test_metadata_parsing_retries_after_failure() {
    let (cache, _key_receiver) = create_test_image_cache();
    let url = ServoUrl::parse("http://example.com/late-header.jpeg").unwrap();
    let origin = mock_origin();

    let id = match cache.get_cached_image_status(url, &origin, None) {
        ImageCacheResult::ReadyForRequest(id) => id,
        _ => panic!("Expected ReadyForRequest"),
    };

    let (sender, receiver) = unbounded();
    cache.add_listener(create_test_listener(id, sender));

    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(create_request_id(), Ok(create_test_metadata(None))),
    );

    let first_chunk_len = 1024;
    let bytes = jpeg_bytes_with_late_sof(first_chunk_len, 2048, 13, 17);

    // The first parse attempt happens once the buffer reaches the initial threshold, and
    // fails because the `SOF0` marker is not part of the first chunk yet.
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseChunk(
            create_request_id(),
            bytes[..first_chunk_len].to_vec().into(),
        ),
    );
    assert!(
        receiver.recv_timeout(Duration::from_millis(100)).is_err(),
        "a failed parse attempt must not report metadata"
    );

    // Once the buffer has doubled the length of the last attempt, the metadata is retried
    // and succeeds exactly once.
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseChunk(
            create_request_id(),
            bytes[first_chunk_len..].to_vec().into(),
        ),
    );
    assert_eq!(recv_metadata_messages(&receiver), vec![(13, 17)]);
}

fn decode_svg(cache: &Arc<dyn ImageCache>, url: &ServoUrl, bytes: &[u8]) -> PendingImageId {
    let origin = mock_origin();
    let ImageCacheResult::ReadyForRequest(id) =
        cache.get_cached_image_status(url.clone(), &origin, None)
    else {
        panic!("未创建图片请求")
    };
    let request = create_request_id();
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponse(request, Ok(create_test_metadata(Some(mime::IMAGE_SVG)))),
    );
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseChunk(request, bytes.to_vec().into()),
    );
    cache.notify_pending_response(
        id,
        FetchResponseMsg::ProcessResponseEOF(request, Ok(()), create_timing()),
    );
    for _ in 0..500 {
        if let Some(net_traits::image_cache::Image::Vector(image)) =
            cache.get_image(url.clone(), origin.clone(), None)
        {
            assert_eq!(image.id, id);
            return id;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("等待 SVG 解码超时")
}

#[test]
fn svg_eviction_resolves_pending_and_late_listeners() {
    let (cache, keys) = create_test_image_cache();
    let url = ServoUrl::parse("https://example.org/replaced.svg").unwrap();
    let id = decode_svg(&cache, &url, &svg_image_bytes());
    let svg = Uuid::nil();
    let (tx, rx) = unbounded();
    let listen = |size| {
        let tx = tx.clone();
        cache.add_rasterization_complete_listener(
            TEST_PIPELINE_ID,
            id,
            size,
            Box::new(move |message| {
                let ImageCacheResponseMessage::VectorImageRasterizationComplete(done) = message
                else {
                    panic!("收到意外的图片回调")
                };
                assert_eq!(done.image_id, id);
                assert_eq!(done.pipeline_id, TEST_PIPELINE_ID);
                tx.send(done.requested_size).unwrap();
            }),
        );
    };
    // 暂缓分配纹理键，确保两个尺寸都在等待中。
    let a = webrender_api::units::DeviceIntSize::new(32, 24);
    let b = webrender_api::units::DeviceIntSize::new(64, 48);
    for size in [a, b] {
        assert!(matches!(
            cache.rasterize_vector_image(id, size, Some(svg)),
            RasterizationResult::PendingRasterization
        ));
        listen(size);
    }
    cache.evict_rasterized_image(&svg);
    let sizes = rx.try_iter().collect::<Vec<_>>();
    assert_eq!(sizes.len(), 2);
    assert!(sizes.contains(&a) && sizes.contains(&b));
    assert_eq!(cache.number_of_rasterize_tasks(), 0);
    listen(a);
    assert_eq!(rx.try_recv().unwrap(), a);
    handle_pending_key_requests(&cache, &keys);
    assert!(rx.try_recv().is_err());
}

#[test]
fn test_evict_svg_before_rasterization() {
    let (cache, _keys) = create_test_image_cache();
    let url = ServoUrl::parse("https://example.org/unused.svg").unwrap();
    let id = decode_svg(&cache, &url, &svg_image_bytes());
    cache.evict_completed_image(&url, &mock_origin(), &None);
    let size = webrender_api::units::DeviceIntSize::new(20, 10);
    assert!(matches!(
        cache.rasterize_vector_image(id, size, None),
        RasterizationResult::InvalidSvgParameters
    ));
    assert_ne!(decode_svg(&cache, &url, &svg_image_bytes()), id);
}

#[test]
#[ignore = "手动测量反复解码并淘汰 SVG 时的峰值内存"]
fn svg_eviction_memory() {
    let (cache, _keys) = create_test_image_cache();
    let url = ServoUrl::parse("https://example.org/unused.svg").unwrap();
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">{}</svg>"#,
        r#"<rect x="1" y="1" width="10" height="10" fill="red"/>"#.repeat(1500)
    );
    for _ in 0..60 {
        decode_svg(&cache, &url, svg.as_bytes());
        cache.evict_completed_image(&url, &mock_origin(), &None);
    }
}

/// 通过实际图片缓存检查 SVG 的样式计算、定时采样和纹理复用。
fn load_svg_frame(bytes: &[u8]) -> (Arc<dyn ImageCache>, PendingImageId, pixels::RasterImage) {
    let (cache, keys) = create_test_image_cache();
    let url = ServoUrl::parse("https://example.org/animated.svg").unwrap();
    let id = decode_svg(&cache, &url, bytes);
    for _ in 0..500 {
        handle_pending_key_requests(&cache, &keys);
        if let RasterizationResult::Image(frame) =
            cache.rasterize_vector_image(id, webrender_api::units::DeviceIntSize::new(20, 10), None)
        {
            return (cache, id, frame);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("等待 SVG 栅格化超时")
}

#[test]
fn test_svg_css_geometry_and_variables() {
    let (_, _, frame) = load_svg_frame(br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">
        <style>:root { --paint: red } .cell { width: 10px; height: 10px; fill: var(--paint) }</style>
        <rect class="cell"/></svg>"#);
    assert_eq!(&frame.bytes[..4], &[255, 0, 0, 255]);
    assert_eq!(&frame.bytes[60..64], &[0; 4]);
}

fn wait_for_svg_pixel(
    cache: &dyn ImageCache,
    id: PendingImageId,
    key: ImageKey,
    x: usize,
    expected: [u8; 4],
) {
    let size = webrender_api::units::DeviceIntSize::new(20, 10);
    for _ in 0..500 {
        if let RasterizationResult::Image(frame) = cache.rasterize_vector_image(id, size, None) {
            assert_eq!(frame.id, Some(key));
            if frame.bytes[x * 4..x * 4 + 4] == expected {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("等待 SVG 像素更新超时，横坐标 {x}，预期 {expected:?}");
}

#[test]
fn test_svg_css_animation_lifecycle() {
    let (cache,id,frame) = load_svg_frame(br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">
        <style>:root {--paint: red;}
        .cell { width: 10px; height: 10px; fill:var(--paint); opacity:0; animation: fade 1s linear forwards 500ms }
        @keyframes fade { from {opacity:0} to {opacity:1} }</style>
        <rect class="cell"/></svg>"#);
    let key = frame.id.unwrap();
    assert_eq!(&frame.bytes[..4], &[0; 4]);
    cache.set_displayed_images(&[key], 10.0);
    assert!(cache.advance_svg_animations(11.0));
    wait_for_svg_pixel(&*cache, id, key, 0, [128, 0, 0, 128]);
    cache.set_displayed_images(&[], 11.0);
    assert!(!cache.has_svg_animations());
    cache.set_displayed_images(&[key], 11.5);
    assert!(cache.advance_svg_animations(11.5));
    wait_for_svg_pixel(&*cache, id, key, 0, [255, 0, 0, 255]);
    assert!(!cache.advance_svg_animations(12.0));
}

#[test]
fn test_svg_smil_path_and_syncbase_loop() {
    let (cache, id, frame) = load_svg_frame(
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">
      <path fill="red"><animate id="a" attributeName="d" begin="0s;b.end" dur="1s"
        values="M0 0H0V10H0Z;M0 0H20V10H0Z" keyTimes="0;1"/></path>
      <path fill="blue"><animate id="b" attributeName="d" begin="a.end" dur="1s"
        values="M0 0H0V10H0Z;M0 0H20V10H0Z"/></path></svg>"#,
    );
    let key = frame.id.unwrap();
    cache.set_displayed_images(&[key], 0.0);
    for (time, pixel) in [
        (0.5, [255, 0, 0, 255]),
        (1.5, [0, 0, 255, 255]),
        (2.5, [255, 0, 0, 255]),
    ] {
        assert!(cache.advance_svg_animations(time));
        wait_for_svg_pixel(&*cache, id, key, 9, pixel);
        wait_for_svg_pixel(&*cache, id, key, 10, [0; 4]);
    }
    cache.clear();
    assert!(!cache.has_svg_animations());
}

#[test]
fn test_svg_css_transform_and_variable_color() {
    let (cache,id,frame) = load_svg_frame(br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">
        <style>:root{--start:red;--end:blue}.cell{animation:none linear 2s infinite;fill:var(--start);transform:translate(0px,0px)}
        @keyframes move{0%{transform:translate(0px,0px);fill:var(--start)}50%,100%{transform:translate(10px,0px);fill:var(--end)}}
        .cell.moving{animation-name:move}</style><rect class="cell moving" width="10" height="10"/></svg>"#);
    let key = frame.id.unwrap();
    assert_eq!(&frame.bytes[..4], &[255, 0, 0, 255]);
    cache.set_displayed_images(&[key], 0.0);
    assert!(cache.advance_svg_animations(0.5));
    wait_for_svg_pixel(&*cache, id, key, 12, [128, 0, 128, 255]);
    wait_for_svg_pixel(&*cache, id, key, 1, [0; 4]);
}

#[test]
fn test_svg_inline_custom_property_does_not_hide_following_declarations() {
    let (_, _, frame) = load_svg_frame(
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">
        <rect width="20" height="10" style="--index:0;fill:#0366d6"/>
    </svg>"##,
    );
    assert_eq!(&frame.bytes[..4], &[3, 102, 214, 255]);
}

#[test]
fn test_svg_smil_successive_tracks_on_one_attribute() {
    let (cache, id, frame) = load_svg_frame(
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">
        <rect width="8" height="10" fill="blue">
          <animate attributeName="x" values="0;10" begin="0s" dur="1s" fill="freeze"/>
          <animate attributeName="x" values="10;20" begin="1.5s" dur="1s" fill="freeze"/>
        </rect></svg>"#,
    );
    let key = frame.id.unwrap();
    cache.set_displayed_images(&[key], 0.0);
    for (time, x) in [(0.5, 6), (1.25, 11), (2.0, 16)] {
        assert!(cache.advance_svg_animations(time));
        wait_for_svg_pixel(&*cache, id, key, x, [0, 0, 255, 255]);
        wait_for_svg_pixel(&*cache, id, key, x - 2, [0; 4]);
    }
    cache.clear();
}

#[test]
fn inline_svg_prepares_the_next_frame_and_releases_cancelled_work() {
    let (cache, keys) = create_test_image_cache();
    let svg = Uuid::nil();
    let origin = mock_origin();
    let size = webrender_api::units::DeviceIntSize::new(72, 48);
    let initial = ServoUrl::parse("data:image/svg+xml,initial").unwrap();
    let first = decode_svg(&cache, &initial, &svg_image_bytes());
    let wait = |id, size| {
        for _ in 0..500 {
            handle_pending_key_requests(&cache, &keys);
            if let RasterizationResult::Image(frame) =
                cache.rasterize_vector_image(id, size, Some(svg))
            {
                return frame;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("内联 SVG 没有交付位图")
    };

    let frame = wait(first, size);
    cache.evict_completed_image(&initial, &origin, &None);
    cache.evict_rasterized_image(&svg);
    let next = ServoUrl::parse("data:image/svg+xml,next").unwrap();
    cache.prepare_inline_svg(svg, next.clone(), &origin, svg_image_bytes());
    let second = match cache.get_cached_image_status(next.clone(), &origin, None) {
        ImageCacheResult::Pending(id) => id,
        ImageCacheResult::Available(ImageOrMetadataAvailable::ImageAvailable {
            image: net_traits::image_cache::Image::Vector(vector),
            ..
        }) => vector.id,
        _ => panic!("预解码不应要求第二次网络请求"),
    };
    assert_ne!(first, second);
    let (tx, rx) = unbounded();
    cache.add_listener(create_test_listener(second, tx));
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        ImageResponse::Loaded(..)
    ));
    let next_frame = wait(second, size);
    assert_ne!(frame.id, next_frame.id);
    assert_eq!(frame.bytes, next_frame.bytes);
    let resized = wait(second, webrender_api::units::DeviceIntSize::new(42, 33));
    assert_eq!((resized.metadata.width, resized.metadata.height), (42, 33));
    cache.evict_completed_image(&next, &origin, &None);
    cache.evict_rasterized_image(&svg);
    let discarded = ServoUrl::parse("data:image/svg+xml,discarded").unwrap();
    cache.prepare_inline_svg(svg, discarded.clone(), &origin, svg_image_bytes());
    cache.evict_completed_image(&discarded, &origin, &None);
    cache.remove_rasterized_image(&svg);
    assert!(cache.fallback_rasterized_vector_image(&svg).is_none());
    assert!(matches!(
        cache.get_cached_image_status(discarded, &origin, None),
        ImageCacheResult::ReadyForRequest(_)
    ));
}

fn render_large_inline_svg(
    xml: &str,
    width: u32,
    height: u32,
) -> (pixels::RasterImage, resvg::tiny_skia::Pixmap) {
    use resvg::tiny_skia::{Pixmap, Transform};

    // 奇数尺寸覆盖最后一个不完整的条带及双线性插值的右边界。
    let data = xml.as_bytes();
    let tree =
        resvg::usvg::Tree::from_data(data, &Default::default(), &Default::default()).unwrap();
    let mut reference = Pixmap::new(width, height).unwrap();
    let transform = Transform::from_scale(width as f32 / 480., height as f32 / 270.);
    resvg::render(&tree, transform, &mut reference.as_mut());
    let (cache, keys) = create_test_image_cache();
    let url = ServoUrl::parse("data:image/svg+xml,large").unwrap();
    let id = decode_svg(&cache, &url, data);
    let size = webrender_api::units::DeviceIntSize::new(width as i32, height as i32);
    let start = std::time::Instant::now();
    loop {
        handle_pending_key_requests(&cache, &keys);
        if let RasterizationResult::Image(frame) =
            cache.rasterize_vector_image(id, size, Some(Uuid::nil()))
        {
            cache.clear();
            return (frame, reference);
        }
        assert!(start.elapsed() < Duration::from_secs(12), "内联 SVG 超时");
        std::thread::sleep(Duration::from_millis(3));
    }
}

#[test]
fn inline_svg_large_blur_keeps_strokes_and_paint_order() {
    let (frame, reference) = render_large_inline_svg(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="480" height="270">
          <filter id="f" x="-30%" y="-30%" width="160%" height="160%">
            <feGaussianBlur stdDeviation="10"/>
          </filter>
          <rect width="480" height="270" fill="#192c40"/>
          <g transform="translate(20 5)">
            <g filter="url(#f)" opacity=".7">
              <rect x="36" y="28" width="342" height="205" fill="#ee9944"/>
            </g>
            <path d="M0 130 H450" stroke="white" stroke-width="2"/>
            <path d="M230 0 V265" stroke="blue" stroke-width="2"/>
          </g>
          <rect x="230" y="120" width="40" height="30" fill="red"/>
        </svg>"##,
        961,
        541,
    );
    let pixel = |x: usize, y: usize| {
        let start = 4 * (y * 961 + x);
        &frame.bytes[start..start + 4]
    };
    assert_eq!(pixel(110, 270), [255, 255, 255, 255]);
    assert_eq!(pixel(500, 480), [0, 0, 255, 255]);
    assert_eq!(pixel(500, 270), [255, 0, 0, 255]);
    assert_eq!(pixel(960, 540), [25, 44, 64, 255]);
    let delta: usize = frame
        .bytes
        .iter()
        .zip(reference.data())
        .map(|(a, b)| usize::from(a.abs_diff(*b)))
        .sum();
    assert_eq!(frame.bytes.len(), reference.data().len());
    assert!(delta < frame.bytes.len() * 2, "整帧色差过大 {delta}");
}

#[test]
fn inline_svg_compound_filter_preserves_full_resolution() {
    let (frame, reference) = render_large_inline_svg(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="480" height="270">
          <filter id="f"><feGaussianBlur stdDeviation="12"/><feOffset dx="12"/></filter>
          <rect x="6" y="10" width="465" height="245" fill="green" filter="url(#f)"/>
        </svg>"#,
        961,
        541,
    );
    assert!(frame.bytes.as_slice() == reference.data());
}

#[test]
fn inline_svg_large_translucent_layers_preserve_premultiplied_color() {
    let (frame, reference) = render_large_inline_svg(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="480" height="270">
          <filter id="a"><feGaussianBlur stdDeviation="3"/></filter>
          <filter id="b"><feGaussianBlur stdDeviation="10"/></filter>
          <rect x="-30" y="-20" width="370" height="255" fill="#30bc18" opacity=".6" filter="url(#a)"/>
          <rect x="114" y="52" width="400" height="243" fill="#ae3044" opacity=".75" filter="url(#b)"/>
        </svg>"##,
        2001,
        1001,
    );
    let mut total = 0usize;
    assert_eq!(frame.bytes.len(), reference.data().len());
    for (actual, expected) in frame
        .bytes
        .chunks_exact(4)
        .zip(reference.data().chunks_exact(4))
    {
        assert!(actual[..3].iter().all(|color| *color <= actual[3]));
        total += actual
            .iter()
            .zip(expected)
            .map(|(a, b)| usize::from(a.abs_diff(*b)))
            .sum::<usize>();
    }
    assert!(total < frame.bytes.len() * 2, "透明度合成色差过大 {total}");
}

#[test]
fn inline_svg_noise_tracks_seed_and_keeps_moving_foreground() {
    use resvg::tiny_skia::{Pixmap, Transform};

    let (cache, keys) = create_test_image_cache();
    let owner = Uuid::nil();
    let size = webrender_api::units::DeviceIntSize::new(647, 401);
    // 首帧建立回退图。后续只移动前景，再改变种子，最后撤掉滤镜。
    for (index, (x, seed)) in [
        (0, None),
        (30, Some(2)),
        (80, Some(2)),
        (80, Some(5)),
        (5, None),
    ]
    .into_iter()
    .enumerate()
    {
        let noise = seed.map_or(String::new(), |seed| {
            format!(
                r#"<filter id="f"><feTurbulence type="fractalNoise" baseFrequency=".2" seed="{seed}"/>
                   <feColorMatrix type="saturate" values=".4"/></filter>
                   <rect width="647" height="401" filter="url(#f)" opacity=".6"/>"#
            )
        });
        let xml = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="647" height="401">
               <rect width="647" height="401" fill="navy"/>{noise}
               <rect x="{x}" y="10" width="20" height="20" fill="red"/></svg>"#
        );
        let url = ServoUrl::parse(&format!("data:image/svg+xml,noise{index}")).unwrap();
        let id = decode_svg(&cache, &url, xml.as_bytes());
        let start = std::time::Instant::now();
        let actual = loop {
            handle_pending_key_requests(&cache, &keys);
            if let RasterizationResult::Image(frame) =
                cache.rasterize_vector_image(id, size, Some(owner))
            {
                break frame;
            }
            assert!(start.elapsed() < Duration::from_secs(12), "噪声层绘制超时");
            std::thread::sleep(Duration::from_millis(3));
        };
        let tree =
            resvg::usvg::Tree::from_str(&xml, &Default::default(), &Default::default()).unwrap();
        let mut reference = Pixmap::new(647, 401).unwrap();
        resvg::render(&tree, Transform::identity(), &mut reference.as_mut());
        let max_delta = actual
            .bytes
            .iter()
            .zip(reference.data())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(max_delta <= 2, "第 {index} 帧最大通道差 {max_delta}");
        cache.evict_rasterized_image(&owner);
    }
    cache.remove_rasterized_image(&owner);
    cache.clear();
}

#[test]
fn inline_svg_shadow_background_tracks_content_and_foreground() {
    use resvg::tiny_skia::{Pixmap, Transform};

    let (cache, keys) = create_test_image_cache();
    let owner = Uuid::nil();
    let size = webrender_api::units::DeviceIntSize::new(960, 540);
    // 依次建立回退帧、建立投影层、仅移动前景、修改渐变、投影参数和几何变换。
    for (index, (x, stop, dx, offset)) in [
        (2, "blue", 4, 0),
        (10, "blue", 4, 0),
        (100, "blue", 4, 0),
        (100, "lime", 4, 0),
        (100, "lime", 30, 0),
        (100, "lime", 30, 45),
    ]
    .into_iter()
    .enumerate()
    {
        let xml = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="960" height="540">
              <defs>
                <linearGradient id="g"><stop stop-color="navy"/><stop offset="1" stop-color="{stop}"/></linearGradient>
                <clipPath id="window"><rect x="2.5" y="2" width="950" height="534"/></clipPath>
                <filter id="f"><feDropShadow dx="{dx}" dy="4" stdDeviation="3"/></filter>
              </defs>
              <g clip-path="url(#window)">
                <rect width="960" height="540" fill="url(#g)"/>
                <rect x="5" y="30" width="20" height="20" fill="green"/>
                <g transform="translate({offset} 0)" filter="url(#f)">
                  <rect x="210" y="90" width="500" height="300" fill="orange"/>
                </g>
                <g opacity="0"><rect width="960" height="540" fill="black"/></g>
                <rect x="{x}" y="20" width="26" height="60" fill="red"/>
                <path d="M4 35 H420" stroke="white" stroke-width="2"/>
                <rect x="300" y="170" width="90" height="10" fill="yellow"/>
                <rect x="400" y="170" width="90" height="10" fill="pink"/>
              </g></svg>"#
        );
        let url = ServoUrl::parse(&format!("data:image/svg+xml,shadow{index}")).unwrap();
        let id = decode_svg(&cache, &url, xml.as_bytes());
        let start = std::time::Instant::now();
        let actual = loop {
            handle_pending_key_requests(&cache, &keys);
            if let RasterizationResult::Image(frame) =
                cache.rasterize_vector_image(id, size, Some(owner))
            {
                break frame;
            }
            assert!(start.elapsed() < Duration::from_secs(12), "投影绘制超时");
            std::thread::sleep(Duration::from_millis(3));
        };
        let tree =
            resvg::usvg::Tree::from_str(&xml, &Default::default(), &Default::default()).unwrap();
        let mut reference = Pixmap::new(960, 540).unwrap();
        resvg::render(&tree, Transform::identity(), &mut reference.as_mut());
        let max_delta = actual
            .bytes
            .iter()
            .zip(reference.data())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(max_delta <= 2, "第 {index} 帧最大通道差 {max_delta}");
        cache.evict_rasterized_image(&owner);
    }
    cache.remove_rasterized_image(&owner);
    cache.clear();
}

#[test]
fn inline_svg_non_rectangular_clip_keeps_hole_and_mask() {
    let (frame, reference) = render_large_inline_svg(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="480" height="270">
          <clipPath id="c"><path clip-rule="evenodd" d="M0 0H480V270H0Z M180 70H300V200H180Z"/></clipPath>
          <filter id="f"><feDropShadow dx="10" dy="10" stdDeviation="4"/></filter>
          <mask id="m"><rect width="240" height="270" fill="white"/></mask>
          <g clip-path="url(#c)">
            <rect width="480" height="270" fill="gray"/>
            <rect width="480" height="270" fill="lime" mask="url(#m)"/>
            <rect x="130" y="60" width="210" height="180" fill="red" filter="url(#f)"/>
            <rect x="30" y="0" width="10" height="10"/>
            <rect x="50" y="0" width="10" height="10"/>
            <rect x="70" y="0" width="10" height="10"/>
            <rect x="90" y="0" width="10" height="10"/>
            <rect x="110" y="0" width="10" height="10"/>
          </g></svg>"#,
        960,
        540,
    );
    assert_eq!(frame.bytes[4 * (270 * 960 + 480) + 3], 0);
    assert!(frame.bytes.as_slice() == reference.data());
}

#[test]
fn inline_svg_viewbox_uses_layout_viewport_and_preserves_alignment() {
    // 宽画布中的竖版图。固有尺寸本身也包含留白，不能再缩放一次留白。
    for (mode, left, right) in [
        ("", 330, 630),
        ("preserveAspectRatio='xMinYMax meet'", 0, 300),
        ("preserveAspectRatio='xMaxYMin meet'", 660, 960),
        ("preserveAspectRatio='xMidYMid slice'", 0, 960),
        ("preserveAspectRatio='none'", 0, 960),
    ] {
        let xml = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="480" height="270"
              viewBox="10 20 100 200" {mode}>
              <rect x="10" y="20" width="100" height="200" fill="blue"/>
              <rect x="10" y="20" width="100" height="20" fill="red"/>
            </svg>"#
        );
        let (actual, _) = render_large_inline_svg(&xml, 960, 600);
        let pixel = |x: usize, y: usize| {
            let start = 4 * (y * 960 + x);
            &actual.bytes[start..start + 4]
        };
        for x in 0..960 {
            let alpha = if (left..right).contains(&x) { 255 } else { 0 };
            assert_eq!(pixel(x, 300)[3], alpha, "{mode} 横坐标 {x}");
        }
        let top = if mode.contains("slice") {
            [0, 0, 255, 255]
        } else {
            [255, 0, 0, 255]
        };
        assert_eq!(pixel(left + 20, 10), top, "{mode} 顶部颜色");
    }
}

#[test]
fn inline_svg_polygon_clip_crosses_bands_without_seams() {
    let (frame, reference) = render_large_inline_svg(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="480" height="270">
          <clipPath id="c"><polygon points="80,0 400,0 440,270 40,270"/></clipPath>
          <rect width="480" height="270" fill="navy"/>
          <g clip-path="url(#c)">
            <rect width="480" height="270" fill="pink"/>
            <path d="M25 0 L460 270" stroke="white" stroke-width="4"/>
          </g>
          <rect x="30" y="0" width="10" height="10"/>
          <rect x="50" y="0" width="10" height="10"/>
          <rect x="70" y="0" width="10" height="10"/>
          <rect x="90" y="0" width="10" height="10"/>
          <rect x="110" y="0" width="10" height="10"/>
          <rect x="130" y="0" width="10" height="10"/>
        </svg>"#,
        961,
        541,
    );
    for y in 0..541 {
        let start = 4 * y * 961;
        let delta: usize = frame.bytes[start..start + 4 * 961]
            .iter()
            .zip(&reference.data()[start..start + 4 * 961])
            .map(|(a, b)| usize::from(a.abs_diff(*b)))
            .sum();
        assert!(delta < 1500, "第 {y} 行颜色偏差 {delta}");
    }
}

#[test]
fn inline_svg_smil_keeps_time_across_snapshots_and_restarts_on_click() {
    let (cache, keys) = create_test_image_cache();
    let owner = Uuid::nil();
    let size = webrender_api::units::DeviceIntSize::new(100, 30);
    let origin = mock_origin();
    let svg = |n| {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="30">
              <g><animateTransform attributeName="transform" type="translate"
                 values="0 0;80 0" dur="4s" repeatCount="indefinite"/>
                 <rect width="10" height="10" fill="blue"/></g>
              <rect x="{n}" y="20" width="4" height="4" fill="red"/>
            </svg>"#
        )
        .into_bytes()
    };
    cache.set_displayed_images(&[], 10.0);
    for (n, (time, generation, expected)) in [
        (10.0, 0, 0),
        (11.0, 0, 20),
        (12.0, 0, 40),
        (12.5, 1, 0),
        (13.5, 1, 20),
    ]
    .into_iter()
    .enumerate()
    {
        let url =
            ServoUrl::parse(&format!("data:image/svg+xml,test{n}#{owner}-{generation}")).unwrap();
        cache.set_displayed_images(&[], time);
        if n == 0 {
            decode_svg(&cache, &url, &svg(n));
        } else {
            cache.prepare_inline_svg(owner, url.clone(), &origin, svg(n));
        }
        let start = std::time::Instant::now();
        let image = loop {
            handle_pending_key_requests(&cache, &keys);
            if let Some(net_traits::image_cache::Image::Vector(vector)) =
                cache.get_image(url.clone(), origin.clone(), None)
                && let RasterizationResult::Image(frame) =
                    cache.rasterize_vector_image(vector.id, size, Some(owner))
            {
                break frame;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "等待快照超时");
            std::thread::sleep(Duration::from_millis(3));
        };
        let x = image.bytes[..400]
            .chunks_exact(4)
            .position(|c| c == [0, 0, 255, 255]);
        assert_eq!(x, Some(expected), "时间 {time} 点击序号 {generation}");
        cache.evict_completed_image(&url, &origin, &None);
        cache.evict_rasterized_image(&owner);
    }
    cache.remove_rasterized_image(&owner);
    cache.clear();
}

#[test]
fn svg_axis_transform_keeps_other_axis_and_moves_between_keyframes() {
    let (cache, id, frame) = load_svg_frame(br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">
       <style>.slide{animation:move 2s linear infinite}
       @keyframes move{from{transform:translateX(0px) scaleY(2)}to{transform:translateX(12px) scaleY(2)}}</style>
       <rect class="slide" width="4" height="2" fill="red"/></svg>"#);
    let key = frame.id.unwrap();
    assert_eq!(&frame.bytes[240..244], &[255, 0, 0, 255]);
    cache.set_displayed_images(&[key], 0.0);
    assert!(cache.advance_svg_animations(1.0));
    wait_for_svg_pixel(&*cache, id, key, 7, [255, 0, 0, 255]);
    wait_for_svg_pixel(&*cache, id, key, 1, [0; 4]);
    wait_for_svg_pixel(&*cache, id, key, 11, [0; 4]);
}
