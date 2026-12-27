/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use cssparser::{Parser, Token};
use resvg::usvg::roxmltree::Node;
use rustc_hash::FxHashMap;
use simplecss::{AttributeOperator, Element, PseudoClass, Selector};

use super::timeline::{Easing, Timing, Track, seconds};
use super::{Tracks, is_property};

struct SvgElement<'a>(Node<'a, 'a>);

impl Element for SvgElement<'_> {
    fn parent_element(&self) -> Option<Self> {
        self.0.parent_element().map(SvgElement)
    }
    fn prev_sibling_element(&self) -> Option<Self> {
        self.0.prev_sibling_element().map(SvgElement)
    }
    fn has_local_name(&self, name: &str) -> bool {
        self.0.tag_name().name() == name
    }
    fn attribute_matches(&self, name: &str, op: AttributeOperator) -> bool {
        self.0.attribute(name).is_some_and(|v| op.matches(v))
    }
    fn pseudo_class_matches(&self, class: PseudoClass) -> bool {
        matches!(class, PseudoClass::FirstChild) && self.prev_sibling_element().is_none()
    }
}

// 使用 CSS 分词器跳过注释、字符串及函数中嵌套的分隔符。
fn blocks(text: &str) -> Vec<(&str, &str)> {
    let mut input = Parser::new(text);
    let mut blocks = Vec::new();
    loop {
        input.skip_whitespace();
        let start = input.position();
        loop {
            let end = input.position();
            match input.next() {
                Ok(Token::CurlyBracketBlock) => {
                    let header = input.slice(start..end).trim();
                    let body = input.parse_nested_block::<_, _, ()>(|inner| {
                        let pos = inner.position();
                        while inner.next().is_ok() {}
                        Ok(inner.slice_from(pos))
                    });
                    if let Ok(body) = body {
                        blocks.push((header, body));
                    }
                    break;
                },
                Ok(Token::Semicolon) => break,
                Err(_) => return blocks,
                _ => {},
            }
        }
    }
}

fn split(text: &str, delimiter: fn(&Token) -> bool) -> Vec<&str> {
    let mut input = Parser::new(text);
    let mut start = input.position();
    let mut values = Vec::new();
    loop {
        let end = input.position();
        match input.next_including_whitespace() {
            Ok(
                Token::Function(_) |
                Token::ParenthesisBlock |
                Token::SquareBracketBlock |
                Token::CurlyBracketBlock,
            ) => {
                let _ = input.parse_nested_block::<_, _, ()>(|inner| {
                    while inner.next().is_ok() {}
                    Ok(())
                });
            },
            Ok(token) if delimiter(token) => {
                let value = input.slice(start..end).trim();
                if !value.is_empty() {
                    values.push(value);
                }
                start = input.position();
            },
            Err(_) => break,
            _ => {},
        }
    }
    let tail = input.slice_from(start).trim();
    if !tail.is_empty() {
        values.push(tail);
    }
    values
}

fn declarations(body: &str) -> impl Iterator<Item = (&str, &str, bool)> {
    split(body, |t| matches!(t, Token::Semicolon))
        .into_iter()
        .filter_map(|decl| {
            let (name, value) = decl.split_once(':')?;
            let important = value.trim().strip_suffix("!important");
            Some((
                name.trim(),
                important.unwrap_or(value).trim(),
                important.is_some(),
            ))
        })
}

type Keyframes<'a> = FxHashMap<&'a str, Vec<(f64, &'a str)>>;
type Rule<'a> = (Option<Selector<'a>>, &'a str);
#[derive(Default)]
pub(super) struct Sheet<'a> {
    rules: Vec<Rule<'a>>,
    frames: FxHashMap<&'a str, Keyframes<'a>>,
}

