/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! 大幅内联 SVG 的宽高斯模糊只需较低的采样频率。先独立计算这些图层，
//! 再按文档顺序分带绘制，其余几何、描边和文字始终使用目标像素尺寸。

use std::sync::OnceLock;

use rayon::prelude::*;
use resvg::tiny_skia::{NonZeroRect, Paint, Pixmap, PixmapMut, Transform};
use resvg::usvg::filtra_types::{EdgeMode, Input, Primitive};
use resvg::usvg::{self, Group, Node};

use crate::image_cache::SUPPRESS_ABORT_IN_PANIC_HOOK;

pub(super) struct Layer<'a> {
    pub(super) node: &'a Node,
    transform: Transform,
    pub(super) area: NonZeroRect,
    scale: u32,
    image: Option<Pixmap>,
}

// resvg 的线程局部崩溃保护须覆盖被其他工作线程接手的任务。
// 在外层 catch_unwind 接收异常之前恢复本线程原有的标记。
pub(super) struct RenderGuard(bool);

impl RenderGuard {
    pub(super) fn enter() -> Self {
        Self(SUPPRESS_ABORT_IN_PANIC_HOOK.replace(true))
    }
}

impl Drop for RenderGuard {
    fn drop(&mut self) {
        SUPPRESS_ABORT_IN_PANIC_HOOK.set(self.0);
    }
}

fn blur_scale(group: &Group, parent: Transform) -> Option<u32> {
    let [filter] = group.filters() else {
        return None;
    };
    let [step] = filter.nodes() else { return None };
    let Primitive::GaussianBlur(blur) = &step.primitive else {
        return None;
    };
    let transform = parent.pre_concat(group.transform());
    if step.inputs != [Input::SourceGraphic]
        || step.subregion != Default::default()
        || blur.edge_mode != EdgeMode::None
        || group.blend_mode() != usvg::BlendMode::Normal
        || transform.kx != 0.0
        || transform.ky != 0.0
        || !group
            .children()
            .iter()
            .all(|node| matches!(node, Node::Path(path) if path.stroke().is_none()))
    {
        return None;
    }
    // 缩小后两轴标准差均至少保留 3.5 个采样点。
    let sigma = (blur.std_dev_x * transform.sx).min(blur.std_dev_y * transform.sy);
    if sigma >= 28.0 {
        Some(8)
    } else if sigma >= 14.0 {
        Some(4)
    } else if sigma >= 7.0 {
        Some(2)
    } else {
        None
    }
}

fn collect<'a>(
    group: &'a Group,
    parent: Transform,
    root: Transform,
    layers: &mut Vec<Layer<'a>>,
) -> Option<()> {
    for node in group.children() {
        let scale = if let Node::Group(child) = node {
            if !child.should_isolate() {
                collect(child, parent.pre_concat(child.transform()), root, layers)?;
                continue;
            }
            // 不拆分隔离组。遮罩、裁剪和复合滤镜的采样范围可能跨带。
            if child.clip_path().is_some() || child.mask().is_some() {
                return None;
            }
            if child.filters().is_empty() {
                if child.children().iter().any(|n| !matches!(n, Node::Path(_))) {
                    return None;
                }
                1
            } else {
                blur_scale(child, parent)?
            }
        } else {
            1
        };
        if layers.len() >= 4096 {
            return None;
        }
        layers.push(Layer::new(node, parent, root, scale)?);
    }
    Some(())
}

impl<'a> Layer<'a> {
    pub(super) fn new(
        node: &'a Node,
        parent: Transform,
        root: Transform,
        scale: u32,
    ) -> Option<Self> {
        // render_node 会自动减去绝对包围盒原点，需抵消这个平移。
        // 水平和垂直路径的几何包围盒可能为空，此时保留实体描边。
        let bounds = node.abs_layer_bounding_box();
        let transform = if let Some(b) = bounds {
            parent.pre_translate(b.x(), b.y())
        } else if let Node::Path(path) = node
            && matches!(path.stroke()?.paint(), usvg::Paint::Color(_))
        {
            parent
        } else {
            return None;
        };
        let area = match node {
            Node::Path(_) | Node::Text(_) => node.abs_stroke_bounding_box()?.to_non_zero_rect()?,
            _ => bounds?,
        }
        .transform(root)?;
        Some(Self {
            node,
            transform,
            area,
            scale,
            image: None,
        })
    }

