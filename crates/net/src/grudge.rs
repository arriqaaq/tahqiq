use crate::Endpoint;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Cut {
    Blackhole,
    Prohibit,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Grudge {
    pairs: BTreeSet<(Endpoint, Endpoint)>,
}
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GrudgeError {
    #[error("{0} cannot be cut from itself")]
    SelfCut(Endpoint),
    #[error("{0} is in more than one group")]
    Overlap(Endpoint),
}
impl Grudge {
    #[must_use]
    pub fn new() -> Grudge {
        Grudge::default()
    }
    pub fn from_pairs(
        pairs: impl IntoIterator<Item = (Endpoint, Endpoint)>,
    ) -> Result<Grudge, GrudgeError> {
        let mut g = Grudge::new();
        for (a, b) in pairs {
            if a == b {
                return Err(GrudgeError::SelfCut(a));
            }
            g.pairs.insert(if a < b { (a, b) } else { (b, a) });
        }
        Ok(g)
    }
    pub fn between(groups: &[Vec<Endpoint>]) -> Result<Grudge, GrudgeError> {
        let mut seen = BTreeSet::new();
        for e in groups.iter().flatten() {
            if !seen.insert(*e) {
                return Err(GrudgeError::Overlap(*e));
            }
        }
        let mut pairs = Vec::new();
        for (i, g) in groups.iter().enumerate() {
            for h in &groups[i + 1..] {
                for &a in g {
                    pairs.extend(h.iter().map(|&b| (a, b)));
                }
            }
        }
        Grudge::from_pairs(pairs)
    }
    #[must_use]
    pub fn blocks(&self, a: Endpoint, b: Endpoint) -> bool {
        self.pairs.contains(&if a < b { (a, b) } else { (b, a) })
    }
    pub fn pairs(&self) -> impl Iterator<Item = (Endpoint, Endpoint)> + '_ {
        self.pairs.iter().copied()
    }
    pub fn directed(&self) -> impl Iterator<Item = (Endpoint, Endpoint)> + '_ {
        self.pairs.iter().flat_map(|&(a, b)| [(a, b), (b, a)])
    }
    #[must_use]
    pub fn endpoints(&self) -> BTreeSet<Endpoint> {
        self.pairs.iter().flat_map(|&(a, b)| [a, b]).collect()
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }
}
