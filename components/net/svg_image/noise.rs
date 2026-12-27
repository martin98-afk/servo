/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! 过程噪声不读取源图。仅对不引用其他图像、蒙版或背景的独立图层复用像素。
use std::sync::Arc;

use super::raster::for_bands;
use malloc_size_of::{MallocSizeOf, MallocSizeOfOps};
use resvg::tiny_skia::{Pixmap, PixmapRef, Transform};
use resvg::usvg::filtra_types::{Filter, Input, Primitive};
use resvg::usvg::{self, Group, Node};

#[derive(PartialEq)]
struct Key {
    width: u32,
    height: u32,
    parent: Transform,
    transform: Transform,
    opacity: f32,
    bounds: resvg::tiny_skia::NonZeroRect,
    filter: Filter<()>,
}

pub(crate) struct NoiseLayer {
    key: Key,
    pixels: Vec<u8>,
}

impl MallocSizeOf for NoiseLayer {
    fn size_of(&self, ops: &mut MallocSizeOfOps) -> usize {
        self.pixels.size_of(ops) + std::mem::size_of_val(self.key.filter.nodes())
    }
}

fn noise_filter(group: &Group) -> Option<Filter<()>> {
    let [filter] = group.filters() else {
        return None;
    };
    let steps = filter.nodes();
    if group.clip_path().is_some()
        || group.mask().is_some()
        || group.blend_mode() != usvg::BlendMode::Normal
        || steps.len() > 2
        || !matches!(steps.first()?.primitive, Primitive::Turbulence(_))
        || !steps[0].inputs.is_empty()
    {
        return None;
    }
    if let Some(step) = steps.get(1)
        && (!matches!(step.primitive, Primitive::ColorMatrix(_))
            || step.inputs != [Input::Result(0)])
    {
        return None;
    }
    // 保留区域、色彩空间、随机种子和每个滤镜参数。禁止缓存外部图像。
    filter.as_ref().as_ref().try_map_images(|_| Err(())).ok()
}

/// 只使用一个全分辨率缓冲区。其余节点仍按原顺序由 resvg 绘制。
pub(crate) fn render(
    tree: &usvg::Tree,
    mut parent: Transform,
    target: &mut Pixmap,
    previous: Option<&Arc<NoiseLayer>>,
) -> Option<Arc<NoiseLayer>> {
    let width = target.width();
    let height = target.height();
    if !(256_000..=4_000_000).contains(&(width as u64 * height as u64))
        || !tree.filters().iter().any(|f| {
            f.nodes()
                .first()
                .is_some_and(|s| matches!(s.primitive, Primitive::Turbulence(_)))
        })
    {
        return None;
    }

    let mut nodes = tree.root().children();
    while let [Node::Group(g)] = nodes {
        if g.should_isolate() {
            break;
        }
        parent = parent.pre_concat(g.transform());
        nodes = g.children();
    }
    if nodes.len() > 4096 {
        return None;
    }
    let (index, key) = nodes.iter().enumerate().find_map(|(i, node)| {
        let Node::Group(g) = node else { return None };
        Some((
            i,
            Key {
                width,
                height,
                parent,
                transform: g.transform(),
                opacity: g.opacity().get(),
                bounds: g.abs_layer_bounding_box()?,
                filter: noise_filter(g)?,
            },
        ))
    })?;
    // render_node 会减去绝对包围盒原点。空的隔离组不产生像素。
    // 无法确认的退化路径交回整图路径，不能丢掉零宽高的描边。
    let transform = |node: &Node| {
        let b = node.abs_layer_bounding_box()?;
        Some(parent.pre_translate(b.x(), b.y()))
    };
    let mut barriers = Vec::new();
    for (i, node) in nodes.iter().enumerate() {
        if transform(node).is_none() {
            if empty_group(node) {
                continue;
            }
            return None;
        }
        if i != index && has_effects(node) {
            if barriers.len() >= 4 {
                return None;
            }
            barriers.push(i);
        }
    }
    let layer = if let Some(hit) = previous.filter(|cached| cached.key == key) {
        hit.clone()
    } else {
        let mut image = Pixmap::new(width, height)?;
        let node = &nodes[index];
        resvg::render_node(node, transform(node)?, &mut image.as_mut())?;
        Arc::new(NoiseLayer {
            key,
            pixels: image.take(),
        })
    };
    let image = PixmapRef::from_bytes(&layer.pixels, width, height)?;
    // 其他滤镜和蒙版需要完整的邻域。以它们为界分段，保持原绘制顺序。
    let mut start = 0;
    for end in barriers.into_iter().chain([nodes.len()]) {
        if end > start {
            for_bands(target, |mut dst, top| {
                for (i, node) in nodes[start..end].iter().enumerate() {
                    if start + i == index {
                        dst.draw_pixmap(
                            0,
                            -(top as i32),
                            image,
                            &Default::default(),
                            Transform::identity(),
                            None,
                        );
                    } else if let Some(ts) = transform(node) {
                        resvg::render_node(node, ts.post_translate(0., -(top as f32)), &mut dst);
                    }
                }
            });
        }
        if let Some(node) = nodes.get(end) {
            resvg::render_node(node, transform(node).unwrap(), &mut target.as_mut());
        }
        start = end + 1;
    }
    Some(layer)
}

fn has_effects(node: &Node) -> bool {
    matches!(node, Node::Group(g) if !g.filters().is_empty() || g.mask().is_some() ||
        g.clip_path().is_some() || g.children().iter().any(has_effects))
}

fn empty_group(node: &Node) -> bool {
    matches!(node, Node::Group(g) if g.layer_bounding_box().is_none() &&
        (g.should_isolate() || g.children().iter().all(empty_group)))
}
