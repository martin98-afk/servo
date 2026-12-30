/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// 每个布局线程只记上一段。增量模式额外验证原切片身份，复用已封闭行的物理字形段。
use std::cell::RefCell;
use std::sync::{Arc, LazyLock, Weak};

use app_units::Au;
use fonts::ShapedTextSlice;
use servo_base::text::Utf32CodeUnits;

use super::text_run::{PlannedRuns, RunSlices, TextRun, TextRunItem, TextRunSegment};
use super::{InlineFormattingContextLayout, TextWrapMode, TypesetOrientation};

static REPLAY: LazyLock<bool> =
    LazyLock::new(|| std::env::var("DRIFOX_STAGE18").as_deref() == Ok("1"));

static COMPACT_LINES: LazyLock<bool> = LazyLock::new(|| {
    // 已启用会话行与续排的客户端默认合并封闭行。仍允许按进程关闭。
    *super::stream_plan::CHAIN
        && *REPLAY
        && std::env::var("DRIFOX_STAGE17").as_deref() == Ok("1")
        && std::env::var_os("DRIFOX_STAGE21").is_none_or(|value| value == "1")
});

#[derive(Default)]
struct Prefix {
    // 弱引用防止地址复用误命中。已验证的片段从不包含尚未显示的文字。
    source: Vec<Weak<ShapedTextSlice>>,
    table: Weak<PlannedRuns>,
    chain: Weak<()>,
    visible: usize,
    sealed: usize,
    spans: Vec<(usize, usize, Arc<ShapedTextSlice>)>,
}

impl Prefix {
    fn validate(&mut self, slices: &RunSlices, same_width: bool) -> usize {
        // 只有通过独立汉字、字体与原文前缀检查的严格追加才能继承标记。
        // 跨多次追加也只读两次均封闭的交集，绝不暴露预排但未揭示的后缀。
        if let RunSlices::Visible { table, end } = slices
            && let Some(chain) = &table.chain
        {
            let visible = self.visible.min(*end);
            let common = if !same_width {
                0
            } else if self.table.as_ptr() == Arc::as_ptr(table) {
                visible
            } else if self.chain.as_ptr() == Arc::as_ptr(chain) {
                visible.min(self.sealed).min(table.sealed)
            } else {
                0
            };
            self.source.clear();
            self.table = Arc::downgrade(table);
            self.chain = Arc::downgrade(chain);
            self.visible = *end;
            self.sealed = table.sealed;
            self.spans
                .truncate(self.spans.partition_point(|(_, end, _)| *end <= common));
            return common;
        }
        self.chain = Weak::new();
        self.visible = 0;
        // 其他计划保留逐片身份核对。
        let same_plan = match slices {
            RunSlices::Visible { table, .. } => {
                let matches = self.table.as_ptr() == Arc::as_ptr(table);
                self.table = Arc::downgrade(table);
                matches
            },
            RunSlices::Owned(_) => {
                self.table = Weak::new();
                false
            },
        };
        let common = if same_plan {
            self.source.len().min(slices.len())
        } else {
            self.source
                .iter()
                .zip(slices.iter())
                .take_while(|(old, new)| old.as_ptr() == Arc::as_ptr(new))
                .count()
        };
        let keep = if same_width {
            self.spans.partition_point(|(_, end, _)| *end <= common)
        } else {
            0
        };
        self.spans.truncate(keep);
        self.source.truncate(common);
        self.source
            .extend(slices[common..].iter().map(Arc::downgrade));
        if same_width { common } else { 0 }
    }

