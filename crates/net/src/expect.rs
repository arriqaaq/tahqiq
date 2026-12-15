use crate::netem::Reported;
use crate::{Cut, Endpoint, Grudge, Netem};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
pub(crate) const EACCES: i32 = 13;
pub(crate) const EINVAL: i32 = 22;
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Decision {
    Forward(Endpoint),
    Cut(Cut),
    Elsewhere(String),
    Refused(i32),
}
impl Decision {
    #[must_use]
    pub fn from_errno(errno: i32) -> Decision {
        match errno {
            EINVAL => Decision::Cut(Cut::Blackhole),
            EACCES => Decision::Cut(Cut::Prohibit),
            e => Decision::Refused(e),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Uplink {
    Lab,
    Other(String),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Queueing {
    Default,
    Netem(Reported),
    Other(String),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CutRule {
    pub from: Endpoint,
    pub to: Endpoint,
    pub cut: Cut,
}
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Snapshot {
    pub decisions: BTreeMap<(Endpoint, Endpoint), Decision>,
    pub uplinks: BTreeMap<Endpoint, Uplink>,
    pub rules: BTreeSet<CutRule>,
    pub stray_rules: Vec<String>,
    pub stray_routes: Vec<String>,
    pub queueing: BTreeMap<Endpoint, Queueing>,
    pub hub_queueing: BTreeMap<Endpoint, Queueing>,
}
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    pub endpoints: BTreeSet<Endpoint>,
    pub partition: Option<(Grudge, Cut)>,
    pub netem: BTreeMap<Endpoint, Netem>,
}
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum Mismatch {
    #[error("{from} to {to}: expected {expected:?}, the hub decides {observed:?}")]
    Decision { from: Endpoint, to: Endpoint, expected: Decision, observed: Option<Decision> },
    #[error("{from} to {to}: a decision for a pair the lab does not have")]
    StrayPair { from: Endpoint, to: Endpoint },
    #[error("{endpoint} routes into the lab {observed:?}")]
    Uplink { endpoint: Endpoint, observed: Option<Uplink> },
    #[error("cut rules: missing {missing:?}, unexpected {unexpected:?}")]
    Rules { missing: Vec<CutRule>, unexpected: Vec<CutRule> },
    #[error("a stray rule in the hub: {0}")]
    StrayRule(String),
    #[error("a stray route in the hub: {0}")]
    StrayRoute(String),
    #[error("{endpoint}: packet faults {expected:?}, the link has {observed:?}")]
    Queueing { endpoint: Endpoint, expected: Option<Netem>, observed: Option<Queueing> },
    #[error("{endpoint}: the hub's end of its link has {observed:?}")]
    HubQueueing { endpoint: Endpoint, observed: Option<Queueing> },
}
impl State {
    #[must_use]
    pub fn decision(&self, from: Endpoint, to: Endpoint) -> Decision {
        match &self.partition {
            Some((g, cut)) if g.blocks(from, to) => Decision::Cut(*cut),
            _ => Decision::Forward(to),
        }
    }
    #[must_use]
    pub fn rules(&self) -> BTreeSet<CutRule> {
        match &self.partition {
            Some((g, cut)) => {
                g.directed().map(|(from, to)| CutRule { from, to, cut: *cut }).collect()
            }
            None => BTreeSet::new(),
        }
    }
    #[must_use]
    pub fn check(&self, s: &Snapshot) -> Vec<Mismatch> {
        let mut out = Vec::new();
        for &from in &self.endpoints {
            for &to in &self.endpoints {
                if from == to {
                    continue;
                }
                let expected = self.decision(from, to);
                let observed = s.decisions.get(&(from, to)).cloned();
                if observed.as_ref() != Some(&expected) {
                    out.push(Mismatch::Decision { from, to, expected, observed });
                }
            }
        }
        for &(from, to) in s.decisions.keys() {
            if from == to || !self.endpoints.contains(&from) || !self.endpoints.contains(&to) {
                out.push(Mismatch::StrayPair { from, to });
            }
        }
        for &e in &self.endpoints {
            let observed = s.uplinks.get(&e);
            if observed != Some(&Uplink::Lab) {
                out.push(Mismatch::Uplink { endpoint: e, observed: observed.cloned() });
            }
        }
        let rules = self.rules();
        let missing: Vec<_> = rules.difference(&s.rules).copied().collect();
        let unexpected: Vec<_> = s.rules.difference(&rules).copied().collect();
        if !missing.is_empty() || !unexpected.is_empty() {
            out.push(Mismatch::Rules { missing, unexpected });
        }
        out.extend(s.stray_rules.iter().cloned().map(Mismatch::StrayRule));
        out.extend(s.stray_routes.iter().cloned().map(Mismatch::StrayRoute));
        for &e in &self.endpoints {
            let expected = self.netem.get(&e);
            let observed = s.queueing.get(&e);
            let ok = match (expected, observed) {
                (None, Some(Queueing::Default)) => true,
                (Some(spec), Some(Queueing::Netem(r))) => r.holds(spec),
                _ => false,
            };
            if !ok {
                out.push(Mismatch::Queueing {
                    endpoint: e,
                    expected: expected.cloned(),
                    observed: observed.cloned(),
                });
            }
            let hub = s.hub_queueing.get(&e);
            if hub != Some(&Queueing::Default) {
                out.push(Mismatch::HubQueueing { endpoint: e, observed: hub.cloned() });
            }
        }
        out
    }
}
