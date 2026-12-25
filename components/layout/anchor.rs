/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! CSS Anchor Positioning support.
//!
//! Stage 1: after every layout, collect the boxes that declare an `anchor-name`
//! into an [`AnchorMap`] so that `anchor()` functions can be resolved against
//! them. See <https://drafts.csswg.org/css-anchor-position-1/>.

use std::collections::HashMap;

use app_units::Au;
use layout_api::{LayoutElement, LayoutNode};
use script::layout_dom::ServoLayoutNode;
use style::logical_geometry::PhysicalSide;
use style::properties::ComputedValues;
use style::values::DashedIdent;
use style::values::computed::Inset;
use style::values::computed::position::AnchorSide;
use style::values::generics::position::AnchorSideKeyword;
use style::values::specified::position::PositionAnchorKeyword;

use crate::context::LayoutContext;
use crate::dom::{NodeExt, WeakLayoutBox};
use crate::geom::{PhysicalRect, PhysicalSides, PhysicalSize};

/// A map from `<dashed-ident>` anchor names to the layout box that declares them.
///
/// The boxes are held weakly and the map is rebuilt after every layout, so entries
/// whose box has gone away simply disappear from the map.
#[derive(Default)]
pub(crate) struct AnchorMap {
    map: HashMap<DashedIdent, WeakLayoutBox>,
}

/// Collect the anchor names declared by `root` and its descendants into
/// `context.anchor_map`, replacing any previous contents.
pub(crate) fn collect_anchor_names(root: ServoLayoutNode<'_>, context: &LayoutContext) {
    let mut map = HashMap::new();
    collect_anchor_names_recursive(&root, context, &mut map);
    *context.anchor_map.lock() = AnchorMap { map };
}

fn collect_anchor_names_recursive(
    node: &ServoLayoutNode,
    context: &LayoutContext,
    map: &mut HashMap<DashedIdent, WeakLayoutBox>,
) {
    // Text nodes inherit the style of their parent element, so only elements may
    // declare anchor names. Elements without style data (e.g. descendants of a
    // `display: none` element) have no computed style to read, and elements
    // without a layout box (e.g. `display: none` itself) are skipped by
    // `anchor_weak_box`.
    if let Some(element) = node.as_element() {
        if element.style_data().is_some() {
            let style = node.style(&context.style_context);
            let anchor_names = &style.get_anchor_name().value.0;
            if !anchor_names.is_empty() {
                if let Some(weak_box) = node.anchor_weak_box() {
                    for anchor_name in anchor_names.iter() {
                        map.insert(anchor_name.clone(), weak_box.clone());
                    }
                }
            }
        }
    }

    for child in node.dom_children() {
        collect_anchor_names_recursive(&child, context, map);
    }
}

/// Resolve any `anchor()` functions in the inset properties of `style` into offsets
/// relative to the containing block with the given physical size `cb_size`.
///
/// A `None` entry means that the property is not an `anchor()` function or that it
/// could not be resolved. In that case the caller keeps the existing value, which is
/// the fallback of the `anchor()` function (if any).
///
/// Known limitations of this stage:
/// - The anchor's `border_rect` is relative to its parent fragment's content box, so
///   this assumes that the anchor's parent fragment is the containing block and that
///   the containing block has no padding or border.
/// - The anchor must be laid out before the anchored element.
/// - `start`/`end` sides are resolved as horizontal left-to-right.
pub(crate) fn resolve_anchor_offsets(
    context: &LayoutContext,
    style: &ComputedValues,
    cb_size: PhysicalSize<Au>,
) -> PhysicalSides<Option<Au>> {
    let position = style.get_position();
    PhysicalSides::new(
        resolve_inset(context, style, &position.top, PhysicalSide::Top, cb_size),
        resolve_inset(
            context,
            style,
            &position.right,
            PhysicalSide::Right,
            cb_size,
        ),
        resolve_inset(
            context,
            style,
            &position.bottom,
            PhysicalSide::Bottom,
            cb_size,
        ),
        resolve_inset(context, style, &position.left, PhysicalSide::Left, cb_size),
    )
}

fn resolve_inset(
    context: &LayoutContext,
    style: &ComputedValues,
    inset: &Inset,
    inset_side: PhysicalSide,
    cb_size: PhysicalSize<Au>,
) -> Option<Au> {
    let Inset::AnchorFunction(function) = inset else {
        return None;
    };

    // An `anchor()` side that isn't parallel to this inset's axis is invalid, so the
    // declaration falls back to the function's fallback value.
    if !function.side.valid_for(inset_side) {
        return None;
    }

    // 显式名称优先，省略时使用定位元素的 position-anchor。
    let name = &function.target_element.value;
    let name = if name.is_empty() {
        let PositionAnchorKeyword::Ident(default_name) = &style.get_position_anchor().value else {
            return None;
        };
        default_name
    } else {
        name
    };
    let anchor_box = context.anchor_map.lock().map.get(name)?.upgrade()?;
    let anchor_rect = anchor_box.with_base(|base| {
        base.fragments()
            .first()
            .and_then(|fragment| fragment.retrieve_box_fragment())
            .map(|box_fragment| box_fragment.border_rect())
    })??;

    Some(anchor_edge(
        &anchor_rect,
        &function.side,
        inset_side,
        cb_size,
    ))
}

/// Resolve `anchor_side` on the anchor's `anchor_rect` into the value of the inset
/// property on `inset_side`, measured from the corresponding edge of the
/// containing block.
/// containing block.
fn anchor_edge(
    anchor_rect: &PhysicalRect<Au>,
    anchor_side: &AnchorSide,
    inset_side: PhysicalSide,
    cb_size: PhysicalSize<Au>,
) -> Au {
    let horizontal = matches!(inset_side, PhysicalSide::Left | PhysicalSide::Right);
    let (start, end) = if horizontal {
        (anchor_rect.min_x(), anchor_rect.max_x())
    } else {
        (anchor_rect.min_y(), anchor_rect.max_y())
    };
    let position = match anchor_side {
        AnchorSide::Percentage(percentage) => {
            start + Au::from_f32_px((end - start).to_f32_px() * percentage.0)
        },
        AnchorSide::Keyword(keyword) => match keyword {
            AnchorSideKeyword::Inside => match inset_side {
                PhysicalSide::Left | PhysicalSide::Top => start,
                PhysicalSide::Right | PhysicalSide::Bottom => end,
            },
            AnchorSideKeyword::Outside => match inset_side {
                PhysicalSide::Left | PhysicalSide::Top => end,
                PhysicalSide::Right | PhysicalSide::Bottom => start,
            },
            AnchorSideKeyword::Start | AnchorSideKeyword::SelfStart => start,
            AnchorSideKeyword::End | AnchorSideKeyword::SelfEnd => end,
            AnchorSideKeyword::Center => {
                Au::from_f32_px((start.to_f32_px() + end.to_f32_px()) / 2.0)
            },
            // Cross-axis keywords are rejected when parsing `anchor()`.
            AnchorSideKeyword::Left | AnchorSideKeyword::Top => start,
            AnchorSideKeyword::Right | AnchorSideKeyword::Bottom => end,
        },
    };

    match inset_side {
        PhysicalSide::Left | PhysicalSide::Top => position,
        PhysicalSide::Right => cb_size.width - position,
        PhysicalSide::Bottom => cb_size.height - position,
    }
}
