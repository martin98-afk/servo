/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// 只复用一份逐字可截断的塑形结果。可见部分的字符数仍来自真实文本节点。
// 未揭示的后缀不生成行框、命中区、选区或显示列表。
use std::cell::RefCell;
use std::sync::{Arc, LazyLock, Weak};

use fonts::{Font, ShapedTextSlicer, ShapingOptions, TrailingWhiteSpace};
use servo_base::text::{Utf8CodeUnits, Utf32CodeUnits};
use style::computed_values::word_break::T as WordBreak;
use style::properties::ComputedValues;

use super::text_run::{FontAndScriptInfo, PlannedRuns, RunSlices};

pub(super) static SHARED: LazyLock<bool> =
    LazyLock::new(|| std::env::var("DRIFOX_STAGE19").as_deref() == Ok("1"));

pub(super) static CHAIN: LazyLock<bool> =
    LazyLock::new(|| *SHARED && std::env::var("DRIFOX_STAGE20").as_deref() == Ok("1"));

struct Plan {
    text: String,
    breaks: Option<Vec<Utf8CodeUnits>>,
    font: Weak<Font>,
    options: ShapingOptions,
    runs: Arc<PlannedRuns>,
    spliceable: bool,
}

impl Plan {
    fn visible(&self, end: usize) -> RunSlices {
        if *SHARED {
            RunSlices::Visible {
                table: self.runs.clone(),
                end,
            }
        } else {
            RunSlices::Owned(self.runs.slices[..end].to_vec())
        }
    }
}

thread_local! {
    static LAST: RefCell<Option<Plan>> = const { RefCell::new(None) };
}

pub(super) static TRACE: LazyLock<bool> =
    LazyLock::new(|| std::env::var("DRIFOX_STREAM_TRACE").as_deref() == Ok("1"));
pub(super) static ENABLED: LazyLock<bool> =
    LazyLock::new(|| std::env::var("DRIFOX_STREAM_PLAN").as_deref() == Ok("1"));
static INCREMENTAL: LazyLock<bool> =
    LazyLock::new(|| std::env::var("DRIFOX_STAGE17").as_deref() == Ok("1"));

// 只从旧段内部有安全标记的位置续接，不假设字符串末尾是安全边界。
// 以 32 字为一段，避免长时间逐字更新后保留数千个小字形对象。
fn resume_at(old: &str, new: &str, spliceable: bool) -> usize {
    if !spliceable || old.len() >= new.len() || !new.starts_with(old) {
        return 0;
    }
    sealed(old.len() / 3)
}

fn sealed(len: usize) -> usize {
    (len.saturating_sub(1) / 32) * 32
}

// 返回安全切片数和对应的字符下标。标点不能单独挪到下一行，
// 旧断点和当前 ICU 的前缀必须逐项相等，否则重新塑形整段。
fn seam(
    chars: usize,
    old: Option<&[Utf8CodeUnits]>,
    new: Option<&[Utf8CodeUnits]>,
) -> (usize, usize) {
    match (old, new) {
        (None, None) => (chars, chars),
        (Some(old), Some(new)) => {
            let count = old.partition_point(|p| p.0 as usize <= chars * 3);
            if count == 0 || !new.starts_with(&old[..count]) {
                return (0, 0);
            }
            (count, old[count - 1].0 as usize / 3)
        },
        _ => (0, 0),
    }
}

