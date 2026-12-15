use history::Payload;
use random::Choices;
use serde::{Deserialize, Serialize};
use types::NodeId;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Anchor {
    RoleChange,
    Join,
    JoinLeader,
    Ack,
    NewLeader,
}
pub type Draws = crate::keyed::ByName<Anchor>;
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Seen<'a> {
    Note { node: Option<NodeId>, kind: &'a str, detail: &'a Payload },
    Joined(NodeId),
    Acked(NodeId),
}
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Anchors {
    pub role_change: f64,
    pub join: f64,
    pub join_leader: f64,
    pub ack: f64,
    pub new_leader: f64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Watch {
    leader: Option<NodeId>,
}
impl Watch {
    #[must_use]
    pub fn leader(&self) -> Option<NodeId> {
        self.leader
    }
}
#[must_use]
pub fn leader_of(detail: &Payload) -> Option<NodeId> {
    let ciborium::Value::Map(entries) = &detail.0 else { return None };
    entries.iter().find_map(|(k, v)| match (k, v) {
        (ciborium::Value::Text(k), ciborium::Value::Integer(n)) if k == "node" => {
            u32::try_from(i128::from(*n)).ok().map(NodeId)
        }
        _ => None,
    })
}
impl Anchors {
    pub fn decide(
        &self,
        watch: &mut Watch,
        seen: Seen<'_>,
        draws: &mut Draws,
    ) -> Option<(NodeId, Anchor)> {
        match seen {
            Seen::Note { kind: "leader", detail, .. } => {
                let new = leader_of(detail)?;
                let old = watch.leader.replace(new);
                if old == Some(new) {
                    return None;
                }
                let kill_new = chance(draws.of(Anchor::NewLeader), self.new_leader);
                let kill_old = chance(draws.of(Anchor::RoleChange), self.role_change);
                if kill_new {
                    Some((new, Anchor::NewLeader))
                } else {
                    old.filter(|_| kill_old).map(|o| (o, Anchor::RoleChange))
                }
            }
            Seen::Note { kind: "role", node: Some(n), .. } => {
                chance(draws.of(Anchor::RoleChange), self.role_change)
                    .then_some((n, Anchor::RoleChange))
            }
            Seen::Note { .. } => None,
            Seen::Joined(n) => {
                let kill_joined = chance(draws.of(Anchor::Join), self.join);
                let kill_leader = chance(draws.of(Anchor::JoinLeader), self.join_leader);
                if kill_joined {
                    Some((n, Anchor::Join))
                } else {
                    watch.leader.filter(|l| kill_leader && *l != n).map(|l| (l, Anchor::JoinLeader))
                }
            }
            Seen::Acked(n) => chance(draws.of(Anchor::Ack), self.ack).then_some((n, Anchor::Ack)),
        }
    }
}
fn chance(rng: &mut Choices, p: f64) -> bool {
    p > 0.0 && rng.chance(p)
}
