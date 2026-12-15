use serde::{Deserialize, Serialize};
pub const Z: f64 = 1.96;
pub const GATE: u32 = 10;
pub const ACCEPT_AT: u32 = 4;
pub const CAP: u32 = 40;
pub const ANCHOR_REPLAYS: u32 = 20;
pub const RANGE_FLOOR: f64 = 0.1;
#[must_use]
pub fn wilson(failures: u32, replays: u32, upper: bool) -> f64 {
    if replays == 0 {
        return if upper { 1.0 } else { 0.0 };
    }
    let n = f64::from(replays);
    let p = f64::from(failures.min(replays)) / n;
    let z2 = Z * Z;
    let centre = p + z2 / (2.0 * n);
    let margin = Z * ((p * (1.0 - p) + z2 / (4.0 * n)) / n).sqrt();
    let denominator = 1.0 + z2 / n;
    let bound = if upper { centre + margin } else { centre - margin } / denominator;
    bound.clamp(0.0, 1.0)
}
#[must_use]
pub fn ceiling() -> f64 {
    wilson(ANCHOR_REPLAYS, ANCHOR_REPLAYS, false)
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Evidence {
    pub failures: u32,
    pub replays: u32,
}
impl Evidence {
    pub fn record(&mut self, failed: bool) {
        self.replays += 1;
        if failed {
            self.failures += 1;
        }
    }
    #[must_use]
    pub fn lower_bound(&self) -> f64 {
        wilson(self.failures, self.replays, false)
    }
    #[must_use]
    pub fn upper_bound(&self) -> f64 {
        wilson(self.failures, self.replays, true)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bar {
    Accept,
    Reject,
    Continue,
}
#[must_use]
pub fn discovery(e: &Evidence) -> Bar {
    let gated = e.failures == 0 && e.replays >= GATE;
    let out_of_reach = e.failures + CAP.saturating_sub(e.replays) < ACCEPT_AT;
    if e.failures >= ACCEPT_AT {
        Bar::Accept
    } else if gated || out_of_reach {
        Bar::Reject
    } else {
        Bar::Continue
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rate {
    pub discovery: Evidence,
    pub anchor: Evidence,
    pub lower_bound: f64,
}
impl Rate {
    #[must_use]
    pub fn in_range(&self) -> bool {
        self.lower_bound >= RANGE_FLOOR
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "stop")]
pub enum Stop {
    HarnessError { replay: u32, error: String },
    WallClock { replay: u32 },
}
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Rejected { discovery: Evidence },
    Reproduced(Rate),
    Stopped { discovery: Evidence, accepted: bool, anchor: Evidence, why: Stop },
}
#[derive(Debug, Clone, PartialEq)]
pub enum Next {
    Replay,
    Decided(Outcome),
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scheme {
    discovery: Evidence,
    accepted: bool,
    rejected: bool,
    anchor: Evidence,
}
impl Scheme {
    #[must_use]
    pub fn new() -> Scheme {
        Scheme::default()
    }
    #[must_use]
    pub fn next(&self) -> Next {
        if self.rejected {
            Next::Decided(Outcome::Rejected { discovery: self.discovery })
        } else if self.accepted && self.anchor.replays >= ANCHOR_REPLAYS {
            let lower_bound = self.anchor.lower_bound().min(ceiling());
            Next::Decided(Outcome::Reproduced(Rate {
                discovery: self.discovery,
                anchor: self.anchor,
                lower_bound,
            }))
        } else {
            Next::Replay
        }
    }
    #[must_use]
    pub fn accepted(&self) -> bool {
        self.accepted
    }
    #[must_use]
    pub fn discovery_evidence(&self) -> Evidence {
        self.discovery
    }
    #[must_use]
    pub fn anchor_evidence(&self) -> Evidence {
        self.anchor
    }
    pub fn record(&mut self, failed: bool) -> Next {
        if self.next() != Next::Replay {
            return self.next();
        }
        if self.accepted {
            self.anchor.record(failed);
        } else {
            self.discovery.record(failed);
            match discovery(&self.discovery) {
                Bar::Accept => self.accepted = true,
                Bar::Reject => self.rejected = true,
                Bar::Continue => {}
            }
        }
        self.next()
    }
    #[must_use]
    pub fn stopped(&self, why: Stop) -> Outcome {
        Outcome::Stopped {
            discovery: self.discovery,
            accepted: self.accepted,
            anchor: self.anchor,
            why,
        }
    }
    #[must_use]
    pub fn replays(&self) -> u32 {
        self.discovery.replays + self.anchor.replays
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trial {
    Failed,
    Missed,
    HarnessError(String),
}
pub const MAX_REPLAYS: u32 = CAP + ANCHOR_REPLAYS;
pub const BATCHES: u32 = 5;
#[must_use]
pub fn composed(per_batch: f64, batches: u32) -> f64 {
    1.0 - (1.0 - per_batch).powi(i32::try_from(batches).unwrap_or(i32::MAX))
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    pub spent: u32,
}
impl Budget {
    pub fn charge(&mut self) -> Option<u32> {
        if self.spent >= BATCHES {
            return None;
        }
        self.spent += 1;
        Some(self.spent)
    }
    #[must_use]
    pub fn left(&self) -> u32 {
        BATCHES.saturating_sub(self.spent)
    }
}
pub fn drive(mut replay: impl FnMut(u32) -> Trial, mut stop: impl FnMut() -> bool) -> Outcome {
    let mut scheme = Scheme::new();
    loop {
        if let Next::Decided(outcome) = scheme.next() {
            return outcome;
        }
        let n = scheme.replays();
        if !scheme.accepted() && stop() {
            return scheme.stopped(Stop::WallClock { replay: n });
        }
        match replay(n) {
            Trial::Failed => scheme.record(true),
            Trial::Missed => scheme.record(false),
            Trial::HarnessError(error) => {
                return scheme.stopped(Stop::HarnessError { replay: n, error });
            }
        };
    }
}
