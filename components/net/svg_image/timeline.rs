/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::fmt::Write;
use std::sync::LazyLock;

use malloc_size_of_derive::MallocSizeOf;
use regex::Regex;
use svgtypes::Color;

pub(super) fn seconds(value: &str) -> Option<f64> {
    let value = value.trim();
    let (n, scale) = if let Some(n) = value.strip_suffix("ms") {
        (n, 0.001)
    } else {
        (value.strip_suffix('s')?, 1.0)
    };
    n.trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|n| n * scale)
}

#[derive(Clone, Copy, Default, MallocSizeOf)]
pub(super) enum Easing {
    #[default]
    Linear,
    Discrete,
    Spline([f64; 4]),
}

impl Easing {
    pub fn spline(args: &str) -> Option<Self> {
        let mut values = svgtypes::NumberListParser::from(args);
        let curve = [
            values.next()?.ok()?,
            values.next()?.ok()?,
            values.next()?.ok()?,
            values.next()?.ok()?,
        ];
        if values.next().is_some() ||
            !(0.0..=1.0).contains(&curve[0]) ||
            !(0.0..=1.0).contains(&curve[2])
        {
            return None;
        }
        Some(Self::Spline(curve))
    }

    fn sample(self, x: f64) -> f64 {
        match self {
            Self::Linear => x,
            Self::Discrete => {
                if x >= 1.0 {
                    1.0
                } else {
                    0.0
                }
            },
            Self::Spline([x1, y1, x2, y2]) => {
                if x <= 0.0 || x >= 1.0 {
                    return x;
                }
                let cubic = |a: f64, b: f64, t: f64| {
                    let s = 1.0 - t;
                    3.0 * s * t * (s * a + t * b) + t * t * t
                };
                let (mut lo, mut hi) = (0.0, 1.0);
                for _ in 0..18 {
                    let mid = (lo + hi) * 0.5;
                    if cubic(x1, x2, mid) < x {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                cubic(y1, y2, (lo + hi) * 0.5)
            },
        }
    }
}

#[derive(Clone, MallocSizeOf)]
pub(super) struct Timing {
    pub begin: f64,
    pub duration: f64,
    pub iterations: f64,
    pub cycle: Option<f64>,
    pub forwards: bool,
    pub backwards: bool,
    pub alternate: bool,
    pub reverse: bool,
    pub easing: Easing,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            begin: 0.0,
            duration: 0.0,
            iterations: 1.0,
            cycle: None,
            forwards: false,
            backwards: false,
            alternate: false,
            reverse: false,
            easing: Easing::Linear,
        }
    }
}

impl Timing {
    pub fn end(&self) -> f64 {
        if self.cycle.is_some() {
            f64::INFINITY
        } else if self.duration == 0.0 {
            self.begin
        } else {
            self.begin + self.duration * self.iterations
        }
    }

    fn progress(&self, now: f64) -> Option<f64> {
        let mut time = now - self.begin;
        if time < 0.0 && !self.backwards {
            return None;
        }
        if let Some(period) = self.cycle {
            time = time.rem_euclid(period);
        }
        let finished = self.duration == 0.0 || time >= self.duration * self.iterations;
        if time >= 0.0 && finished && !self.forwards {
            return None;
        }
        let (iteration, progress) = if time < 0.0 {
            (0.0, 0.0)
        } else if finished {
            let n = self.iterations.ceil().max(1.0) - 1.0;
            (n, self.iterations - n)
        } else {
            let t = time / self.duration;
            (t.floor(), t.fract())
        };
        Some(
            if self.reverse ^ (self.alternate && iteration % 2.0 == 1.0) {
                1.0 - progress
            } else {
                progress
            },
        )
    }
}

#[derive(Clone, MallocSizeOf)]
pub(super) struct Track {
    pub timing: Timing,
    pub frames: Vec<(f64, String)>,
    pub splines: Vec<Easing>,
}

impl Track {
    pub fn sample(&self, now: f64, base: &str) -> String {
        let Some(t) = self.timing.progress(now) else {
            return base.to_owned();
        };
        let i = self.frames.partition_point(|(offset, _)| *offset <= t);
        let (start, left) = i.checked_sub(1).map_or((0.0, base), |j| {
            (self.frames[j].0, self.frames[j].1.as_str())
        });
        let (end, right) = self
            .frames
            .get(i)
            .map_or((1.0, base), |(o, v)| (*o, v.as_str()));
        if start >= end || t == start || left == right {
            return left.to_owned();
        }
        let easing = self
            .splines
            .get(i.saturating_sub(1))
            .copied()
            .unwrap_or(self.timing.easing);
        let fraction = easing.sample((t - start) / (end - start));
        interpolate(left, right, fraction).unwrap_or_else(|| {
            if fraction < 0.5 {
                left.to_owned()
            } else {
                right.to_owned()
            }
        })
    }
}

fn interpolate(a: &str, b: &str, t: f64) -> Option<String> {
    if let (Ok(a), Ok(b)) = (a.parse::<Color>(), b.parse::<Color>()) {
        let mix = |x: u8, y: u8| (f64::from(x) + (f64::from(y) - f64::from(x)) * t).round() as u8;
        return Some(format!(
            "#{:02x}{:02x}{:02x}{:02x}",
            mix(a.red, b.red),
            mix(a.green, b.green),
            mix(a.blue, b.blue),
            mix(a.alpha, b.alpha)
        ));
    }
    // 仅对命令、单位及参数数量一致的路径、变换和数值列表插值。
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[+-]?(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:[eE][+-]?[0-9]+)?").unwrap()
    });
    let mut other = NUMBER.find_iter(b);
    let (mut ia, mut ib) = (0, 0);
    let mut output = String::new();
    for x in NUMBER.find_iter(a) {
        let y = other.next()?;
        let prefix = &a[ia..x.start()];
        if prefix != &b[ib..y.start()] {
            return None;
        }
        let u = x.as_str().parse::<f64>().ok()?;
        let v = y.as_str().parse::<f64>().ok()?;
        output.push_str(prefix);
        write!(&mut output, "{}", u + (v - u) * t).ok()?;
        ia = x.end();
        ib = y.end();
    }
    if ia == 0 || a[ia..] != b[ib..] {
        return None;
    }
    output.push_str(&a[ia..]);
    Some(output)
}
