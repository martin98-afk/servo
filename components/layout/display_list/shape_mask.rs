/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! CSS polygon() 与 path() 共用一条局部轮廓，分别用于命中测试和合成层裁剪。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use kurbo::{BezPath, PathEl, Point, Shape};
use malloc_size_of::{MallocSizeOf, MallocSizeOfOps};
use resvg::tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Transform};
use style::values::computed::Length;
use style::values::computed::basic_shape::{BasicShape, PathOrShapeFunction};
use style::values::generics::basic_shape::FillRule as CssFillRule;
use style_traits::CssWriter;
use webrender_api::units::{DeviceIntSize, LayoutPoint, LayoutRect};

use super::{DisplayListBuilder, wr};

#[derive(Clone)]
pub(super) struct ShapeMask {
    path: BezPath,
    origin: LayoutPoint,
    even_odd: bool,
    key: u64,
}

impl MallocSizeOf for ShapeMask {
    fn size_of(&self, _: &mut MallocSizeOfOps) -> usize {
        std::mem::size_of_val(self.path.elements())
    }
}

impl ShapeMask {
    pub(super) fn resolve(shape: &BasicShape, rect: LayoutRect) -> Option<Self> {
        let mut hash = DefaultHasher::new();
        // 位置仅参与合成，平移不重新生成同一份蒙版。
        "css-clip".hash(&mut hash);
        let mut path = BezPath::new();
        let fill = match shape {
            BasicShape::Polygon(polygon) => {
                if polygon.coordinates.len() > 65536 {
                    return None;
                }
                let width = Length::new(rect.width());
                let height = Length::new(rect.height());
                for (i, coord) in polygon.coordinates.iter().enumerate() {
                    let x = coord.0.resolve(width).px();
                    let y = coord.1.resolve(height).px();
                    x.to_bits().hash(&mut hash);
                    y.to_bits().hash(&mut hash);
                    let point = Point::new(x as f64, y as f64);
                    if i == 0 {
                        path.move_to(point);
                    } else {
                        path.line_to(point);
                    }
                }
                if !path.is_empty() {
                    path.close_path();
                }
                polygon.fill
            },
            BasicShape::PathOrShape(PathOrShapeFunction::Path(css)) => {
                if css.path.commands().len() > 65536 {
                    return None;
                }
                let mut data = String::new();
                css.path
                    .to_css(&mut CssWriter::new(&mut data), false)
                    .ok()?;
                data.hash(&mut hash);
                // 填充时隐式闭合每个子路径，命中测试也要包含回到起点的边。
                let mut open = false;
                for &element in BezPath::from_svg(&data).ok()?.elements() {
                    if open && matches!(element, PathEl::MoveTo(_)) {
                        path.close_path();
                    }
                    open = !matches!(element, PathEl::ClosePath);
                    path.push(element);
                }
                if open {
                    path.close_path();
                }
                css.fill
            },
            _ => return None,
        };
        let even_odd = fill == CssFillRule::Evenodd;
        even_odd.hash(&mut hash);
        path.is_finite().then_some(Self {
            path,
            origin: rect.min,
            even_odd,
            key: hash.finish(),
        })
    }

    pub(super) fn contains(&self, point: LayoutPoint) -> bool {
        let offset = point - self.origin;
        let winding = self
            .path
            .winding(Point::new(offset.x as f64, offset.y as f64));
        if self.even_odd {
            winding % 2 != 0
        } else {
            winding != 0
        }
    }

    pub(super) fn bounds(&self) -> LayoutRect {
        let b = self.path.bounding_box();
        let rect = LayoutRect::new(
            LayoutPoint::new(b.x0 as f32, b.y0 as f32),
            LayoutPoint::new(b.x1 as f32, b.y1 as f32),
        );
        rect.translate(self.origin.to_vector())
    }

    fn rasterize(&self, size: DeviceIntSize) -> Option<Vec<u8>> {
        let b = self.path.bounding_box();
        let x = |pt: Point| ((pt.x - b.x0) * size.width as f64 / b.width()) as f32;
        let y = |pt: Point| ((pt.y - b.y0) * size.height as f64 / b.height()) as f32;
        let mut builder = PathBuilder::new();
        for &element in self.path.elements() {
            match element {
                PathEl::MoveTo(p) => builder.move_to(x(p), y(p)),
                PathEl::LineTo(p) => builder.line_to(x(p), y(p)),
                PathEl::QuadTo(a, p) => builder.quad_to(x(a), y(a), x(p), y(p)),
                PathEl::CurveTo(a, c, p) => builder.cubic_to(x(a), y(a), x(c), y(c), x(p), y(p)),
                PathEl::ClosePath => builder.close(),
            }
        }
        let mut pixels = Pixmap::new(size.width as u32, size.height as u32)?;
        let rule = if self.even_odd {
            FillRule::EvenOdd
        } else {
            FillRule::Winding
        };
        let mut paint = Paint::default();
        paint.set_color_rgba8(255, 255, 255, 255);
        pixels.fill_path(
            &builder.finish()?,
            &paint,
            rule,
            Transform::identity(),
            None,
        );
        Some(pixels.take())
    }

    pub(super) fn define_clip(
        &self,
        builder: &mut DisplayListBuilder,
        spatial: wr::SpatialId,
        rect: LayoutRect,
    ) -> wr::ClipId {
        // 大画布等比降低蒙版采样密度，长边限制 4096，面积约 400 万像素。
        let scale = builder
            .device_pixel_ratio
            .get()
            .min(4096. / rect.width().max(rect.height()))
            .min(2048. / (rect.width() * rect.height()).sqrt());
        let size = DeviceIntSize::new(
            (rect.width() * scale).ceil() as i32,
            (rect.height() * scale).ceil() as i32,
        );
        if rect.is_empty()
            || size.width <= 0
            || size.height <= 0
            || size.width > 4096
            || size.height > 4096
        {
            return builder.wr().define_clip_rect(spatial, LayoutRect::zero());
        }
        let mut hash = DefaultHasher::new();
        self.key.hash(&mut hash);
        size.hash(&mut hash);
        let Some(image) =
            builder
                .image_resolver
                .image_cache
                .layout_mask(hash.finish(), size, &mut || self.rasterize(size))
        else {
            return builder.wr().define_clip_rect(spatial, LayoutRect::zero());
        };
        builder.image_keys.push(image);
        builder.wr().define_clip_image_mask(
            spatial,
            wr::ImageMask { image, rect },
            &[],
            wr::FillRule::Nonzero,
        )
    }
}
