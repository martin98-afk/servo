/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! 外部 SVG 图片的声明式样式与动画。只把当前帧的属性交给 usvg，
//! 不建立脚本环境，不启用外部资源加载，也不缓存整段动画的位图。

mod background;
mod css;
mod noise;
mod raster;
mod scene;
mod smil;
mod timeline;

use std::collections::BTreeMap;
use std::sync::Arc;

use malloc_size_of_derive::MallocSizeOf;
use resvg::usvg::roxmltree::{Document, Node};
use resvg::{tiny_skia, usvg};

use self::timeline::Track;

// 同一个图片缓存只保留一个大图层，噪声和投影共用容量上限。
#[derive(Clone, MallocSizeOf)]
pub(crate) enum RetainedLayer {
    Noise(#[conditional_malloc_size_of] Arc<noise::NoiseLayer>),
    Background(#[conditional_malloc_size_of] Arc<background::Background>),
}

pub(crate) fn render_frame(
    tree: &usvg::Tree,
    transform: tiny_skia::Transform,
    target: &mut tiny_skia::Pixmap,
    retain: bool,
    previous: Option<RetainedLayer>,
) -> Option<RetainedLayer> {
    if retain {
        let old_noise = match &previous {
            Some(RetainedLayer::Noise(layer)) => Some(layer),
            _ => None,
        };
        if let Some(layer) = noise::render(tree, transform, target, old_noise) {
            return Some(RetainedLayer::Noise(layer));
        }
    }
    if raster::render_blurred_layers(tree, transform, target) {
        return None;
    }
    let mut background = match previous {
        Some(RetainedLayer::Background(layer)) => Some(layer),
        _ => None,
    };
    if scene::render(tree, transform, target, retain.then_some(&mut background)).is_some() {
        return background.map(RetainedLayer::Background);
    }
    resvg::render(tree, transform, &mut target.as_mut());
    None
}

type Tracks = BTreeMap<String, Vec<Track>>;

fn geometry(name: &str) -> bool {
    matches!(
        name,
        "width" |
            "height" |
            "x" |
            "y" |
            "x1" |
            "x2" |
            "y1" |
            "y2" |
            "rx" |
            "ry" |
            "cx" |
            "cy" |
            "r" |
            "d" |
            "points"
    )
}

fn is_property(name: &str) -> bool {
    geometry(name) ||
        matches!(
            name,
            "opacity" |
                "fill" |
                "stroke" |
                "color" |
                "fill-opacity" |
                "stroke-opacity" |
                "stroke-width" |
                "stroke-dasharray" |
                "stroke-dashoffset" |
                "transform" |
                "font-size" |
                "font-weight" |
                "stop-color" |
                "stop-opacity" |
                "visibility" |
                "offset"
        )
}

#[derive(MallocSizeOf)]
struct Slot {
    offset: usize,
    base: String,
    tracks: Vec<Track>,
    transform: bool,
}

#[derive(Default, MallocSizeOf)]
pub(crate) struct SvgProgram {
    xml: String,
    slots: Vec<Slot>,
    end: f64,
}

fn escape(xml: &mut String, value: &str) {
    for c in value.chars() {
        match c {
            '&' => xml.push_str("&amp;"),
            '<' => xml.push_str("&lt;"),
            '"' => xml.push_str("&quot;"),
            _ => xml.push(c),
        }
    }
}

fn write_value(xml: &mut String, value: &str, transform: bool) {
    if transform {
        // SVG 属性只接受二维 translate/scale。保留函数顺序，单轴缩放另一轴应为 1。
        let clean = value.replace("px", "").replace("deg", "");
        if !clean.contains(['X', 'Y', 'x', 'y']) {
            return escape(xml, &clean);
        }
        static AXIS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"(?i)\b(translate|scale)([xy])\(\s*([+0-9.e-]+)\s*\)").unwrap()
        });
        let normalized = AXIS.replace_all(&clean, |args: &regex::Captures<'_>| {
            let (name, identity) = if args[1].eq_ignore_ascii_case("scale") {
                ("scale", "1")
            } else {
                ("translate", "0")
            };
            let n = &args[3];
            if args[2].eq_ignore_ascii_case("x") {
                format!("{name}({n} {identity})")
            } else {
                format!("{name}({identity} {n})")
            }
        });
        escape(xml, &normalized);
    } else {
        escape(xml, value);
    }
}

fn default_value(name: &str) -> &'static str {
    match name {
        "opacity" | "fill-opacity" | "stroke-opacity" | "stop-opacity" | "stroke-width" => "1",
        "fill" | "color" | "stop-color" => "black",
        "transform" | "d" | "points" => "",
        "font-size" => "16px",
        _ => "0",
    }
}

