/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::rc::Rc;

use atomic_refcell::AtomicRefCell;
use base64::Engine as _;
use cssparser::Parser;
use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use layout_api::SVGElementData;
use servo_url::ServoUrl;
use style::attr::{AttrValue, parse_double};
use style::parser::ParserContext;
use style::str::char_is_whitespace;
use style::stylesheets::Origin;
use style::values::specified::LengthPercentage;
use style_traits::ParsingMode;
use uuid::Uuid;
use xml5ever::serialize::TraversalScope;

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, LayoutDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::console::Console;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::event::Event;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{CloneChildrenFlag, Node, NodeDamage, NodeTraits, UnbindContext};
use crate::dom::svg::svggraphicselement::SVGGraphicsElement;

#[dom_struct]
pub(crate) struct SVGSVGElement {
    svggraphicselement: SVGGraphicsElement,
    #[no_trace]
    uuid: Uuid,
    viewbox_ratio: Cell<Option<f32>>,
    // 变更只标记一次。布局消费当前快照后，才将最新的 DOM 序列化为下一帧。
    needs_snapshot: Cell<bool>,
    // 每次点击从新快照的零时刻开始，避免重复播放时命中上一轮的缓存。
    click_generation: Cell<u64>,
    #[no_trace]
    cached_serialized_data_url: AtomicRefCell<Option<Result<ServoUrl, ()>>>,
}

