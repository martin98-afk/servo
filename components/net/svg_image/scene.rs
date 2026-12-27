/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! 大幅动画中，普通矢量和简单几何裁剪可以按行并行。滤镜、蒙版和复合裁剪须完整绘制，
//! 不得把某一行带的边缘当作滤镜输入的边缘。

use std::sync::Arc;

use resvg::tiny_skia::{BlendMode, FillRule, Paint, Path, PathBuilder, Pixmap, Transform};
use resvg::usvg::{self, Group, Node};

use super::background::{self, Background};
use super::raster::{Layer, RenderGuard, for_bands, large_frame_pool};

// 只拆开单独包住全图的矩形裁剪。保留小数边缘和留白，非矩形或嵌套裁剪交给 resvg。
fn rectangle_clip(
    group: &Group,
    parent: Transform,
    target: &Pixmap,
) -> Option<Option<(Path, bool)>> {
    let clip = group.clip_path()?;
    let [Node::Path(path)] = clip.root().children() else {
        return None;
    };
    let ts = parent.pre_concat(clip.transform());
    let rect = path.data().bounds();
    if group.opacity().get() != 1.
        || group.mask().is_some()
        || !group.filters().is_empty()
        || group.blend_mode() != usvg::BlendMode::Normal
        || clip.clip_path().is_some()
        || !path.is_visible()
        || !matches!(path.fill()?.paint(), usvg::Paint::Color(_))
        || path.fill()?.opacity().get() != 1.
        || ts.kx != 0.
        || ts.ky != 0.
        || *path.data() != PathBuilder::from_rect(rect)
    {
        return None;
    }
    let r = rect.transform(ts)?;
    if r.left() <= 0.
        && r.top() <= 0.
        && r.right() >= target.width() as f32
        && r.bottom() >= target.height() as f32
    {
        return Some(None);
    }
    // 将裁剪范围外的部分一次性清空，避免逐像素处理整张透明度蒙版。
    let mut outline = PathBuilder::new();
    let canvas =
        resvg::tiny_skia::Rect::from_xywh(0., 0., target.width() as f32, target.height() as f32)?;
    outline.push_rect(canvas);
    outline.push_rect(r.intersect(&canvas)?);
    Some(Some((
        outline.finish()?,
        path.rendering_mode().use_shape_antialiasing(),
    )))
}

fn needs_full_layer(node: &Node) -> bool {
    match node {
        Node::Group(group) => {
            !group.filters().is_empty()
                || group.mask().is_some()
                || group.clip_path().is_some_and(|clip| {
                    clip.clip_path().is_some()
                        || !clip
                            .root()
                            .children()
                            .iter()
                            .all(|n| matches!(n, Node::Path(_)))
                })
                || group.children().iter().any(needs_full_layer)
        },
        Node::Text(text) => text.flattened().children().iter().any(needs_full_layer),
        Node::Image(_) => true,
        Node::Path(_) => false,
    }
}

fn paint_bands(layers: &[Layer], dst: &mut Pixmap) {
    if !layers.is_empty() {
        for_bands(dst, |mut band, top| {
            for layer in layers {
                if layer.area.bottom() + 2. >= top as f32
                    && layer.area.top() - 2. <= (top + band.height() as usize) as f32
                {
                    layer.draw(&mut band, top);
                }
            }
        });
    }
}

fn paint(
    layers: &[Layer],
    barriers: &[usize],
    parent: Transform,
    dst: &mut Pixmap,
    cache: Option<&mut Option<Arc<Background>>>,
) {
    let mut start = 0;
    let mut barriers = barriers.iter().copied().peekable();
    // 背景和投影共同复用。命中时仍从该组之后开始按原顺序绘制运动的前景。
    if let Some(cache) = cache {
        let old = cache.take();
        if let Some(&end) = barriers.peek()
            && layers[end].area.width() * layers[end].area.height() >= 128_000.
            && let Some(key) = background::key(&layers[..=end], parent, dst.width(), dst.height())
        {
            if let Some(previous) = old.filter(|bg| bg.key == key) {
                dst.data_mut().copy_from_slice(&previous.pixels);
                *cache = Some(previous);
            } else {
                paint_bands(&layers[..end], dst);
                layers[end].draw(&mut dst.as_mut(), 0);
                *cache = Some(Arc::new(Background {
                    key,
                    pixels: dst.data().to_vec(),
                }));
            }
            start = end + 1;
            barriers.next();
        }
    }
    for end in barriers.chain([layers.len()]) {
        paint_bands(&layers[start..end], dst);
        if let Some(layer) = layers.get(end) {
            layer.draw(&mut dst.as_mut(), 0);
        }
        start = end + 1;
    }
}

pub(crate) fn render(
    tree: &usvg::Tree,
    root: Transform,
    target: &mut Pixmap,
    cache: Option<&mut Option<Arc<Background>>>,
) -> Option<()> {
    let pixels = u64::from(target.width()) * u64::from(target.height());
    if !(512_000..=4_000_000).contains(&pixels)
        || target.height() < 256
        || !tree.patterns().is_empty()
    {
        return None;
    }
    let mut nodes = tree.root().children();
    let mut parent = root;
    let mut clip = None;
    while let [Node::Group(g)] = nodes {
        let ts = parent.pre_concat(g.transform());
        if g.should_isolate() {
            if clip.is_some() {
                return None;
            }
            clip = rectangle_clip(g, ts, target)?;
        }
        parent = ts;
        nodes = g.children();
    }
    if !(8..=4096).contains(&nodes.len())
        || (tree.filters().is_empty() && tree.clip_paths().is_empty() && nodes.len() < 32)
    {
        return None;
    }
    let mut layers = Vec::new();
    let mut barriers = Vec::new();
    for node in nodes {
        if let Node::Group(g) = node
            && g.opacity().get() == 0.
            && g.blend_mode() == usvg::BlendMode::Normal
        {
            continue;
        }
        let layer = Layer::new(node, parent, root, 1)?;
        if needs_full_layer(node) {
            if barriers.len() >= 8 {
                return None;
            }
            barriers.push(layers.len());
        }
        layers.push(layer);
    }
    if let Some(pool) = large_frame_pool() {
        pool.install(|| {
            let _guard = RenderGuard::enter();
            paint(&layers, &barriers, parent, target, cache);
        });
    } else {
        paint(&layers, &barriers, parent, target, cache);
    }
    if let Some((outline, anti_alias)) = clip {
        let paint = Paint {
            blend_mode: BlendMode::Clear,
            anti_alias,
            ..Paint::default()
        };
        target.fill_path(
            &outline,
            &paint,
            FillRule::EvenOdd,
            Transform::identity(),
            None,
        );
    }
    Some(())
}