// usvg 解码时已将 viewBox 映射到根元素的固有尺寸。CSS 百分比布局可能
// 得到不同纵横比的视口，需要抵消上一次对齐，再映射到实际的绘制尺寸。
#[derive(Clone, Copy, Default, MallocSizeOf)]
pub(crate) struct Viewport {
    width: f32,
    height: f32,
    x: f32,
    y: f32,
    slice: bool,
}

impl Viewport {
    fn parse(root: Node) -> Option<Self> {
        use svgtypes::{Align, AspectRatio, ViewBox};

        let view = root.attribute("viewBox")?.parse::<ViewBox>().ok()?;
        let aspect = root
            .attribute("preserveAspectRatio")
            .and_then(|s| s.parse::<AspectRatio>().ok())
            .unwrap_or_default();
        let (x, y) = match aspect.align {
            Align::None => return None,
            Align::XMinYMin => (0., 0.),
            Align::XMidYMin => (0.5, 0.),
            Align::XMaxYMin => (1., 0.),
            Align::XMinYMid => (0., 0.5),
            Align::XMidYMid => (0.5, 0.5),
            Align::XMaxYMid => (1., 0.5),
            Align::XMinYMax => (0., 1.),
            Align::XMidYMax => (0.5, 1.),
            Align::XMaxYMax => (1., 1.),
        };
        Some(Self {
            width: view.w as f32,
            height: view.h as f32,
            x,
            y,
            slice: aspect.slice,
        })
    }

    pub(crate) fn transform(
        self,
        size: tiny_skia::Size,
        width: u32,
        height: u32,
    ) -> tiny_skia::Transform {
        let (w, h) = (width as f32, height as f32);
        if self.width > 0. && self.height > 0. {
            let fit = |w: f32, h: f32| {
                let (sx, sy) = (w / self.width, h / self.height);
                if self.slice { sx.max(sy) } else { sx.min(sy) }
            };
            let scale = fit(w, h) / fit(size.width(), size.height());
            if scale.is_finite() && scale > 0. {
                return tiny_skia::Transform::from_scale(scale, scale).post_translate(
                    (w - size.width() * scale) * self.x,
                    (h - size.height() * scale) * self.y,
                );
            }
        }
        tiny_skia::Transform::from_scale(w / size.width(), h / size.height())
    }
}

