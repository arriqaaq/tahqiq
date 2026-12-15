use super::facts::{deletes, vid};
use super::{Analysis, Class, Facts, Vid, show};
use crate::graph::TxnIx;
use crate::lattice::Direct;
use history::certificate::{DirectCertificate, DirectKind, OpRef};
use history::{Key, Mop, Outcome, VersionRef};
use std::collections::{BTreeMap, BTreeSet};
fn cert(kind: DirectKind, key: &Key, op: OpRef, mop: u32) -> DirectCertificate {
    DirectCertificate {
        kind,
        key: key.clone(),
        op,
        mop,
        version: None,
        expected: None,
        got: None,
        other: None,
        other_mop: None,
        commits: Vec::new(),
    }
}
pub fn ambiguous(f: &Facts<'_>, a: &mut Analysis) {
    for v in &f.ambiguous {
        let i = f.installs[v];
        let detail = format!("{}.{} of {} is installed more than once", v.0, v.1, show(i.key));
        a.report(Class::CorruptValue, i.key, f.op(i.t), detail, None);
    }
}
pub fn reads(f: &Facts<'_>, a: &mut Analysis) {
    for (&key, r) in f.committed_reads() {
        {
            let at = f.op(r.t);
            let single: Vec<VersionRef> = r.version.map(|v| vec![*v]).unwrap_or_default();
            let list: &[VersionRef] = r.list.unwrap_or(&single);
            if list.last().map(vid) != r.version.map(vid) {
                let d = format!(
                    "{} read {} with a version that is not its last element",
                    at.0,
                    show(key)
                );
                a.report(Class::CorruptValue, key, at, d, None);
                continue;
            }
            let mut seen = BTreeSet::new();
            if let Some(e) = list.iter().find(|e| !seen.insert(vid(e))) {
                let d = format!("{} read {} listing {}.{} twice", at.0, show(key), e.writer, e.seq);
                a.report(Class::Direct(Direct::DuplicateElements), key, at, d, None);
            }
            for e in list {
                version(f, a, key, r.t, r.mop, e);
            }
            if let Some(last) = list.last()
                && let Some(i) = f.installer(vid(last))
                && i.t != r.t
                && f.ops[i.t.ix()]
                    .iter()
                    .skip(i.mop as usize + 1)
                    .any(|m| (m.is_write() && m.key() == Some(key)) || deletes(m, key))
            {
                let mut c = cert(DirectKind::G1b, key, at, r.mop);
                c.version = Some(*last);
                c.other = Some(f.op(i.t));
                c.other_mop = Some(i.mop);
                let d = format!(
                    "{} read {} ending at {}.{}, which {} wrote again",
                    at.0,
                    show(key),
                    last.writer,
                    last.seq,
                    f.op(i.t).0
                );
                a.report(Class::Direct(Direct::G1b), key, at, d, Some(c));
            }
        }
    }
}
fn version(
    f: &Facts<'_>,
    a: &mut Analysis,
    key: &Key,
    reader: crate::graph::TxnIx,
    mop: u32,
    e: &VersionRef,
) {
    let at = f.op(reader);
    match f.installs.get(&vid(e)) {
        None if f.unrecorded(e.writer) => {
            a.unrecorded_read.get_or_insert(at.0);
        }
        None => {
            let mut c = cert(DirectKind::Garbage, key, at, mop);
            c.version = Some(*e);
            let d = format!(
                "{} read {} showing {}.{}, which nobody wrote",
                at.0,
                show(key),
                e.writer,
                e.seq
            );
            a.report(Class::Garbage, key, at, d, Some(c));
        }
        Some(i) if i.key != key => {
            let d = format!(
                "{} read {} showing {}.{}, which was written to {}",
                at.0,
                show(key),
                e.writer,
                e.seq,
                show(i.key)
            );
            a.report(Class::Garbage, key, at, d, None);
        }
        Some(i) if i.t == reader && i.mop > mop => {
            let d = format!(
                "{} read {} showing its own later write {}.{}",
                at.0,
                show(key),
                e.writer,
                e.seq
            );
            a.report(Class::Direct(Direct::FutureRead), key, at, d, None);
        }
        Some(i) if i.t != reader && f.outcome(i.t) == Outcome::Fail => {
            let mut c = cert(DirectKind::G1a, key, at, mop);
            c.version = Some(*e);
            c.other = Some(f.op(i.t));
            c.other_mop = Some(i.mop);
            let d = format!(
                "{} read {} showing {}.{}, written by {}, which failed",
                at.0,
                show(key),
                e.writer,
                e.seq,
                f.op(i.t).0
            );
            a.report(Class::Direct(Direct::G1a), key, at, d, Some(c));
        }
        _ => {}
    }
}
type Implied<'a> = (Option<&'a VersionRef>, Option<Vec<Vid>>);
struct FirstRead {
    t: TxnIx,
    mop: u32,
    realtime: bool,
}
pub fn transactions(f: &Facts<'_>, a: &mut Analysis) {
    let mut first_reads: BTreeMap<(&Key, Option<Vid>), Vec<FirstRead>> = BTreeMap::new();
    let keys = f.keys();
    for t in f.txns.ids().filter(|&t| f.is_committed(t)) {
        let mut implied: BTreeMap<&Key, Implied<'_>> = BTreeMap::new();
        let mut first: BTreeMap<&Key, Option<(u32, Option<Vid>)>> = BTreeMap::new();
        let mut wrote: BTreeSet<&Key> = BTreeSet::new();
        let mut present: BTreeMap<&Key, bool> = BTreeMap::new();
        for (i, m) in f.ops[t.ix()].iter().enumerate() {
            let mop = u32::try_from(i).expect("fits");
            if let Mop::Scan { rows, .. } = m {
                for &k in keys.iter().filter(|k| m.covers(k)) {
                    let row = rows.iter().find(|(r, _)| r == k).map(|(_, v)| vid(v));
                    first.entry(k).or_insert(Some((mop, row)));
                    present.insert(k, row.is_some());
                }
                continue;
            }
            if let Mop::DeleteRange { range } = m {
                for &k in keys.iter().filter(|k| range.contains(k)) {
                    first.entry(k).or_insert(None);
                    if present.get(k) != Some(&false) {
                        wrote.insert(k);
                    }
                    present.insert(k, false);
                    implied.insert(k, (None, Some(vec![])));
                }
                continue;
            }
            let Some(key) = m.key() else { continue };
            match m {
                Mop::Read { version, elements, .. } => {
                    let list: Option<Vec<Vid>> = match version {
                        None => Some(vec![]),
                        Some(_) if !elements.is_empty() => Some(elements.iter().map(vid).collect()),
                        Some(_) => None,
                    };
                    if let Some((exp, exp_list)) = implied.get(key) {
                        let at = f.op(t);
                        if exp.map(vid) != version.as_ref().map(vid) {
                            let mut c = cert(DirectKind::Internal, key, at, mop);
                            c.expected = exp.copied();
                            c.got = *version;
                            let d = format!(
                                "{} read {} and got other than its own earlier mops imply",
                                at.0,
                                show(key)
                            );
                            a.report(Class::Direct(Direct::Internal), key, at, d, Some(c));
                        } else if let (Some(e), Some(g)) = (exp_list, &list)
                            && e != g
                        {
                            let d = format!(
                                "{} read {} and got a list other than its own earlier mops imply",
                                at.0,
                                show(key)
                            );
                            a.report(Class::Direct(Direct::Internal), key, at, d, None);
                        }
                    }
                    first.entry(key).or_insert(Some((mop, version.as_ref().map(vid))));
                    present.insert(key, version.is_some());
                    implied.insert(key, (version.as_ref(), list));
                }
                Mop::Write { version, .. } | Mop::Cas { version, applied: true, .. } => {
                    first.entry(key).or_insert(None);
                    wrote.insert(key);
                    present.insert(key, true);
                    let list = implied.get(key).and_then(|(_, l)| l.clone()).map(|mut l| {
                        l.push(vid(version));
                        l
                    });
                    implied.insert(key, (Some(version), list));
                }
                Mop::Delete { .. } => {
                    first.entry(key).or_insert(None);
                    wrote.insert(key);
                    present.insert(key, false);
                    implied.insert(key, (None, Some(vec![])));
                }
                _ => {
                    first.entry(key).or_insert(None);
                }
            }
        }
        for (key, fr) in first {
            let Some((mop, v)) = fr else { continue };
            if !wrote.contains(key) {
                continue;
            }
            if v.is_some() || f.unborn(key, t, mop) {
                first_reads.entry((key, v)).or_default().push(FirstRead {
                    t,
                    mop,
                    realtime: false,
                });
            } else if f.unborn_in_real_time(key, t, mop) {
                first_reads.entry((key, v)).or_default().push(FirstRead { t, mop, realtime: true });
            }
        }
    }
    for ((key, v), ts) in &first_reads {
        if ts.len() < 2 {
            continue;
        }
        a.dirty_keys.insert((*key).clone());
        let pairs = ts.iter().enumerate().flat_map(|(x, a)| {
            ts[x + 1..]
                .iter()
                .filter(move |b| f.era(a.t) == f.era(b.t))
                .map(move |b| (a.t, a.mop, b.t, b.mop, a.realtime || b.realtime))
        });
        let Some((t1, m1, t2, m2, realtime)) = pairs.min_by_key(|p| p.4) else {
            continue;
        };
        let c = v.and_then(|v| f.installer(v)).map(|i| {
            let mut c = cert(DirectKind::LostUpdate, key, f.op(t1), m1);
            c.version = Some(*i.version);
            c.other = Some(f.op(t2));
            c.other_mop = Some(m2);
            c
        });
        let what = super::name(*v);
        let d = format!(
            "{} and {} both read {what} of {} and both wrote it",
            f.op(t1).0,
            f.op(t2).0,
            show(key)
        );
        a.report(Class::Direct(Direct::LostUpdate), key, f.op(t1), d, c);
        if realtime && let Some(last) = a.anomalies.last_mut() {
            last.realtime = true;
        }
    }
}
