use crate::anchor::leader_of;
use assert::{Site, Tally, site};
use history::{Entry, Event, FaultStep, KillCause, Payload};
use std::collections::{BTreeMap, BTreeSet};
use types::{Endpoint, FaultClass, NodeId};
fn did_nothing(detail: &Payload) -> bool {
    let ciborium::Value::Map(m) = &detail.0 else { return false };
    let field = |name: &str| {
        m.iter().find(|(k, _)| matches!(k, ciborium::Value::Text(t) if t == name)).map(|(_, v)| v)
    };
    let yes = |name: &str| matches!(field(name), Some(ciborium::Value::Bool(true)));
    field("not-run").is_some()
        || field("error").is_some_and(|v| !v.is_null())
        || (field("ok").is_some() && !yes("ok") && !yes("killed"))
}
fn call_package(kind: &str) -> Option<&'static Site> {
    Some(match kind {
        crate::act::MAINTAIN => site!(Sometimes, "the maintain package fired"),
        crate::act::SHUTDOWN => site!(Sometimes, "the shutdown package fired"),
        crate::act::UPGRADE => site!(Sometimes, "the upgrade package fired"),
        crate::act::MEMBERSHIP => site!(Sometimes, "the membership package fired"),
        _ => return None,
    })
}
#[must_use]
pub fn evaluate(entries: &[Entry]) -> Tally {
    let mut t = Tally::new();
    fired(entries, &mut t);
    distributed(entries, &mut t);
    t
}
fn fired(entries: &[Entry], t: &mut Tally) {
    let rot_fired = site!(Sometimes, "the rot package fired");
    let mut invokes: BTreeMap<u64, String> = BTreeMap::new();
    let mut kills: BTreeSet<(NodeId, types::Incarnation)> = BTreeSet::new();
    let mut powered: BTreeSet<(NodeId, types::Incarnation)> = BTreeSet::new();
    for e in entries {
        match &e.event {
            Event::Kill { node, incarnation, cause, .. } => {
                let drawn = matches!(cause, KillCause::Timer)
                    || matches!(cause, KillCause::Other(c) if c.starts_with("anchored"));
                if drawn {
                    kills.insert((*node, *incarnation));
                }
                if *cause == KillCause::DiskOp {
                    t.evaluate(site!(Sometimes, "a kill at a disk operation landed"), true);
                }
            }
            Event::PowerLoss { node, incarnation, .. } => {
                powered.insert((*node, *incarnation));
                t.evaluate(site!(Sometimes, "the power package fired"), true);
            }
            Event::Pause { resumed: false, .. } => {
                t.evaluate(site!(Sometimes, "the pause package fired"), true);
            }
            Event::Partition { healed: false, .. } => {
                t.evaluate(site!(Sometimes, "the partition package fired"), true);
            }
            Event::Netem { spec: Some(_), .. } => {
                t.evaluate(site!(Sometimes, "the packet package fired"), true);
            }
            Event::Clock { offset_ns, rate_ppb, drifted, .. } => {
                let off =
                    *offset_ns != 0 || rate_ppb.is_some_and(|r| r != 1_000_000_000) || *drifted;
                if off {
                    t.evaluate(site!(Sometimes, "the clock package fired"), true);
                }
            }
            Event::Damage { .. } => {
                t.evaluate(rot_fired, true);
            }
            Event::Fault { action, .. } => {
                let rot = action.decode::<disk::policy::FaultRecord>().is_ok_and(|r| {
                    matches!(
                        r.action,
                        disk::policy::Action::Corrupt(_)
                            | disk::policy::Action::Misdirect
                            | disk::policy::Action::Lose
                    )
                });
                if rot {
                    t.evaluate(rot_fired, true);
                }
                for c in e.event.fault_classes() {
                    match c {
                        FaultClass::IoError => {
                            t.evaluate(site!(Sometimes, "the io-error package fired"), true);
                        }
                        FaultClass::DiskFull => {
                            t.evaluate(site!(Sometimes, "the disk-full package fired"), true);
                        }
                        _ => {}
                    }
                }
            }
            Event::FaultOp { op, .. } => match op.step {
                FaultStep::Invoke => {
                    invokes.insert(e.index, op.kind.0.clone());
                }
                FaultStep::Complete { invoke } => {
                    if let Some(kind) = invokes.remove(&invoke)
                        && let Some(s) = call_package(&kind)
                        && !did_nothing(&op.detail)
                    {
                        t.evaluate(s, true);
                    }
                }
            },
            _ => {}
        }
    }
    for k in &kills {
        t.evaluate(site!(Sometimes, "the kill package fired"), !powered.contains(k));
    }
}
#[must_use]
pub fn cut_off(grudge: &net::Grudge, members: &BTreeSet<NodeId>, node: NodeId) -> bool {
    let reaches = members
        .iter()
        .filter(|m| **m == node || !grudge.blocks(Endpoint::Node(node), Endpoint::Node(**m)))
        .count();
    members.contains(&node) && reaches * 2 <= members.len()
}
fn distributed(entries: &[Entry], t: &mut Tally) {
    let mut leader: Option<NodeId> = None;
    let mut members: BTreeSet<NodeId> = BTreeSet::new();
    let mut in_flight: BTreeMap<u64, Option<NodeId>> = BTreeMap::new();
    let mut paused: BTreeMap<NodeId, (bool, bool)> = BTreeMap::new();
    let mut powered: BTreeSet<u64> = BTreeSet::new();
    let mut ready: BTreeSet<NodeId> = BTreeSet::new();
    let mut stopped: BTreeSet<NodeId> = BTreeSet::new();
    let mut grudge: Option<net::Grudge> = None;
    for e in entries {
        match &e.event {
            Event::Launch { node, .. } => {
                members.insert(*node);
                ready.remove(node);
            }
            Event::Ready { node, .. } => {
                ready.insert(*node);
            }
            Event::Kill { node, .. }
            | Event::Exit { node, .. }
            | Event::PowerLoss { node, .. }
            | Event::Refused { node, .. }
            | Event::Restart { node, .. } => {
                ready.remove(node);
            }
            Event::Replace { old, new } => {
                members.remove(old);
                members.insert(*new);
                ready.remove(old);
            }
            Event::Note { kind, detail, .. } if kind == "leader" => {
                if let Some(n) = leader_of(detail) {
                    if leader != Some(n) {
                        for (p, (was_leader, other)) in &mut paused {
                            *other |= *was_leader && *p != n;
                        }
                    }
                    leader = Some(n);
                }
            }
            Event::Invoke { node, .. } => {
                in_flight.insert(e.index, *node);
            }
            Event::Complete { invoke, .. } | Event::Abandon { invoke, .. } => {
                in_flight.remove(invoke);
            }
            Event::FaultOp { op, .. } => match op.step {
                FaultStep::Invoke => {
                    if op.kind.0 == crate::act::POWER_LOSS {
                        powered.insert(e.index);
                    }
                }
                FaultStep::Complete { invoke } => {
                    let took: BTreeSet<NodeId> = op.nodes.iter().copied().collect();
                    if powered.remove(&invoke) && !took.is_empty() && members.len() > 1 {
                        let serving = ready
                            .iter()
                            .filter(|n| members.contains(n) && !took.contains(n))
                            .filter(|n| !stopped.contains(n))
                            .filter(|n| grudge.as_ref().is_none_or(|g| !cut_off(g, &members, **n)))
                            .count();
                        t.evaluate(
                            site!(
                                Sometimes,
                                "a power loss took a minority while the majority served"
                            ),
                            took.len() * 2 < members.len() && serving * 2 > members.len(),
                        );
                    }
                }
            },
            Event::Partition { healed: true, .. } => {
                grudge = None;
            }
            Event::Partition { healed: false, grudge: recorded } => {
                let Ok((g, _)) = recorded.decode::<(net::Grudge, net::Cut)>() else { continue };
                grudge = Some(g.clone());
                let cut_off = |n: NodeId| cut_off(&g, &members, n);
                if let Some(l) = leader {
                    t.evaluate(
                        site!(Sometimes, "a partition cut off the node last noted leader"),
                        cut_off(l),
                    );
                }
                let busy = in_flight.values().any(|n| n.is_some_and(cut_off));
                t.evaluate(
                    site!(Sometimes, "an operation was in flight on a node a partition cut off"),
                    busy,
                );
            }
            Event::Pause { node, resumed: false } => {
                paused.insert(*node, (leader == Some(*node), false));
                stopped.insert(*node);
            }
            Event::Pause { node, resumed: true } => {
                stopped.remove(node);
                if let Some((true, other)) = paused.remove(node) {
                    t.evaluate(
                        site!(Sometimes, "a paused leader resumed after another was noted leader"),
                        other,
                    );
                }
            }
            _ => {}
        }
    }
}