impl SVGSVGElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGSVGElement {
        document.set_has_svg_root();
        SVGSVGElement {
            svggraphicselement: SVGGraphicsElement::new_inherited(local_name, prefix, document),
            uuid: Uuid::new_v4(),
            viewbox_ratio: Default::default(),
            needs_snapshot: Cell::new(false),
            click_generation: Cell::new(0),
            cached_serialized_data_url: Default::default(),
        }
    }

    #[cfg_attr(crown, allow(crown::unrooted_must_root))]
    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGSVGElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGSVGElement::new_inherited(local_name, prefix, document)),
            document,
            proto,
        )
    }

    pub(crate) fn serialize_and_cache_subtree(&self) {
        let mut xml_source = Vec::new();
        let next = self.serialize_subtree(&mut xml_source);
        self.needs_snapshot.set(false);
        if self.cached_serialized_data_url.borrow().as_ref() == Some(&next) {
            return;
        }
        let had_snapshot = self.cached_serialized_data_url.borrow().is_some();
        self.clear_snapshot();
        if had_snapshot && let Ok(url) = &next {
            let window = self.owner_window();
            window.image_cache().prepare_inline_svg(
                self.uuid,
                url.clone(),
                window.origin().immutable(),
                xml_source,
            );
        }
        *self.cached_serialized_data_url.borrow_mut() = Some(next);
    }

    fn serialize_subtree(&self, xml_source: &mut Vec<u8>) -> Result<ServoUrl, ()> {
        // 在 XML 写出期间合并计算样式。连续动画不再为每次采样创建完整的 DOM 副本。
        xml5ever::serialize::serialize(
            &mut *xml_source,
            &crate::dom::servoparser::html::HtmlSerialize::for_svg(self),
            xml5ever::serialize::SerializeOpts {
                traversal_scope: TraversalScope::IncludeNode,
            },
        )
        .map_err(|error| error!("无法序列化内联 SVG：{error}"))?;
        let base64_encoded_source = base64::engine::general_purpose::STANDARD.encode(xml_source);
        // Keep each inline `<svg>` on its own image-cache entry. Identical markup serializes to
        // the same data URL, so invalidating one element would evict the shared entry and
        // delete the rasterized image still displayed by other elements.
        let data_url = format!(
            "data:image/svg+xml;base64,{base64_encoded_source}#{}-{}",
            self.uuid,
            self.click_generation.get()
        );
        ServoUrl::parse(&data_url).map_err(|error| error!("无法解析内联 SVG 数据地址：{error}"))
    }

    /// 仅替换写入绘制快照的属性。普通 XML 序列化和脚本读到的仍是原始值。
    pub(crate) fn snapshot_attributes(
        &self,
        original_element: &Element,
        mut set: impl FnMut(LocalName, String),
    ) {
        use style::computed_values::mix_blend_mode::T as MixBlendMode;
        use style::properties::{ComputedValues, LonghandId, PropertyDeclarationId};

        // 副本同样会继承父节点的样式。只写有差异的值或需要覆盖呈现属性的值，
        // 避免深层动画为每个图元重复构造相同的样式字符串。
        type InheritedProperty = (LonghandId, fn(&ComputedValues, &ComputedValues) -> bool);
        const PAINT: &[InheritedProperty] = &[
            (LonghandId::Fill, ComputedValues::fill_equals),
            (LonghandId::FillOpacity, ComputedValues::fill_opacity_equals),
            (LonghandId::FillRule, ComputedValues::fill_rule_equals),
            (LonghandId::PaintOrder, ComputedValues::paint_order_equals),
            (LonghandId::Stroke, ComputedValues::stroke_equals),
            (LonghandId::StrokeWidth, ComputedValues::stroke_width_equals),
            (
                LonghandId::StrokeLinecap,
                ComputedValues::stroke_linecap_equals,
            ),
            (
                LonghandId::StrokeLinejoin,
                ComputedValues::stroke_linejoin_equals,
            ),
            (
                LonghandId::StrokeDasharray,
                ComputedValues::stroke_dasharray_equals,
            ),
            (
                LonghandId::StrokeDashoffset,
                ComputedValues::stroke_dashoffset_equals,
            ),
            (
                LonghandId::StrokeMiterlimit,
                ComputedValues::stroke_miterlimit_equals,
            ),
            (
                LonghandId::StrokeOpacity,
                ComputedValues::stroke_opacity_equals,
            ),
            (LonghandId::Visibility, ComputedValues::visibility_equals),
            (LonghandId::Color, ComputedValues::color_equals),
        ];
        // 排印属性还没有全部映射到 Stylo，保留原有 SVG 属性的优先级。
        const FONT: &[InheritedProperty] = &[
            (LonghandId::FontFamily, ComputedValues::font_family_equals),
            (LonghandId::FontSize, ComputedValues::font_size_equals),
            (LonghandId::FontStyle, ComputedValues::font_style_equals),
            (LonghandId::FontWeight, ComputedValues::font_weight_equals),
            (
                LonghandId::LetterSpacing,
                ComputedValues::letter_spacing_equals,
            ),
            (LonghandId::WordSpacing, ComputedValues::word_spacing_equals),
        ];

        let original_node = original_element.upcast::<Node>();
        let root = original_element == self.upcast::<Element>();
        if root {
            self.inline_svg_viewport_size(&mut set);
        }
        if self.click_generation.get() != 0
            && let Some(id) = self.upcast::<Element>().get_id()
            && let Some(begin) = Self::click_begin(original_element, &id)
        {
            set(LocalName::from("begin"), begin);
        }
        let Some(style) = original_element.style_without_reflow() else {
            return;
        };

        // 外部样式表也能覆盖 rect 的几何属性，usvg 只接收合并后的绘制快照。
        if original_element.local_name() == &local_name!("rect") {
            for (name, id) in [
                (local_name!("width"), LonghandId::Width),
                (local_name!("height"), LonghandId::Height),
            ] {
                let value = style.computed_value_to_string(PropertyDeclarationId::Longhand(id));
                if value.ends_with("px") || value.ends_with('%') {
                    set(name, value);
                }
            }
        }
        let parent = original_node
            .GetParentElement()
            .filter(|el| el.namespace() == &ns!(svg) && !root)
            .and_then(|el| el.style_without_reflow());
        let mut declarations = String::new();
        let mut append = |id: LonghandId| {
            let value = style.computed_value_to_string(PropertyDeclarationId::Longhand(id));
            let value = if matches!(id, LonghandId::Fill | LonghandId::Stroke) {
                let Some(value) = Self::localize_svg_paint_url(&value) else {
                    return;
                };
                value
            } else {
                value
            };
            if !value.is_empty() {
                declarations.push_str(id.name());
                declarations.push(':');
                declarations.push_str(&value);
                declarations.push(';');
            }
        };
        for &(id, equals) in PAINT {
            if parent.as_ref().is_some_and(|p| equals(&style, p))
                && !original_element.has_attribute(&LocalName::from(id.name()))
            {
                continue;
            }
            append(id);
        }
        for &(id, equals) in FONT {
            if parent.as_ref().is_some_and(|p| equals(&style, p))
                || original_element.has_attribute(&LocalName::from(id.name()))
            {
                continue;
            }
            append(id);
        }
        if *style.get_opacity() != 1.0 || original_element.has_attribute(&local_name!("opacity")) {
            append(LonghandId::Opacity);
        }
        if style.get_mix_blend_mode() != &MixBlendMode::Normal {
            append(LonghandId::MixBlendMode);
        }
        // 后代的 CSS 动画可能完全来自外部样式表。根变换由布局处理，
        // 后代只写入不需要额外参考盒的二维矩阵，避免把百分比当作零。
        let transforms = &style.get_box().transform;
        if !root &&
            !transforms.0.is_empty() &&
            !style
                .computed_value_to_string(PropertyDeclarationId::Longhand(LonghandId::Transform))
                .contains('%') &&
            let Ok((matrix, false)) = transforms.to_transform_3d_matrix(None)
        {
            use style::values::computed::transform::Matrix3D;
            use style_traits::ToCss;

            if let Ok(matrix) = Matrix3D::from(matrix).into_2d() {
                declarations.push_str("transform:");
                declarations.push_str(&matrix.to_css_string());
                declarations.push(';');
            }
        }
        if declarations.is_empty() {
            return;
        }

        let mut style_attr = if root {
            self.root_style_for_snapshot()
        } else {
            original_element
                .get_string_attribute(&local_name!("style"))
                .str()
                .to_owned()
        };
        if !style_attr.is_empty() && !style_attr.ends_with(';') {
            style_attr.push(';');
        }
        style_attr.push_str(&declarations);
        set(local_name!("style"), style_attr);
    }

    /// 根元素的 CSS 变换已应用在布局盒上，栅格化时不能再次缩放或平移。
    /// 仅从绘制副本的行内声明中移除 transform，保留后代和源 DOM 的变换。
    fn root_style_for_snapshot(&self) -> String {
        use style::properties::{LonghandId, PropertyId};

        let element = self.upcast::<Element>();
        if let Some(block) = element.style_attribute().borrow().as_ref() {
            let document = self.owner_document();
            let guard = document.style_shared_author_lock().read();
            let block = block.read_with(&guard);
            let property = PropertyId::NonCustom(LonghandId::Transform.into());
            if let Some(index) = block.first_declaration_to_remove(&property) {
                let mut copy = block.clone();
                copy.remove_property(&property, index);
                let mut serialized = String::new();
                copy.to_css(&mut serialized).unwrap();
                return serialized;
            }
        }
        element
            .get_string_attribute(&local_name!("style"))
            .str()
            .to_owned()
    }

    /// 图片解码器使用根属性确定视口，CSS 指定的绝对像素尺寸需要一并写出。
    fn inline_svg_viewport_size(&self, set: &mut impl FnMut(LocalName, String)) {
        use style::properties::{LonghandId, PropertyDeclarationId};

        let element = self.upcast::<Element>();
        let Some(style) = element.style_without_reflow() else {
            return;
        };
        for (local_name, longhand) in [
            (local_name!("width"), LonghandId::Width),
            (local_name!("height"), LonghandId::Height),
        ] {
            let value = style.computed_value_to_string(PropertyDeclarationId::Longhand(longhand));
            let Some(number) = value.strip_suffix("px") else {
                continue;
            };
            if !number
                .parse::<f32>()
                .is_ok_and(|number| number.is_finite() && number >= 0.0)
            {
                continue;
            }
            set(local_name, value);
        }
    }

    /// Stylo serializes computed url() values as absolute URLs, while the SVG rasterizer
    /// resolves paint servers by local fragment identifier. Rewrite fragment URLs back to
    /// url(#id) and skip URLs that cannot refer to an element in this SVG.
    fn localize_svg_paint_url(value: &str) -> Option<String> {
        let Some(rest) = value.strip_prefix("url(") else {
            return Some(value.to_owned());
        };
        let close = rest.find(')')?;
        let raw_url = rest[..close].trim();
        let suffix = &rest[close + 1..];
        let (quote, url) = if raw_url.len() >= 2
            && ((raw_url.starts_with('"') && raw_url.ends_with('"'))
                || (raw_url.starts_with('\'') && raw_url.ends_with('\'')))
        {
            (&raw_url[..1], &raw_url[1..raw_url.len() - 1])
        } else {
            ("", raw_url)
        };
        let fragment = url.rfind('#')?;
        Some(format!("url({quote}{}{quote}){suffix}", &url[fragment..]))
    }

    pub(crate) fn external_use_target(
        &self,
        cx: &mut JSContext,
        use_element: &Element,
    ) -> Option<DomRoot<Element>> {
        let href = use_element.get_string_attribute(&local_name!("href"));
        let Some(id_string) = href.str().strip_prefix("#").map(DOMString::from) else {
            return None;
        };

        let document = self.upcast::<Node>().owner_doc();
        let Some(referenced_element) = document.GetElementById(cx, id_string) else {
            return None;
        };
        let referenced_node = referenced_element.upcast::<Node>();

        // Don't use this node if it doesn't have an `<svg>` ancestor.
        if !referenced_node
            .inclusive_ancestors_unrooted(cx.no_gc(), ShadowIncluding::No)
            .any(|ancestor| ancestor.is::<SVGSVGElement>())
        {
            return None;
        };

        // Don't use this node if it already exists within the same `<svg>` element.
        if referenced_node
            .inclusive_ancestors_unrooted(cx.no_gc(), ShadowIncluding::No)
            .any(|ancestor| *ancestor == self.upcast())
        {
            return None;
        };

        Some(referenced_element)
    }

    // 将引用根元素的点击事件换算为相对时间。只改绘制副本，不改脚本可见的属性。
    fn click_begin(element: &Element, id: &str) -> Option<String> {
        if !matches!(
            &**element.local_name(),
            "animate" | "animateTransform" | "set"
        ) {
            return None;
        }
        let begin = element.get_attribute_string_value(&LocalName::from("begin"))?;
        let mut matched = false;
        let offsets = begin
            .split(';')
            .map(|item| {
                let item = item.trim();
                let Some(offset) = item.strip_prefix(id).and_then(|s| s.strip_prefix(".click"))
                else {
                    return item;
                };
                let offset = offset.trim();
                if !offset.is_empty() && !offset.starts_with(['+', '-']) {
                    return item;
                }
                matched = true;
                if offset.is_empty() {
                    "0s"
                } else {
                    offset.trim_start_matches('+').trim()
                }
            })
            .collect::<Vec<_>>();
        matched.then(|| offsets.join(";"))
    }

    pub(crate) fn invalidate_cached_serialized_subtree(&self, no_gc: &NoGC) {
        // 连续的动画回调可能在下一次布局前就更新属性。保留正在解码或栅格化的
        // 快照，否则每一帧都会在尚未产出像素时被取消。
        if !self.needs_snapshot.replace(true) {
            self.upcast::<Node>().dirty(no_gc, NodeDamage::Other);
        }
    }

    fn clear_snapshot(&self) {
        let Some(Ok(url)) = self.cached_serialized_data_url.borrow_mut().take() else {
            return;
        };
        let window = self.owner_window();
        window.layout_mut().remove_cached_image(&url);
        window
            .image_cache()
            .evict_completed_image(&url, window.origin().immutable(), &None);
        window.image_cache().evict_rasterized_image(&self.uuid);
    }

    /// <https://www.w3.org/TR/SVG11/coords.html#ViewBoxAttribute>
    pub fn ratio_from_view_box(&self, view_box: Option<&DOMString>) -> Option<f32> {
        let view_box = view_box?;

        let view_box_str = view_box.str();
        let mut iter = view_box_str
            .split(|c| char_is_whitespace(c) || c == ',')
            .filter(|part| !part.is_empty());
        let _min_x = iter.next().and_then(|string| parse_double(string).ok())?;
        let _min_y = iter.next().and_then(|string| parse_double(string).ok())?;

        let width = iter.next().and_then(|string| parse_double(string).ok())?;
        if width == 0f64 {
            return None;
        }
        let height = iter.next().and_then(|string| parse_double(string).ok())?;
        if height == 0f64 {
            return None;
        }
        if width < 0f64 || height < 0f64 {
            Console::error_to_console(
                &self.global(),
                "ViewBox does not have valid dimension".into(),
            );
            return None;
        }

        if iter.next().is_none() {
            Some(width as f32 / height as f32)
        } else {
            None
        }
    }
}

