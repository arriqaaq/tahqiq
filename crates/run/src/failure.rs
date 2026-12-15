use crate::rate::{self, Evidence, Outcome, Stop};
use crate::replay::{Attempt, Attribution, Divergence};
use serde::{Deserialize, Serialize};
use std::path::Path;
use types::{Fingerprint, Validity};
pub const FILE: &str = "failure.toml";
pub const VERSION: u32 = 1;
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Replay {
    pub n: u32,
    pub phase: String,
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validity: Option<Validity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<Fingerprint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub divergence: Option<Divergence>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttributionRecord {
    #[serde(flatten)]
    pub attribution: Attribution,
    #[serde(default)]
    pub replays: Vec<Replay>,
}
pub mod outcome {
    pub const RUNNING: &str = "running";
    pub const COUNTED: &str = "counted";
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FailureFile {
    pub version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<Fingerprint>,
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reproduction: Option<u32>,
    pub mode: String,
    pub without_damage: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording_binary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    pub across_builds: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub counted: Option<Evidence>,
    pub summary: String,
    pub accepted: bool,
    pub discovery: Evidence,
    pub anchor: Evidence,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lower_bound: Option<f64>,
    pub ceiling: f64,
    pub z: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
    pub replays: Vec<Replay>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribution: Option<AttributionRecord>,
}
#[must_use]
pub fn summary(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Reproduced(r) => {
            format!(
                "reproduced {} of {} replays ({} of {} to accept, {} of {} past it), lower bound {:.2}",
                r.discovery.failures + r.anchor.failures,
                r.discovery.replays + r.anchor.replays,
                r.discovery.failures,
                r.discovery.replays,
                r.anchor.failures,
                r.anchor.replays,
                r.lower_bound,
            )
        }
        Outcome::Rejected { discovery } => {
            format!(
                "not reproduced: {} of {} replays failed with it, rejected",
                discovery.failures, discovery.replays
            )
        }
        Outcome::Stopped { discovery, accepted, anchor, why } => {
            let so_far = if *accepted {
                format!(
                    "accepted ({} of {} to accept), {} of {} past it: no rate",
                    discovery.failures, discovery.replays, anchor.failures, anchor.replays
                )
            } else {
                format!(
                    "{} of {} replays failed with it, nothing decided",
                    discovery.failures, discovery.replays
                )
            };
            format!("stopped ({}): {so_far}", stop(why))
        }
    }
}
#[must_use]
pub fn stop(why: &Stop) -> String {
    match why {
        Stop::HarnessError { replay, error } => {
            format!("a harness error at replay {replay}, counted neither way: {error}")
        }
        Stop::WallClock { replay } => {
            format!("the wall-clock cap, before replay {replay}")
        }
    }
}
#[must_use]
pub fn range(outcome: &Outcome) -> Option<String> {
    match outcome {
        Outcome::Reproduced(r) if !r.in_range() => Some(format!(
            "the lower bound {:.2} is below {}, outside the range the scheme is meant for \
             (failures reproducing at least about a tenth of the time): there its interval is \
             anti-conservative, covering the true rate less often than its nominal 97.5 % (down \
             to 84 %)",
            r.lower_bound,
            rate::RANGE_FLOOR
        )),
        Outcome::Rejected { .. } => Some(format!(
            "the scheme is meant for failures reproducing at least about a tenth of the time; \
             one at {} is rejected more often than not (accepted 45 % of the time), and a rarer \
             one more often still: a rejection says the failure is rare, not that it is gone",
            rate::RANGE_FLOOR
        )),
        _ => None,
    }
}
#[must_use]
pub fn replays(
    dir: &Path,
    attempts: &[Attempt],
    phase: impl Fn(u32) -> &'static str,
) -> Vec<Replay> {
    attempts
        .iter()
        .zip(0u32..)
        .map(|(a, n)| Replay {
            n,
            phase: phase(n).to_string(),
            outcome: match a.trial() {
                rate::Trial::Failed => "failed",
                rate::Trial::Missed => "missed",
                rate::Trial::HarnessError(_) => "harness-error",
            }
            .to_string(),
            dir: a
                .run
                .dir
                .as_ref()
                .map(|d| d.strip_prefix(dir).unwrap_or(d).to_string_lossy().into_owned()),
            validity: a.run.result.as_ref().map(|r| r.validity),
            fingerprint: a.run.result.as_ref().and_then(|r| r.fingerprint.clone()),
            error: a.harness_error.clone(),
            binary: a.binary.clone(),
            divergence: a.divergence.clone(),
        })
        .collect()
}
impl FailureFile {
    #[must_use]
    pub fn new(
        dir: &Path,
        fingerprint: &Fingerprint,
        outcome: &Outcome,
        attempts: &[Attempt],
    ) -> FailureFile {
        let (discovery, accepted, anchor, lower_bound, kind, stopped) = match outcome {
            Outcome::Reproduced(r) => {
                (r.discovery, true, r.anchor, Some(r.lower_bound), "reproduced", None)
            }
            Outcome::Rejected { discovery } => {
                (*discovery, false, Evidence::default(), None, "rejected", None)
            }
            Outcome::Stopped { discovery, accepted, anchor, why } => {
                (*discovery, *accepted, *anchor, None, "stopped", Some(stop(why)))
            }
        };
        let phase = |n: u32| {
            if n < discovery.replays || !accepted { "discovery" } else { "anchor" }
        };
        FailureFile {
            version: VERSION,
            fingerprint: Some(fingerprint.clone()),
            outcome: kind.to_string(),
            mode: "rate".to_string(),
            summary: summary(outcome),
            accepted,
            discovery,
            anchor,
            lower_bound,
            ceiling: rate::ceiling(),
            z: rate::Z,
            range: range(outcome),
            stopped,
            replays: replays(dir, attempts, phase),
            ..FailureFile::default()
        }
    }
    #[must_use]
    pub fn running(
        dir: &Path,
        fingerprint: &Fingerprint,
        scheme: &rate::Scheme,
        attempts: &[Attempt],
    ) -> FailureFile {
        let (discovery, accepted, anchor) =
            (scheme.discovery_evidence(), scheme.accepted(), scheme.anchor_evidence());
        let phase = |n: u32| {
            if n < discovery.replays || !accepted { "discovery" } else { "anchor" }
        };
        FailureFile {
            version: VERSION,
            fingerprint: Some(fingerprint.clone()),
            outcome: outcome::RUNNING.to_string(),
            mode: "rate".to_string(),
            summary: format!(
                "running: {} of {} replays failed with it so far",
                discovery.failures + anchor.failures,
                discovery.replays + anchor.replays
            ),
            accepted,
            discovery,
            anchor,
            ceiling: rate::ceiling(),
            z: rate::Z,
            replays: replays(dir, attempts, phase),
            ..FailureFile::default()
        }
    }
    #[must_use]
    pub fn counted(
        dir: &Path,
        fingerprint: Option<&Fingerprint>,
        attempts: &[Attempt],
        stopped: Option<&Stop>,
        finished: bool,
    ) -> FailureFile {
        let mut counted = Evidence::default();
        for a in attempts.iter().filter(|a| a.harness_error.is_none()) {
            counted.record(a.reproduced);
        }
        let kind = match (stopped, finished) {
            (Some(_), _) => "stopped",
            (None, true) => outcome::COUNTED,
            (None, false) => outcome::RUNNING,
        };
        FailureFile {
            version: VERSION,
            fingerprint: fingerprint.cloned(),
            outcome: kind.to_string(),
            mode: "attempts".to_string(),
            summary: format!(
                "reproduced {} of {} judged replays (counts only: a rate is --until-rate's)",
                counted.failures, counted.replays
            ),
            counted: Some(counted),
            ceiling: rate::ceiling(),
            z: rate::Z,
            stopped: stopped.map(stop),
            replays: replays(dir, attempts, |_| "attempt"),
            ..FailureFile::default()
        }
    }
    #[must_use]
    pub fn decided(&self) -> bool {
        matches!(self.outcome.as_str(), "reproduced" | "rejected")
    }
    #[must_use]
    pub fn is_rate(&self) -> bool {
        self.mode.is_empty() || self.mode == "rate"
    }
    pub fn write(&self, dir: &Path) -> Result<(), String> {
        let text = toml::to_string(self).map_err(|e| format!("{FILE}: {e}"))?;
        let head = "# What `tahqiq reproduce` found of this failure's reproduction rate.\n";
        let path = dir.join(FILE);
        let tmp = dir.join(format!(".{FILE}.tmp"));
        std::fs::write(&tmp, format!("{head}{text}"))
            .and_then(|()| std::fs::rename(&tmp, &path))
            .map_err(|e| format!("{}: {e}", path.display()))
    }
    pub fn read(dir: &Path) -> Result<FailureFile, String> {
        let path = dir.join(FILE);
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    }
    pub fn establish(&self, dir: &Path) -> Result<bool, String> {
        if !self.is_rate() {
            return Ok(false);
        }
        if dir.join(FILE).exists() {
            let standing = FailureFile::read(dir)?;
            if standing.decided() && !self.decided() {
                return Ok(false);
            }
        }
        self.write(dir)?;
        Ok(true)
    }
}
