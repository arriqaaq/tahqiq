use crate::rate::{Evidence, wilson};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Effect {
    Trigger,
    Suppressor,
    Neither,
}
pub const METHOD: &str = "Newcombe's hybrid score interval (1998, method 10) on the difference \
                          of the failure rates with the feature on and off, from Wilson score \
                          bounds at z = 1.96; 95 %";
#[must_use]
pub fn newcombe(on: Evidence, off: Evidence) -> (f64, f64) {
    let rate = |e: Evidence| {
        if e.replays == 0 { 0.0 } else { f64::from(e.failures) / f64::from(e.replays) }
    };
    let (p1, p0) = (rate(on), rate(off));
    let (l1, u1) = (wilson(on.failures, on.replays, false), wilson(on.failures, on.replays, true));
    let (l0, u0) =
        (wilson(off.failures, off.replays, false), wilson(off.failures, off.replays, true));
    let d = p1 - p0;
    let lo = d - ((p1 - l1).powi(2) + (u0 - p0).powi(2)).sqrt();
    let hi = d + ((u1 - p1).powi(2) + (p0 - l0).powi(2)).sqrt();
    (lo.max(-1.0), hi.min(1.0))
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Feature {
    pub feature: String,
    pub on: Evidence,
    pub off: Evidence,
    pub interval: (f64, f64),
    pub effect: Effect,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub on: BTreeSet<String>,
    pub failed: bool,
}
#[must_use]
pub fn features(runs: &[Run], packages: &BTreeSet<String>) -> Vec<Feature> {
    let mut all: BTreeSet<String> = packages.clone();
    for r in runs {
        all.extend(r.on.iter().cloned());
    }
    let mut out = Vec::new();
    for p in all {
        let mut on = Evidence::default();
        let mut off = Evidence::default();
        for r in runs {
            if r.on.contains(&p) { on.record(r.failed) } else { off.record(r.failed) }
        }
        let interval = newcombe(on, off);
        let effect = if on.replays == 0 || off.replays == 0 {
            Effect::Neither
        } else if interval.0 > 0.0 {
            Effect::Trigger
        } else if interval.1 < 0.0 {
            Effect::Suppressor
        } else {
            Effect::Neither
        };
        out.push(Feature { feature: format!("{p} on"), on, off, interval, effect });
    }
    out
}
#[must_use]
pub fn of_draws(draws: &BTreeMap<u64, (crate::swarm::Draw, bool)>) -> Vec<Run> {
    draws
        .values()
        .map(|(d, failed)| Run { on: d.on.keys().cloned().collect(), failed: *failed })
        .collect()
}