    pub(super) fn draw(&self, dst: &mut PixmapMut, top: usize) {
        if let Some(image) = &self.image {
            match self.scale {
                2 => upsample::<2>(image, dst, top, self.area),
                4 => upsample::<4>(image, dst, top, self.area),
                _ => upsample::<8>(image, dst, top, self.area),
            }
            return;
        }
        let transform = self.transform.post_translate(0., -(top as f32));
        if resvg::render_node(self.node, transform, dst).is_none()
            && let Node::Path(path) = self.node
            && path.is_visible()
            && let Some(stroke) = path.stroke()
            && let usvg::Paint::Color(color) = stroke.paint()
        {
            let mut paint = Paint::default();
            paint.set_color_rgba8(color.red, color.green, color.blue, stroke.opacity().to_u8());
            paint.anti_alias = path.rendering_mode().use_shape_antialiasing();
            dst.stroke_path(path.data(), &paint, &stroke.to_tiny_skia(), transform, None);
        }
    }
}

/// 返回 false 时尚未写入目标位图，调用者可直接走整图渲染。
pub(crate) fn render_blurred_layers(
    tree: &usvg::Tree,
    root: Transform,
    target: &mut Pixmap,
) -> bool {
    let width = target.width();
    let height = target.height();
    let pixels = u64::from(width) * u64::from(height);
    if tree.filters().is_empty() || !(512_000..=10_000_000).contains(&pixels) || height < 128 {
        return false;
    }
    let mut layers = Vec::new();
    if collect(tree.root(), root, root, &mut layers).is_none() {
        return false;
    }
    // 对离屏图层和辅助位图的总量设限。普通 SVG 不为分带绘制付出调度成本。
    layers.retain(|l| {
        l.area.bottom() > -2.
            && l.area.top() < height as f32 + 2.
            && l.area.right() > -2.
            && l.area.left() < width as f32 + 2.
    });
    let blurred: Vec<_> = layers.iter().filter(|l| l.scale > 1).collect();
    if blurred.is_empty()
        || blurred.len() > 4
        || !blurred
            .iter()
            .any(|l| l.area.width() * l.area.height() >= 256_000.)
    {
        return false;
    }
    // 普通分辨率复用解码线程池。大图只在有富余核心时按需初始化一个进程共享池，
    // 避免提高所有网络请求的并发度，也不为每个文档或每一帧创建线程。
    if pixels >= 2_000_000
        && let Some(pool) = large_frame_pool()
    {
        return pool.install(|| draw_layers(&mut layers, target));
    }
    draw_layers(&mut layers, target)
}

pub(super) fn large_frame_pool() -> Option<&'static rayon::ThreadPool> {
    static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        let cores = std::thread::available_parallelism().ok()?.get();
        // 留出脚本、合成和窗口事件处理的资源。创建失败时仍能在解码池内完成。
        let workers = cores.saturating_sub(3).min(10);
        if workers < 6 || workers <= rayon::current_num_threads() {
            return None;
        }
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .thread_name(|index| format!("SvgRaster#{index}"))
            .build()
            .ok()
    })
    .as_ref()
}

