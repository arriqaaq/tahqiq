use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use types::NodeId;
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Observed {
    Serving,
    Recovering,
    Joining,
    Leaderless,
    Maintaining,
    ShuttingDown,
    Noted(String),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Launched(NodeId),
    Joining(NodeId),
    Ready(NodeId),
    Lost(NodeId),
    Back(NodeId),
    Leader(NodeId),
    Noted(NodeId, Option<String>),
}
#[must_use]
pub fn cut_off_by(grudge: &net::Grudge, members: &BTreeSet<NodeId>) -> BTreeSet<NodeId> {
    members.iter().copied().filter(|n| crate::properties::cut_off(grudge, members, *n)).collect()
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Phases {
    recovering: BTreeSet<NodeId>,
    joining: BTreeSet<NodeId>,
    leader: Option<NodeId>,
    leaderless: bool,
    noted: BTreeMap<NodeId, String>,
}
impl Phases {
    pub fn on(&mut self, change: &Change) {
        match change {
            Change::Launched(n) => {
                self.recovering.insert(*n);
                self.lost(*n);
            }
            Change::Joining(n) => {
                self.joining.insert(*n);
            }
            Change::Ready(n) => {
                self.recovering.remove(n);
                self.joining.remove(n);
            }
            Change::Lost(n) => self.lost(*n),
            Change::Back(n) => {
                if self.leader == Some(*n) {
                    self.leaderless = false;
                }
            }
            Change::Leader(n) => {
                self.leader = Some(*n);
                self.leaderless = false;
            }
            Change::Noted(n, Some(p)) => {
                self.noted.insert(*n, p.clone());
            }
            Change::Noted(n, None) => {
                self.noted.remove(n);
            }
        }
    }
    fn lost(&mut self, n: NodeId) {
        if self.leader == Some(n) {
            self.leaderless = true;
        }
    }
    #[must_use]
    pub fn current(&self) -> BTreeSet<Observed> {
        let mut out = BTreeSet::new();
        if !self.recovering.is_empty() {
            out.insert(Observed::Recovering);
        }
        if !self.joining.is_empty() {
            out.insert(Observed::Joining);
        }
        if self.leaderless {
            out.insert(Observed::Leaderless);
        }
        out.extend(self.noted.values().cloned().map(Observed::Noted));
        if out.is_empty() {
            out.insert(Observed::Serving);
        }
        out
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Admit {
    Run(Observed),
    Defer,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Balance {
    budget: u32,
    counts: BTreeMap<String, BTreeMap<Observed, u64>>,
    deferred: BTreeMap<String, u32>,
}
impl Balance {
    #[must_use]
    pub fn new(budget: u32) -> Balance {
        Balance { budget, ..Balance::default() }
    }
    pub fn admit(&mut self, kind: &str, current: &BTreeSet<Observed>) -> Admit {
        let counts = self.counts.entry(kind.to_string()).or_default();
        for p in current {
            counts.entry(p.clone()).or_insert(0);
        }
        let floor = counts.values().copied().min().unwrap_or(0);
        let Some((phase, &count)) =
            counts.iter().filter(|(p, _)| current.contains(p)).min_by_key(|(_, c)| **c)
        else {
            return Admit::Defer;
        };
        let deferred = self.deferred.entry(kind.to_string()).or_insert(0);
        if count > floor && *deferred < self.budget {
            *deferred += 1;
            return Admit::Defer;
        }
        Admit::Run(phase.clone())
    }
    pub fn charge(&mut self, kind: &str, phase: &Observed) {
        self.deferred.insert(kind.to_string(), 0);
        *self.counts.entry(kind.to_string()).or_default().entry(phase.clone()).or_insert(0) += 1;
    }
    #[must_use]
    pub fn coverage(&self) -> &BTreeMap<String, BTreeMap<Observed, u64>> {
        &self.counts
    }
}
