use super::facts::{deletes, vid};
use super::{Facts, KeyTree, Read};
use crate::graph::TxnIx;
use crate::graph::absent::{Absences, KeyAbsences, Order, Saw, Write};
use history::{Key, Mop, Outcome, VersionRef};
use std::collections::BTreeSet;
fn writes(mops: &[Mop], i: usize, key: &Key) -> Option<bool> {
    match &mops[i] {
        Mop::Write { key: k, .. } | Mop::Cas { key: k, applied: true, .. } if k == key => {
            Some(true)
        }
        Mop::Delete { key: k } if k == key => Some(false),
        Mop::DeleteRange { range } if range.contains(key) => {
            let seen = mops[..i].iter().rev().find_map(|m| match m {
                Mop::Read { key: k, version, .. } if k == key => Some(version.is_some()),
                Mop::Write { key: k, .. } | Mop::Cas { key: k, applied: true, .. } if k == key => {
                    Some(true)
                }
                m @ Mop::Scan { rows, .. } if m.covers(key) => {
                    Some(rows.iter().any(|(r, _)| r == key))
                }
                m if deletes(m, key) => Some(false),
                _ => None,
            });
            (seen != Some(false)).then_some(false)
        }
        _ => None,
    }
}
fn saw(f: &Facts<'_>, mops: &[Mop], key: &Key) -> Saw {
    let version = |v: Option<&VersionRef>| match v {
        None => Saw::Absent,
        Some(v) => f.installs.get(&vid(v)).map_or(Saw::Nothing, |i| Saw::Left(i.t)),
    };
    let mut seen = Saw::Nothing;
    for m in mops {
        match m {
            Mop::Read { key: k, version: v, .. } if k == key => {
                seen = version(v.as_ref());
            }
            m @ Mop::Scan { rows, .. } if m.covers(key) => {
                seen = version(rows.iter().find(|(r, _)| r == key).map(|(_, v)| v));
            }
            Mop::Cas { key: k, expected, applied: true, .. } if k == key => {
                return version(expected.as_ref());
            }
            m if m.key() == Some(key) && m.is_write() => return seen,
            Mop::DeleteRange { range } if range.contains(key) && seen != Saw::Absent => {
                return seen;
            }
            _ => {}
        }
    }
    seen
}
pub fn add(f: &Facts<'_>, key: &Key, tree: &KeyTree, out: &mut Absences) {
    let Some(deads) = f.deads.get(key) else {
        return;
    };
    let completed = |t: TxnIx| f.txns.get(t).complete.unwrap_or(u64::MAX);
    let reads: Vec<&Read<'_>> =
        f.reads.get(key).into_iter().chain(f.info_reads.get(key)).flatten().collect();
    let children = tree.children();
    for d in deads {
        let Some(Some(p)) = d.replaced else { continue };
        if children.get(&Some(p)).is_some_and(|c| !c.is_empty()) {
            continue;
        }
        for r in &reads {
            if r.version.map(vid) == Some(p) && r.t != d.deleter {
                out.fixed.push(Order { from: r.t, to: d.deleter, anti: true });
            }
        }
    }
    let mut writers: Vec<Write> = f
        .txns
        .ids()
        .filter(|&t| f.outcome(t) != Outcome::Fail)
        .filter_map(|t| {
            let mops = f.ops[t.ix()];
            let present = (0..mops.len()).rev().find_map(|i| writes(mops, i, key))?;
            Some(Write { t, present, completed: completed(t), saw: saw(f, mops, key) })
        })
        .collect();
    writers.sort_by_key(|w| (w.completed, w.t));
    let wrote: BTreeSet<TxnIx> = writers.iter().map(|w| w.t).collect();
    let mut readers: BTreeSet<TxnIx> = BTreeSet::new();
    for r in reads.iter().filter(|r| r.version.is_none() && !wrote.contains(&r.t)) {
        let mops = &f.ops[r.t.ix()][..r.mop as usize];
        if mops.iter().any(|m| deletes(m, key)) {
            continue;
        }
        readers.insert(r.t);
    }
    out.keys.push(KeyAbsences {
        writers,
        readers: readers.into_iter().map(|t| (t, completed(t))).collect(),
    });
}
pub fn info_reads(f: &Facts<'_>, key: &Key, tree: &KeyTree, out: &mut Absences) {
    let Some(reads) = f.info_reads.get(key) else { return };
    let children = tree.children();
    for r in reads.iter().filter(|r| !f.committed.contains(&r.t)) {
        let p = r.version.map(vid);
        if p.is_none() && f.deads.contains_key(key) {
            continue;
        }
        if let Some(i) = p.and_then(|p| f.installer(p)).filter(|i| i.t != r.t) {
            out.fixed.push(Order { from: i.t, to: r.t, anti: false });
        }
        for &c in children.get(&p).into_iter().flatten() {
            if let Some(ic) = f.installer(c).filter(|i| i.t != r.t) {
                out.fixed.push(Order { from: r.t, to: ic.t, anti: true });
            }
        }
    }
}