impl<'dom> LayoutDom<'dom, SVGSVGElement> {
    pub(crate) fn data(self) -> SVGElementData<'dom> {
        let svg_id = self.unsafe_get().uuid;
        let element = self.upcast::<Element>();
        let width = element.get_attr_for_layout(&ns!(), &local_name!("width"));
        let height = element.get_attr_for_layout(&ns!(), &local_name!("height"));
        let view_box_ratio = self.unsafe_get().viewbox_ratio.get();
        SVGElementData {
            needs_snapshot: self.unsafe_get().needs_snapshot.get(),
            source: self
                .unsafe_get()
                .cached_serialized_data_url
                .borrow()
                .clone(),
            width,
            height,
            view_box_ratio,
            svg_id,
        }
    }
}

impl VirtualMethods for SVGSVGElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGGraphicsElement>() as &dyn VirtualMethods)
    }

    fn handle_event(&self, cx: &mut JSContext, event: &Event) {
        self.super_type().unwrap().handle_event(cx, event);
        if &*event.type_() != "click" {
            return;
        }
        let Some(id) = self.upcast::<Element>().get_id() else {
            return;
        };
        if self
            .upcast::<Node>()
            .traverse_preorder(ShadowIncluding::No)
            .any(|node| {
                node.downcast::<Element>()
                    .is_some_and(|el| Self::click_begin(el, &id).is_some())
            })
        {
            self.click_generation
                .set(self.click_generation.get().wrapping_add(1));
            self.invalidate_cached_serialized_subtree(cx.no_gc());
        }
    }

    fn cloning_steps(
        &self,
        cx: &mut js::context::JSContext,
        copy: &Node,
        maybe_doc: Option<&Document>,
        clone_children: CloneChildrenFlag,
    ) {
        if let Some(super_type) = self.super_type() {
            super_type.cloning_steps(cx, copy, maybe_doc, clone_children);
        }
        // Cloning copies attributes without going through `parse_plain_attribute`, so the
        // cached viewBox ratio would stay unset on the copy (cloneNode / `icon()` templates).
        // Recompute it from the copied attribute so layout sees the real viewBox.
        let Some(copy_svg) = copy.downcast::<SVGSVGElement>() else {
            return;
        };
        let view_box = copy_svg
            .upcast::<Element>()
            .get_attribute_string_value_with_namespace(&ns!(), &local_name!("viewBox"))
            .map(DOMString::from);
        copy_svg
            .viewbox_ratio
            .set(copy_svg.ratio_from_view_box(view_box.as_ref()));
    }

    fn attribute_affects_presentational_hints(&self, attr: AttrRef<'_>) -> bool {
        match attr.local_name() {
            &local_name!("width") | &local_name!("height") => true,
            _ => self
                .super_type()
                .unwrap()
                .attribute_affects_presentational_hints(attr),
        }
    }

    fn parse_plain_attribute(&self, name: &LocalName, value: DOMString) -> AttrValue {
        match *name {
            local_name!("width") | local_name!("height") => {
                let value = &value.str();
                let parser = &mut Parser::new(value);
                let doc = self.owner_document();
                let url = doc.url().into_url().into();
                let context = ParserContext::new(
                    Origin::Author,
                    &url,
                    None,
                    ParsingMode::ALLOW_UNITLESS_LENGTH,
                    doc.quirks_mode(),
                    /* namespaces = */ Default::default(),
                    None,
                    None,
                    /* attr_taint = */ Default::default(),
                );
                let val = LengthPercentage::parse_quirky(
                    &context,
                    parser,
                    style::values::specified::AllowQuirks::Always,
                );
                AttrValue::LengthPercentage(value.to_string(), val.ok())
            },

            local_name!("viewBox") => {
                let viewbox_ratio = self.ratio_from_view_box(Some(&value));
                self.viewbox_ratio.set(viewbox_ratio);
                self.super_type()
                    .unwrap()
                    .parse_plain_attribute(name, value)
            },
            _ => self
                .super_type()
                .unwrap()
                .parse_plain_attribute(name, value),
        }
    }

    fn unbind_from_tree(&self, cx: &mut js::context::JSContext, context: &UnbindContext<'_>) {
        if let Some(s) = self.super_type() {
            s.unbind_from_tree(cx, context);
        }

        self.needs_snapshot.set(false);
        self.clear_snapshot();
        self.owner_window().image_cache().remove_rasterized_image(&self.uuid);
    }
}
