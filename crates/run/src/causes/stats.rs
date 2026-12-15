use crate::rate::{self, Bar, Evidence};
use serde::{Deserialize, Serialize};
pub const WITH: u32 = 20;
pub const WITHOUT: u32 = 10;
pub const MAX_WITHOUT: u32 = 60;
#[must_use]
pub fn sized(base: Evidence) -> Option<u32> {
    let floor = base.lower_bound();
    if floor <= 0.0 {
        return None;
    }
    (WITHOUT..=100_000).find(|&n| Evidence { failures: 0, replays: n }.upper_bound() < floor)
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Effect {
    Depends,
    Suppresses,
    NotShown,
}
#[must_use]
pub fn effect(with: Evidence, without: Evidence) -> Effect {
    if without.replays == 0 || with.replays == 0 {
        return Effect::NotShown;
    }
    if without.upper_bound() < with.lower_bound() {
        Effect::Depends
    } else if without.lower_bound() > with.upper_bound() {
        Effect::Suppresses
    } else {
        Effect::NotShown
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub k: usize,
    pub evidence: Evidence,
}
pub const SPAN: f64 = 1.920_7;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "reading")]
pub enum Reading {
    Rise { from: usize, to: usize },
    Flat,
}
fn log_likelihood(e: Evidence) -> f64 {
    if e.replays == 0 || e.failures == 0 || e.failures >= e.replays {
        return 0.0;
    }
    let (f, n) = (f64::from(e.failures), f64::from(e.replays));
    let p = f / n;
    f * p.ln() + (n - f) * (1.0 - p).ln()
}
#[must_use]
pub fn read(points: &[Point]) -> Reading {
    let mut sorted: Vec<Point> =
        points.iter().copied().filter(|p| p.evidence.replays > 0).collect();
    sorted.sort_by_key(|p| p.k);
    let mut merged: Vec<Point> = Vec::new();
    for p in sorted {
        match merged.last_mut() {
            Some(last) if last.k == p.k => {
                last.evidence.failures += p.evidence.failures;
                last.evidence.replays += p.evidence.replays;
            }
            _ => merged.push(p),
        }
    }
    let pool = |ps: &[Point]| {
        ps.iter().fold(Evidence::default(), |mut a, p| {
            a.failures += p.evidence.failures;
            a.replays += p.evidence.replays;
            a
        })
    };
    let splits: Vec<(usize, f64, Evidence, Evidence)> = (1..merged.len())
        .filter_map(|s| {
            let (l, r) = (pool(&merged[..s]), pool(&merged[s..]));
            (u64::from(r.failures) * u64::from(l.replays)
                > u64::from(l.failures) * u64::from(r.replays))
            .then(|| (s, log_likelihood(l) + log_likelihood(r), l, r))
        })
        .collect();
    let Some(&(best, top, l, r)) =
        splits.iter().fold(None, |b: Option<&(usize, f64, Evidence, Evidence)>, x| match b {
            Some(y) if y.1 >= x.1 => Some(y),
            _ => Some(x),
        })
    else {
        return Reading::Flat;
    };
    if l.upper_bound() >= r.lower_bound() {
        return Reading::Flat;
    }
    let (mut from, mut to) = (merged[best - 1].k, merged[best].k);
    for &(s, ll, _, _) in &splits {
        if ll >= top - SPAN {
            from = from.min(merged[s - 1].k);
            to = to.max(merged[s].k);
        }
    }
    Reading::Rise { from, to }
}
#[must_use]
pub fn bisect(reading: Reading, measured: &[usize]) -> Option<usize> {
    let Reading::Rise { from, to } = reading else { return None };
    let mut ks: Vec<usize> =
        measured.iter().copied().filter(|k| (from..=to).contains(k)).chain([from, to]).collect();
    ks.sort_unstable();
    ks.dedup();
    let mut best: Option<(usize, usize)> = None;
    for w in ks.windows(2) {
        let (a, b) = (w[0], w[1]);
        if b > a + 1 && best.is_none_or(|(x, y)| b - a > y - x) {
            best = Some((a, b));
        }
    }
    best.map(|(a, b)| a + (b - a) / 2)
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    Fails,
    Passes,
    Unresolved,
}
#[must_use]
pub fn verdict(e: &Evidence) -> Option<Verdict> {
    match rate::discovery(e) {
        Bar::Accept => Some(Verdict::Fails),
        Bar::Reject => Some(Verdict::Passes),
        Bar::Continue => None,
    }
}
#[must_use]
pub fn binomial(n: u32, p: f64) -> Vec<f64> {
    let mut out = vec![0.0; n as usize + 1];
    let mut c = 1.0f64;
    for (k, o) in out.iter_mut().enumerate() {
        let k = k as u32;
        if k > 0 {
            c = c * f64::from(n - k + 1) / f64::from(k);
        }
        *o = c * p.powi(k as i32) * (1.0 - p).powi((n - k) as i32);
    }
    out
}
#[must_use]
pub fn effect_probability(
    with: u32,
    p_with: f64,
    without: u32,
    p_without: f64,
    want: Effect,
) -> f64 {
    let a = binomial(with, p_with);
    let b = binomial(without, p_without);
    let mut total = 0.0;
    for (i, pa) in a.iter().enumerate() {
        for (j, pb) in b.iter().enumerate() {
            let e = effect(
                Evidence { failures: i as u32, replays: with },
                Evidence { failures: j as u32, replays: without },
            );
            if e == want {
                total += pa * pb;
            }
        }
    }
    total
}
#[must_use]
pub fn grid(n: usize, grid: usize) -> Vec<usize> {
    let g = grid.max(2);
    let mut out: Vec<usize> = (0..g).map(|i| (i * n + (g - 1) / 2) / (g - 1)).collect();
    out.dedup();
    out
}
pub fn curve(
    n: usize,
    points: usize,
    refine: usize,
    mut measure: impl FnMut(usize) -> Result<Evidence, String>,
) -> (Vec<Point>, Reading, Option<String>) {
    let mut got: Vec<Point> = Vec::new();
    for k in grid(n, points) {
        match measure(k) {
            Ok(evidence) => got.push(Point { k, evidence }),
            Err(e) => {
                let r = read(&got);
                return (got, r, Some(e));
            }
        }
    }
    for _ in 0..refine {
        let measured: Vec<usize> = got.iter().map(|p| p.k).collect();
        let Some(k) = bisect(read(&got), &measured) else { break };
        match measure(k) {
            Ok(evidence) => got.push(Point { k, evidence }),
            Err(e) => {
                let r = read(&got);
                return (got, r, Some(e));
            }
        }
    }
    let r = read(&got);
    (got, r, None)
}
