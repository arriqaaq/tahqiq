use crate::verdict::Finding;
use history::{Entry, Event};
use std::collections::BTreeMap;
use types::{ClassFamily, Contract, Damage, Fingerprint, NodeId, Response, Rot, Validity};
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub id: u64,
    pub how: Rot,
    pub response: Response,
    pub path: String,
    pub start: u64,
    pub cleared: Option<u64>,
    pub read: Option<types::ReadDamage>,
    pub intact: Option<u32>,
}
impl Span {
    #[must_use]
    pub fn active_at(&self, index: u64) -> bool {
        self.start <= index && self.cleared.is_none_or(|c| index < c)
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Active {
    spans: BTreeMap<NodeId, Vec<Span>>,
    members: usize,
}
impl Active {
    #[must_use]
    pub fn from_history(entries: &[Entry], contract: &Contract) -> Active {
        let mut spans: BTreeMap<NodeId, Vec<Span>> = BTreeMap::new();
        for e in entries {
            match &e.event {
                Event::Damage { node, id, how, path, read, intact, .. }
                    if contract.detects(how.damage()) =>
                {
                    spans.entry(*node).or_default().push(Span {
                        id: *id,
                        how: *how,
                        response: contract.response(how.damage()),
                        path: path.clone(),
                        start: e.index,
                        cleared: None,
                        read: *read,
                        intact: *intact,
                    });
                }
                Event::DamageCleared { node, id, .. } => {
                    if let Some(s) = spans
                        .get_mut(node)
                        .and_then(|v| v.iter_mut().find(|s| s.id == *id && s.cleared.is_none()))
                    {
                        s.cleared = Some(e.index);
                    }
                }
                _ => {}
            }
        }
        Active { spans, members: crate::survival::windows::members(entries) }
    }
    fn intact_on_a_majority(&self, index: u64) -> bool {
        let majority = self.members / 2 + 1;
        self.spans
            .values()
            .flatten()
            .filter(|s| s.active_at(index))
            .all(|s| s.intact.is_none_or(|n| n as usize >= majority))
    }
    #[must_use]
    pub fn on(&self, node: NodeId, index: u64) -> Option<&Span> {
        self.spans.get(&node)?.iter().find(|s| s.active_at(index))
    }
    #[must_use]
    pub fn any(&self, index: u64) -> Option<&Span> {
        self.spans.values().flatten().find(|s| s.active_at(index))
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }
    #[must_use]
    pub fn attribute(&self, findings: Vec<Finding>) -> Vec<Finding> {
        findings
            .into_iter()
            .map(|f| {
                let wrong = f.validity == Validity::Invalid
                    && matches!(
                        f.fingerprint.family,
                        ClassFamily::Value
                            | ClassFamily::Survival
                            | ClassFamily::Cycle
                            | ClassFamily::Direct
                            | ClassFamily::Linearizability
                    );
                match self.any(f.at).filter(|_| wrong) {
                    Some(s) if !self.intact_on_a_majority(f.at) => Finding::unknown(
                        Fingerprint::new(
                            "damage",
                            "harness",
                            "intact-on-a-minority",
                            ClassFamily::Harness,
                        ),
                        f.at,
                        format!(
                            "{} while damage {} on {:?} left items intact on fewer than a \
                             majority of {} nodes: the harness's, not the store's: {}",
                            f.fingerprint.class, s.id, s.path, self.members, f.detail
                        ),
                    ),
                    Some(s) => {
                        let clause = format!(
                            "{}:{}",
                            damage_name(s.how.damage()),
                            response_name(s.response)
                        );
                        let what = match s.read {
                            None => "damage at rest",
                            Some(types::ReadDamage::Sticky) => "a sticky misread",
                            Some(types::ReadDamage::Transient) => "a transient misread",
                        };
                        Finding {
                            detail: format!(
                                "{} while {what} was active ({} of {:?}, damage {}): {}",
                                f.fingerprint.class,
                                s.how.name(),
                                s.path,
                                s.id,
                                f.detail
                            ),
                            fingerprint: Fingerprint::new(
                                "damage",
                                clause,
                                SERVED_CORRUPT,
                                ClassFamily::Value,
                            ),
                            ..f
                        }
                    }
                    None => f,
                }
            })
            .collect()
    }
}
pub const SERVED_CORRUPT: &str = types::verdict::SERVED_CORRUPT;
fn damage_name(d: Damage) -> &'static str {
    match d {
        Damage::BitFlip => "bit-flip",
        Damage::Torn => "torn",
        Damage::Misdirected => "misdirected",
        Damage::Stale => "stale",
        Damage::Unreadable => "unreadable",
        Damage::Metadata => "metadata",
    }
}
fn response_name(r: Response) -> &'static str {
    match r {
        Response::Undefined => "undefined",
        Response::Detect => "detect",
        Response::Repair => "repair",
    }
}
