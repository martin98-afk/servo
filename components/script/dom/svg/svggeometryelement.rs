/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::LazyCell;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::JSContext;
use kurbo::{BezPath, Ellipse, Line, ParamCurve, ParamCurveArclen, PathEl, Rect, Shape};
use script_bindings::error::{Error, Fallible};
use script_bindings::num::Finite;
use script_bindings::root::DomRoot;
use style::properties::{LonghandId, PropertyDeclarationId};
use stylo_dom::ElementState;
use svgtypes::{Length, LengthUnit, PointsParser, ViewBox};

use crate::dom::bindings::codegen::Bindings::SVGElementBinding::SVGElementMethods;
use crate::dom::bindings::codegen::Bindings::SVGGeometryElementBinding::SVGGeometryElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::document::Document;
use crate::dom::dompoint::DOMPoint;
use crate::dom::domrect::DOMRect;
use crate::dom::element::Element;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svggraphicselement::SVGGraphicsElement;

#[dom_struct]
pub(crate) struct SVGGeometryElement {
    svggraphicselement: SVGGraphicsElement,
}

impl SVGGeometryElement {
    pub(crate) fn new_inherited(
        tag_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGGeometryElement {
        SVGGeometryElement::new_inherited_with_state(
            ElementState::empty(),
            tag_name,
            prefix,
            document,
        )
    }

    pub(crate) fn new_inherited_with_state(
        state: ElementState,
        tag_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGGeometryElement {
        SVGGeometryElement {
            svggraphicselement: SVGGraphicsElement::new_inherited_with_state(
                state, tag_name, prefix, document,
            ),
        }
    }
}

impl VirtualMethods for SVGGeometryElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGGraphicsElement>() as &dyn VirtualMethods)
    }
}

/// 在当前用户坐标系中测量，不包含祖先变换或 pathLength 的归一化。
const LENGTH_TOLERANCE: f64 = 0.0001;

impl SVGGeometryElement {
    /// 最近的 SVG 视口决定百分比的基准，外层 CSS 缩放不改变 viewBox 的用户单位。
    fn viewport(&self, cx: &mut JSContext) -> Option<(f64, f64)> {
        let owner = self.upcast::<SVGElement>().GetOwnerSVGElement(cx.no_gc())?;
        let root = owner.upcast::<Element>();
        if let Some(view) = root
            .get_attribute_string_value_with_namespace(&ns!(), &local_name!("viewBox"))
            .and_then(|value| value.parse::<ViewBox>().ok())
        {
            return Some((view.w, view.h));
        }
        let rect = root.client_rect(cx);
        let dimension = |name, pixels| {
            if pixels > 0 {
                return Some(f64::from(pixels));
            }
            let value = root
                .get_string_attribute(&name)
                .str()
                .parse::<Length>()
                .ok()?;
            matches!(value.unit, LengthUnit::None | LengthUnit::Px).then_some(value.number)
        };
        Some((
            dimension(local_name!("width"), rect.size.width)?,
            dimension(local_name!("height"), rect.size.height)?,
        ))
    }