impl<'a> Sheet<'a> {
    pub fn parse(styles: impl Iterator<Item = &'a str>) -> Self {
        let mut sheet = Self::default();
        let mut budget = 8 * 1024 * 1024;
        for (head, body) in styles.flat_map(blocks) {
            if let Some(name) = head.strip_prefix("@keyframes") {
                let mut frames = Keyframes::default();
                for (offsets, decls) in blocks(body) {
                    // 防止长选择器列表与长声明块相乘造成无界展开。
                    let Some(total) = offsets.split(',').count().checked_mul(decls.len()) else {
                        continue;
                    };
                    if total > budget {
                        continue;
                    }
                    budget -= total;
                    for offset in offsets.split(',').map(str::trim) {
                        let time = match offset {
                            "from" => 0.0,
                            "to" => 1.0,
                            _ => {
                                let Some(n) =
                                    offset.strip_suffix('%').and_then(|v| v.parse::<f64>().ok())
                                else {
                                    continue;
                                };
                                n / 100.0
                            },
                        };
                        if !(0.0..=1.0).contains(&time) {
                            continue;
                        }
                        for (name, value, important) in declarations(decls) {
                            if is_property(name) && !important {
                                frames.entry(name).or_default().push((time, value));
                            }
                        }
                    }
                }
                for list in frames.values_mut() {
                    list.sort_by(|a, b| a.0.total_cmp(&b.0));
                }
                sheet.frames.insert(name.trim(), frames);
            } else if !head.starts_with('@') {
                for s in split(head, |t| matches!(t, Token::Comma)) {
                    if s == ":root" {
                        sheet.rules.push((None, body));
                    } else if s.len() < 512 &&
                        let Some(selector) = Selector::parse(s)
                    {
                        sheet.rules.push((Some(selector), body));
                    }
                }
            }
        }
        sheet
            .rules
            .sort_by_key(|(s, _)| s.as_ref().map_or([0, 1, 0], Selector::specificity));
        sheet
    }

    pub fn style(
        &self,
        node: Node<'a, 'a>,
        vars: &mut Variables<'a>,
        budget: &mut usize,
    ) -> Option<(Vec<(&'a str, String)>, Tracks)> {
        *budget = budget.checked_sub(self.rules.len())?;
        let mut matched = Vec::new();
        for (selector, body) in &self.rules {
            if selector.as_ref().map_or_else(
                || node.parent_element().is_none(),
                |s| s.matches(&SvgElement(node)),
            ) {
                *budget = budget.checked_sub(body.len())?;
                matched.extend(declarations(body));
            }
        }
        if let Some(inline) = node.attribute("style") {
            matched.extend(declarations(inline));
        }
        matched.sort_by_key(|d| d.2);
        for &(name, value, _) in &matched {
            if name.starts_with("--") {
                vars.insert(name, value);
            }
        }
        let mut timing = Timing::default();
        let mut animation = String::new();
        let mut properties = Vec::new();
        for (name, v, important) in matched {
            if name.starts_with("--") {
                continue;
            }
            let Some(value) = resolve(v, vars) else {
                continue;
            };
            *budget = budget.checked_sub(value.len())?;
            match name {
                "animation" => {
                    timing = Timing {
                        easing: Easing::Spline([0.25, 0.1, 0.25, 1.0]),
                        ..Timing::default()
                    };
                    animation.clear();
                    let mut duration_set = false;
                    for part in split(&value, |t| matches!(t, Token::WhiteSpace(_))) {
                        if let Some(n) = seconds(part) {
                            if duration_set {
                                timing.begin = n;
                            } else {
                                timing.duration = n.max(0.0);
                                duration_set = true;
                            }
                        } else if let Some(ease) = easing(part) {
                            timing.easing = ease;
                        } else if let Some(n) = iterations(part) {
                            timing.iterations = n;
                        } else {
                            match part {
                                "forwards" | "backwards" | "both" => fill(&mut timing, part),
                                "reverse" | "alternate" | "alternate-reverse" | "normal" => {
                                    direction(&mut timing, part)
                                },
                                "running" | "none" => {},
                                _ => animation = part.to_owned(),
                            }
                        }
                    }
                },
                "animation-name" => animation = value,
                "animation-delay" => timing.begin = seconds(&value).unwrap_or_default(),
                "animation-duration" => {
                    timing.duration = seconds(&value).unwrap_or_default().max(0.0)
                },
                "animation-fill-mode" => fill(&mut timing, &value),
                "animation-direction" => direction(&mut timing, &value),
                "animation-timing-function" => timing.easing = easing(&value).unwrap_or_default(),
                "animation-iteration-count" => {
                    timing.iterations = iterations(&value).unwrap_or(1.0)
                },
                _ => properties.push((name, value, important)),
            }
        }
        let mut tracks = Tracks::default();
        if let Some(frames) = self.frames.get(animation.as_str()) {
            for (&name, points) in frames {
                if properties.iter().any(|(key, _, imp)| *key == name && *imp) {
                    continue;
                }
                let mut values = Vec::new();
                for &(offset, v) in points {
                    if let Some(value) = resolve(v, vars) &&
                        !value.starts_with("calc(")
                    {
                        *budget = budget.checked_sub(value.len() + 32)?;
                        values.push((offset, value));
                    }
                }
                if !values.is_empty() {
                    tracks.insert(
                        name.to_owned(),
                        vec![Track {
                            timing: timing.clone(),
                            frames: values,
                            splines: Vec::new(),
                        }],
                    );
                }
            }
        }
        Some((
            properties.into_iter().map(|(n, v, _)| (n, v)).collect(),
            tracks,
        ))
    }
}

pub(super) type Variables<'a> = FxHashMap<&'a str, &'a str>;

pub(super) fn resolve(s: &str, vars: &Variables<'_>) -> Option<String> {
    let mut value = s.to_owned();
    for _ in 0..32 {
        let Some(i) = value.rfind("var(") else {
            return Some(value);
        };
        let end = value[i..].find(')')? + i;
        let mut args = value[i + 4..end].splitn(2, ',');
        let replacement = vars
            .get(args.next()?.trim())
            .copied()
            .or_else(|| args.next().map(str::trim))?
            .to_owned();
        if replacement.len() + value.len() > 65536 {
            return None;
        }
        value.replace_range(i..=end, &replacement);
    }
    None
}

fn iterations(s: &str) -> Option<f64> {
    if s == "infinite" {
        Some(f64::INFINITY)
    } else {
        s.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0)
    }
}

