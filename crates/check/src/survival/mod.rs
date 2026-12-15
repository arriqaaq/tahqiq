pub mod windows;
use crate::graph::{LossWindow, Survivors, TxnIx, Txns};
use crate::verdict::{Finding, Property};
use history::certificate::{Attestation, OpRef, Window};
use history::{Entry, Event, Key, Mop, Outcome};
use std::collections::{BTreeMap, BTreeSet};
use types::{
    ClassFamily, Contract, FaultClass, Fingerprint, Phase, Scope, Survival, SurvivalClause, TxnId,
};
pub use windows::{RawWindow, Span};
#[derive(Debug, Clone, Copy)]
pub struct Inputs<'a> {
    pub txns: &'a Txns,
    pub contract: &'a Contract,
    pub order: Option<&'a BTreeMap<Vid, Vid>>,
    pub damage: &'a crate::damage::Active,
    pub embedded: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Judged {
    pub window: LossWindow,
    pub clause: Option<SurvivalClause>,
    pub raw: RawWindow,
}
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Report {
    pub windows: Vec<Judged>,
    pub attest: crate::graph::Attestations,
    pub findings: Vec<Finding>,
    pub properties: Vec<Property>,
    pub recovered: BTreeMap<usize, BTreeMap<Key, Sightings>>,
    pub deleters: BTreeMap<Key, Vec<OpRef>>,
}
impl Report {
    #[must_use]
    pub fn loss_windows(&self) -> Vec<LossWindow> {
        self.windows.iter().map(|j| j.window.clone()).collect()
    }
}
use crate::analyzer::Vid;
fn vid(v: &history::VersionRef) -> Vid {
    (v.writer, v.seq)
}
struct Op<'a> {
    phase: Phase,
    mops: &'a [Mop],
}
struct Index<'a> {
    ops: Vec<Option<Op<'a>>>,
    deletes: BTreeMap<&'a Key, Vec<TxnIx>>,
    keys: BTreeSet<&'a Key>,
    order: Option<&'a BTreeMap<Vid, Vid>>,
    installs: BTreeMap<Vid, (TxnIx, &'a Key, Option<Vid>)>,
    unrecorded: BTreeSet<TxnIx>,
}
impl<'a> Index<'a> {
    fn build(
        entries: &'a [Entry],
        txns: &Txns,
        order: Option<&'a BTreeMap<Vid, Vid>>,
    ) -> Index<'a> {
        let mut phases: BTreeMap<u64, Phase> = BTreeMap::new();
        let mut ops: Vec<Option<Op<'a>>> = (0..txns.len()).map(|_| None).collect();
        let mut installs = BTreeMap::new();
        let mut best: Vec<(Option<u8>, &'a [Mop])> = vec![(None, &[]); txns.len()];
        let mut chosen = |invoke: &u64, mops: &'a [Mop], rank: u8| {
            if let Some(ix) = txns.by_op(OpRef(*invoke))
                && best[ix.ix()].0.is_none_or(|r| rank >= r)
            {
                best[ix.ix()] = (Some(rank), mops);
            }
        };
        for e in entries {
            match &e.event {
                Event::Invoke { phase, .. } => {
                    phases.insert(e.index, *phase);
                }
                Event::Complete { invoke, observed, .. } => {
                    chosen(invoke, &observed.mops, 2);
                }
                Event::Late { invoke, observed, .. } => chosen(invoke, &observed.mops, 1),
                Event::Abandon { invoke, recorded, .. } => chosen(invoke, recorded, 0),
                _ => {}
            }
        }
        let unrecorded: BTreeSet<TxnIx> = best
            .iter()
            .enumerate()
            .filter(|(_, (rank, mops))| rank.is_none_or(|r| r == 0) && mops.is_empty())
            .map(|(i, _)| TxnIx(u32::try_from(i).expect("fits")))
            .collect();
        for (i, (rank, mops)) in best.into_iter().enumerate() {
            let ix = TxnIx(u32::try_from(i).expect("fits"));
            if rank.is_none() {
                continue;
            }
            for m in mops {
                match m {
                    Mop::Write { key, version } | Mop::Cas { key, version, applied: true, .. } => {
                        installs.insert(vid(version), (ix, key, version.prev));
                    }
                    _ => {}
                }
            }
            let at = txns.get(ix).op.0;
            let phase = phases.get(&at).copied().unwrap_or(Phase::Drive);
            ops[i] = Some(Op { phase, mops });
        }
        for (ix, op) in ops.iter_mut().enumerate() {
            if op.is_none() {
                let at = txns.get(TxnIx(u32::try_from(ix).expect("fits"))).op.0;
                let phase = phases.get(&at).copied().unwrap_or(Phase::Drive);
                *op = Some(Op { phase, mops: &[] });
            }
        }
        let mut deletes: BTreeMap<&Key, Vec<TxnIx>> = BTreeMap::new();
        let keys: BTreeSet<&Key> = ops
            .iter()
            .flatten()
            .flat_map(|o| o.mops.iter())
            .flat_map(|m| match m {
                Mop::Scan { rows, .. } => rows.iter().map(|(k, _)| k).collect::<Vec<_>>(),
                m => m.key().into_iter().collect(),
            })
            .collect();
        for (i, op) in ops.iter().enumerate() {
            let Some(op) = op else { continue };
            if txns.get(TxnIx(u32::try_from(i).expect("fits"))).outcome == Outcome::Fail {
                continue;
            }
            let t = TxnIx(u32::try_from(i).expect("fits"));
            for m in op.mops {
                match m {
                    Mop::Delete { key } => deletes.entry(key).or_default().push(t),
                    Mop::DeleteRange { range } => {
                        for &k in keys.iter().filter(|k| range.contains(k)) {
                            deletes.entry(k).or_default().push(t);
                        }
                    }
                    _ => {}
                }
            }
        }
        Index { ops, order, deletes, keys, installs, unrecorded }
    }
    fn op(&self, ix: TxnIx) -> &Op<'a> {
        self.ops[ix.ix()].as_ref().expect("filled")
    }
    fn reads(
        &self,
        ix: TxnIx,
        txns: &Txns,
        applied: bool,
    ) -> Vec<(&'a Key, Vid, Option<history::VersionRef>)> {
        let own = txns.get(ix).writer;
        let applied = applied || txns.get(ix).outcome == Outcome::Ok;
        let mut out = Vec::new();
        for m in self.op(ix).mops {
            match m {
                Mop::Read { key, version: Some(v), elements } => {
                    for e in elements.iter().filter(|e| vid(e) != vid(v)) {
                        if Some(e.writer) != own {
                            out.push((key, vid(e), Some(*e)));
                        }
                    }
                    if Some(v.writer) != own {
                        out.push((key, vid(v), Some(*v)));
                    }
                }
                Mop::Scan { rows, .. } => {
                    for (k, v) in rows {
                        if Some(v.writer) != own {
                            out.push((k, vid(v), Some(*v)));
                        }
                    }
                }
                Mop::Cas { key, expected: Some(v), applied: true, .. }
                    if applied && Some(v.writer) != own =>
                {
                    out.push((key, vid(v), None));
                }
                _ => {}
            }
        }
        out
    }
    fn read_absent(&self, ix: TxnIx, key: &Key) -> bool {
        self.op(ix).mops.iter().any(|m| match m {
            Mop::Read { key: k, version: None, .. } => k == key,
            m @ Mop::Scan { rows, .. } => m.covers(key) && !rows.iter().any(|(k, _)| k == key),
            _ => false,
        })
    }
    fn first_read(&self, ix: TxnIx, key: &Key) -> Option<Option<Vid>> {
        for m in self.op(ix).mops {
            match m {
                Mop::Read { key: k, version, .. } if k == key => {
                    return Some(version.as_ref().map(vid));
                }
                m @ Mop::Scan { rows, .. } if m.covers(key) => {
                    return Some(rows.iter().find(|(k, _)| k == key).map(|(_, v)| vid(v)));
                }
                m if m.key() == Some(key) && m.is_write() => return None,
                _ => {}
            }
        }
        None
    }
    fn may_write(&self, ix: TxnIx, txns: &Txns, key: &Key) -> bool {
        let t = txns.get(ix);
        let mops = self.op(ix).mops;
        if self.unrecorded.contains(&ix) {
            return t.outcome != Outcome::Fail && !(t.outcome == Outcome::Ok && t.read_only);
        }
        mops.iter().any(|m| {
            m.is_write()
                && match m {
                    Mop::DeleteRange { range } => range.contains(key),
                    m => m.key() == Some(key),
                }
        })
    }
    fn effects(&self, ix: TxnIx) -> BTreeMap<&'a Key, Effect> {
        let mut out: BTreeMap<&'a Key, Effect> = BTreeMap::new();
        let mut found: BTreeMap<&'a Key, Option<Vid>> = BTreeMap::new();
        let mut mine: BTreeSet<&'a Key> = BTreeSet::new();
        let own = |v: Vid| self.installs.get(&v).is_some_and(|i| i.0 == ix);
        for m in self.op(ix).mops {
            let sights: Vec<(&'a Key, Option<Vid>)> = match m {
                Mop::Read { key, version, .. } => vec![(key, version.as_ref().map(vid))],
                Mop::Scan { rows, .. } => rows.iter().map(|(k, v)| (k, Some(vid(v)))).collect(),
                _ => Vec::new(),
            };
            for (key, v) in sights {
                if v.is_none_or(|v| !own(v)) {
                    found.insert(key, v);
                    mine.remove(key);
                }
            }
            match m {
                Mop::Write { key, version } | Mop::Cas { key, version, applied: true, .. } => {
                    out.insert(key, Effect::Install(vid(version)));
                    mine.insert(key);
                }
                Mop::Delete { key } => {
                    out.insert(key, Effect::Delete(found.get(key).copied().flatten()));
                    found.insert(key, None);
                    mine.remove(key);
                }
                Mop::DeleteRange { range } => {
                    let present: BTreeSet<&'a Key> = found
                        .iter()
                        .filter(|(_, v)| v.is_some())
                        .map(|(k, _)| *k)
                        .chain(mine.iter().copied())
                        .filter(|k| range.contains(k))
                        .collect();
                    for key in present {
                        out.insert(key, Effect::Delete(found.get(key).copied().flatten()));
                        found.insert(key, None);
                        mine.remove(key);
                    }
                }
                _ => {}
            }
        }
        out
    }
    fn ancestor_or_self(&self, a: Vid, b: Vid) -> bool {
        let mut at = Some(b);
        let mut steps = 0;
        while let Some(v) = at {
            if v == a {
                return true;
            }
            steps += 1;
            if steps > self.installs.len() {
                return false;
            }
            at = self.prev(v);
        }
        false
    }
    fn prev(&self, v: Vid) -> Option<Vid> {
        self.installs
            .get(&v)
            .and_then(|i| i.2)
            .or_else(|| self.order.and_then(|o| o.get(&v).copied()))
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Effect {
    Install(Vid),
    Delete(Option<Vid>),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seen {
    Observed,
    Lost(u64),
    Unknown,
}
fn every_read(
    reads: Option<&Vec<(u64, Option<Vid>)>>,
    judge: impl Fn(u64, Option<Vid>) -> Seen,
) -> Seen {
    let Some(reads) = reads.filter(|r| !r.is_empty()) else { return Seen::Unknown };
    let mut first = None;
    for &(at, seen) in reads {
        match judge(at, seen) {
            Seen::Lost(at) => {
                first.get_or_insert(at);
            }
            _ => return Seen::Unknown,
        }
    }
    first.map_or(Seen::Unknown, Seen::Lost)
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Survived,
    Lost,
    Unknown,
}
fn scope_name(s: Scope) -> &'static str {
    match s {
        Scope::One => "one",
        Scope::MinorityThird => "minority-third",
        Scope::Minority => "minority",
        Scope::Majority => "majority",
        Scope::All => "all",
        Scope::Primaries => "primaries",
    }
}
fn level_name(l: Survival) -> &'static str {
    match l {
        Survival::Synced => "synced",
        Survival::Prefix => "prefix",
        Survival::Atomic => "atomic",
        Survival::Nothing => "nothing",
    }
}
#[must_use]
pub fn clause_name(c: &SurvivalClause) -> String {
    format!("{}:{}:{}", c.fault.name(), scope_name(c.scope), level_name(c.level))
}
fn show(k: &Key) -> String {
    String::from_utf8_lossy(&k.0).into_owned()
}
fn refused(
    w: &RawWindow,
    clause: &SurvivalClause,
    name: &str,
    fp: &dyn Fn(&str) -> Fingerprint,
    report: &mut Report,
) {
    if clause.may_refuse_open {
        return;
    }
    for (at, node, what) in &w.refused {
        report.findings.push(Finding::invalid(
            fp("refused"),
            *at,
            format!("node {node} refused to open ({what}), which {name} does not allow"),
        ));
    }
}
fn observe(
    ix: &Index<'_>,
    txns: &Txns,
    silent: bool,
    observers: &[TxnIx],
    fp: &dyn Fn(&str) -> Fingerprint,
    report: &mut Report,
) -> BTreeMap<Vid, Option<(OpRef, history::VersionRef)>> {
    let mut observed: BTreeMap<Vid, Option<(OpRef, history::VersionRef)>> = BTreeMap::new();
    for &o in observers {
        for (key, v, point) in ix.reads(o, txns, false) {
            let by = point.map(|p| (txns.get(o).op, p));
            let unrecorded = match txns.by_writer(v.0) {
                Some(u) => ix.unrecorded.contains(&u),
                None => silent,
            };
            match ix.installs.get(&v) {
                Some((_, k, _)) if *k == key => {}
                _ if unrecorded => {}
                _ => {
                    report.findings.push(Finding::invalid(
                        fp("garbage"),
                        txns.get(o).op.0,
                        format!(
                            "{} read version {}.{} of {}, which nobody wrote there",
                            txns.get(o).op.0,
                            v.0,
                            v.1,
                            show(key)
                        ),
                    ));
                }
            }
            let slot = observed.entry(v).or_insert(None);
            if slot.is_none() {
                *slot = by;
            }
        }
    }
    observed
}
pub type Sightings = Vec<(OpRef, Option<Vid>)>;
#[must_use]
pub fn check(entries: &[Entry], inputs: &Inputs<'_>) -> Report {
    let txns = inputs.txns;
    let ix = Index::build(entries, txns, inputs.order);
    let raw = windows::windows(entries, inputs.damage);
    let n = windows::members(entries);
    let seats = windows::Seats::of(entries);
    let mut report = Report::default();
    let mut survival = Property::of(assert::site!(Reachable, "survival checked"));
    let mut combined = Property::of(assert::site!(Sometimes, "combined faults"));
    let mut two_classes =
        Property::of(assert::site!(Sometimes, "faults of two classes shared a loss window"));
    let mut lost_before: BTreeSet<TxnIx> = BTreeSet::new();
    let mut maybe_lost: BTreeSet<TxnIx> = BTreeSet::new();
    let mut states: BTreeMap<usize, State<'_>> = BTreeMap::new();
    let silent =
        txns.ids().any(|t| ix.unrecorded.contains(&t) && txns.get(t).outcome == Outcome::Info);
    for (w_no, w) in raw.iter().enumerate() {
        let next_open = raw.get(w_no + 1).map_or(u64::MAX, |x| x.open);
        let classes = w.classes();
        combined.evaluate(w.spans.len() > 1);
        two_classes.evaluate(classes.len() > 1);
        let clause = if classes.is_empty() {
            Some(SurvivalClause {
                fault: FaultClass::Kill,
                scope: Scope::All,
                level: Survival::Synced,
                may_refuse_open: false,
            })
        } else {
            inputs.contract.combined(&classes, seats.count(&w.nodes()), n)
        };
        let window = |level: Option<Survival>| Window {
            open: w.open,
            recovery: w.recovery,
            close: w.close,
            synced: level == Some(Survival::Synced),
            prefix: matches!(level, Some(Survival::Synced | Survival::Prefix)),
        };
        let Some(clause) = clause else {
            let names: Vec<&str> = classes.iter().map(|c| c.name()).collect();
            report.findings.push(Finding::unknown(
                Fingerprint::new("survival", "contract", "no-clause", ClassFamily::Harness),
                w.open,
                format!(
                    "no clause covers {} on {} of {n} nodes; nothing was judged",
                    names.join(" and "),
                    seats.count(&w.nodes())
                ),
            ));
            let unknown: BTreeSet<TxnIx> =
                txns.ids().filter(|&t| txns.get(t).op.0 < w.open).collect();
            report.windows.push(Judged {
                window: LossWindow {
                    window: window(None),
                    survivors: Survivors::Listed { survived: BTreeSet::new(), unknown },
                },
                clause: None,
                raw: w.clone(),
            });
            continue;
        };
        let name = if classes.is_empty() {
            "no-fault:all:synced".to_string()
        } else {
            clause_name(&clause)
        };
        let fp = |class: &str| {
            Fingerprint::new(
                "survival",
                &name,
                class,
                ClassFamily::of(class, ClassFamily::Survival),
            )
        };
        let synced = clause.level == Survival::Synced;
        if let Some(wipe) = w.wiped {
            refused(w, &clause, &name, &fp, &mut report);
            survival.evaluate(true);
            let observers: Vec<TxnIx> = txns
                .ids()
                .filter(|&t| {
                    let x = txns.get(t);
                    x.outcome != Outcome::Fail && x.op.0 >= w.recovery && x.op.0 < next_open
                })
                .collect();
            let observed = observe(&ix, txns, silent, &observers, &fp, &mut report);
            for v in observed.keys() {
                if let Some((t, k, _)) = ix.installs.get(v)
                    && txns.get(*t).op.0 < wipe
                {
                    report.findings.push(Finding::invalid(
                        fp("resurrected"),
                        w.recovery,
                        format!(
                            "transaction {}, written before the node was wiped at {wipe}, is \
                             visible in {}",
                            txns.get(*t).op.0,
                            show(k)
                        ),
                    ));
                }
            }
            lost_before.extend(txns.ids().filter(|&t| txns.get(t).op.0 < wipe));
            report.windows.push(Judged {
                window: LossWindow {
                    window: window(Some(clause.level)),
                    survivors: Survivors::Listed {
                        survived: BTreeSet::new(),
                        unknown: BTreeSet::new(),
                    },
                },
                clause: Some(clause),
                raw: w.clone(),
            });
            continue;
        }
        if !w.refused.is_empty() && !inputs.embedded {
            refused(w, &clause, &name, &fp, &mut report);
        } else if !w.refused.is_empty() {
            refused(w, &clause, &name, &fp, &mut report);
            survival.evaluate(true);
            report.windows.push(Judged {
                window: LossWindow {
                    window: window(Some(clause.level)),
                    survivors: Survivors::Listed {
                        survived: BTreeSet::new(),
                        unknown: BTreeSet::new(),
                    },
                },
                clause: Some(clause),
                raw: w.clone(),
            });
            continue;
        }
        let first_after = txns.all().partition_point(|t| t.op.0 < w.recovery);
        let first_after = u32::try_from(first_after).expect("fits");
        let observers: Vec<TxnIx> = txns
            .ids()
            .filter(|&t| {
                let x = txns.get(t);
                x.outcome != Outcome::Fail && x.op.0 >= w.recovery && x.op.0 < next_open
            })
            .collect();
        let observed = observe(&ix, txns, silent, &observers, &fp, &mut report);
        let observed_writers: BTreeSet<(TxnId, &Key)> =
            observed.keys().filter_map(|v| ix.installs.get(v).map(|i| (v.0, i.1))).collect();
        let observed_ids: BTreeSet<TxnId> = observed.keys().map(|v| v.0).collect();
        let mut state: State<'_> = BTreeMap::new();
        for &o in &observers {
            if !matches!(ix.op(o).phase, Phase::Recovery | Phase::Final) {
                continue;
            }
            let x = txns.get(o);
            for m in ix.op(o).mops {
                let keys: Vec<&Key> = match m {
                    Mop::Read { key, .. } => vec![key],
                    m @ Mop::Scan { .. } => {
                        ix.keys.iter().copied().filter(|k| m.covers(k)).collect()
                    }
                    _ => vec![],
                };
                for key in keys {
                    let reads = state.get(key);
                    if reads.is_some_and(|r| r.last().is_some_and(|&(at, _)| at == x.op.0)) {
                        continue;
                    }
                    let Some(seen) = ix.first_read(o, key) else { continue };
                    let end = x.complete.unwrap_or(u64::MAX);
                    let alone = !(first_after..txns.vertices()).map(TxnIx).any(|t| {
                        let y = txns.get(t);
                        t != o && y.op.0 < end && ix.may_write(t, txns, key)
                    });
                    if alone {
                        state.entry(key).or_default().push((x.op.0, seen));
                    }
                }
            }
        }
        let mut deletes: BTreeMap<&Key, Vec<(TxnIx, Option<Vid>)>> = BTreeMap::new();
        let mut range_deletes: Vec<(TxnIx, &history::KeyRange)> = Vec::new();
        let candidates: Vec<TxnIx> = txns
            .ids()
            .filter(|&t| txns.get(t).op.0 < w.open && !lost_before.contains(&t))
            .collect();
        for t in txns
            .ids()
            .filter(|&t| txns.get(t).op.0 < w.recovery && txns.get(t).outcome != Outcome::Fail)
        {
            for (k, e) in ix.effects(t) {
                if let Effect::Delete(r) = e {
                    deletes.entry(k).or_default().push((t, r));
                }
            }
            for m in ix.op(t).mops {
                if let Mop::DeleteRange { range } = m {
                    range_deletes.push((t, range));
                }
            }
        }
        let mut excluded: BTreeSet<TxnIx> = BTreeSet::new();
        let (status, found) = loop {
            let mut status: BTreeMap<TxnIx, Status> = BTreeMap::new();
            let mut found: Vec<Finding> = Vec::new();
            for &t in &candidates {
                let x = txns.get(t);
                let effects = ix.effects(t);
                if effects.is_empty() {
                    if ix.unrecorded.contains(&t)
                        && x.writer.is_some_and(|w| observed_ids.contains(&w))
                    {
                        status.insert(t, Status::Survived);
                    }
                    continue;
                }
                let open_at_recovery = !inputs.embedded
                    && !(x.outcome != Outcome::Info && x.complete.is_some_and(|c| c < w.recovery));
                let mut seen: Vec<(&Key, Seen)> = Vec::new();
                for (k, e) in &effects {
                    let s = match *e {
                        Effect::Install(v) => {
                            if observed_writers.contains(&(v.0, *k)) {
                                Seen::Observed
                            } else {
                                let later = |d: TxnIx| {
                                    d != t && txns.get(d).complete.is_none_or(|c| c > x.op.0)
                                };
                                let hides = |d: TxnIx| later(d) && !excluded.contains(&d);
                                let may_hide = || {
                                    deletes.get(k).into_iter().flatten().any(|(d, _)| hides(*d))
                                        || range_deletes
                                            .iter()
                                            .any(|(d, r)| r.contains(k) && hides(*d))
                                };
                                every_read(state.get(k), |at, seen| match seen {
                                    Some(b) if ix.ancestor_or_self(v, b) => Seen::Unknown,
                                    Some(b) if ix.ancestor_or_self(b, v) => Seen::Lost(at),
                                    Some(_) => Seen::Unknown,
                                    None if may_hide() => Seen::Unknown,
                                    None => Seen::Lost(at),
                                })
                            }
                        }
                        Effect::Delete(replaced) => {
                            every_read(state.get(k), |at, seen| match (seen, replaced) {
                                (Some(b), Some(r)) if ix.ancestor_or_self(b, r) => Seen::Lost(at),
                                _ => Seen::Unknown,
                            })
                        }
                    };
                    let s = if open_at_recovery && matches!(s, Seen::Lost(_)) {
                        Seen::Unknown
                    } else {
                        s
                    };
                    seen.push((k, s));
                }
                let any_obs = seen.iter().any(|(_, s)| *s == Seen::Observed);
                let lost: Vec<(&Key, u64)> = seen
                    .iter()
                    .filter_map(
                        |(k, s)| {
                            if let Seen::Lost(at) = s { Some((*k, *at)) } else { None }
                        },
                    )
                    .collect();
                if any_obs {
                    if let Some((k, at)) = lost.first() {
                        found.push(Finding::invalid(
                            fp("torn-transaction"),
                            *at,
                            format!(
                                "transaction {} survived in part: its write of {} is gone",
                                x.op.0,
                                show(k)
                            ),
                        ));
                    }
                    if x.outcome == Outcome::Fail {
                        found.push(Finding::invalid(
                            fp("aborted-survived"),
                            x.op.0,
                            format!(
                                "transaction {}, which failed, is visible after the loss",
                                x.op.0
                            ),
                        ));
                    }
                    status.insert(t, Status::Survived);
                } else if let Some((k, at)) = lost.first() {
                    status.insert(t, Status::Lost);
                    let acked = x.outcome == Outcome::Ok && x.complete.is_some_and(|c| c < w.open);
                    if synced && acked && !maybe_lost.contains(&t) {
                        let deleted =
                            effects.get(k).is_some_and(|e| matches!(e, Effect::Delete(_)));
                        let (class, what) = if deleted {
                            (
                                "resurrected",
                                format!(
                                    "{} is back after its delete by {} was acknowledged",
                                    show(k),
                                    x.op.0
                                ),
                            )
                        } else {
                            (
                                "lost-write",
                                format!(
                                    "transaction {}, acknowledged before the loss, is gone from {}",
                                    x.op.0,
                                    show(k)
                                ),
                            )
                        };
                        found.push(Finding::invalid(fp(class), *at, what));
                    }
                } else {
                    status.insert(t, Status::Unknown);
                }
            }
            let lost: BTreeSet<TxnIx> = deletes
                .values()
                .flatten()
                .map(|(d, _)| *d)
                .chain(range_deletes.iter().map(|(d, _)| *d))
                .filter(|d| status.get(d) == Some(&Status::Lost))
                .collect();
            if lost == excluded {
                break (status, found);
            }
            excluded = lost;
        };
        report.findings.extend(found);
        for &v in observed.keys() {
            if let Some((t, k, _)) = ix.installs.get(&v)
                && lost_before.contains(t)
            {
                report.findings.push(Finding::invalid(
                    fp("resurrected"),
                    w.recovery,
                    format!(
                        "transaction {}, lost in an earlier window, is visible again in {}",
                        txns.get(*t).op.0,
                        show(k)
                    ),
                ));
            }
        }
        let is_lost = |u: TxnIx| {
            status.get(&u) == Some(&Status::Lost) && txns.get(u).outcome != Outcome::Fail
        };
        let excused = |u: TxnIx, survived: bool| !survived && maybe_lost.contains(&u);
        for &t in &candidates {
            let x = txns.get(t);
            let survived = status.get(&t) == Some(&Status::Survived);
            let acked =
                synced && x.outcome == Outcome::Ok && x.complete.is_some_and(|c| c < w.open);
            let ro_acked = acked
                && (x.read_only
                    || (status.get(&t) != Some(&Status::Lost) && !maybe_lost.contains(&t)));
            if !survived && !ro_acked {
                continue;
            }
            for (key, v, _) in ix.reads(t, txns, survived) {
                if let Some((u, _, _)) = ix.installs.get(&v)
                    && is_lost(*u)
                    && !excused(*u, survived)
                {
                    report.findings.push(Finding::invalid(
                        fp("lost-dependency"),
                        x.op.0,
                        format!(
                            "transaction {} {} but read {} from {}, which is gone",
                            x.op.0,
                            if survived { "survived" } else { "was acknowledged" },
                            show(key),
                            txns.get(*u).op.0
                        ),
                    ));
                    break;
                }
            }
        }
        if clause.level == Survival::Prefix {
            let first_lost = status
                .iter()
                .filter(|&(&u, &su)| su == Status::Lost && txns.get(u).outcome == Outcome::Ok)
                .filter_map(|(&u, _)| txns.get(u).complete.map(|c| (c, u)))
                .min();
            for (&t, &s) in &status {
                let x = txns.get(t);
                if s != Status::Survived {
                    continue;
                }
                if let Some((c, u)) = first_lost
                    && c < x.op.0
                {
                    report
                        .findings
                        .push(
                            Finding::invalid(
                                fp("hole"),
                                x.op.0,
                                format!(
                                    "transaction {} survived, but {}, acknowledged before it began, is gone",
                                    x.op.0, txns.get(u).op.0
                                ),
                            ),
                        );
                }
            }
        }
        survival.evaluate(true);
        let mut survived = BTreeSet::new();
        let mut unknown = BTreeSet::new();
        for &t in &candidates {
            let x = txns.get(t);
            match status.get(&t) {
                Some(Status::Survived) => {
                    survived.insert(t);
                    maybe_lost.remove(&t);
                }
                Some(Status::Lost) => {
                    lost_before.insert(t);
                    maybe_lost.remove(&t);
                }
                Some(Status::Unknown) | None => {
                    if !synced {
                        maybe_lost.insert(t);
                    }
                    let acked = x.outcome == Outcome::Ok && x.complete.is_some_and(|c| c < w.open);
                    if synced && acked && !maybe_lost.contains(&t) {
                        survived.insert(t);
                    } else if x.read_only && !ix.op(t).mops.is_empty() {
                        continue;
                    } else {
                        unknown.insert(t);
                    }
                }
            }
        }
        let era_after = u32::try_from(w_no + 1).expect("fits");
        let settled = settle(&ix, txns, &state, &mut survived, &mut unknown);
        for &t in &survived {
            if let Some(a) = settled.get(&t) {
                report.attest.entry(era_after).or_default().insert(t, a.clone());
                continue;
            }
            let attest = ix.effects(t).values().find_map(|e| match e {
                Effect::Install(v) => {
                    observed.iter().filter(|&(&a, _)| a.0 == v.0).find_map(|(_, by)| *by)
                }
                Effect::Delete(_) => None,
            });
            if let Some((by, version)) = attest {
                report
                    .attest
                    .entry(era_after)
                    .or_default()
                    .insert(t, Attestation::Observed { by, version });
            }
        }
        report.recovered.insert(
            report.windows.len(),
            state
                .iter()
                .map(|(k, rs)| ((*k).clone(), rs.iter().map(|&(at, v)| (OpRef(at), v)).collect()))
                .collect(),
        );
        states.insert(report.windows.len(), state);
        report.windows.push(Judged {
            window: LossWindow {
                window: window(Some(clause.level)),
                survivors: Survivors::Listed { survived, unknown },
            },
            clause: Some(clause),
            raw: w.clone(),
        });
    }
    report.deleters = ix
        .deletes
        .iter()
        .map(|(k, ts)| ((*k).clone(), ts.iter().map(|&t| txns.get(t).op).collect()))
        .collect();
    loop {
        let before = survivors(&report);
        backfill(&mut report, &ix, txns, &states);
        prefix_closure(&mut report, &ix, txns, &states);
        synced_holds(&mut report, &ix, txns, &states);
        if survivors(&report) == before {
            break;
        }
    }
    join_stages(&mut report, txns);
    report.properties = vec![survival, combined, two_classes];
    report
}
type State<'a> = BTreeMap<&'a Key, Vec<(u64, Option<Vid>)>>;
fn settle(
    ix: &Index<'_>,
    txns: &Txns,
    state: &State<'_>,
    survived: &mut BTreeSet<TxnIx>,
    unknown: &mut BTreeSet<TxnIx>,
) -> BTreeMap<TxnIx, Attestation> {
    let mut deleted_by: BTreeMap<TxnIx, (u64, history::VersionRef)> = BTreeMap::new();
    let mut deleted_read: BTreeMap<TxnIx, (TxnIx, history::VersionRef)> = BTreeMap::new();
    let mut by_reader: BTreeMap<TxnIx, TxnIx> = BTreeMap::new();
    loop {
        let before = survived.len();
        for t in unknown.clone() {
            for (k, e) in ix.effects(t) {
                let Effect::Delete(Some(r)) = e else { continue };
                let Some(reads) = state.get(k).filter(|r| r.iter().all(|(_, s)| s.is_none()))
                else {
                    continue;
                };
                let Some(&(at, _)) = reads.first() else { continue };
                let others_before = |w: TxnIx| {
                    let invoked = txns.get(w).op.0;
                    ix.deletes.get(k).into_iter().flatten().all(|&d| {
                        d == t
                            || txns.get(d).complete.is_some_and(|c| c < invoked)
                            || txns.get(d).op.0 > at
                    })
                };
                let mut at_v = Some(r);
                let mut steps = 0;
                while let Some(v) = at_v {
                    if let Some(&(writer, _, prev)) = ix.installs.get(&v)
                        && survived.contains(&writer)
                        && others_before(writer)
                    {
                        unknown.remove(&t);
                        survived.insert(t);
                        let version = history::VersionRef { writer: v.0, seq: v.1, prev };
                        deleted_by.insert(t, (at, version));
                        break;
                    }
                    steps += 1;
                    if steps > ix.installs.len() {
                        break;
                    }
                    at_v = ix.prev(v);
                }
            }
        }
        for t in unknown.clone() {
            for (k, e) in ix.effects(t) {
                let Effect::Delete(Some(r)) = e else { continue };
                let readers: Vec<TxnIx> = survived
                    .iter()
                    .copied()
                    .filter(|&by| by != t && ix.read_absent(by, k))
                    .collect();
                'by: for by in readers {
                    let (invoked, ended) =
                        (txns.get(by).op.0, txns.get(by).complete.unwrap_or(u64::MAX));
                    let mut at_v = Some(r);
                    let mut steps = 0;
                    while let Some(v) = at_v {
                        if let Some(&(writer, _, prev)) = ix.installs.get(&v)
                            && survived.contains(&writer)
                            && txns.get(writer).complete.is_some_and(|c| c < invoked)
                        {
                            let from = txns.get(writer).op.0;
                            let alone = ix.deletes.get(k).into_iter().flatten().all(|&d| {
                                d == t
                                    || txns.get(d).complete.is_some_and(|c| c < from)
                                    || txns.get(d).op.0 > ended
                            });
                            if alone {
                                unknown.remove(&t);
                                survived.insert(t);
                                let version = history::VersionRef { writer: v.0, seq: v.1, prev };
                                deleted_read.insert(t, (by, version));
                                break 'by;
                            }
                        }
                        steps += 1;
                        if steps > ix.installs.len() {
                            break;
                        }
                        at_v = ix.prev(v);
                    }
                }
            }
        }
        let mut work: Vec<TxnIx> = survived.iter().copied().collect();
        while let Some(t) = work.pop() {
            if txns.get(t).outcome == Outcome::Fail {
                continue;
            }
            for (_, v, _) in ix.reads(t, txns, true) {
                if let Some(&(u, _, _)) = ix.installs.get(&v)
                    && txns.get(u).outcome != Outcome::Fail
                    && unknown.remove(&u)
                {
                    survived.insert(u);
                    by_reader.insert(u, t);
                    work.push(u);
                }
            }
        }
        if survived.len() == before {
            break;
        }
    }
    let mut out: BTreeMap<TxnIx, Attestation> = BTreeMap::new();
    for (t, (by, version)) in deleted_by {
        out.insert(t, Attestation::Deleted { by: OpRef(by), version });
    }
    for (t, (by, version)) in deleted_read {
        out.insert(t, Attestation::DeletedRead { by: txns.get(by).op, version });
    }
    for (t, by) in by_reader {
        out.entry(t).or_insert(Attestation::ReadBy { by: txns.get(by).op });
    }
    out
}
fn survivors(report: &Report) -> Vec<usize> {
    report
        .windows
        .iter()
        .map(|j| match &j.window.survivors {
            Survivors::Listed { survived, .. } => survived.len(),
            Survivors::Acknowledged => usize::MAX,
        })
        .collect()
}
fn prefix_closure(
    report: &mut Report,
    ix: &Index<'_>,
    txns: &Txns,
    states: &BTreeMap<usize, State<'_>>,
) {
    let opens: Vec<u64> = report.windows.iter().map(|j| j.window.window.open).collect();
    let era = |t: TxnIx| opens.iter().filter(|&&o| o < txns.get(t).op.0).count();
    let writes = |t: TxnIx| ix.op(t).mops.iter().any(Mop::is_write);
    let mut before: Option<BTreeSet<TxnIx>> = None;
    for k in 0..report.windows.len() {
        let prefix = report.windows[k].clause.is_some_and(|c| c.level == Survival::Prefix)
            && report.windows[k].raw.wiped.is_none()
            && report.windows[k].raw.refused.is_empty();
        let Survivors::Listed { survived, unknown } = &mut report.windows[k].window.survivors
        else {
            before = None;
            continue;
        };
        if prefix {
            let writers: Vec<TxnIx> = survived.iter().copied().filter(|&t| writes(t)).collect();
            let present = |a: TxnIx| era(a) == k || before.as_ref().is_some_and(|b| b.contains(&a));
            let forced: Vec<(TxnIx, TxnIx)> = unknown
                .iter()
                .copied()
                .filter(|&a| txns.get(a).outcome == Outcome::Ok && writes(a) && present(a))
                .filter_map(|a| {
                    let done = txns.get(a).complete?;
                    let later = |t: &&TxnIx| txns.get(**t).op.0 > done;
                    let same = writers.iter().filter(later).find(|&&t| era(t) == era(a));
                    let any = writers.iter().filter(later).max_by_key(|&&t| txns.get(t).op.0);
                    same.or(any).map(|&t| (a, t))
                })
                .collect();
            let view = u32::try_from(k + 1).expect("fits");
            let any = !forced.is_empty();
            for (a, t) in forced {
                unknown.remove(&a);
                survived.insert(a);
                report
                    .attest
                    .entry(view)
                    .or_default()
                    .insert(a, Attestation::Prefix { after: txns.get(t).op });
            }
            if any {
                let none = State::new();
                let state = states.get(&k).unwrap_or(&none);
                for (t, a) in settle(ix, txns, state, survived, unknown) {
                    report.attest.entry(view).or_default().insert(t, a);
                }
            }
        }
        before = Some(survived.clone());
    }
}
fn backfill(report: &mut Report, ix: &Index<'_>, txns: &Txns, states: &BTreeMap<usize, State<'_>>) {
    let empty = State::new();
    let n = report.windows.len();
    for j in (0..n).rev() {
        let era_j = u32::try_from(j + 1).expect("fits");
        let observed: Vec<(TxnIx, Attestation)> = report
            .attest
            .get(&era_j)
            .into_iter()
            .flatten()
            .filter(|(_, a)| {
                matches!(a, Attestation::Observed { .. } | Attestation::Deleted { .. })
            })
            .map(|(t, a)| (*t, a.clone()))
            .collect();
        for i in 0..j {
            let era_i = u32::try_from(i + 1).expect("fits");
            let Survivors::Listed { survived, unknown } = &mut report.windows[i].window.survivors
            else {
                continue;
            };
            let mut moved = false;
            for (t, a) in &observed {
                if unknown.remove(t) {
                    survived.insert(*t);
                    report.attest.entry(era_i).or_default().entry(*t).or_insert_with(|| a.clone());
                    moved = true;
                }
            }
            if moved {
                let settled = settle(ix, txns, states.get(&i).unwrap_or(&empty), survived, unknown);
                for (t, a) in settled {
                    report.attest.entry(era_i).or_default().entry(t).or_insert(a);
                }
            }
        }
    }
}
fn synced_holds(
    report: &mut Report,
    ix: &Index<'_>,
    txns: &Txns,
    states: &BTreeMap<usize, State<'_>>,
) {
    let opens: Vec<u64> = report.windows.iter().map(|j| j.window.window.open).collect();
    let era = |t: TxnIx| opens.iter().filter(|&&o| o < txns.get(t).op.0).count();
    for k in 0..report.windows.len() {
        let w = report.windows[k].window.window;
        if !w.synced {
            continue;
        }
        let Survivors::Listed { unknown, .. } = &report.windows[k].window.survivors else {
            continue;
        };
        let held: Vec<TxnIx> = unknown
            .iter()
            .copied()
            .filter(|&t| {
                let x = txns.get(t);
                x.outcome == Outcome::Ok
                    && x.complete.is_some_and(|c| c < w.open)
                    && (era(t)..k).all(|i| match &report.windows[i].window.survivors {
                        Survivors::Acknowledged => true,
                        Survivors::Listed { survived, .. } => survived.contains(&t),
                    })
            })
            .collect();
        if held.is_empty() {
            continue;
        }
        let era_after = u32::try_from(k + 1).expect("fits");
        let empty = State::new();
        let state = states.get(&k).unwrap_or(&empty);
        if let Survivors::Listed { survived, unknown } = &mut report.windows[k].window.survivors {
            for t in held {
                unknown.remove(&t);
                survived.insert(t);
            }
            let settled = settle(ix, txns, state, survived, unknown);
            for (t, a) in settled {
                report.attest.entry(era_after).or_default().entry(t).or_insert(a);
            }
        }
    }
}
fn join_stages(report: &mut Report, txns: &Txns) {
    let opens: Vec<u64> = report.windows.iter().map(|j| j.window.window.open).collect();
    let era = |t: TxnIx| opens.iter().filter(|&&o| o < txns.get(t).op.0).count();
    for k in 1..report.windows.len() {
        let w = report.windows[k].window.window;
        let Survivors::Listed { survived, .. } = &report.windows[k].window.survivors else {
            continue;
        };
        let (here, view) = (u32::try_from(k).expect("fits"), u32::try_from(k + 1).expect("fits"));
        let joined: Vec<(TxnIx, Attestation)> = survived
            .iter()
            .copied()
            .filter(|&t| {
                era(t) < k && !report.attest.get(&view).is_some_and(|a| a.contains_key(&t))
            })
            .filter(|&t| {
                let x = txns.get(t);
                w.synced && x.outcome == Outcome::Ok && x.complete.is_some_and(|c| c < w.open)
            })
            .filter_map(|t| {
                let before = report.attest.get(&here)?.get(&t)?;
                let extends = match before {
                    Attestation::Then { after, .. } => **after == Attestation::Acknowledged,
                    a => *a == Attestation::Acknowledged,
                };
                let att = if extends {
                    before.clone()
                } else {
                    Attestation::Then {
                        era: here,
                        before: Box::new(before.clone()),
                        after: Box::new(Attestation::Acknowledged),
                    }
                };
                Some((t, att))
            })
            .collect();
        for (t, att) in joined {
            report.attest.entry(view).or_default().insert(t, att);
        }
    }
}
