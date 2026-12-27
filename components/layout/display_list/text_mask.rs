/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! 文字裁剪复用排版后的字形编号、字体实例和基线。颜色与渐变仍由 WebRender 绘制。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use crate::style_ext::ComputedValuesExt;
use resvg::tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};
use skrifa::{DrawMemory, GlyphId, PathSink};

use super::{
    Au, BuilderForBoxFragment, ClipChainId, DeviceIntSize, DisplayListBuilder, Fragment,
    GlyphInstance, LayoutRect, PhysicalPoint, TextFragment, TraversalState, Visibility,
    collect_glyphs, wr,
};

struct Pen<'a> {
    path: &'a mut PathBuilder,
    x: f32,
    y: f32,
}

impl PathSink for Pen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.path.move_to(self.x + x, self.y - y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.path.line_to(self.x + x, self.y - y);
    }

    fn quad_to(&mut self, a: f32, b: f32, x: f32, y: f32) {
        self.path
            .quad_to(self.x + a, self.y - b, self.x + x, self.y - y);
    }

    fn curve_to(&mut self, a: f32, b: f32, c: f32, d: f32, x: f32, y: f32) {
        self.path.cubic_to(
            self.x + a,
            self.y - b,
            self.x + c,
            self.y - d,
            self.x + x,
            self.y - y,
        );
    }

    fn close(&mut self) {
        self.path.close();
    }
}

struct Run<'a> {
    fragment: &'a TextFragment,
    glyphs: Vec<GlyphInstance>,
}

fn gather<'a>(children: &'a [Fragment], origin: PhysicalPoint<Au>, runs: &mut Vec<Run<'a>>) {
    for child in children {
        match child {
            Fragment::Text(text) => {
                let Some(slice) = &text.shaped_text_slice else {
                    continue;
                };
                let style = text.style();
                if style.get_inherited_box().visibility != Visibility::Visible {
                    continue;
                }
                let rect = text.base.rect().translate(origin.to_vector());
                let metrics = text.font.metrics(style.typographic_mode());
                let baseline = text.orientation.line_left_and_line_over_corner(&rect)
                    + text
                        .orientation
                        .line_under_offset_to_physical(metrics.ascent);
                let mut glyphs = Vec::new();
                collect_glyphs(
                    &mut glyphs,
                    slice,
                    baseline,
                    text.orientation,
                    text.justification_adjustment,
                );
                runs.push(Run {
                    fragment: text,
                    glyphs,
                });
            },
            Fragment::Positioning(line) => {
                gather(
                    &line.children,
                    origin + line.base.rect().origin.to_vector(),
                    runs,
                );
            },
            Fragment::Box(child) | Fragment::Float(child) => {
                gather(
                    &child.children,
                    origin + child.content_rect().origin.to_vector(),
                    runs,
                );
            },
            _ => {},
        }
    }
}

