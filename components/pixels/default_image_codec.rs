/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::io::Cursor;
use std::num::NonZeroU32;
use std::time::Duration;
use std::{cmp, fmt};

use image::codecs::{bmp, gif, ico, jpeg, png, webp};
use image::metadata::LoopCount;
use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageResult, Limits};
use log::debug;
use weezl::{BitOrder, decode::Decoder as LzwDecoder};

use crate::cur_decoder::RustIcoDecoder;
use crate::{
    DecodedRasterImage, ImageCodec, ImageFrame, ImageMetadata, PixelFormat, Repeat,
    detect_image_format, rgba8_premultiply_inplace,
};

/// Image formats supported by Servo
#[derive(Debug)]
pub enum ImageFormat {
    Gif,
    Jpeg,
    Png,
    WebP,
    Bmp,
    Ico,
    Cur,
}

impl fmt::Display for ImageFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self)
    }
}

enum GenericImageDecoder<'a> {
    Apng(Box<png::ApngDecoder<Cursor<&'a [u8]>>>),
    Png(Box<png::PngDecoder<Cursor<&'a [u8]>>>),
    Gif(Box<gif::GifDecoder<Cursor<&'a [u8]>>>),
    Webp(Box<webp::WebPDecoder<Cursor<&'a [u8]>>>),
    Jpeg(Box<jpeg::JpegDecoder<Cursor<&'a [u8]>>>),
    Bmp(Box<bmp::BmpDecoder<Cursor<&'a [u8]>>>),
    Ico(Box<ico::IcoDecoder<Cursor<&'a [u8]>>>),
    Cur(Box<RustIcoDecoder>),
}

impl<'a> std::fmt::Debug for GenericImageDecoder<'a> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Apng(_) => f.debug_tuple("Apng").finish(),
            Self::Png(_) => f.debug_tuple("Png").finish(),
            Self::Gif(_) => f.debug_tuple("Gif").finish(),
            Self::Webp(_) => f.debug_tuple("Webp").finish(),
            Self::Jpeg(_) => f.debug_tuple("Jpeg").finish(),
            Self::Bmp(_) => f.debug_tuple("Bmp").finish(),
            Self::Ico(_) => f.debug_tuple("Ico").finish(),
            Self::Cur(_) => f.debug_tuple("Cur").finish(),
        }
    }
}

impl<'a> GenericImageDecoder<'a> {
    fn is_animated(&self) -> bool {
        match &self {
            GenericImageDecoder::Apng(_) | GenericImageDecoder::Gif(_) => true,
            GenericImageDecoder::Webp(decoder) => decoder.has_animation(),
            GenericImageDecoder::Png(_)
            | GenericImageDecoder::Jpeg(_)
            | GenericImageDecoder::Bmp(_)
            | GenericImageDecoder::Cur(_)
            | GenericImageDecoder::Ico(_) => false,
        }
    }
}

/// Notice that we implement methods that are implemented by default. However, these methods are necessary as the default implementation
/// will return not correct defaults.
impl<'a> image::ImageDecoder for GenericImageDecoder<'a> {
    fn dimensions(&self) -> (u32, u32) {
        match self {
            GenericImageDecoder::Apng(_) => {
                unreachable!("Animated image should never go into non-animated values")
            },
            GenericImageDecoder::Png(d) => d.dimensions(),
            GenericImageDecoder::Gif(d) => d.dimensions(),
            GenericImageDecoder::Webp(d) => d.dimensions(),
            GenericImageDecoder::Jpeg(d) => d.dimensions(),
            GenericImageDecoder::Bmp(d) => d.dimensions(),
            GenericImageDecoder::Ico(d) => d.dimensions(),
            GenericImageDecoder::Cur(d) => d.dimensions(),
        }
    }

    fn color_type(&self) -> image::ColorType {
        match self {
            GenericImageDecoder::Apng(_) => {
                unreachable!("Animated image should never go into non-animated values")
            },
            GenericImageDecoder::Png(d) => d.color_type(),
            GenericImageDecoder::Gif(d) => d.color_type(),
            GenericImageDecoder::Webp(d) => d.color_type(),
            GenericImageDecoder::Jpeg(d) => d.color_type(),
            GenericImageDecoder::Bmp(d) => d.color_type(),
            GenericImageDecoder::Ico(d) => d.color_type(),
            GenericImageDecoder::Cur(d) => d.color_type(),
        }
    }

    fn read_image(self, buf: &mut [u8]) -> ImageResult<()>
    where
        Self: Sized,
    {
        match self {
            GenericImageDecoder::Apng(_) => {
                unreachable!("Animated image should never go into non-animated values")
            },
            GenericImageDecoder::Png(d) => d.read_image(buf),
            GenericImageDecoder::Gif(d) => d.read_image(buf),
            GenericImageDecoder::Webp(d) => d.read_image(buf),
            GenericImageDecoder::Jpeg(d) => d.read_image(buf),
            GenericImageDecoder::Bmp(d) => d.read_image(buf),
            GenericImageDecoder::Ico(d) => d.read_image(buf),
            GenericImageDecoder::Cur(d) => d.read_image(buf),
        }
    }

    fn read_image_boxed(self: Box<Self>, buf: &mut [u8]) -> ImageResult<()> {
        match *self {
            GenericImageDecoder::Apng(_) => {
                unreachable!("Animated image should never go into non-animated values")
            },
            GenericImageDecoder::Png(d) => d.read_image_boxed(buf),
            GenericImageDecoder::Gif(d) => d.read_image_boxed(buf),
            GenericImageDecoder::Webp(d) => d.read_image_boxed(buf),
            GenericImageDecoder::Jpeg(d) => d.read_image_boxed(buf),
            GenericImageDecoder::Bmp(d) => d.read_image_boxed(buf),
            GenericImageDecoder::Ico(d) => d.read_image_boxed(buf),
            GenericImageDecoder::Cur(d) => d.read_image_boxed(buf),
        }
    }

    fn icc_profile(&mut self) -> ImageResult<Option<Vec<u8>>> {
        match self {
            GenericImageDecoder::Apng(_) => {
                unreachable!("Animated image should never go into non-animated values")
            },
            GenericImageDecoder::Png(d) => d.icc_profile(),
            GenericImageDecoder::Gif(d) => d.icc_profile(),
            GenericImageDecoder::Webp(d) => d.icc_profile(),
            GenericImageDecoder::Jpeg(d) => d.icc_profile(),
            GenericImageDecoder::Bmp(d) => d.icc_profile(),
            GenericImageDecoder::Ico(d) => d.icc_profile(),
            GenericImageDecoder::Cur(d) => d.icc_profile(),
        }
    }

    fn exif_metadata(&mut self) -> ImageResult<Option<Vec<u8>>> {
        match self {
            GenericImageDecoder::Apng(_) => {
                unreachable!("Animated image should never go into non-animated values")
            },
            GenericImageDecoder::Png(d) => d.exif_metadata(),
            GenericImageDecoder::Gif(d) => d.exif_metadata(),
            GenericImageDecoder::Webp(d) => d.exif_metadata(),
            GenericImageDecoder::Jpeg(d) => d.exif_metadata(),
            GenericImageDecoder::Bmp(d) => d.exif_metadata(),
            GenericImageDecoder::Ico(d) => d.exif_metadata(),
            GenericImageDecoder::Cur(d) => d.exif_metadata(),
        }
    }

    fn xmp_metadata(&mut self) -> ImageResult<Option<Vec<u8>>> {
        match self {
            GenericImageDecoder::Apng(_) => {
                unreachable!("Animated image should never go into non-animated values")
            },
            GenericImageDecoder::Png(d) => d.xmp_metadata(),
            GenericImageDecoder::Gif(d) => d.xmp_metadata(),
            GenericImageDecoder::Webp(d) => d.xmp_metadata(),
            GenericImageDecoder::Jpeg(d) => d.xmp_metadata(),
            GenericImageDecoder::Bmp(d) => d.xmp_metadata(),
            GenericImageDecoder::Ico(d) => d.xmp_metadata(),
            GenericImageDecoder::Cur(d) => d.xmp_metadata(),
        }
    }

    fn iptc_metadata(&mut self) -> ImageResult<Option<Vec<u8>>> {
        match self {
            GenericImageDecoder::Apng(_) => {
                unreachable!("Animated image should never go into non-animated values")
            },
            GenericImageDecoder::Png(d) => d.iptc_metadata(),
            GenericImageDecoder::Gif(d) => d.iptc_metadata(),
            GenericImageDecoder::Webp(d) => d.iptc_metadata(),
            GenericImageDecoder::Jpeg(d) => d.iptc_metadata(),
            GenericImageDecoder::Bmp(d) => d.iptc_metadata(),
            GenericImageDecoder::Ico(d) => d.iptc_metadata(),
            GenericImageDecoder::Cur(d) => d.iptc_metadata(),
        }
    }
}

/// See documentation on impl `image::ImageDecoder`
impl<'a> AnimationDecoder<'a> for GenericImageDecoder<'a> {
    fn into_frames(self) -> image::Frames<'a> {
        match self {
            GenericImageDecoder::Apng(decoder) => decoder.into_frames(),
            GenericImageDecoder::Gif(decoder) => decoder.into_frames(),
            GenericImageDecoder::Webp(decoder) => decoder.into_frames(),
            _ => unreachable!("Should never decode these images with animated decoder"),
        }
    }

    fn loop_count(&self) -> LoopCount {
        match self {
            GenericImageDecoder::Apng(decoder) => decoder.loop_count(),
            GenericImageDecoder::Gif(decoder) => decoder.loop_count(),
            GenericImageDecoder::Webp(decoder) => decoder.loop_count(),
            _ => unreachable!("Should never decode these images with animated decoder"),
        }
    }
}

fn decode_static_image(mut image_decoder: impl ImageDecoder) -> Option<DecodedRasterImage> {
    let orientation = image_decoder.orientation();

    let Ok(mut dynamic_image) = DynamicImage::from_decoder(image_decoder) else {
        debug!("Image decoding error");
        return None;
    };

    if let Ok(orientation) = orientation {
        dynamic_image.apply_orientation(orientation);
    }

    // Without an alpha channel every pixel is opaque, so premultiplying would change nothing.
    let has_alpha = dynamic_image.color().has_alpha();
    let mut rgba = dynamic_image.into_rgba8();

    // Store pre-multiplied data as that prevents having to do conversions of the data at later
    // times. This does cause an issue with some canvas APIs. See:
    // https://github.com/servo/servo/issues/40257
    let is_opaque = !has_alpha || rgba8_premultiply_inplace(&mut rgba);

    let frame = ImageFrame {
        delay: None,
        byte_range: 0..rgba.len(),
        width: rgba.width(),
        height: rgba.height(),
    };
    Some(DecodedRasterImage {
        metadata: ImageMetadata {
            width: rgba.width(),
            height: rgba.height(),
        },
        format: PixelFormat::RGBA8,
        frames: vec![frame],
        bytes: rgba.into_vec(),
        is_opaque,
        loop_count: None,
    })
}

fn decode_animated_image<'a, T>(animated_image_decoder: T) -> Option<DecodedRasterImage>
where
    T: AnimationDecoder<'a>,
{
    let mut width = 0;
    let mut height = 0;

    // This uses `map_while`, because the first non-decodable frame seems to
    // send the frame iterator into an infinite loop. See
    // <https://github.com/image-rs/image/issues/2442>.
    // Append each decoded frame directly to its final backing buffer. Keeping every
    // DynamicImage alive until the end doubles peak memory for large animations.
    let mut bytes = Vec::new();
    let mut total_number_of_bytes = 0;
    let mut is_opaque = true;
    let loop_count = match animated_image_decoder.loop_count() {
        LoopCount::Finite(repeat_time) => Repeat::Finite(repeat_time),
        LoopCount::Infinite => Repeat::Infinite,
    };
    let frames: Vec<ImageFrame> = animated_image_decoder
        .into_frames()
        .map_while(|decoded_frame| {
            let mut animated_frame = match decoded_frame {
                Ok(decoded_frame) => decoded_frame,
                Err(error) => {
                    debug!("decode Animated frame error: {error}");
                    return None;
                },
            };

            // Store pre-multiplied data as that prevents having to do conversions of the data at later
            // times. This does cause an issue with some canvas APIs. See:
            // https://github.com/servo/servo/issues/40257
            is_opaque = rgba8_premultiply_inplace(animated_frame.buffer_mut()) && is_opaque;

            let frame_start = total_number_of_bytes;
            let frame_bytes = animated_frame.buffer();
            let frame_end = total_number_of_bytes + frame_bytes.len();
            bytes.extend_from_slice(frame_bytes);
            total_number_of_bytes = frame_end;

            // The image size should be at least as large as the largest frame.
            let frame_width = animated_frame.buffer().width();
            let frame_height = animated_frame.buffer().height();
            width = cmp::max(width, frame_width);
            height = cmp::max(height, frame_height);

            let frame = ImageFrame {
                byte_range: frame_start..total_number_of_bytes,
                delay: Some(Duration::from(animated_frame.delay())),
                width: frame_width,
                height: frame_height,
            };

            Some(frame)
        })
        .collect();

    if frames.is_empty() {
        debug!("Animated Image decoding error");
        return None;
    }

    Some(DecodedRasterImage {
        metadata: ImageMetadata { width, height },
        frames,
        format: PixelFormat::RGBA8,
        bytes,
        is_opaque,
        loop_count: Some(loop_count),
    })
}

/// GIF encoders in the wild use both GIF and TIFF LZW code-width transitions.
///
/// The default image-rs GIF decoder only accepts the GIF transition rule. Retry streams that
/// fail with TIFF's one-code-later transition, which Chromium and other browser decoders accept.
fn decode_gif_image(buffer: &[u8]) -> Option<DecodedRasterImage> {
    const MAX_DECODED_BYTES: usize = 256 * 1024 * 1024;

    let mut options = gif_format::DecodeOptions::new();
    options.skip_frame_decoding(true);
    options.set_color_output(gif_format::ColorOutput::Indexed);
    let mut decoder = options.read_info(Cursor::new(buffer)).ok()?;
    let width = u32::from(decoder.width());
    let height = u32::from(decoder.height());
    let frame_bytes = usize::try_from(width.checked_mul(height)?.checked_mul(4)?).ok()?;
    if width == 0 || height == 0 || frame_bytes > MAX_DECODED_BYTES {
        return None;
    }

    let global_palette = decoder.global_palette().map(<[u8]>::to_vec);
    let loop_count = match decoder.repeat() {
        gif_format::Repeat::Infinite | gif_format::Repeat::Finite(0) => Repeat::Infinite,
        gif_format::Repeat::Finite(count) => Repeat::Finite(NonZeroU32::new(u32::from(count))?),
    };
    let mut canvas = vec![0; frame_bytes];
    let mut previous_disposal = gif_format::DisposalMethod::Any;
    let mut previous_rect = (0u32, 0u32, 0u32, 0u32);
    let mut restore_canvas = None;
    let mut bytes = Vec::new();
    let mut frames = Vec::new();

    while let Some(frame) = decoder.read_next_frame().ok()? {
        let (left, top, previous_width, previous_height) = previous_rect;
        match previous_disposal {
            gif_format::DisposalMethod::Background => {
                for y in top..top.saturating_add(previous_height).min(height) {
                    let start = ((y * width + left) * 4) as usize;
                    let end =
                        ((y * width + left.saturating_add(previous_width).min(width)) * 4) as usize;
                    canvas[start..end].fill(0);
                }
            },
            gif_format::DisposalMethod::Previous => {
                if let Some(previous) = restore_canvas.take() {
                    canvas = previous;
                }
            },
            gif_format::DisposalMethod::Any | gif_format::DisposalMethod::Keep => {},
        }

        let frame_left = u32::from(frame.left);
        let frame_top = u32::from(frame.top);
        let frame_width = u32::from(frame.width);
        let frame_height = u32::from(frame.height);
        if frame_width == 0 || frame_height == 0 {
            return None;
        }
        let Some(palette) = frame.palette.as_deref().or(global_palette.as_deref()) else {
            return None;
        };
        let expected_pixels = usize::try_from(frame_width.checked_mul(frame_height)?).ok()?;
        if expected_pixels.checked_mul(4)? > MAX_DECODED_BYTES {
            return None;
        }
        let Some((&minimum_code_size, compressed)) = frame.buffer.split_first() else {
            return None;
        };
        let indices = decode_gif_lzw(compressed, minimum_code_size, expected_pixels)?;
        let indices = deinterlace_gif_frame(indices, frame_width, frame_height, frame.interlaced)?;
        let restore_before_next_frame =
            (frame.dispose == gif_format::DisposalMethod::Previous).then(|| canvas.clone());

        for (index, color_index) in indices.into_iter().enumerate() {
            let palette_offset = usize::from(color_index) * 3;
            if palette_offset + 2 >= palette.len() {
                return None;
            }
            let x = frame_left + (index as u32 % frame_width);
            let y = frame_top + (index as u32 / frame_width);
            if x >= width || y >= height {
                continue;
            }
            if frame.transparent == Some(color_index) {
                continue;
            }
            let offset = ((y * width + x) * 4) as usize;
            canvas[offset..offset + 4].copy_from_slice(&[
                palette[palette_offset],
                palette[palette_offset + 1],
                palette[palette_offset + 2],
                255,
            ]);
        }

        if bytes.len().checked_add(frame_bytes)? > MAX_DECODED_BYTES {
            return None;
        }
        let start = bytes.len();
        bytes.extend_from_slice(&canvas);
        frames.push(ImageFrame {
            delay: Some(Duration::from_millis(u64::from(frame.delay) * 10)),
            byte_range: start..bytes.len(),
            width,
            height,
        });
        restore_canvas = restore_before_next_frame;
        previous_disposal = frame.dispose;
        previous_rect = (frame_left, frame_top, frame_width, frame_height);
    }

    if frames.is_empty() {
        return None;
    }
    let is_opaque = rgba8_premultiply_inplace(&mut bytes);
    Some(DecodedRasterImage {
        metadata: ImageMetadata { width, height },
        format: PixelFormat::RGBA8,
        bytes,
        frames,
        is_opaque,
        loop_count: Some(loop_count),
    })
}

fn decode_gif_lzw(
    compressed: &[u8],
    minimum_code_size: u8,
    expected_pixels: usize,
) -> Option<Vec<u8>> {
    fn decode_with(
        mut decoder: LzwDecoder,
        compressed: &[u8],
        expected_pixels: usize,
    ) -> Option<Vec<u8>> {
        let mut output = vec![0; expected_pixels];
        let (mut input_offset, mut output_offset) = (0, 0);
        while input_offset < compressed.len() && output_offset < expected_pixels {
            let result =
                decoder.decode_bytes(&compressed[input_offset..], &mut output[output_offset..]);
            input_offset += result.consumed_in;
            output_offset += result.consumed_out;
            match result.status.ok()? {
                weezl::LzwStatus::Done => break,
                weezl::LzwStatus::NoProgress
                    if result.consumed_in == 0 && result.consumed_out == 0 =>
                {
                    break;
                },
                weezl::LzwStatus::Ok | weezl::LzwStatus::NoProgress => {
                    if result.consumed_in == 0 && result.consumed_out == 0 {
                        break;
                    }
                },
            }
        }
        (output_offset == expected_pixels).then_some(output)
    }

    decode_with(
        LzwDecoder::new(BitOrder::Lsb, minimum_code_size),
        compressed,
        expected_pixels,
    )
    .or_else(|| {
        decode_with(
            LzwDecoder::with_tiff_size_switch(BitOrder::Lsb, minimum_code_size),
            compressed,
            expected_pixels,
        )
    })
}

fn deinterlace_gif_frame(
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    interlaced: bool,
) -> Option<Vec<u8>> {
    if !interlaced {
        return Some(pixels);
    }
    let width = usize::try_from(width).ok()?;
    let height = usize::try_from(height).ok()?;
    let mut output = vec![0; pixels.len()];
    let mut source_row: usize = 0;
    for (start, step) in [(0, 8), (4, 8), (2, 4), (1, 2)] {
        for row in (start..height).step_by(step) {
            let source_start = source_row.checked_mul(width)?;
            let target_start = row.checked_mul(width)?;
            output[target_start..target_start + width]
                .copy_from_slice(&pixels[source_start..source_start + width]);
            source_row += 1;
        }
    }
    (source_row == height).then_some(output)
}

#[derive(Default)]
pub struct DefaultImageCodec;

impl DefaultImageCodec {
    fn make_decoder<'a>(
        format: ImageFormat,
        buffer: &'a [u8],
    ) -> ImageResult<GenericImageDecoder<'a>> {
        let reader = Cursor::new(buffer);
        let decoder = match format {
            ImageFormat::Png => {
                let limits = Limits::default();
                let png_decoder = png::PngDecoder::with_limits(reader, limits)?;
                if png_decoder.is_apng().unwrap_or_default() {
                    let decoder = png_decoder.apng()?;
                    GenericImageDecoder::Apng(Box::new(decoder))
                } else {
                    GenericImageDecoder::Png(Box::new(png_decoder))
                }
            },
            ImageFormat::Gif => GenericImageDecoder::Gif(Box::new(gif::GifDecoder::new(reader)?)),
            ImageFormat::WebP => {
                GenericImageDecoder::Webp(Box::new(webp::WebPDecoder::new(reader)?))
            },
            ImageFormat::Jpeg => {
                GenericImageDecoder::Jpeg(Box::new(jpeg::JpegDecoder::new(reader)?))
            },
            ImageFormat::Bmp => GenericImageDecoder::Bmp(Box::new(bmp::BmpDecoder::new(reader)?)),
            ImageFormat::Ico => GenericImageDecoder::Ico(Box::new(ico::IcoDecoder::new(reader)?)),
            ImageFormat::Cur => GenericImageDecoder::Cur(Box::new(RustIcoDecoder::new(reader)?)),
        };
        Ok(decoder)
    }
}

impl ImageCodec for DefaultImageCodec {
    fn decode_image(&self, buffer: &[u8]) -> Option<DecodedRasterImage> {
        let image_fmt_result = detect_image_format(buffer);
        match image_fmt_result {
            Err(msg) => {
                debug!("{}", msg);
                None
            },
            Ok(ImageFormat::Gif) => decode_gif_image(buffer),
            Ok(format) => {
                let Ok(image_decoder) = Self::make_decoder(format, buffer) else {
                    return None;
                };

                if image_decoder.is_animated() {
                    decode_animated_image(image_decoder)
                } else {
                    decode_static_image(image_decoder)
                }
            },
        }
    }
}