    fn next(
        &mut self,
        cursor: &mut usize,
        slices: &[Arc<ShapedTextSlice>],
        start: usize,
        end: usize,
    ) -> (usize, Arc<ShapedTextSlice>) {
        if let Some((from, to, span)) = self.spans.get(*cursor) {
            if *from == start && *to <= end {
                *cursor += 1;
                return (*to - start, span.clone());
            }
            self.spans.truncate(*cursor);
        }
        let parts = &slices[start..end];
        // 仅在有追加证明且换行已封闭时压紧。尾行继续指向原字形，下一次追加仍可重排。
        let (count, part) = if *COMPACT_LINES
            && self.chain.strong_count() > 0
            && let Some(line) = ShapedTextSlice::compact_simple_line(parts)
        {
            if *super::stream_plan::TRACE {
                eprintln!("封闭行合并 {} {}", parts.len(), line.glyph_count());
            }
            (parts.len(), line)
        } else {
            ShapedTextSlice::contiguous_prefix(parts)
        };
        self.spans.push((start, start + count, part.clone()));
        *cursor += 1;
        (count, part)
    }
}

#[derive(Default)]
struct LinePlan {
    width: Au,
    first_width: Au,
    advances: Vec<Au>,
    prefix: Prefix,
    // 每个已封闭行的右开边界和实际占宽。最后一个未封闭行不能作为下次的起点。
    closed: Vec<(usize, Au)>,
}

impl LinePlan {
    fn extend(&mut self, width: Au, first_width: Au, common: usize) -> (usize, Au) {
        // 行末以后一片的宽度也必须相同，才能证明该片仍会换行。
        if self.width != width || self.first_width != first_width {
            self.closed.clear();
            self.width = width;
            self.first_width = first_width;
        } else {
            self.closed
                .truncate(self.closed.partition_point(|&(end, _)| end < common));
        }
        let mut start = self.closed.last().map_or(0, |row| row.0);
        let mut used = Au(0);
        for (index, advance) in self.advances.iter().enumerate().skip(start) {
            let available = if start == 0 { first_width } else { width };
            if index != start && advance.0 > available.0 - used.0 {
                self.closed.push((index, used));
                start = index;
                used = Au(0);
            }
            used += *advance;
        }
        (self.advances.len(), used)
    }
}

thread_local! {
    static LAST: RefCell<LinePlan> = RefCell::default();
}