    fn geometry_path(&self, cx: &mut JSContext) -> BezPath {
        let element = self.upcast::<Element>();
        let attr = |name: &str| {
            element.get_attribute_string_value_with_namespace(&ns!(), &LocalName::from(name))
        };
        let kind = &**element.local_name();
        // 路径和点列完全由用户坐标给出，无需为其触发布局查询。
        let style = match kind {
            "circle" | "rect" | "ellipse" | "line" => element.style(cx),
            _ => None,
        };
        let viewport = LazyCell::new(|| self.viewport(cx));
        let length = |name: &str| {
            let property = match (kind, name) {
                ("rect", "width") => Some(LonghandId::Width),
                ("rect", "height") => Some(LonghandId::Height),
                _ => None,
            };
            let value = property
                .and_then(|id| {
                    style
                        .as_ref()?
                        .computed_value_to_string(PropertyDeclarationId::Longhand(id))
                        .parse::<Length>()
                        .ok()
                })
                .or_else(|| attr(name)?.trim().parse::<Length>().ok())?;
            let scale = match value.unit {
                LengthUnit::None | LengthUnit::Px => 1.0,
                LengthUnit::In => 96.0,
                LengthUnit::Cm => 96.0 / 2.54,
                LengthUnit::Mm => 96.0 / 25.4,
                LengthUnit::Pt => 96.0 / 72.0,
                LengthUnit::Pc => 16.0,
                LengthUnit::Percent => {
                    let (width, height) = (*viewport)?;
                    let basis = match name {
                        "y" | "y1" | "y2" | "cy" | "ry" | "height" => height,
                        "r" => width.hypot(height) / std::f64::consts::SQRT_2,
                        _ => width,
                    };
                    basis / 100.0
                },
                LengthUnit::Em | LengthUnit::Ex => {
                    let em = style.as_ref().map_or(16.0, |s| {
                        f64::from(s.get_font().font_size.computed_size().px())
                    });
                    // 未取得当前字体的 x 高度时沿用 CSS 的半 em 回退。
                    if value.unit == LengthUnit::Ex {
                        em * 0.5
                    } else {
                        em
                    }
                },
            };
            let n = value.number * scale;
            n.is_finite().then_some(n)
        };
        let coord = |name| length(name).unwrap_or_default();
        let path = match kind {
            "path" => attr("d")
                .and_then(|d| BezPath::from_svg(&d).ok())
                .unwrap_or_default(),
            "line" => Line::new((coord("x1"), coord("y1")), (coord("x2"), coord("y2")))
                .to_path(LENGTH_TOLERANCE),
            "polyline" | "polygon" => {
                let mut path = BezPath::new();
                let points = attr("points").unwrap_or_default();
                let mut iter = PointsParser::from(points.as_str());
                if let Some(first) = iter.next() {
                    path.move_to(first);
                    for point in iter {
                        path.line_to(point);
                    }
                    if kind == "polygon" {
                        path.close_path();
                    }
                }
                path
            },
            "circle" | "ellipse" => {
                let (rx, ry) = if kind == "circle" {
                    (coord("r"), coord("r"))
                } else {
                    (
                        length("rx").unwrap_or_else(|| coord("ry")),
                        length("ry").unwrap_or_else(|| coord("rx")),
                    )
                };
                if rx <= 0.0 || ry <= 0.0 {
                    return BezPath::new();
                }
                // 大坐标下限制相对细分精度，避免为一个椭圆生成过多曲线。
                let tolerance = LENGTH_TOLERANCE.max(rx.max(ry) * 1e-8);
                Ellipse::new((coord("cx"), coord("cy")), (rx, ry), 0.0).to_path(tolerance)
            },
            "rect" => {
                let (x, y, w, h) = (coord("x"), coord("y"), coord("width"), coord("height"));
                if w <= 0.0 || h <= 0.0 {
                    return BezPath::new();
                }
                let rx = length("rx")
                    .unwrap_or_else(|| coord("ry"))
                    .clamp(0.0, w / 2.0);
                let ry = length("ry")
                    .unwrap_or_else(|| coord("rx"))
                    .clamp(0.0, h / 2.0);
                if rx == 0.0 || ry == 0.0 {
                    Rect::new(x, y, x + w, y + h).to_path(LENGTH_TOLERANCE)
                } else {
                    let right = x + w;
                    let bottom = y + h;
                    let d = format!(
                        "M{} {y} H{} A{rx} {ry} 0 0 1 {right} {} V{} A{rx} {ry} 0 0 1 {} {bottom} H{} A{rx} {ry} 0 0 1 {x} {} V{} A{rx} {ry} 0 0 1 {} {y} Z",
                        x + rx,
                        right - rx,
                        y + ry,
                        bottom - ry,
                        right - rx,
                        x + rx,
                        bottom - ry,
                        y + ry,
                        x + rx
                    );
                    BezPath::from_svg(&d).unwrap_or_default()
                }
            },
            _ => BezPath::new(),
        };
        if path.is_finite() {
            path
        } else {
            BezPath::new()
        }
    }
}

impl SVGGeometryElementMethods<crate::DomTypeHolder> for SVGGeometryElement {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGraphicsElement__getBBox>
    fn GetBBox(&self, cx: &mut JSContext) -> DomRoot<DOMRect> {
        // 使用局部用户坐标。元素自身的变换、描边宽度和外部页面缩放不计入填充边界。
        let bounds = self.geometry_path(cx).bounding_box();
        DOMRect::new(
            cx,
            &self.global(),
            bounds.x0,
            bounds.y0,
            bounds.width(),
            bounds.height(),
        )
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGeometryElement__getTotalLength>
    fn GetTotalLength(&self, cx: &mut JSContext) -> Finite<f32> {
        let length = self.geometry_path(cx).perimeter(LENGTH_TOLERANCE);
        Finite::wrap(length.min(f32::MAX as f64) as f32)
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGeometryElement__getPointAtLength>
    fn GetPointAtLength(
        &self,
        cx: &mut JSContext,
        distance: Finite<f32>,
    ) -> Fallible<DomRoot<DOMPoint>> {
        let path = self.geometry_path(cx);
        let Some(PathEl::MoveTo(mut point)) = path.elements().first().copied() else {
            return Err(Error::InvalidState(None));
        };
        let mut remaining = f64::from(*distance).max(0.0);
        for segment in path.segments() {
            let length = segment.arclen(LENGTH_TOLERANCE);
            if remaining <= length {
                let t = if remaining == 0.0 {
                    0.0
                } else {
                    segment.inv_arclen(remaining, LENGTH_TOLERANCE)
                };
                point = segment.eval(t);
                break;
            }
            point = segment.end();
            remaining -= length;
        }
        Ok(DOMPoint::new(
            cx,
            &self.global(),
            point.x,
            point.y,
            0.0,
            1.0,
        ))
    }
}
