use super::txn::Txns;
use history::certificate::{OpRef, Return};
use history::{Entry, Event, Incarnations, Mop, Outcome, VersionRef};
use std::collections::BTreeMap;
use types::TxnId;
type Id = (TxnId, u32);
fn id(v: &VersionRef) -> Id {
    (v.writer, v.seq)
}
pub fn resolve_returns(txns: &mut Txns, entries: &[Entry], embedded: bool) {
    let mut parent: BTreeMap<Id, Id> = BTreeMap::new();
    let mut installs: Vec<(Id, u64)> = Vec::new();
    let mut obs: Vec<(u64, OpRef, VersionRef)> = Vec::new();
    for e in entries {
        let Event::Complete { invoke, completion, observed } = &e.event else { continue };
        for m in &observed.mops {
            if let Mop::Cas { expected: Some(v), applied: true, .. } = m
                && completion.outcome == Outcome::Ok
            {
                obs.push((e.index, OpRef(*invoke), *v));
            }
            match m {
                Mop::Write { version, .. } | Mop::Cas { version, .. } => {
                    if let Some(p) = version.prev {
                        parent.insert(id(version), p);
                    }
                    installs.push((id(version), *invoke));
                }
                Mop::Read { version: Some(v), .. } if completion.outcome == Outcome::Ok => {
                    obs.push((e.index, OpRef(*invoke), *v));
                }
                Mop::Scan { rows, .. } if completion.outcome == Outcome::Ok => {
                    for (_, v) in rows {
                        obs.push((e.index, OpRef(*invoke), *v));
                    }
                }
                _ => {}
            }
        }
    }
    obs.sort_by_key(|o| (o.0, o.1, id(&o.2)));
    let mut best: BTreeMap<Id, (u64, OpRef, VersionRef)> = BTreeMap::new();
    for (t, by, v) in &obs {
        let mut cur = id(v);
        loop {
            if best.contains_key(&cur) {
                break;
            }
            best.insert(cur, (*t, *by, *v));
            match parent.get(&cur) {
                Some(&p) => cur = p,
                None => break,
            }
        }
    }
    let mut earliest: BTreeMap<u64, (u64, OpRef, VersionRef)> = BTreeMap::new();
    for (v, op) in &installs {
        if let Some(&b) = best.get(v) {
            let slot = earliest.entry(*op).or_insert(b);
            if (b.0, b.1) < (slot.0, slot.1) {
                *slot = b;
            }
        }
    }
    let incs = history::fold::run(Incarnations::default(), entries);
    for i in 0..txns.len() {
        let ix = super::txn::TxnIx(u32::try_from(i).expect("fits"));
        let t = txns.get(ix);
        if t.outcome != Outcome::Info || t.returned.is_some() {
            continue;
        }
        let observed = earliest
            .get(&t.op.0)
            .filter(|b| b.0 > t.op.0)
            .map(|&(index, by, version)| Return::Observed { index, by, version });
        let reaped = if embedded {
            t.node.zip(t.incarnation).and_then(|(node, incarnation)| {
                incs.get(node, incarnation)
                    .and_then(|s| s.exit)
                    .filter(|&x| x > t.op.0)
                    .map(|index| Return::Reap { index, node, incarnation })
            })
        } else {
            None
        };
        let chosen = match (observed, reaped) {
            (Some(a), Some(b)) => Some(if a.index() <= b.index() { a } else { b }),
            (a, b) => a.or(b),
        };
        txns.get_mut(ix).returned = chosen;
    }
}
