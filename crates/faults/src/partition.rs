use crate::members::{Members, Undrawable, covering};
use net::{Cut, Grudge};
use random::Choices;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use types::{Endpoint, NodeId, Scope};
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Shape {
    IsolateOne,
    Halves,
    MajoritiesRing,
    MinorityThird,
    Bridge,
    IsolatePrimaries,
    ClientsCutOff,
    CutLink,
    IsolateFromPrimary,
    PeersNotClients,
}
impl Shape {
    pub const ALL: [Shape; 10] = [
        Shape::IsolateOne,
        Shape::Halves,
        Shape::MajoritiesRing,
        Shape::MinorityThird,
        Shape::Bridge,
        Shape::IsolatePrimaries,
        Shape::ClientsCutOff,
        Shape::CutLink,
        Shape::IsolateFromPrimary,
        Shape::PeersNotClients,
    ];
    #[must_use]
    pub fn needs_primary(self) -> bool {
        matches!(self, Shape::IsolatePrimaries | Shape::IsolateFromPrimary)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Menu(pub Vec<(Shape, u32)>);
impl Default for Menu {
    fn default() -> Menu {
        Menu(vec![
            (Shape::IsolateFromPrimary, 6),
            (Shape::IsolatePrimaries, 5),
            (Shape::IsolateOne, 5),
            (Shape::CutLink, 4),
            (Shape::PeersNotClients, 3),
            (Shape::Halves, 3),
            (Shape::ClientsCutOff, 2),
            (Shape::MinorityThird, 1),
            (Shape::MajoritiesRing, 1),
            (Shape::Bridge, 1),
        ])
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Partition {
    pub shape: Shape,
    pub grudge: Grudge,
    pub cut: Cut,
    pub nodes: Vec<NodeId>,
    pub scope: Scope,
}
fn node(n: NodeId) -> Endpoint {
    Endpoint::Node(n)
}
fn shuffled<T: Copy>(items: &[T], rng: &mut Choices) -> Vec<T> {
    let mut v = items.to_vec();
    for i in (1..v.len()).rev() {
        let j = usize::try_from(rng.range(0, i as u64)).unwrap_or(i);
        v.swap(i, j);
    }
    v
}
fn groups(sides: &[&[NodeId]]) -> Grudge {
    let g: Vec<Vec<Endpoint>> =
        sides.iter().map(|s| s.iter().copied().map(node).collect()).collect();
    Grudge::between(&g).unwrap_or_default()
}
fn pairs(p: impl IntoIterator<Item = (Endpoint, Endpoint)>) -> Grudge {
    Grudge::from_pairs(p).unwrap_or_default()
}
pub fn draw(shape: Shape, m: &Members, rng: &mut Choices) -> Result<Partition, Undrawable> {
    let n = m.nodes.len();
    let need = |k: usize| {
        if n < k {
            Err(Undrawable::TooFewNodes { shape: format!("{shape:?}"), need: k, have: n })
        } else {
            Ok(())
        }
    };
    let order = shuffled(&m.nodes, rng);
    let primary =
        || m.primaries.iter().copied().filter(|p| m.nodes.contains(p)).collect::<Vec<_>>();
    let (grudge, touched): (Grudge, Vec<NodeId>) = match shape {
        Shape::IsolateOne => {
            need(2)?;
            let (one, rest) = order.split_at(1);
            (groups(&[one, rest]), one.to_vec())
        }
        Shape::Halves => {
            need(3)?;
            let k = Scope::Minority.size(n).unwrap_or(1);
            let (small, big) = order.split_at(k);
            (groups(&[small, big]), small.to_vec())
        }
        Shape::MinorityThird => {
            need(4)?;
            let k = Scope::MinorityThird.size(n).unwrap_or(0);
            let (small, big) = order.split_at(k);
            (groups(&[small, big]), small.to_vec())
        }
        Shape::MajoritiesRing => {
            need(4)?;
            let majority = Scope::Majority.size(n).unwrap_or(n);
            let d = (majority - 1).div_ceil(2);
            let mut cut = Vec::new();
            for i in 0..n {
                for j in i + 1..n {
                    let dist = (j - i).min(n - (j - i));
                    if dist > d {
                        cut.push((node(order[i]), node(order[j])));
                    }
                }
            }
            (pairs(cut), order.clone())
        }
        Shape::Bridge => {
            need(3)?;
            let rest = &order[1..];
            let (a, b) = rest.split_at(rest.len() / 2);
            (groups(&[a, b]), rest.to_vec())
        }
        Shape::IsolatePrimaries => {
            let p = primary();
            if p.is_empty() {
                return Err(Undrawable::NoPrimary { shape: format!("{shape:?}") });
            }
            need(p.len() + 1)?;
            let rest: Vec<NodeId> = m.nodes.iter().copied().filter(|x| !p.contains(x)).collect();
            (groups(&[&p, &rest]), p)
        }
        Shape::ClientsCutOff => {
            need(1)?;
            if m.clients.is_empty() {
                return Err(Undrawable::NoClients { shape: format!("{shape:?}") });
            }
            let k = Scope::Minority.size(n).unwrap_or(1).max(1);
            let cut_from: Vec<NodeId> = order[..k].to_vec();
            let cs = shuffled(&m.clients, rng);
            let c = usize::try_from(rng.range(1, cs.len() as u64)).unwrap_or(1);
            let mut p = Vec::new();
            for &client in &cs[..c] {
                for &x in &cut_from {
                    p.push((Endpoint::Client(client), node(x)));
                }
            }
            (pairs(p), cut_from)
        }
        Shape::CutLink => {
            need(3)?;
            (pairs([(node(order[0]), node(order[1]))]), vec![order[0], order[1]])
        }
        Shape::IsolateFromPrimary => {
            let Some(&p) = primary().first() else {
                return Err(Undrawable::NoPrimary { shape: format!("{shape:?}") });
            };
            need(3)?;
            let others: Vec<NodeId> = order.iter().copied().filter(|&x| x != p).collect();
            (pairs([(node(others[0]), node(p))]), vec![others[0]])
        }
        Shape::PeersNotClients => {
            need(2)?;
            let x = order[0];
            (pairs(order[1..].iter().map(|&y| (node(x), node(y)))), vec![x])
        }
    };
    let cut = if rng.chance(0.5) { Cut::Blackhole } else { Cut::Prohibit };
    let nodes: Vec<NodeId> = touched.into_iter().collect::<BTreeSet<_>>().into_iter().collect();
    let scope = covering(nodes.len(), n);
    Ok(Partition { shape, grudge, cut, nodes, scope })
}
