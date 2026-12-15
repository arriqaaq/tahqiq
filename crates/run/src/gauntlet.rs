use crate::rate::{ANCHOR_REPLAYS, Evidence, ceiling};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
pub const CAP: u32 = 30;
pub const GAMMA: f64 = 0.8;
pub const FLOOR: f64 = 0.05;
pub const HIGH_WATER: f64 = 0.8;
pub const MIN_FAILS: u32 = 4;
pub const MIN_FAILS_CEILING: u32 = 8;
pub const BUDGET: f64 = 0.02;
pub const FLUKE: f64 = 0.02;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    Accept,
    Reject,
    Continue,
}
#[must_use]
pub fn threshold(anchor: f64) -> f64 {
    let gamma = if anchor >= HIGH_WATER { 1.0 } else { GAMMA };
    (gamma * anchor).max(FLOOR)
}
#[must_use]
pub fn verdict(e: &Evidence, anchor: f64, min_fails: u32) -> Verdict {
    at(e, threshold(anchor), min_fails)
}
fn at(e: &Evidence, threshold: f64, min_fails: u32) -> Verdict {
    if e.failures >= min_fails && e.lower_bound() >= threshold {
        Verdict::Accept
    } else if e.upper_bound() < threshold || e.replays >= CAP {
        Verdict::Reject
    } else {
        Verdict::Continue
    }
}
#[must_use]
pub fn accept_probability(seed: Evidence, threshold: f64, min_fails: u32, q: f64) -> f64 {
    let mut mass = BTreeMap::from([((seed.replays, seed.failures), 1.0f64)]);
    let mut accept = 0.0;
    while !mass.is_empty() {
        let mut next = BTreeMap::new();
        for (&(replays, failures), &m) in &mass {
            match at(&Evidence { failures, replays }, threshold, min_fails) {
                Verdict::Accept => accept += m,
                Verdict::Reject => {}
                Verdict::Continue => {
                    *next.entry((replays + 1, failures + 1)).or_insert(0.0) += m * q;
                    *next.entry((replays + 1, failures)).or_insert(0.0) += m * (1.0 - q);
                }
            }
        }
        mass = next;
    }
    accept
}
#[must_use]
pub fn alpha(anchor: f64, min_fails: u32) -> f64 {
    accept_probability(Evidence::default(), threshold(anchor), min_fails, FLUKE)
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Spend {
    pub remaining: f64,
    pub min_fails: u32,
}
impl Default for Spend {
    fn default() -> Spend {
        Spend { remaining: BUDGET, min_fails: MIN_FAILS }
    }
}
impl Spend {
    pub fn charge(&mut self, anchor: f64) -> u32 {
        loop {
            let charge = alpha(anchor, self.min_fails);
            if charge <= self.remaining || self.min_fails >= MIN_FAILS_CEILING {
                self.remaining -= charge;
                return self.min_fails;
            }
            self.min_fails += 1;
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Anchor(pub f64);
impl Anchor {
    pub fn raise(&mut self, topped_up: &Evidence) {
        let lb = topped_up.lower_bound().min(ceiling());
        if lb > self.0 {
            self.0 = lb;
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Trial {
    pub anchor: f64,
    pub min_fails: u32,
    pub evidence: Evidence,
    pub accepted: bool,
    pub at_accept: Option<Evidence>,
}
impl Default for Trial {
    fn default() -> Trial {
        Trial {
            anchor: 0.0,
            min_fails: MIN_FAILS,
            evidence: Evidence::default(),
            accepted: false,
            at_accept: None,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    Replay,
    Done(bool),
}
impl Trial {
    pub fn charged(spend: &mut Spend, anchor: f64) -> Trial {
        let min_fails = spend.charge(anchor);
        Trial { anchor, min_fails, ..Trial::default() }
    }
    #[must_use]
    pub fn next(&self) -> Next {
        if self.accepted {
            return if self.evidence.replays >= ANCHOR_REPLAYS {
                Next::Done(true)
            } else {
                Next::Replay
            };
        }
        match verdict(&self.evidence, self.anchor, self.min_fails) {
            Verdict::Continue => Next::Replay,
            Verdict::Reject => Next::Done(false),
            Verdict::Accept if self.evidence.replays >= ANCHOR_REPLAYS => Next::Done(true),
            Verdict::Accept => Next::Replay,
        }
    }
    pub fn record(&mut self, failed: bool) {
        self.evidence.record(failed);
        if !self.accepted && verdict(&self.evidence, self.anchor, self.min_fails) == Verdict::Accept
        {
            self.accepted = true;
            self.at_accept = Some(self.evidence);
        }
    }
    #[must_use]
    pub fn accepted_at_threshold(&self) -> bool {
        self.at_accept.is_some_and(|e| e.lower_bound() >= threshold(self.anchor))
    }
}
pub fn drive(trial: &mut Trial, mut replay: impl FnMut(u32) -> Option<bool>) -> Option<bool> {
    loop {
        match trial.next() {
            Next::Done(a) => return Some(a),
            Next::Replay => trial.record(replay(trial.evidence.replays)?),
        }
    }
}
