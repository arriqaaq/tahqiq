use super::txn::Txns;
use std::collections::{BTreeMap, BTreeSet};
#[must_use]
pub fn realtime_edges(txns: &Txns, members: &[u32]) -> Vec<(u32, u32)> {
    let mut events: Vec<(u64, u32, bool)> = Vec::with_capacity(members.len() * 2);
    for &m in members {
        let t = txns.get(super::txn::TxnIx(m));
        events.push((t.op.0, m, true));
        if let Some(r) = &t.returned {
            events.push((r.index(), m, false));
        }
    }
    events.sort_unstable();
    let mut buffer: BTreeSet<u32> = BTreeSet::new();
    let mut into: Vec<u32> = Vec::new();
    let mut span: BTreeMap<u32, (usize, usize)> = BTreeMap::new();
    let mut edges: Vec<(u32, u32)> = Vec::new();
    for (_, m, invoke) in events {
        if invoke {
            let start = into.len();
            for &a in &buffer {
                edges.push((a, m));
                into.push(a);
            }
            span.insert(m, (start, into.len() - start));
        } else {
            if let Some(&(start, len)) = span.get(&m) {
                for a in &into[start..start + len] {
                    buffer.remove(a);
                }
            }
            buffer.insert(m);
        }
    }
    edges
}
#[must_use]
pub fn process_edges(txns: &Txns, members: &[u32]) -> Vec<(u32, u32)> {
    let mut last: BTreeMap<u64, u32> = BTreeMap::new();
    let mut edges = Vec::new();
    for &m in members {
        let t = txns.get(super::txn::TxnIx(m));
        if t.outcome == history::Outcome::Fail {
            continue;
        }
        if let Some(prev) = last.insert(t.process.0, m) {
            edges.push((prev, m));
        }
    }
    edges
}