pub(super) fn layout(
    layout: &mut InlineFormattingContextLayout,
    text: &TextRun,
    segment: &TextRunSegment,
) -> bool {
    let slices = &segment.runs;
    // 前一字体留下的部分行只影响第一行可用宽度。仅接受真实软断点后的最后一个批次。
    let continuation = text.items.len() > 1
        && segment.break_at_start
        && matches!(slices, RunSlices::Visible { .. })
        && *super::stream_plan::CHAIN
        && matches!(text.items.last(), Some(TextRunItem::TextSegment(last)) if std::ptr::eq(last.as_ref(), segment))
        && text.items.iter().all(|item| matches!(item, TextRunItem::TextSegment(run)
            if run.info.font_info.bidi_level.number() == 0 && run.info.orientation == TypesetOrientation::Horizontal));
    if !(32..=4096).contains(&slices.len())
        || layout.ifc.inline_items.len() != 1
        || (text.items.len() != 1 && !continuation)
        || layout.sequential_layout_state.is_some()
        || layout.text_wrap_mode != TextWrapMode::Wrap
        || segment.info.orientation != TypesetOrientation::Horizontal
        || segment.info.font_info.bidi_level.number() != 0
        || layout.containing_block().style.writing_mode.is_vertical()
        || (layout.current_line.inline_position != Au(0) && !continuation)
        || layout.ifc.is_single_line_text_input
        || layout.containing_block().inline_size() <= Au(0)
    {
        return false;
    }
    // 后续整行重放会按正常方式提交到下一行。避免极端 CSS 宽度下 Au 饱和使两行误合并。
    let width = layout.containing_block().inline_size();
    if width.0 > app_units::MAX_AU.0 / 2 {
        return false;
    }
    LAST.with(|cache| {
        let Ok(mut plan) = cache.try_borrow_mut() else {
            return false;
        };
        let replay = *REPLAY && segment.shaped_text.is_none();
        let mut prefix = if replay {
            Some(std::mem::take(&mut plan.prefix))
        } else {
            if *REPLAY {
                plan.prefix = Prefix::default();
            }
            None
        };
        let checked = prefix
            .as_mut()
            .map_or(0, |p| p.validate(slices, width == plan.width));
        let mut common = checked;
        for (i, slice) in slices.iter().enumerate().skip(checked) {
            let advance = slice.total_advance();
            // 必须是独立的自然断点，没有可折叠空白、悬挂标点或逆向游标。
            if slice.is_rtl()
                || slice.all_white_space()
                || !slice.has_non_hangable_non_removable_content()
                || slice.hangable_advance() != Au(0)
                || slice.removable_advance() != Au(0)
                || slice.total_word_separators() != 0
                || advance <= Au(0)
                || advance > width
            {
                plan.closed.clear();
                return false;
            }
            if common == i && plan.advances.get(i) == Some(&advance) {
                common += 1;
            } else {
                if i == common {
                    plan.advances.truncate(i);
                }
                plan.advances.push(advance);
            }
        }
        plan.advances.truncate(slices.len());
        let first_width = if continuation {
            // 校验全部完成后才提交前一批次。第一片放不下时由原换行器移到下一行。
            layout.process_soft_wrap_opportunity();
            let occupied = layout.current_line.inline_position;
            if occupied < Au(0) || !layout.current_line.has_content {
                plan.closed.clear();
                return false;
            }
            let available = width - occupied;
            if available >= plan.advances[0] {
                available
            } else {
                width
            }
        } else {
            width
        };
        let tail = plan.extend(width, first_width, common);
        let mut start = 0;
        let mut cursor = 0;
        let mut next_span = |start, end| match &mut prefix {
            Some(p) if end < slices.len() => p.next(&mut cursor, slices, start, end),
            _ => ShapedTextSlice::contiguous_prefix(&slices[start..end]),
        };
        let mut offset =
            segment.character_range.start - text.run_data.character_range_in_ifc_text.start;
        for &(end, advance) in plan.closed.iter().chain(std::iter::once(&tail)) {
            if start != 0 {
                layout.process_soft_wrap_opportunity();
            }
            // 跨越续接点时按原始字形缓冲分段，整行只计算一次块轴贡献。
            let (count, first) = next_span(start, end);
            let next = offset + first.character_count();
            layout.push_shaped_text_slice_to_unbreakable_segment(
                first,
                text,
                segment.info.font_info.font.clone(),
                segment.info.font_info.bidi_level,
                segment.info.orientation,
                offset..next,
            );
            layout.current_line_segment.inline_size = advance;
            offset = next;
            start += count;
            while start < end {
                let (count, slice) = next_span(start, end);
                let next: Utf32CodeUnits = offset + slice.character_count();
                layout.push_text_item(
                    slice,
                    text,
                    segment.info.font_info.font.clone(),
                    segment.info.font_info.bidi_level,
                    segment.info.orientation,
                    offset..next,
                );
                offset = next;
                start += count;
            }
        }
        if let Some(mut prefix) = prefix {
            prefix.spans.truncate(cursor);
            plan.prefix = prefix;
        }
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_lines_revalidate_overflow_neighbor_and_resize() {
        let mut plan = LinePlan {
            advances: vec![Au(3); 7],
            ..Default::default()
        };
        assert_eq!(plan.extend(Au(8), Au(8), 0), (7, Au(3)));
        assert_eq!(plan.closed, [(2, Au(6)), (4, Au(6)), (6, Au(6))]);
        plan.advances[4] = Au(2);
        assert_eq!(plan.extend(Au(8), Au(8), 4), (7, Au(6)));
        assert_eq!(plan.closed, [(2, Au(6)), (5, Au(8))]);
        assert_eq!(plan.extend(Au(20), Au(20), 7), (7, Au(20)));
        assert!(plan.closed.is_empty());
        assert_eq!(plan.extend(Au(10), Au(6), 7), (7, Au(6)));
        assert_eq!(plan.closed, [(2, Au(6)), (5, Au(8))]);
        assert_eq!(plan.extend(Au(10), Au(3), 7), (7, Au(8)));
        assert_eq!(plan.closed, [(1, Au(3)), (4, Au(9))]);
    }
}
