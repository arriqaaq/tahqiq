use random::Choices;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use types::{ClientId, NodeId, Scope};
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Members {
    pub nodes: Vec<NodeId>,
    pub clients: Vec<ClientId>,
    pub primaries: BTreeSet<NodeId>,
    #[serde(default)]
    pub clocked: BTreeSet<NodeId>,
    #[serde(default)]
    pub unavailable: BTreeSet<NodeId>,
}
impl Members {
    pub fn leader(&mut self, node: NodeId) {
        self.primaries = [node].into();
    }
    pub fn lost(&mut self, node: NodeId) {
        self.unavailable.insert(node);
        self.clocked.remove(&node);
        self.primaries.remove(&node);
    }
    pub fn replaced(&mut self, old: NodeId, new: NodeId) {
        self.lost(old);
        self.unavailable.remove(&old);
        self.nodes.retain(|&n| n != old);
        if !self.nodes.contains(&new) {
            self.nodes.push(new);
            self.nodes.sort_unstable();
        }
        self.unavailable.insert(new);
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Undrawable {
    #[error("{shape} needs {need} nodes, the cluster has {have}")]
    TooFewNodes { shape: String, need: usize, have: usize },
    #[error("{shape} needs a primary, and none is noted")]
    NoPrimary { shape: String },
    #[error("{shape}: no node's clock is under the preload")]
    NoClock { shape: String },
    #[error("{shape} needs clients, and the run has none")]
    NoClients { shape: String },
}
const BY_SIZE: [Scope; 5] =
    [Scope::One, Scope::MinorityThird, Scope::Minority, Scope::Majority, Scope::All];
#[must_use]
pub fn covering(k: usize, n: usize) -> Scope {
    BY_SIZE
        .into_iter()
        .find(|s| s.size(n).is_some_and(|size| size >= k.max(1)))
        .unwrap_or(Scope::All)
}
pub fn draw_nodes(scope: Scope, m: &Members, rng: &mut Choices) -> Result<Vec<NodeId>, Undrawable> {
    draw_from(scope, m, &m.nodes, rng)
}
pub fn draw_from(
    scope: Scope,
    m: &Members,
    pool: &[NodeId],
    rng: &mut Choices,
) -> Result<Vec<NodeId>, Undrawable> {
    let name = format!("{scope:?}");
    let mut picked: Vec<NodeId> = match scope.size(m.nodes.len()) {
        None => m.primaries.iter().copied().filter(|p| pool.contains(p)).collect(),
        Some(k) if k > pool.len() => {
            return Err(Undrawable::TooFewNodes { shape: name, need: k, have: pool.len() });
        }
        Some(k) => {
            let mut left = pool.to_vec();
            let mut out = Vec::with_capacity(k);
            for _ in 0..k {
                let i = usize::try_from(rng.range(0, left.len() as u64 - 1)).unwrap_or(0);
                out.push(left.remove(i));
            }
            out
        }
    };
    if picked.is_empty() {
        return Err(match scope {
            Scope::Primaries => Undrawable::NoPrimary { shape: name },
            _ => Undrawable::TooFewNodes { shape: name, need: 1, have: pool.len() },
        });
    }
    picked.sort();
    Ok(picked)
}
