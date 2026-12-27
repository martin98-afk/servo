/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! 记录从透明画布到首个大型投影组的绘制参数。逐项比较解析后的值，
//! 不依赖 DOM 标识、资源地址或有碰撞风险的摘要。

use malloc_size_of::{MallocSizeOf, MallocSizeOfOps};
use resvg::tiny_skia::{Path, Stroke, Transform};
use resvg::usvg::filtra_types::{Filter, Primitive};
use resvg::usvg::{self, Node, Paint};

use super::raster::Layer;

#[derive(PartialEq)]
enum Brush {
    Solid(usvg::Color),
    Linear([f32; 4], Gradient),
    Radial([f32; 6], Gradient),
}

#[derive(PartialEq)]
struct Gradient {
    transform: Transform,
    spread: usvg::SpreadMethod,
    space: usvg::ColorInterpolation,
    stops: Vec<(f32, usvg::Color, f32)>,
}

fn brush(value: &Paint) -> Option<Brush> {
    let gradient = |g: &usvg::BaseGradient| {
        if g.stops().len() > 32 {
            return None;
        }
        Some(Gradient {
            transform: g.transform(),
            spread: g.spread_method(),
            space: g.color_interpolation(),
            stops: g
                .stops()
                .iter()
                .map(|s| (s.offset().get(), s.color(), s.opacity().get()))
                .collect(),
        })
    };
    Some(match value {
        Paint::Color(c) => Brush::Solid(*c),
        Paint::LinearGradient(g) => Brush::Linear([g.x1(), g.y1(), g.x2(), g.y2()], gradient(g)?),
        Paint::RadialGradient(g) => Brush::Radial(
            [g.cx(), g.cy(), g.r().get(), g.fx(), g.fy(), g.fr().get()],
            gradient(g)?,
        ),
        Paint::Pattern(_) => return None,
    })
}

#[derive(PartialEq)]
enum Op {
    Group {
        count: usize,
        transform: Transform,
        opacity: f32,
        isolate: bool,
        shadow: Option<Filter<()>>,
    },
    Shape {
        path: Path,
        visible: bool,
        mode: usvg::ShapeRendering,
        order: usvg::PaintOrder,
        fill: Option<(Brush, f32, usvg::FillRule)>,
        stroke: Option<(Brush, f32, Stroke)>,
    },
}

#[derive(PartialEq)]
pub(super) struct Key {
    width: u32,
    height: u32,
    parent: Transform,
    ops: Vec<Op>,
}

pub(crate) struct Background {
    pub(super) key: Key,
    pub(super) pixels: Vec<u8>,
}

impl Brush {
    fn stop_bytes(&self) -> usize {
        match self {
            Self::Solid(_) => 0,
            Self::Linear(_, g) | Self::Radial(_, g) => std::mem::size_of_val(g.stops.as_slice()),
        }
    }
}

impl MallocSizeOf for Background {
    fn size_of(&self, ops: &mut MallocSizeOfOps) -> usize {
        let mut bytes =
            self.pixels.size_of(ops) + self.key.ops.capacity() * std::mem::size_of::<Op>();
        for op in &self.key.ops {
            bytes += match op {
                Op::Group { shadow, .. } => shadow
                    .as_ref()
                    .map_or(0, |f| std::mem::size_of_val(f.nodes())),
                Op::Shape {
                    path, fill, stroke, ..
                } => {
                    std::mem::size_of_val(path.points())
                        + std::mem::size_of_val(path.verbs())
                        + fill.as_ref().map_or(0, |f| f.0.stop_bytes())
                        + stroke.as_ref().map_or(0, |s| s.0.stop_bytes())
                },
            };
        }
        bytes
    }
}

fn record(node: &Node, ops: &mut Vec<Op>, budget: &mut usize) -> Option<()> {
    if ops.len() >= 256 {
        return None;
    }
    match node {
        Node::Group(g) => {
            if g.clip_path().is_some()
                || g.mask().is_some()
                || g.blend_mode() != usvg::BlendMode::Normal
            {
                return None;
            }
            let shadow = match g.filters() {
                [] => None,
                [f] if f.nodes().len() == 1
                    && matches!(f.nodes()[0].primitive, Primitive::DropShadow(_)) =>
                {
                    Some(f.as_ref().as_ref().try_map_images(|_| Err(())).ok()?)
                },
                _ => return None,
            };
            ops.push(Op::Group {
                count: g.children().len(),
                transform: g.transform(),
                opacity: g.opacity().get(),
                isolate: g.isolate(),
                shadow,
            });
            for child in g.children() {
                record(child, ops, budget)?;
            }
        },
        Node::Path(p) => {
            *budget = budget.checked_sub(p.data().points().len() + p.data().verbs().len())?;
            let fill = match p.fill() {
                Some(f) => Some((brush(f.paint())?, f.opacity().get(), f.rule())),
                None => None,
            };
            let stroke = match p.stroke() {
                Some(s) => {
                    *budget = budget.checked_sub(s.dasharray().map_or(0, <[f32]>::len))?;
                    Some((brush(s.paint())?, s.opacity().get(), s.to_tiny_skia()))
                },
                None => None,
            };
            ops.push(Op::Shape {
                path: p.data().clone(),
                visible: p.is_visible(),
                mode: p.rendering_mode(),
                order: p.paint_order(),
                fill,
                stroke,
            });
        },
        Node::Text(_) | Node::Image(_) => return None,
    }
    Some(())
}

pub(super) fn key(layers: &[Layer], parent: Transform, width: u32, height: u32) -> Option<Key> {
    let mut ops = Vec::new();
    let mut budget = 16_384;
    for layer in layers {
        record(layer.node, &mut ops, &mut budget)?;
    }
    if !ops.iter().any(|op| {
        matches!(
            op,
            Op::Group {
                shadow: Some(_),
                ..
            }
        )
    }) {
        return None;
    }
    Some(Key {
        width,
        height,
        parent,
        ops,
    })
}