fn rasterize(
    runs: &[Run<'_>],
    rect: LayoutRect,
    size: DeviceIntSize,
    stroke: f32,
) -> Option<Vec<u8>> {
    let mut path = PathBuilder::new();
    for run in runs {
        let scaler = run.fragment.font.outline_scaler();
        for glyph in &run.glyphs {
            let Some(outline) = scaler.outline(GlyphId::new(glyph.index)) else {
                continue;
            };
            let mut pen = Pen {
                path: &mut path,
                x: glyph.point.x - rect.min.x,
                y: glyph.point.y - rect.min.y,
            };
            outline.draw(DrawMemory::Scratch, &mut pen).ok()?;
        }
    }
    let path = path.finish()?;
    let mut pixmap = Pixmap::new(size.width as u32, size.height as u32)?;
    let transform = Transform::from_scale(
        size.width as f32 / rect.width(),
        size.height as f32 / rect.height(),
    );
    let mut paint = Paint::default();
    paint.set_color_rgba8(255, 255, 255, 255);
    if stroke > 0. {
        let line = Stroke {
            width: stroke,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &line, transform, None);
    } else {
        pixmap.fill_path(&path, &paint, FillRule::Winding, transform, None);
    }
    Some(pixmap.take())
}

fn mask_image(
    builder: &mut DisplayListBuilder,
    runs: &[Run<'_>],
    rect: LayoutRect,
    stroke: f32,
) -> Option<wr::ImageKey> {
    if runs.is_empty() || rect.is_empty() {
        return None;
    }
    // 按设备像素栅格化，限制极长标题或异常 CSS 尺寸的瞬时内存。
    let scale = builder
        .device_pixel_ratio
        .get()
        .min(4096. / rect.width().max(rect.height()));
    let size = DeviceIntSize::new(
        (rect.width() * scale).ceil() as i32,
        (rect.height() * scale).ceil() as i32,
    );
    if size.width <= 0 || size.height <= 0 || size.area() > 4 * 1024 * 1024 {
        return None;
    }
    let mut hash = DefaultHasher::new();
    size.hash(&mut hash);
    rect.width().to_bits().hash(&mut hash);
    rect.height().to_bits().hash(&mut hash);
    stroke.to_bits().hash(&mut hash);
    for run in runs {
        run.fragment.font_key.hash(&mut hash);
        run.glyphs.len().hash(&mut hash);
        for glyph in &run.glyphs {
            glyph.index.hash(&mut hash);
            (glyph.point.x - rect.min.x).to_bits().hash(&mut hash);
            (glyph.point.y - rect.min.y).to_bits().hash(&mut hash);
        }
    }
    let image = builder
        .image_resolver
        .image_cache
        .layout_mask(hash.finish(), size, &mut || {
            rasterize(runs, rect, size, stroke)
        })?;
    builder.image_keys.push(image);
    Some(image)
}

pub(super) fn background(
    fb: &BuilderForBoxFragment,
    builder: &mut DisplayListBuilder,
    state: &TraversalState,
) -> ClipChainId {
    let origin = fb.containing_block_origin + fb.fragment.content_rect().origin.to_vector();
    let mut runs = Vec::new();
    gather(&fb.fragment.children, origin, &mut runs);
    let spatial = builder.spatial_id(state.spatial_id);
    let parent = builder.clip_chain_id(state.clip_id);
    let rect = fb.border_rect;
    let clip = match mask_image(builder, &runs, rect, 0.) {
        Some(image) => builder.wr().define_clip_image_mask(
            spatial,
            wr::ImageMask { image, rect },
            &[],
            wr::FillRule::Nonzero,
        ),
        None => builder.wr().define_clip_rect(spatial, LayoutRect::zero()),
    };
    let parent = (parent != ClipChainId::INVALID).then_some(parent);
    builder.wr().define_clip_chain(parent, [clip])
}

/// WebRender 的矩形与图像快速路径不接受图像蒙版。只在隔离层上合成文字裁剪。
pub(super) fn begin_layer(builder: &mut DisplayListBuilder, common: &mut wr::CommonItemProperties) {
    builder.wr().push_stacking_context(
        common.spatial_id,
        wr::PrimitiveFlags::default(),
        Some(common.clip_chain_id),
        wr::TransformStyle::Flat,
        wr::MixBlendMode::Normal,
        &[],
        &[],
        wr::RasterSpace::Screen,
        wr::StackingContextFlags::FORCED_ISOLATION,
        None,
    );
    common.clip_chain_id = ClipChainId::INVALID;
}

pub(super) fn stroke(
    fragment: &TextFragment,
    builder: &mut DisplayListBuilder,
    common: &wr::CommonItemProperties,
    rect: LayoutRect,
    glyphs: Vec<GlyphInstance>,
    width: f32,
    color: wr::ColorF,
) {
    let bounds = rect.inflate(width + rect.height() * 0.35, width + rect.height() * 0.35);
    let run = Run { fragment, glyphs };
    if let Some(key) = mask_image(builder, &[run], bounds, width) {
        builder.wr().push_image(
            common,
            bounds,
            wr::ImageRendering::Auto,
            wr::AlphaType::PremultipliedAlpha,
            key,
            color,
        );
    }
}