impl SvgProgram {
    pub fn compile(bytes: &[u8], viewport: &mut Viewport) -> Option<Self> {
        let source = std::str::from_utf8(bytes).ok()?;
        if source.len() > 4 * 1024 * 1024 {
            return None;
        }
        let needs_program = [
            "<animate",
            "<set ",
            "animation",
            "var(",
            "<style",
            "style=",
            "font-family",
        ]
        .iter()
        .any(|p| source.contains(p));
        if !needs_program && !source.contains("viewBox") {
            return None;
        }
        let doc = Document::parse_with_options(
            source,
            resvg::usvg::roxmltree::ParsingOptions {
                nodes_limit: 100_000,
                ..Default::default()
            },
        )
        .ok()?;
        *viewport = Viewport::parse(doc.root_element()).unwrap_or_default();
        if !needs_program {
            return None;
        }
        let sheet = css::Sheet::parse(
            doc.descendants()
                .filter(|n| {
                    n.has_tag_name("style") && n.attribute("type").is_none_or(|t| t == "text/css")
                })
                .filter_map(|n| n.text()),
        );
        let mut smil = smil::collect(&doc);
        let mut program = Self::default();
        let mut cursor = 0;
        let mut scopes = Vec::<(usize, css::Variables)>::new();
        // 限制选择器匹配与变量展开工作量，超出时退回静态解码。
        let mut budget = 8 * 1024 * 1024usize;
        let mut changed = false;
        for node in doc.descendants().filter(|n| n.is_element()) {
            let range = node.range();
            if range.start < cursor {
                continue;
            }
            let tag = node.tag_name().name();
            if matches!(tag, "style" | "animate" | "animateTransform" | "set") {
                program.xml.push_str(&source[cursor..range.start]);
                cursor = range.end;
                continue;
            }
            while scopes.last().is_some_and(|(end, _)| *end <= range.start) {
                scopes.pop();
            }
            if scopes.len() > 500 {
                return None;
            }
            if let Some((_, vars)) = scopes.last() {
                budget = budget.checked_sub(vars.len())?;
            }
            let mut vars = scopes.last().map(|(_, v)| v.clone()).unwrap_or_default();
            let (styles, mut tracks) = sheet.style(node, &mut vars, &mut budget)?;
            if let Some(extra) = smil.remove(&node.id()) {
                tracks.extend(extra);
            }
            let mut props = BTreeMap::new();
            if let Some(value) = node
                .attribute("font-family")
                .and_then(|s| css::normalize_fonts(s, false))
            {
                props.insert("font-family".to_owned(), value);
                changed = true;
            }
            for attr in node.attributes().filter(|a| {
                a.namespace().is_none() && is_property(a.name()) && a.value().contains("var(")
            }) {
                if let Some(value) = css::resolve(attr.value(), &vars) {
                    props.insert(attr.name().to_owned(), value);
                    changed = true;
                }
            }
            changed |= node.attribute("style").is_some_and(|s| s.contains("--"));
            if node.has_children() {
                scopes.push((range.end, vars));
            }
            let mut style = String::new();
            for (name, value) in styles {
                if geometry(name) || tracks.contains_key(name) || name == "transform" {
                    props.insert(name.to_owned(), value);
                    changed = true;
                } else {
                    style.push_str(name);
                    style.push(':');
                    if matches!(name, "font" | "font-family") &&
                        let Some(normalized) = css::normalize_fonts(&value, name == "font")
                    {
                        changed = true;
                        style.push_str(&normalized);
                    } else {
                        style.push_str(&value);
                    }
                    style.push(';');
                }
            }
            changed |= !tracks.is_empty();
            for key in tracks.keys() {
                props.entry(key.clone()).or_insert_with(|| {
                    node.attribute(key.as_str())
                        .unwrap_or_else(|| default_value(key))
                        .to_owned()
                });
            }
            if props.is_empty() && style.is_empty() && !node.has_attribute("style") {
                continue;
            }
            // 沿用原来的命名空间、链接和文本。只重写允许的属性及内联样式。
            let end = start_tag_end(node, source)?;
            for attr in node.attributes() {
                if attr.namespace().is_none() &&
                    (attr.name() == "style" || props.contains_key(attr.name()))
                {
                    program
                        .xml
                        .push_str(source.get(cursor..attr.range().start)?);
                    cursor = attr.range().end;
                }
            }
            program.xml.push_str(source.get(cursor..end)?);
            cursor = end;
            for (name, base) in props {
                let track = tracks.remove(&name);
                program.xml.push(' ');
                program.xml.push_str(&name);
                program.xml.push_str("=\"");
                if let Some(mut tracks) = track {
                    // 同一属性可以依次播放多段动画。开始时间相同时，靠后的声明优先。
                    tracks.sort_by(|a, b| a.timing.begin.total_cmp(&b.timing.begin));
                    for track in &tracks {
                        program.end = program.end.max(track.timing.end());
                    }
                    program.slots.push(Slot {
                        offset: program.xml.len(),
                        base,
                        tracks,
                        transform: name == "transform",
                    });
                } else {
                    write_value(&mut program.xml, &base, name == "transform");
                }
                program.xml.push('"');
            }
            if !style.is_empty() {
                program.xml.push_str(" style=\"");
                escape(&mut program.xml, &style);
                program.xml.push('"');
            }
            if program.xml.len() > 16 * 1024 * 1024 {
                return None;
            }
        }
        if !changed && !source.contains("var(") {
            return None;
        }
        program.xml.push_str(source.get(cursor..)?);
        Some(program)
    }

    pub fn end_time(&self) -> f64 {
        self.end
    }

    pub fn sample(&self, seconds: f64) -> String {
        let mut result = String::with_capacity(self.xml.len() + self.slots.len() * 16);
        let mut cursor = 0;
        for slot in &self.slots {
            result.push_str(&self.xml[cursor..slot.offset]);
            cursor = slot.offset;
            let value = slot
                .tracks
                .iter()
                .rev()
                .find_map(|track| track.sample(seconds, &slot.base))
                .unwrap_or_else(|| slot.base.clone());
            write_value(&mut result, &value, slot.transform);
        }
        result.push_str(&self.xml[cursor..]);
        result
    }
}

fn start_tag_end(node: Node<'_, '_>, source: &str) -> Option<usize> {
    let start = node
        .attributes()
        .last()
        .map_or(node.range().start, |a| a.range().end);
    let end = start + source.get(start..node.range().end)?.find('>')?;
    Some(
        if source.as_bytes().get(end.checked_sub(1)?) == Some(&b'/') {
            end - 1
        } else {
            end
        },
    )
}
