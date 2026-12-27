/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use resvg::usvg::roxmltree::{Document, Node, NodeId};
use rustc_hash::{FxHashMap, FxHashSet};

use super::timeline::{Easing, Timing, Track, seconds};
use super::{Tracks, is_property};

fn clock(s: &str) -> Option<f64> {
    seconds(s).or_else(|| s.trim().parse::<f64>().ok().filter(|v| v.is_finite()))
}

fn duration(node: Node<'_, '_>) -> Option<f64> {
    clock(node.attribute("dur")?).filter(|v| *v > 0.0)
}

fn iterations(node: Node<'_, '_>) -> f64 {
    match node.attribute("repeatCount") {
        Some("indefinite") => f64::INFINITY,
        Some(n) => n
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(1.0),
        None => 1.0,
    }
}

/// 沿结束事件向前解析起点。带有显式起点的闭环按整组动画的周期播放。
fn schedule<'a>(
    mut node: Node<'a, 'a>,
    ids: &FxHashMap<&str, Node<'a, 'a>>,
    budget: &mut usize,
) -> Option<(f64, Option<f64>)> {
    let mut visited = FxHashSet::default();
    let mut time = 0.0;
    let mut start = None;
    let first = node.id();
    while visited.len() < 256 {
        if !visited.insert(node.id()) {
            return Some((start?, (node.id() == first && time > 0.0).then_some(time)));
        }
        *budget = budget.checked_sub(1 + node.attribute("begin").map_or(0, str::len))?;
        let mut previous = None;
        for event in node
            .attribute("begin")
            .unwrap_or("0")
            .split(';')
            .map(str::trim)
        {
            if let Some(offset) = clock(event) {
                start = Some(start.map_or(time + offset, |s: f64| s.min(time + offset)));
            } else if let Some((id, offset)) = event.split_once(".end") &&
                let Some(&target) = ids.get(id)
            {
                previous = Some((target, clock(offset).unwrap_or(0.0)));
            }
        }
        let Some((target, offset)) = previous else {
            return Some((start?, None));
        };
        time += duration(target)? * iterations(target) + offset;
        if !time.is_finite() {
            return None;
        }
        node = target;
    }
    None
}

pub(super) fn collect(doc: &Document<'_>) -> FxHashMap<NodeId, Tracks> {
    let ids = doc
        .descendants()
        .filter_map(|node| Some((node.attribute("id")?, node)))
        .collect();
    let mut result = FxHashMap::<NodeId, Tracks>::default();
    let mut budget = 8 * 1024 * 1024;
    for node in doc.descendants().filter(|n| {
        n.is_element() && matches!(n.tag_name().name(), "animate" | "animateTransform" | "set")
    }) {
        let target = match node
            .attribute("href")
            .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
        {
            Some(href) => href
                .strip_prefix('#')
                .and_then(|id| FxHashMap::get(&ids, id))
                .copied(),
            None => node.parent_element(),
        };
        let Some(target) = target else { continue };
        let Some(name) = node.attribute("attributeName").filter(|n| is_property(n)) else {
            continue;
        };
        let Some((begin, cycle)) = schedule(node, &ids, &mut budget) else {
            continue;
        };
        let Some(duration) = duration(node) else {
            continue;
        };
        let mode = node.attribute("calcMode").unwrap_or("linear");
        let timing = Timing {
            begin,
            cycle,
            duration,
            iterations: iterations(node),
            forwards: node.attribute("fill") == Some("freeze"),
            easing: if mode == "discrete" {
                Easing::Discrete
            } else {
                Easing::Linear
            },
            ..Timing::default()
        };
        let mut values: Vec<_> = if let Some(values) = node.attribute("values") {
            values
                .split(';')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .collect()
        } else if let Some(to) = node.attribute("to") {
            vec![
                node.attribute("from")
                    .or_else(|| target.attribute(name))
                    .unwrap_or("0"),
                to,
            ]
        } else {
            continue;
        };
        if node.has_tag_name("set") {
            values.remove(0);
        }
        if values.is_empty() {
            continue;
        }
        let times = node
            .attribute("keyTimes")
            .and_then(|s| {
                s.split(';')
                    .map(|t| t.trim().parse::<f64>().ok())
                    .collect::<Option<Vec<_>>>()
            })
            .filter(|v| {
                v.len() == values.len() &&
                    v.windows(2).all(|w| w[0] <= w[1]) &&
                    v.iter().all(|x| (0.0..=1.0).contains(x))
            });
        let splines = if mode == "spline" {
            node.attribute("keySplines")
                .unwrap_or_default()
                .split(';')
                .filter_map(Easing::spline)
                .collect()
        } else {
            Vec::new()
        };
        let count = values.len();
        let mut frames = Vec::new();
        for (i, value) in values.into_iter().enumerate() {
            let offset = times.as_ref().map_or_else(
                || {
                    i as f64 /
                        if mode == "discrete" {
                            count
                        } else {
                            (count - 1).max(1)
                        } as f64
                },
                |t| t[i],
            );
            let value = match node.attribute("type") {
                Some(kind @ ("rotate" | "translate" | "scale" | "skewX" | "skewY"))
                    if node.has_tag_name("animateTransform") =>
                {
                    format!("{kind}({value})")
                },
                _ => value.to_owned(),
            };
            frames.push((offset, value));
        }
        if count == 1 || mode == "discrete" {
            frames.push((1.0, frames[count - 1].1.clone()));
        }
        result
            .entry(target.id())
            .or_default()
            .entry(name.to_owned())
            .or_default()
            .push(Track {
                timing,
                frames,
                splines,
            });
    }
    result
}
