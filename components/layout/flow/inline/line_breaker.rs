/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::borrow::Cow;
use std::ops::Range;

use icu_segmenter::LineSegmenter;
use icu_segmenter::options::{LineBreakOptions, LineBreakWordOption};
use servo_base::text::Utf8CodeUnits;

// 基本汉字全部占三个 UTF-8 字节，普通分词时任意两个之间都可换行。
// 只共享断点，行宽、基线、字距、塑形和断行选择仍随每次布局计算。
static HAN_BREAKS: [Utf8CodeUnits; 4096] = {
    let mut breaks = [Utf8CodeUnits(0); 4096];
    let mut i = 0;
    while i < breaks.len() {
        breaks[i] = Utf8CodeUnits(3 * (i as u32 + 1));
        i += 1;
    }
    breaks
};

fn han_breaks(text: &str, options: LineBreakOptions<'_>) -> Option<&'static [Utf8CodeUnits]> {
    if (24..=HAN_BREAKS.len() * 3).contains(&text.len()) &&
        text.len().is_multiple_of(3) &&
        options.word_option.unwrap_or_default() == LineBreakWordOption::Normal &&
        text.chars()
            .all(|ch| ('\u{4e00}'..='\u{9fff}').contains(&ch))
    {
        Some(&HAN_BREAKS[..text.len() / 3])
    } else {
        None
    }
}

pub(crate) struct LineBreaker {
    linebreaks: Cow<'static, [Utf8CodeUnits]>,
    current_linebreak_offset: usize,
    /// Whether or not the line breaker should include a break at this starting index.
    additional_break_at_start: Option<Utf8CodeUnits>,
}

impl LineBreaker {
    pub(crate) fn new(string: &str, options: LineBreakOptions<'_>) -> Self {
        if let Some(breaks) = han_breaks(string, options) {
            return Self {
                linebreaks: Cow::Borrowed(breaks),
                current_linebreak_offset: 0,
                additional_break_at_start: None,
            };
        }
        let line_segmenter = LineSegmenter::new_auto(options);
        Self {
            // From https://docs.rs/icu_segmenter/1.5.0/icu_segmenter/struct.LineSegmenter.html
            // > For consistency with the grapheme, word, and sentence segmenters, there is always a
            // > breakpoint returned at index 0, but this breakpoint is not a meaningful line break
            // > opportunity.
            //
            // Skip this first line break opportunity, as it isn't interesting to us.
            linebreaks: line_segmenter
                .segment_str(string)
                .skip(1)
                .map(|offset| Utf8CodeUnits(offset as u32))
                .collect(),
            current_linebreak_offset: 0,
            additional_break_at_start: None,
        }
    }

    // 预检不消费游标。高频追加失败时通用切片器仍读取完整的 ICU 断点。
    pub(super) fn tail_breaks(&self, start: Utf8CodeUnits) -> Vec<Utf8CodeUnits> {
        let points = &self.linebreaks[self.current_linebreak_offset..];
        let first = points.partition_point(|p| *p <= start);
        points[first..].iter().map(|p| *p - start).collect()
    }

    pub(super) fn uses_han_breaks(&self) -> bool {
        matches!(self.linebreaks, Cow::Borrowed(_))
    }

    pub(crate) fn advance_to_linebreaks_in_range(
        &mut self,
        text_range: Range<Utf8CodeUnits>,
    ) -> &[Utf8CodeUnits] {
        let linebreaks_in_range = self.linebreaks_in_range_after_current_offset(text_range);
        self.current_linebreak_offset = linebreaks_in_range.end;
        &self.linebreaks[linebreaks_in_range]
    }

    fn linebreaks_in_range_after_current_offset(
        &self,
        text_range: Range<Utf8CodeUnits>,
    ) -> Range<usize> {
        assert!(text_range.start <= text_range.end);

        if let Cow::Borrowed(points) = &self.linebreaks {
            // 找到不小于边界的第一个断点，保留末端哨兵，与通用扫描一致。
            let index = |offset: u32| {
                ((offset.saturating_sub(1) / 3) as usize)
                    .clamp(self.current_linebreak_offset, points.len() - 1)
            };
            return index(text_range.start.0)..index(text_range.end.0);
        }

        let mut linebreaks_range = self.current_linebreak_offset..self.linebreaks.len();

        while self.linebreaks[linebreaks_range.start] < text_range.start &&
            linebreaks_range.len() > 1
        {
            linebreaks_range.start += 1;
        }

        let mut ending_linebreak_index = linebreaks_range.start;
        while self.linebreaks[ending_linebreak_index] < text_range.end &&
            ending_linebreak_index < self.linebreaks.len() - 1
        {
            ending_linebreak_index += 1;
        }
        linebreaks_range.end = ending_linebreak_index;
        linebreaks_range
    }

    pub(crate) fn set_additional_break_at_start(&mut self, index: Utf8CodeUnits) {
        debug_assert!(self.additional_break_at_start.is_none());
        self.additional_break_at_start = Some(index);
    }

    pub(crate) fn take_additional_break_at_start(&mut self) -> Option<Utf8CodeUnits> {
        self.additional_break_at_start.take()
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn linebreaks_in_range_after_current_offset(
        linebreaker: &LineBreaker,
        range: Range<u32>,
    ) -> Range<usize> {
        linebreaker.linebreaks_in_range_after_current_offset(
            Utf8CodeUnits(range.start)..Utf8CodeUnits(range.end),
        )
    }

    #[test]
    fn uniform_run_breaks_match_icu() {
        use icu_segmenter::options::LineBreakStrictness;
        let all: String = ('\u{4e00}'..='\u{9fff}').collect();
        let zh = icu_locale_core::LanguageIdentifier::try_from_locale_bytes(b"zh").unwrap();
        for strictness in [
            LineBreakStrictness::Normal,
            LineBreakStrictness::Loose,
            LineBreakStrictness::Strict,
            LineBreakStrictness::Anywhere,
        ] {
            let mut options = LineBreakOptions::default();
            options.strictness = Some(strictness);
            options.content_locale = Some(&zh);
            for bytes in all.as_bytes().chunks(3000) {
                let text = std::str::from_utf8(bytes).unwrap();
                let mut fast = LineBreaker::new(text, options);
                let mut reference = LineBreaker::new(text, options);
                reference.linebreaks = Cow::Owned(
                    LineSegmenter::new_auto(options)
                        .segment_str(text)
                        .skip(1)
                        .map(|pos| Utf8CodeUnits(pos as u32))
                        .collect(),
                );
                assert_eq!(fast.linebreaks, reference.linebreaks);
                for i in (0..text.len() as u32).step_by(21) {
                    let range = Utf8CodeUnits(i)..Utf8CodeUnits((i + 21).min(text.len() as u32));
                    assert_eq!(
                        fast.advance_to_linebreaks_in_range(range.clone()),
                        reference.advance_to_linebreaks_in_range(range)
                    );
                }
            }
        }
        for text in [
            "中文普通正文包含标点。",
            "中文普通正文加变体\u{fe0f}",
            "正文\n换行",
            "",
        ] {
            assert!(han_breaks(text, LineBreakOptions::default()).is_none());
        }
        let mut keep = LineBreakOptions::default();
        keep.word_option = Some(LineBreakWordOption::KeepAll);
        assert!(han_breaks("普通正文禁止换行测试", keep).is_none());
    }

    #[test]
    fn test_linebreaker_ranges() {
        let linebreaker = LineBreaker::new("abc def", LineBreakOptions::default());
        assert_eq!(
            linebreaker.linebreaks.as_ref(),
            [Utf8CodeUnits(4), Utf8CodeUnits(7)]
        );
        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 0..5),
            0..1
        );
        // The last linebreak should not be included for the text range we are interested in.
        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 0..7),
            0..1
        );

        let linebreaker = LineBreaker::new("abc d def", LineBreakOptions::default());
        assert_eq!(
            linebreaker.linebreaks.as_ref(),
            [Utf8CodeUnits(4), Utf8CodeUnits(6), Utf8CodeUnits(9)]
        );
        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 0..5),
            0..1
        );
        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 0..7),
            0..2
        );
        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 0..9),
            0..2
        );

        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 4..9),
            0..2
        );

        std::panic::catch_unwind(|| {
            let linebreaker = LineBreaker::new("abc def", LineBreakOptions::default());
            linebreaks_in_range_after_current_offset(&linebreaker, 5..2);
        })
        .expect_err("Reversed range should cause an assertion failure.");
    }

    fn advance_to_linebreaks_in_range(
        linebreaker: &mut LineBreaker,
        range: Range<u32>,
    ) -> &[Utf8CodeUnits] {
        linebreaker
            .advance_to_linebreaks_in_range(Utf8CodeUnits(range.start)..Utf8CodeUnits(range.end))
    }

    #[test]
    fn test_linebreaker_stateful_advance() {
        let mut linebreaker = LineBreaker::new("abc d def", LineBreakOptions::default());
        assert_eq!(
            linebreaker.linebreaks.as_ref(),
            [Utf8CodeUnits(4), Utf8CodeUnits(6), Utf8CodeUnits(9)]
        );
        assert!(
            advance_to_linebreaks_in_range(&mut linebreaker, 0..7) ==
                &[Utf8CodeUnits(4), Utf8CodeUnits(6)]
        );
        assert!(advance_to_linebreaks_in_range(&mut linebreaker, 8..9).is_empty());

        // We've already advanced, so a range from the beginning shouldn't affect things.
        assert!(advance_to_linebreaks_in_range(&mut linebreaker, 0..9).is_empty());

        linebreaker.current_linebreak_offset = 0;

        // Sending a value out of range shouldn't break things.
        assert!(
            advance_to_linebreaks_in_range(&mut linebreaker, 0..999) ==
                &[Utf8CodeUnits(4), Utf8CodeUnits(6)]
        );

        linebreaker.current_linebreak_offset = 0;

        std::panic::catch_unwind(|| {
            let mut linebreaker = LineBreaker::new("abc d def", LineBreakOptions::default());
            advance_to_linebreaks_in_range(&mut linebreaker, 2..0);
        })
        .expect_err("Reversed range should cause an assertion failure.");
    }
}
