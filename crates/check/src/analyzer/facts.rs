use super::Vid;
use crate::graph::{TxnIx, Txns};
use history::certificate::OpRef;
use history::{Entry, Event, Key, Mop, Outcome, VersionRef};
use std::collections::{BTreeMap, BTreeSet};
use types::TxnId;
pub(crate) fn vid(v: &VersionRef) -> Vid {
    (v.writer, v.seq)
}
#[derive(Debug, Clone, Copy)]
pub struct Read<'a> {
    pub t: TxnIx,
    pub mop: u32,
    pub version: Option<&'a VersionRef>,
    pub list: Option<&'a [VersionRef]>,
    pub era: usize,
}
#[derive(Debug, Clone, Copy)]
pub struct Dead {
    pub deleter: TxnIx,
    pub mop: u32,
    pub seen_mop: Option<u32>,
    pub replaced: Option<Option<Vid>>,
}
pub(crate) fn deletes(m: &Mop, key: &Key) -> bool {
    match m {
        Mop::Delete { key: k } => k == key,
        Mop::DeleteRange { range } => range.contains(key),
        _ => false,
    }
}
fn touches(m: &Mop, key: &Key) -> bool {
    match m {
        Mop::Scan { .. } => m.covers(key),
        Mop::DeleteRange { range } => range.contains(key),
        _ => m.key() == Some(key),
    }
}
fn dead(deleter: TxnIx, mops: &[Mop], at: usize, key: &Key) -> Dead {
    let seen = mops[..at].iter().rposition(|m| touches(m, key));
    let replaced = seen.and_then(|i| match &mops[i] {
        Mop::Read { version, .. } => Some(version.as_ref().map(vid)),
        Mop::Scan { rows, .. } => Some(rows.iter().find(|(k, _)| k == key).map(|(_, v)| vid(v))),
        m if deletes(m, key) => Some(None),
        _ => None,
    });
    let own = |v: Vid| {
        mops[..at].iter().any(|m| match m {
            Mop::Write { version, .. } | Mop::Cas { version, applied: true, .. } => {
                vid(version) == v
            }
            _ => false,
        })
    };
    let replaced = replaced.filter(|r| r.is_none_or(|v| !own(v)));
    Dead {
        deleter,
        mop: u32::try_from(at).expect("fits"),
        seen_mop: seen.map(|i| u32::try_from(i).expect("fits")),
        replaced,
    }
}
#[derive(Debug, Clone, Copy)]
pub struct Install<'a> {
    pub t: TxnIx,
    pub mop: u32,
    pub key: &'a Key,
    pub version: &'a VersionRef,
}
pub struct Facts<'a> {
    pub txns: &'a Txns,
    pub ops: Vec<&'a [Mop]>,
    pub installs: BTreeMap<Vid, Install<'a>>,
    pub ambiguous: BTreeSet<Vid>,
    pub reads: BTreeMap<&'a Key, Vec<Read<'a>>>,
    pub info_reads: BTreeMap<&'a Key, Vec<Read<'a>>>,
    pub deleted: BTreeMap<&'a Key, u64>,
    pub deleters: BTreeMap<&'a Key, BTreeSet<TxnIx>>,
    pub deads: BTreeMap<&'a Key, Vec<Dead>>,
    pub listed_anywhere: BTreeSet<Vid>,
    pub committed: BTreeSet<TxnIx>,
    opens: &'a [u64],
    silent: bool,
    whole: Vec<bool>,
}
impl<'a> Facts<'a> {
    #[must_use]
    pub fn gather(
        entries: &'a [Entry],
        txns: &'a Txns,
        opens: &'a [u64],
        known: &BTreeSet<TxnIx>,
    ) -> Facts<'a> {
        let mut ops: Vec<&[Mop]> = vec![&[]; txns.len()];
        let mut ranks: Vec<u8> = vec![0; txns.len()];
        for e in entries {
            let (invoke, mops, rank) = match &e.event {
                Event::Complete { invoke, observed, .. } => (invoke, &observed.mops, 2),
                Event::Late { invoke, observed, .. } => (invoke, &observed.mops, 1),
                Event::Abandon { invoke, recorded, .. } => (invoke, recorded, 0),
                _ => continue,
            };
            if let Some(t) = txns.by_op(OpRef(*invoke))
                && rank >= ranks[t.ix()]
            {
                ops[t.ix()] = mops;
                ranks[t.ix()] = rank;
            }
        }
        let mut f = Facts {
            txns,
            ops,
            installs: BTreeMap::new(),
            ambiguous: BTreeSet::new(),
            reads: BTreeMap::new(),
            info_reads: BTreeMap::new(),
            deleted: BTreeMap::new(),
            deleters: BTreeMap::new(),
            deads: BTreeMap::new(),
            listed_anywhere: BTreeSet::new(),
            committed: known
                .iter()
                .copied()
                .filter(|&t| txns.get(t).outcome == Outcome::Info)
                .collect(),
            opens,
            silent: false,
            whole: ranks.iter().map(|&r| r >= 1).collect(),
        };
        f.silent = txns.ids().any(|t| f.no_record(t) && f.outcome(t) == Outcome::Info);
        let all_keys: BTreeSet<&Key> =
            f.ops.iter().flat_map(|o| o.iter()).filter_map(Mop::key).collect();
        for t in txns.ids() {
            let at = f.op(t).0;
            let failed = f.outcome(t) == Outcome::Fail;
            for (i, m) in f.ops[t.ix()].iter().enumerate() {
                let mop = u32::try_from(i).expect("fits");
                match m {
                    Mop::Write { key, version } | Mop::Cas { key, version, applied: true, .. } => {
                        let new = Install { t, mop, key, version };
                        if f.installs.insert(vid(version), new).is_some() {
                            f.ambiguous.insert(vid(version));
                        }
                    }
                    Mop::Delete { key } if !failed => {
                        let d = f.deleted.entry(key).or_insert(at);
                        *d = (*d).min(at);
                        f.deleters.entry(key).or_default().insert(t);
                        f.deads.entry(key).or_default().push(dead(t, f.ops[t.ix()], i, key));
                    }
                    Mop::DeleteRange { range } if !failed => {
                        for &k in all_keys.iter().filter(|k| range.contains(k)) {
                            let d = f.deleted.entry(k).or_insert(at);
                            *d = (*d).min(at);
                            f.deleters.entry(k).or_default().insert(t);
                            f.deads.entry(k).or_default().push(dead(t, f.ops[t.ix()], i, k));
                        }
                    }
                    Mop::Scan { rows, .. } => {
                        f.listed_anywhere.extend(rows.iter().map(|(_, v)| vid(v)));
                        if failed {
                            continue;
                        }
                        let era = f.era(t);
                        let ok = f.outcome(t) == Outcome::Ok;
                        for &k in all_keys.iter().filter(|k| m.covers(k)) {
                            let row = rows.iter().find(|(rk, _)| rk == k).map(|(_, v)| v);
                            let list = if row.is_none() { Some(&[][..]) } else { None };
                            let r = Read { t, mop, version: row, list, era };
                            let into = if ok { &mut f.reads } else { &mut f.info_reads };
                            into.entry(k).or_default().push(r);
                        }
                    }
                    Mop::Read { key, version, elements } => {
                        f.listed_anywhere.extend(elements.iter().chain(version.iter()).map(vid));
                        if failed {
                            continue;
                        }
                        let list = match (version, elements.is_empty()) {
                            (None, _) => Some(&[][..]),
                            (Some(_), false) => Some(&elements[..]),
                            (Some(_), true) => None,
                        };
                        let r = Read { t, mop, version: version.as_ref(), list, era: f.era(t) };
                        let into = if f.outcome(t) == Outcome::Ok {
                            &mut f.reads
                        } else {
                            &mut f.info_reads
                        };
                        into.entry(key).or_default().push(r);
                    }
                    _ => {}
                }
            }
        }
        loop {
            let shown: BTreeSet<TxnIx> = f
                .reads
                .values()
                .flatten()
                .chain(f.info_reads.values().flatten().filter(|r| f.committed.contains(&r.t)))
                .flat_map(|r| r.list.into_iter().flatten().chain(r.version))
                .filter_map(|e| f.installer(vid(e)))
                .map(|i| i.t)
                .filter(|&t| f.outcome(t) == Outcome::Info)
                .collect();
            if shown.is_subset(&f.committed) {
                break;
            }
            f.committed.extend(shown);
        }
        f
    }
    #[must_use]
    pub fn op(&self, t: TxnIx) -> OpRef {
        self.txns.get(t).op
    }
    #[must_use]
    pub fn outcome(&self, t: TxnIx) -> Outcome {
        self.txns.get(t).outcome
    }
    #[must_use]
    pub fn era(&self, t: TxnIx) -> usize {
        let at = self.op(t).0;
        self.opens.partition_point(|&o| o < at)
    }
    #[must_use]
    pub fn installer(&self, v: Vid) -> Option<Install<'a>> {
        self.installs.get(&v).filter(|_| !self.ambiguous.contains(&v)).copied()
    }
    #[must_use]
    pub fn unrecorded(&self, w: TxnId) -> bool {
        match self.txns.by_writer(w) {
            Some(t) => self.no_record(t),
            None => self.silent,
        }
    }
    fn no_record(&self, t: TxnIx) -> bool {
        !self.whole[t.ix()] && self.ops[t.ix()].is_empty()
    }
    #[must_use]
    pub fn read_absent_first(&self, i: &Install<'_>) -> bool {
        self.ops[i.t.ix()].iter().take(i.mop as usize).any(|m| match m {
            Mop::Read { key, version: None, .. } => key == i.key,
            Mop::Scan { rows, .. } => m.covers(i.key) && !rows.iter().any(|(k, _)| k == i.key),
            _ => false,
        })
    }
    #[must_use]
    pub fn read_first(&self, i: &Install<'_>) -> bool {
        self.ops[i.t.ix()].iter().take(i.mop as usize).any(|m| match m {
            Mop::Read { key, .. } => key == i.key,
            Mop::Scan { .. } => m.covers(i.key),
            _ => false,
        })
    }
    #[must_use]
    pub fn unborn(&self, key: &Key, r: TxnIx, mop: u32) -> bool {
        self.deleters.get(key).is_none_or(|d| d.iter().all(|&t| t == r || self.after(key, t, r)))
            && !self.ops[r.ix()][..mop as usize].iter().any(|m| deletes(m, key))
    }
    fn after(&self, key: &Key, t: TxnIx, r: TxnIx) -> bool {
        self.deads.get(key).into_iter().flatten().filter(|d| d.deleter == t).all(|d| {
            let Some(Some(mut v)) = d.replaced else { return false };
            for _ in 0..=self.installs.len() {
                let Some(i) = self.installer(v).filter(|i| i.key == key) else { return false };
                if i.t == r {
                    return true;
                }
                let Some(p) = i.version.prev else { return false };
                v = p;
            }
            false
        })
    }
    #[must_use]
    pub fn unborn_in_real_time(&self, key: &Key, r: TxnIx, mop: u32) -> bool {
        let Some(done) =
            self.txns.get(r).returned.as_ref().map(history::certificate::Return::index)
        else {
            return false;
        };
        self.deleters.get(key).is_none_or(|d| {
            d.iter().all(|&t| t == r || self.op(t).0 > done || self.after(key, t, r))
        }) && !self.ops[r.ix()][..mop as usize].iter().any(|m| deletes(m, key))
    }
    #[must_use]
    pub fn is_committed(&self, t: TxnIx) -> bool {
        self.outcome(t) == Outcome::Ok || self.committed.contains(&t)
    }
    pub fn committed_reads(&self) -> impl Iterator<Item = (&&'a Key, &Read<'a>)> {
        self.reads.iter().flat_map(|(k, rs)| rs.iter().map(move |r| (k, r))).chain(
            self.info_reads
                .iter()
                .flat_map(|(k, rs)| rs.iter().map(move |r| (k, r)))
                .filter(|(_, r)| self.committed.contains(&r.t)),
        )
    }
    #[must_use]
    pub fn keys(&self) -> BTreeSet<&'a Key> {
        let mut keys: BTreeSet<&Key> = self.reads.keys().copied().collect();
        keys.extend(self.installs.values().map(|i| i.key));
        keys
    }
}