pub(super) fn visible_runs(
    visible: &str,
    info: &FontAndScriptInfo,
    style: &ComputedValues,
    breaks: Option<&[Utf8CodeUnits]>,
) -> Option<RunSlices> {
    if style.get_inherited_text().word_break == WordBreak::KeepAll {
        return None;
    }
    let properties = style.custom_properties();
    let value = properties
        .get_for_cssom(&style::Atom::from("dfx-stream-plan"))
        .map(|v| v.to_variable_value());
    let hinted = value
        .as_ref()
        .map(|v| v.css_text().trim())
        .filter(|s| (96..=12288).contains(&s.len()) && s.starts_with(visible));
    let incremental = *INCREMENTAL
        && properties
            .get_for_cssom(&style::Atom::from("dfx-live-tail"))
            .is_some();
    if hinted.is_none() && (!incremental || visible.len() < 96) {
        return None;
    }
    // 混排只处理已显示的实际文本。只允许三字节字符，避免断点落入字节中间。
    if let Some(points) = breaks
        && (!incremental
            || points.last()?.0 as usize != visible.len()
            || !visible.chars().all(|ch| ch.len_utf8() == 3))
    {
        return None;
    }
    let text = if breaks.is_some() {
        visible
    } else {
        hinted.unwrap_or(visible)
    };
    let font = &info.font_info.font;
    let options = ShapingOptions::from(info);
    let count = breaks.map_or(visible.len() / 3, |points| points.len());
    LAST.with(|slot| {
        let mut last = slot.try_borrow_mut().ok()?;
        let prior = last
            .as_ref()
            .filter(|plan| plan.options == options && plan.font.as_ptr() == Arc::as_ptr(font));
        if let Some(plan) = prior
            && plan.text == text
            && plan.breaks.as_deref() == breaks
        {
            if *TRACE {
                eprintln!("流式塑形复用 {count}");
            }
            return Some(plan.visible(count));
        }
        let (start, offset) = prior.map_or((0, 0), |p| {
            let chars = resume_at(&p.text, text, incremental && p.spliceable);
            seam(chars, p.breaks.as_deref(), breaks)
        });
        let boundary = sealed(text.len() / 3);
        let sealed = breaks.map_or(boundary, |points| {
            points.partition_point(|p| p.0 as usize <= boundary * 3)
        });
        let suffix = &text[offset * 3..];
        let (shaped, spliceable) = font.shape_han_run(suffix, &options, breaks.is_some())?;
        if start != 0 && !spliceable {
            // 新接缝依赖左侧上下文时，交回未分段的普通排版。
            *last = None;
            return None;
        }
        let mut slicer = ShapedTextSlicer::new(Arc::new(shaped));
        let end = breaks.map_or(text.len() / 3, |points| points.len());
        let mut runs = Vec::with_capacity(end - start);
        for i in start..end {
            let cursor = breaks.map_or(i + 1, |points| points[i].0 as usize / 3);
            runs.push(slicer.slice_until_character_offset(
                Utf32CodeUnits((cursor - offset) as u32),
                TrailingWhiteSpace::default(),
                false,
            )?);
        }
        if start != 0 {
            let plan = last.as_mut()?;
            // 只有旧布局还在读取切片表时才复制。切勿在接缝校验前修改已提交的前缀。
            if plan.runs.chain.is_some() && Arc::strong_count(&plan.runs) > 1 {
                // 旧帧仍在使用时，只拷贝封闭段。避免复制后马上丢弃尾段，再扩容。
                let mut slices = Vec::with_capacity(start + runs.len());
                slices.extend_from_slice(&plan.runs.slices[..start]);
                slices.extend(runs);
                plan.runs = Arc::new(PlannedRuns {
                    slices,
                    sealed,
                    chain: plan.runs.chain.clone(),
                });
            } else {
                let table = Arc::make_mut(&mut plan.runs);
                table.sealed = sealed;
                table.slices.truncate(start);
                table.slices.extend(runs);
            }
            if let (Some(stored), Some(points)) = (&mut plan.breaks, breaks) {
                stored.truncate(start);
                stored.extend_from_slice(&points[start..]);
                if *TRACE {
                    eprintln!("混排断点复用 {start} {offset}");
                }
            }
            plan.text.push_str(&text[plan.text.len()..]);
            if *TRACE {
                eprintln!("流式尾段拼接 {start} {}", suffix.len() / 3);
            }
            return Some(plan.visible(count));
        }
        if *TRACE {
            eprintln!("流式塑形准备 {}", runs.len());
        }
        let plan = Plan {
            text: text.to_owned(),
            breaks: breaks.map(<[_]>::to_vec),
            font: Arc::downgrade(font),
            options,
            runs: Arc::new(PlannedRuns {
                slices: runs,
                sealed,
                chain: (*CHAIN && spliceable).then(|| Arc::new(())),
            }),
            spliceable,
        };
        let output = plan.visible(count);
        *last = Some(plan);
        Some(output)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_plan_obeys_real_icu_seams() {
        let a = [3, 9, 12, 15].map(Utf8CodeUnits);
        let b = [3, 9, 12, 18].map(Utf8CodeUnits);
        assert_eq!(seam(2, Some(&a), Some(&b)), (1, 1));
        assert_eq!(seam(3, Some(&a), Some(&b)), (2, 3));
        assert_eq!(seam(5, Some(&a), Some(&b)), (0, 0));
        assert_eq!(seam(4, None, Some(&a)), (0, 0));
    }

    #[test]
    fn stream_plan_rejects_rewrites_and_unverified_joins() {
        let a = "甲".repeat(32);
        let b = "甲".repeat(33);
        let c = "甲".repeat(70);
        assert_eq!(resume_at(&a, &b, true), 0);
        for n in 1..=4096 {
            assert!(sealed(n) < n);
            assert_eq!(sealed(n) % 32, 0);
            assert!(sealed(n + 1) >= sealed(n));
        }
        assert_eq!(resume_at(&b, &c, true), 32);
        assert_eq!(resume_at(&b, &c, false), 0);
        assert_eq!(resume_at(&c, &b, true), 0);
        assert_eq!(resume_at(&b, &c.replacen('甲', "乙", 1), true), 0);
    }
}
