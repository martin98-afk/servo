/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! 只复用已经揭示的不可变字形段。颜色、裁剪、选区和命中仍由本帧生成。

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Weak};

use rustc_hash::FxHashMap;

use super::{
    Au, GlyphInstance, PhysicalPoint, ShapedTextSlice, TypesetOrientation, collect_glyphs,
};
use style::properties::ComputedValues;

struct Commands {
    // 即使字形段已销毁，弱引用也保证索引地址不会被其他缓冲重用。
    owner: Weak<ShapedTextSlice>,
    origin: PhysicalPoint<Au>,
    advance: Au,
    glyphs: Rc<[GlyphInstance]>,
}

thread_local! {
    static RUNS: RefCell<FxHashMap<usize, Commands>> = RefCell::default();
}

static BORROW: LazyLock<bool> =
    LazyLock::new(|| std::env::var("DRIFOX_STAGE19").as_deref() == Ok("1"));

static ENABLED: LazyLock<bool> =
    LazyLock::new(|| std::env::var("DRIFOX_STAGE18").as_deref() == Ok("1"));

pub(super) fn collect(
    output: &mut Vec<GlyphInstance>,
    slice: &Arc<ShapedTextSlice>,
    origin: PhysicalPoint<Au>,
    orientation: TypesetOrientation,
    adjustment: Au,
    style: &ComputedValues,
) -> (Au, Option<Rc<[GlyphInstance]>>) {
    let mut normal = || collect_glyphs(output, slice, origin, orientation, adjustment);
    if !*ENABLED
        || orientation != TypesetOrientation::Horizontal
        || adjustment != Au(0)
        || !(8..=128).contains(&slice.glyph_count())
        || style
            .custom_properties()
            .get_for_cssom(&style::Atom::from("dfx-live-tail"))
            .is_none()
    {
        return (normal(), None);
    }
    RUNS.with(|runs| {
        let mut runs = runs.borrow_mut();
        let key = Arc::as_ptr(slice) as usize;
        if let Some(old) = runs.get(&key)
            && old.origin == origin
        {
            // 列表提交前保留强引用，避免再次搬运字形和长时间持有线程缓存借用。
            if *BORROW {
                return (old.advance, Some(old.glyphs.clone()));
            }
            output.clear();
            output.extend_from_slice(&old.glyphs);
            return (old.advance, None);
        }
        let advance = collect_glyphs(output, slice, origin, orientation, adjustment);
        if runs.len() >= 128 {
            runs.retain(|_, entry| entry.owner.strong_count() > 0);
        }
        if runs.len() < 128 {
            runs.insert(
                key,
                Commands {
                    owner: Arc::downgrade(slice),
                    origin,
                    advance,
                    glyphs: output.as_slice().into(),
                },
            );
        }
        (advance, None)
    })
}
