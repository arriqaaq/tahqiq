use history::certificate::OpRef;
use history::{Entry, Event, Key, Mop, Outcome, VersionRef};
use std::collections::BTreeMap;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreOrder {
    NotApplicable,
    Consistent,
    Diverges { op: OpRef, reason: String },
}
fn same(a: Option<VersionRef>, b: Option<VersionRef>) -> bool {
    a.map(|v| (v.writer, v.seq)) == b.map(|v| (v.writer, v.seq))
}
#[must_use]
pub fn store_order(entries: &[Entry], commit: &BTreeMap<OpRef, u64>) -> StoreOrder {
    let mut ops: Vec<(u64, OpRef, &[Mop])> = Vec::new();
    for e in entries {
        if let Event::Complete { invoke, completion, observed } = &e.event
            && completion.outcome == Outcome::Ok
            && let Some(&v) = commit.get(&OpRef(*invoke))
        {
            ops.push((v, OpRef(*invoke), &observed.mops));
        }
    }
    if ops.is_empty() {
        return StoreOrder::NotApplicable;
    }
    ops.sort_by_key(|o| (o.0, o.1));
    let mut state: BTreeMap<Key, VersionRef> = BTreeMap::new();
    for (_, op, mops) in ops {
        let mut own: BTreeMap<Key, Option<VersionRef>> = BTreeMap::new();
        for m in mops {
            let current = |own: &BTreeMap<Key, Option<VersionRef>>, k: &Key| {
                own.get(k).copied().unwrap_or_else(|| state.get(k).copied())
            };
            match m {
                Mop::Read { key, version, .. } => {
                    let now = current(&own, key);
                    if !same(now, *version) {
                        return StoreOrder::Diverges {
                            op,
                            reason: format!(
                                "a read of {key:?} returned {version:?}, but the commit order has {now:?}"
                            ),
                        };
                    }
                }
                Mop::Write { key, version } => {
                    own.insert(key.clone(), Some(*version));
                }
                Mop::Delete { key } => {
                    own.insert(key.clone(), None);
                }
                Mop::Cas { key, expected, version, applied } => {
                    let now = current(&own, key);
                    if *applied != same(now, *expected) {
                        return StoreOrder::Diverges {
                            op,
                            reason: format!(
                                "a cas on {key:?} expecting {expected:?} {} but the commit order has {now:?}",
                                if *applied { "applied" } else { "did not apply" }
                            ),
                        };
                    }
                    if *applied {
                        own.insert(key.clone(), Some(*version));
                    }
                }
                Mop::DeleteRange { range } => {
                    let keys: Vec<Key> = state
                        .keys()
                        .chain(own.keys())
                        .filter(|k| range.contains(k))
                        .cloned()
                        .collect();
                    for k in keys {
                        own.insert(k, None);
                    }
                }
                Mop::Scan { .. } | Mop::Stamp { .. } | Mop::Count { .. } => {}
            }
        }
        for (k, v) in own {
            match v {
                Some(v) => {
                    state.insert(k, v);
                }
                None => {
                    state.remove(&k);
                }
            }
        }
    }
    StoreOrder::Consistent
}