fn draw_layers(layers: &mut [Layer<'_>], target: &mut Pixmap) -> bool {
    let width = target.width();
    let height = target.height();
    // 单个图层只模糊一次，避免带间接缝。
    let rendered = layers
        .par_iter_mut()
        .filter(|layer| layer.scale > 1)
        .all(|layer| {
            let _guard = RenderGuard::enter();
            let scale = layer.scale;
            let Some(mut image) = Pixmap::new(width.div_ceil(scale), height.div_ceil(scale)) else {
                return false;
            };
            let ratio = 1. / scale as f32;
            let transform = layer.transform.post_scale(ratio, ratio);
            if resvg::render_node(layer.node, transform, &mut image.as_mut()).is_none() {
                return false;
            }
            layer.image = Some(image);
            true
        });
    if !rendered {
        return false;
    }
    for_bands(target, |mut dst, top| {
        for layer in layers.iter() {
            if layer.area.bottom() + 2. >= top as f32
                && layer.area.top() - 2. <= (top + dst.height() as usize) as f32
            {
                layer.draw(&mut dst, top);
            }
        }
    });
    true
}

pub(super) fn for_bands(target: &mut Pixmap, paint: impl Fn(PixmapMut<'_>, usize) + Sync) {
    let width = target.width();
    let height = target.height();
    let bands = if height >= 768 { 16 } else { 8 };
    let rows = height.div_ceil(bands) as usize;
    let stride = width as usize * 4;
    target
        .data_mut()
        .par_chunks_mut(rows * stride)
        .enumerate()
        .for_each(|(i, bytes)| {
            let _guard = RenderGuard::enter();
            let top = i * rows;
            let count = (bytes.len() / stride) as u32;
            let dst = PixmapMut::from_bytes(bytes, width, count).unwrap();
            paint(dst, top);
        });
}

// 每个通道使用 16 位进行双线性插值。最大权重和为 (2×8)²，
// 255×256 加上舍入偏移仍小于 65536，四通道之间不会进位。
const MASK: u64 = 0x00ff_00ff_00ff_00ff;
const ONE: u64 = 0x0001_0001_0001_0001;

// 小端读取后按 R、B、G、A 排列，便于同时处理四个通道。
#[inline]
fn expand(c: &[u8]) -> u64 {
    let x = u32::from_le_bytes(c[..4].try_into().unwrap()) as u64;
    (x | (x << 24)) & MASK
}

// 预乘色的 source-over，按最接近的整数计算 dst × (255 - alpha) / 255。
#[inline]
fn combine(dst: &mut [u8], src: u64) {
    let a = src >> 48;
    if a == 0 {
        return;
    }
    let t = expand(dst) * (255 - a) + 128 * ONE;
    let o = src + (((t + ((t >> 8) & MASK)) >> 8) & MASK);
    dst.copy_from_slice(&((o | (o >> 24)) as u32).to_le_bytes());
}

// 以整张位图的像素中心为基准，先沿纵向逐行插值，再沿横向插值。
fn upsample<const S: usize>(src: &Pixmap, dst: &mut PixmapMut, y0: usize, area: NonZeroRect) {
    let w = dst.width() as usize;
    let sw = src.width() as usize;
    let top = area.top().floor() as i32;
    let bottom = top.saturating_add(area.height().ceil() as i32);
    let left = area.left().floor() as i32;
    let right = left.saturating_add(area.width().ceil() as i32);
    let x0 = left.clamp(0, w as i32) as usize;
    let end = right.clamp(0, w as i32) as usize;
    let mut row = vec![0u64; sw + 2];
    for (r, bytes) in dst.data_mut().chunks_exact_mut(4 * w).enumerate() {
        let y = y0 + r;
        if (y as i32) < top || y as i32 >= bottom {
            continue;
        }
        let j = (y + S / 2) / S;
        let t = (2 * ((y + S / 2) % S) + 1) as u64;
        let width = sw * 4;
        let a = &src.data()[j.saturating_sub(1) * width..][..width];
        let b = &src.data()[j.min(src.height() as usize - 1) * width..][..width];
        for ((v, u), l) in row[1..]
            .iter_mut()
            .zip(a.chunks_exact(4))
            .zip(b.chunks_exact(4))
        {
            *v = expand(u) * (2 * S as u64 - t) + expand(l) * t;
        }
        row[0] = row[1];
        row[sw + 1] = row[sw];
        for (i, pixel) in bytes[x0 * 4..end * 4].chunks_exact_mut(4).enumerate() {
            let x = i + x0 + S / 2;
            let j = x / S;
            let a = row[j];
            let b = row[j + 1];
            if a | b == 0 {
                continue;
            }
            let t = (2 * (x % S) + 1) as u64;
            let sum = a * (2 * S as u64 - t) + b * t;
            let c = ((sum + ONE * (2 * S * S) as u64) >> (4 * S * S).trailing_zeros()) & MASK;
            combine(pixel, c);
        }
    }
}