fn direction(t: &mut Timing, v: &str) {
    t.alternate = v.starts_with("alternate");
    t.reverse = v.ends_with("reverse");
}

fn fill(t: &mut Timing, v: &str) {
    t.forwards = matches!(v, "forwards" | "both");
    t.backwards = matches!(v, "backwards" | "both");
}

fn easing(v: &str) -> Option<Easing> {
    Some(match v {
        "linear" => Easing::Linear,
        "ease" => Easing::Spline([0.25, 0.1, 0.25, 1.0]),
        "ease-in" => Easing::Spline([0.42, 0.0, 1.0, 1.0]),
        "ease-out" => Easing::Spline([0.0, 0.0, 0.58, 1.0]),
        "ease-in-out" => Easing::Spline([0.42, 0.0, 0.58, 1.0]),
        "step-end" => Easing::Discrete,
        _ => return Easing::spline(v.strip_prefix("cubic-bezier(")?.strip_suffix(')')?),
    })
}

/// svgtypes 按字面匹配通用字体族。仅折叠未加引号的通用关键字。
pub(super) fn normalize_fonts(value: &str, shorthand: bool) -> Option<String> {
    let families = if shorthand {
        svgtypes::FontShorthand::from_str(value).ok()?.font_family
    } else {
        value
    };
    let mut result = value[..value.len() - families.len()].to_owned();
    let mut changed = false;
    for (index, item) in split(families, |t| matches!(t, Token::Comma))
        .into_iter()
        .enumerate()
    {
        if index > 0 {
            result.push_str(", ");
        }
        if let Some(keyword) = ["serif", "sans-serif", "monospace", "cursive", "fantasy"]
            .into_iter()
            .find(|family| item.eq_ignore_ascii_case(family))
        {
            result.push_str(keyword);
            changed |= item != keyword;
        } else {
            result.push_str(item);
        }
    }
    changed.then_some(result)
}
