use super::model::{RegisterOp, RegisterOut, Vid};
use super::search::Op;
use crate::graph::Txns;
use history::{Entry, Event, Key, Mop, Outcome, VersionRef};
use std::collections::{BTreeMap, BTreeSet};
fn vid(v: &VersionRef) -> Vid {
    (v.writer.0, v.seq)
}
#[derive(Debug, Clone, Default)]
pub struct KeyOps {
    pub ops: Vec<Op<RegisterOp, RegisterOut>>,
    pub unrecorded: BTreeSet<Vid>,
    pub preceded: BTreeSet<Vid>,
    pub effects: BTreeMap<u64, RegisterOut>,
}
impl KeyOps {
    #[must_use]
    pub fn named(&self, v: &Vid) -> bool {
        self.preceded.contains(v)
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Skipped {
    pub transactions: u64,
    pub other: u64,
}
#[must_use]
pub fn register_ops(entries: &[Entry], txns: &Txns) -> (BTreeMap<Key, KeyOps>, Skipped) {
    let (mut keys, skipped) = collect(entries, txns);
    for k in keys.values_mut() {
        let preceded = std::mem::take(&mut k.preceded);
        prune(&mut k.ops, |v| preceded.contains(v));
        k.preceded = preceded;
    }
    (keys, skipped)
}
pub fn prune(ops: &mut Vec<Op<RegisterOp, RegisterOut>>, named: impl Fn(&Vid) -> bool + Copy) {
    leave_out_outrun(ops, named);
    leave_out_unknown(ops, named);
    mark_blank(ops, named);
}
#[must_use]
pub fn collect(entries: &[Entry], txns: &Txns) -> (BTreeMap<Key, KeyOps>, Skipped) {
    let mut mops: BTreeMap<u64, &[Mop]> = BTreeMap::new();
    for e in entries {
        match &e.event {
            Event::Complete { invoke, observed, .. } => {
                mops.insert(*invoke, &observed.mops);
            }
            Event::Abandon { invoke, recorded, .. } => {
                mops.entry(*invoke).or_insert(recorded);
            }
            _ => {}
        }
    }
    let mut keys: BTreeMap<Key, KeyOps> = BTreeMap::new();
    let mut skipped = Skipped::default();
    let mut installed: BTreeMap<Key, BTreeSet<Vid>> = BTreeMap::new();
    let mut needed: BTreeMap<Key, BTreeSet<Vid>> = BTreeMap::new();
    let mut preceded: BTreeMap<Key, BTreeSet<Vid>> = BTreeMap::new();
    let mut prev_of = |key: &Key, v: &VersionRef| {
        if let Some((w, s)) = v.prev {
            preceded.entry(key.clone()).or_default().insert((w.0, s));
        }
    };
    for ix in txns.ids() {
        let t = txns.get(ix);
        let Some(ms) = mops.get(&t.op.0) else { continue };
        match t.outcome {
            Outcome::Fail => continue,
            Outcome::Ok | Outcome::Info => {}
        }
        let [m] = ms else {
            if !ms.is_empty() {
                skipped.transactions += 1;
            }
            continue;
        };
        let ok = t.outcome == Outcome::Ok;
        let (key, input, output) = match m {
            Mop::Read { key, version, .. } => {
                if !ok {
                    continue;
                }
                if let Some(v) = version {
                    needed.entry(key.clone()).or_default().insert(vid(v));
                }
                (key, RegisterOp::Read, Some(RegisterOut::Read(version.as_ref().map(vid))))
            }
            Mop::Write { key, version } => {
                installed.entry(key.clone()).or_default().insert(vid(version));
                prev_of(key, version);
                (key, RegisterOp::Write(vid(version)), ok.then_some(RegisterOut::Done))
            }
            Mop::Delete { key } => (key, RegisterOp::Delete, ok.then_some(RegisterOut::Done)),
            Mop::Cas { key, expected, version, applied } => {
                installed.entry(key.clone()).or_default().insert(vid(version));
                if *applied {
                    prev_of(key, version);
                }
                if *applied && let Some(e) = expected {
                    needed.entry(key.clone()).or_default().insert(vid(e));
                }
                let input = RegisterOp::Cas {
                    expected: expected.as_ref().map(vid),
                    new: Some(vid(version)),
                };
                (key, input, ok.then_some(RegisterOut::Cas(*applied)))
            }
            Mop::Scan { .. } | Mop::DeleteRange { .. } | Mop::Stamp { .. } | Mop::Count { .. } => {
                skipped.other += 1;
                continue;
            }
        };
        let ret = if ok {
            t.complete
        } else {
            t.returned.as_ref().map(history::certificate::Return::index)
        };
        let k = keys.entry(key.clone()).or_default();
        if !ok {
            let effect = match m {
                Mop::Write { .. } | Mop::Delete { .. } => Some(RegisterOut::Done),
                Mop::Cas { applied, .. } => Some(RegisterOut::Cas(*applied)),
                _ => None,
            };
            if let Some(e) = effect {
                k.effects.insert(t.op.0, e);
            }
        }
        k.ops.push(Op { id: t.op.0, call: t.op.0, ret, input, output, lazy: false });
    }
    for (key, k) in &mut keys {
        k.preceded = preceded.remove(key).unwrap_or_default();
    }
    for (key, need) in needed {
        let have = installed.get(&key);
        let missing: BTreeSet<Vid> =
            need.into_iter().filter(|v| !have.is_some_and(|h| h.contains(v))).collect();
        if !missing.is_empty() {
            keys.entry(key).or_default().unrecorded = missing;
        }
    }
    (keys, skipped)
}
pub(super) fn leave_out_unknown(
    ops: &mut Vec<Op<RegisterOp, RegisterOut>>,
    named: impl Fn(&Vid) -> bool,
) {
    let referred = referred(ops);
    let mut last_mismatch = None;
    for op in ops.iter() {
        if let Some(RegisterOut::Cas(false)) = &op.output {
            let r = op.ret.unwrap_or(u64::MAX);
            last_mismatch = Some(last_mismatch.map_or(r, |m: u64| m.max(r)));
        }
    }
    ops.retain(|op| {
        let version = match &op.input {
            RegisterOp::Write(v) | RegisterOp::Cas { new: Some(v), .. } => Some(v),
            _ => None,
        };
        let explains_none = last_mismatch.is_none_or(|r| r < op.call);
        let unreferred = version.is_some_and(|v| !referred.contains(v) && !named(v));
        !(op.output.is_none() && explains_none && unreferred)
    });
}
fn referred(ops: &[Op<RegisterOp, RegisterOut>]) -> BTreeSet<Vid> {
    let mut out = BTreeSet::new();
    for op in ops {
        match (&op.input, &op.output) {
            (_, Some(RegisterOut::Read(Some(v)))) => {
                out.insert(*v);
            }
            (RegisterOp::Cas { expected: Some(e), .. }, Some(RegisterOut::Cas(true)) | None) => {
                out.insert(*e);
            }
            _ => {}
        }
    }
    out
}
pub(super) fn leave_out_outrun(
    ops: &mut Vec<Op<RegisterOp, RegisterOut>>,
    named: impl Fn(&Vid) -> bool,
) {
    let applied: BTreeSet<Vid> = ops
        .iter()
        .filter_map(|op| match (&op.input, &op.output) {
            (RegisterOp::Cas { expected: Some(e), .. }, Some(RegisterOut::Cas(true))) => Some(*e),
            _ => None,
        })
        .collect();
    if applied.is_empty() {
        return;
    }
    let referred = referred(ops);
    ops.retain(|op| match (&op.input, &op.output) {
        (RegisterOp::Cas { expected: Some(e), new: Some(n) }, None) => {
            !(applied.contains(e) && !referred.contains(n) && !named(n))
        }
        _ => true,
    });
}
pub(super) fn mark_blank(ops: &mut [Op<RegisterOp, RegisterOut>], named: impl Fn(&Vid) -> bool) {
    let mut seen: BTreeSet<Vid> = BTreeSet::new();
    for op in ops.iter() {
        match (&op.input, &op.output) {
            (_, Some(RegisterOut::Read(Some(v))))
            | (RegisterOp::Cas { expected: Some(v), .. }, _) => {
                seen.insert(*v);
            }
            _ => {}
        }
    }
    for op in ops.iter_mut() {
        if let (RegisterOp::Write(v), None) = (&op.input, &op.output) {
            op.lazy = !seen.contains(v) && !named(v);
        }
    }
}
