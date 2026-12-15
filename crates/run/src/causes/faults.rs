use crate::replay::{Plan, Step};
use disk::policy::Action;
use history::{Entry, Event as HEvent};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use types::{FaultKey, FsOpKind, Incarnation, NodeId, Phase};
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum Kind {
    Step { index: usize, heal: Option<usize> },
    Disk { index: usize },
    Power { node: NodeId, incarnation: u32 },
    Damage { index: usize },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fault {
    pub id: usize,
    pub kind: Kind,
    pub package: String,
    pub label: String,
    pub at: usize,
    pub incarnation: Option<u32>,
    pub ends: Option<u32>,
    pub nodes: Vec<NodeId>,
}
fn disk_package(a: Action) -> &'static str {
    match a {
        Action::KillBefore | Action::KillAfter | Action::TornWrite(_) => "kill",
        Action::Errno(disk::policy::Errno::NoSpace | disk::policy::Errno::Quota)
        | Action::WritebackError(disk::policy::Errno::NoSpace | disk::policy::Errno::Quota) => {
            "disk-full"
        }
        Action::DamageAfter | Action::Corrupt(_) | Action::Misdirect | Action::Lose => "rot",
        _ => "io-error",
    }
}
fn act_package(a: &faults::Act) -> (&'static str, bool) {
    use faults::Act;
    match a {
        Act::Partition(_) => ("partition", false),
        Act::HealPartition { .. } => ("partition", true),
        Act::Pause { .. } => ("pause", false),
        Act::Resume { .. } => ("pause", true),
        Act::Packet { .. } => ("packet", false),
        Act::ClearPacket { .. } => ("packet", true),
        Act::Clock { .. } => ("clock", false),
        Act::ClockReset { .. } => ("clock", true),
        Act::Kill { .. } => ("kill", false),
        Act::PowerLoss { .. } => ("power", false),
        Act::Replace { .. } => (faults::act::MEMBERSHIP, false),
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counts {
    all: BTreeMap<(u64, FsOpKind, String), u64>,
    recovery: BTreeMap<(u64, FsOpKind, String), u64>,
    reads: BTreeMap<(u64, String, u64), std::ops::Range<u64>>,
    calls: BTreeMap<usize, Vec<OpAt>>,
    shared: BTreeMap<(u64, FsOpKind, String), BTreeSet<u64>>,
    txn_incarnations: BTreeMap<usize, u64>,
}
type OpAt = (u64, FsOpKind, String, u64);
impl Counts {
    #[must_use]
    pub fn of(journal: &[disk::journal::Record]) -> Counts {
        let mut out = Counts::default();
        let mut calls: BTreeMap<u64, (usize, u64)> = BTreeMap::new();
        let mut open: BTreeSet<u64> = BTreeSet::new();
        for r in journal {
            if let disk::journal::Record::Call { incarnation, invoke, end, .. } = r {
                if *end {
                    open.remove(invoke);
                } else {
                    let n = calls.len();
                    let (ordinal, inc) = *calls.entry(*invoke).or_insert((n, *incarnation));
                    out.txn_incarnations.entry(ordinal).or_insert(inc);
                    open.insert(*invoke);
                }
            }
            if let disk::journal::Record::Op(e) = r {
                let mine: Vec<&u64> = open
                    .iter()
                    .filter(|c| calls.get(c).is_some_and(|&(_, inc)| inc == e.incarnation))
                    .collect();
                if mine.len() > 1 && e.phase != types::NodePhase::Recovering {
                    out.shared
                        .entry((e.incarnation, e.key.op, e.key.path.clone()))
                        .or_default()
                        .insert(e.key.nth);
                }
                if let [only] = open.iter().collect::<Vec<_>>()[..]
                    && let Some(&(ordinal, inc)) = calls.get(only)
                    && inc == e.incarnation
                    && e.phase != types::NodePhase::Recovering
                {
                    out.calls.entry(ordinal).or_default().push((
                        e.incarnation,
                        e.key.op,
                        e.key.path.clone(),
                        e.key.nth,
                    ));
                }
                let k = (e.incarnation, e.key.op, e.key.path.clone());
                if e.key.op == FsOpKind::Read {
                    out.reads.insert(
                        (e.incarnation, e.key.path.clone(), e.key.nth),
                        e.offset..e.offset + e.size,
                    );
                }
                if e.phase == types::NodePhase::Recovering {
                    let n = out.recovery.entry(k.clone()).or_default();
                    *n = (*n).max(e.key.nth + 1);
                }
                let n = out.all.entry(k).or_default();
                *n = (*n).max(e.key.nth + 1);
            }
        }
        out
    }
    #[must_use]
    pub fn get(&self, incarnation: u64, op: FsOpKind, path: &str) -> u64 {
        self.all.get(&(incarnation, op, path.to_string())).copied().unwrap_or(0)
    }
    #[must_use]
    pub fn recovery(&self, incarnation: u64, op: FsOpKind, path: &str) -> u64 {
        self.recovery.get(&(incarnation, op, path.to_string())).copied().unwrap_or(0)
    }
    #[must_use]
    pub fn with(mut self, incarnation: u64, op: FsOpKind, path: &str, n: u64) -> Counts {
        self.all.insert((incarnation, op, path.to_string()), n);
        self
    }
    #[must_use]
    pub fn read(&self, incarnation: u64, path: &str, nth: u64) -> Option<std::ops::Range<u64>> {
        self.reads.get(&(incarnation, path.to_string(), nth)).cloned()
    }
    #[must_use]
    pub fn with_read(
        mut self,
        incarnation: u64,
        path: &str,
        nth: u64,
        range: std::ops::Range<u64>,
    ) -> Counts {
        self.reads.insert((incarnation, path.to_string(), nth), range);
        self
    }
    #[must_use]
    pub fn incarnations_of(&self, gone: &BTreeSet<usize>) -> BTreeSet<u64> {
        let mut out: BTreeSet<u64> =
            gone.iter().filter_map(|o| self.txn_incarnations.get(o).copied()).collect();
        out.extend(self.made_by(gone).keys().map(|(i, _, _)| *i));
        out
    }
    #[must_use]
    pub fn with_call(mut self, ordinal: usize, incarnation: u64) -> Counts {
        self.txn_incarnations.insert(ordinal, incarnation);
        self
    }
    #[must_use]
    pub fn with_txn(mut self, ordinal: usize, ops: &[(u64, FsOpKind, &str, u64)]) -> Counts {
        self.calls
            .entry(ordinal)
            .or_default()
            .extend(ops.iter().map(|&(i, op, p, n)| (i, op, p.to_string(), n)));
        self
    }
    pub(crate) fn made_by(
        &self,
        gone: &BTreeSet<usize>,
    ) -> BTreeMap<(u64, FsOpKind, String), BTreeSet<u64>> {
        let mut out: BTreeMap<(u64, FsOpKind, String), BTreeSet<u64>> = BTreeMap::new();
        for (i, op, path, nth) in gone.iter().filter_map(|o| self.calls.get(o)).flatten() {
            out.entry((*i, *op, path.clone())).or_default().insert(*nth);
        }
        out
    }
    #[must_use]
    pub fn shared_before(&self, incarnation: u64, key: &FaultKey) -> u64 {
        self.shared
            .get(&(incarnation, key.op, key.path.clone()))
            .map_or(0, |s| u64::try_from(s.range(..key.nth).count()).unwrap_or(u64::MAX))
    }
    #[must_use]
    pub fn with_shared(
        mut self,
        incarnation: u64,
        op: FsOpKind,
        path: &str,
        nths: &[u64],
    ) -> Counts {
        self.shared.entry((incarnation, op, path.to_string())).or_default().extend(nths);
        self
    }
    #[must_use]
    pub fn with_recovery(mut self, incarnation: u64, op: FsOpKind, path: &str, n: u64) -> Counts {
        self.recovery.insert((incarnation, op, path.to_string()), n);
        self
    }
}
#[derive(Debug, Clone, Default)]
pub struct Timeline {
    completed: Vec<BTreeSet<usize>>,
    before: BTreeMap<u64, usize>,
    running: Vec<Option<u32>>,
}
impl Timeline {
    #[must_use]
    pub fn of(entries: &[Entry]) -> Timeline {
        let mut ordinal_of: BTreeMap<u64, usize> = BTreeMap::new();
        let mut done = BTreeSet::new();
        let mut t = Timeline::default();
        let mut invoked = 0usize;
        let mut running = None;
        for e in entries {
            match &e.event {
                HEvent::Launch { incarnation, .. } => running = Some(incarnation.0),
                HEvent::Invoke { phase: Phase::Drive, .. } => {
                    t.running.push(running);
                    t.completed.push(done.clone());
                    ordinal_of.insert(e.index, invoked);
                    invoked += 1;
                }
                HEvent::Complete { invoke, .. } | HEvent::Abandon { invoke, .. } => {
                    if let Some(&o) = ordinal_of.get(invoke) {
                        done.insert(o);
                    }
                }
                HEvent::Phase { phase: Phase::Heal } if t.completed.len() == invoked => {
                    t.running.push(running);
                    t.completed.push(done.clone());
                }
                HEvent::Fault { .. }
                | HEvent::PowerLoss { .. }
                | HEvent::Damage { .. }
                | HEvent::Kill { .. } => {
                    t.before.insert(e.index, invoked);
                }
                _ => {}
            }
        }
        if t.completed.len() == invoked {
            t.running.push(running);
            t.completed.push(done);
        }
        t
    }
    #[must_use]
    pub fn running_at(&self, k: usize) -> Option<u32> {
        self.running.get(k).or_else(|| self.running.last()).copied().flatten()
    }
    #[must_use]
    pub fn transactions(&self) -> usize {
        self.completed.len().saturating_sub(1)
    }
    #[must_use]
    pub fn completed_at(&self, k: usize) -> BTreeSet<usize> {
        self.completed.get(k).or_else(|| self.completed.last()).cloned().unwrap_or_default()
    }
}
fn step_points(plan: &Plan) -> Vec<usize> {
    let mut txns = 0;
    plan.steps
        .iter()
        .map(|s| {
            let at = txns;
            if matches!(s, Step::Txn { .. }) {
                txns += 1;
            }
            at
        })
        .collect()
}
fn step_incarnations(entries: &[Entry]) -> Vec<(Option<u32>, bool)> {
    #[derive(Deserialize)]
    struct Why {
        why: crate::composer::KillWhy,
    }
    let mut out: Vec<(Option<u32>, bool)> = Vec::new();
    let mut anchored = BTreeSet::new();
    let mut running: Option<u32> = None;
    let mut pending: Option<usize> = None;
    let mut lifecycle: Option<usize> = None;
    let mut phase = Phase::Setup;
    for e in entries {
        match &e.event {
            HEvent::Phase { phase: p } => phase = *p,
            HEvent::Launch { incarnation, .. } => running = Some(incarnation.0),
            HEvent::Invoke { phase: Phase::Drive, .. } => out.push((running, false)),
            HEvent::FaultOp { op, .. } if op.step == history::FaultStep::Invoke => {
                let why = op.detail.decode::<Why>().map(|d| d.why);
                if op.kind.0 == "kill" && why.is_ok_and(|w| w != crate::composer::KillWhy::Heal) {
                    pending = Some(out.len());
                    out.push((running, false));
                } else if matches!(op.kind.0.as_str(), "maintain" | "shutdown")
                    && op.detail.decode::<crate::runner::LifecycleDetail>().is_ok()
                {
                    lifecycle = Some(out.len());
                    out.push((running, op.kind.0 == "shutdown"));
                } else if phase == Phase::Drive && op.detail.decode::<faults::Act>().is_ok() {
                    out.push((running, false));
                }
            }
            HEvent::Kill { cause, anchor, incarnation, .. } => match cause {
                history::KillCause::Timer => {
                    if let Some(i) = pending.take() {
                        if anchor.is_some() {
                            anchored.insert(i);
                        } else if out[i].0 == Some(incarnation.0) {
                            out[i].1 = true;
                        }
                    }
                }
                history::KillCause::Maintain | history::KillCause::Shutdown => {
                    if let Some(i) = lifecycle.take()
                        && out[i].0 == Some(incarnation.0)
                    {
                        out[i].1 = true;
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    out.into_iter().enumerate().filter(|(i, _)| !anchored.contains(i)).map(|(_, x)| x).collect()
}
#[must_use]
pub fn list(entries: &[Entry]) -> (Plan, Vec<Fault>) {
    let plan = Plan::from_history(entries);
    let faults = faults_of(&plan, entries);
    (plan, faults)
}
fn faults_of(plan: &Plan, entries: &[Entry]) -> Vec<Fault> {
    let timeline = Timeline::of(entries);
    let points = step_points(plan);
    let incarnations = step_incarnations(entries);
    let mut out = Vec::new();
    let mut healed: BTreeSet<usize> = BTreeSet::new();
    for (i, s) in plan.steps.iter().enumerate() {
        let (package, label, nodes, heal) = match s {
            Step::Txn { .. } => continue,
            Step::Kill { .. } => {
                ("kill".to_string(), "a timer kill".to_string(), vec![NodeId(0)], None)
            }
            Step::Lifecycle { call, kill_ns, .. } => {
                let p = call.package().to_string();
                let label = match kill_ns {
                    Some(k) => format!("{p} ({call:?}), killed {k} ns into it"),
                    None => format!("{p} ({call:?})"),
                };
                (p, label, vec![NodeId(0)], None)
            }
            Step::Act { resolved, .. } => {
                let (p, heals) = act_package(&resolved.act);
                if heals && healed.contains(&i) {
                    continue;
                }
                let heal = (!heals)
                    .then(|| {
                        plan.steps.iter().enumerate().skip(i + 1).find_map(|(j, t)| match t {
                            Step::Act { resolved: r, .. }
                                if act_package(&r.act) == (p, true) && !healed.contains(&j) =>
                            {
                                Some(j)
                            }
                            _ => None,
                        })
                    })
                    .flatten();
                if let Some(j) = heal {
                    healed.insert(j);
                }
                let label = format!("{:?} over {:?}", resolved.act, resolved.scope);
                (p.to_string(), label, resolved.act.nodes().to_vec(), heal)
            }
        };
        let label = match heal {
            Some(j) => format!("{label}, healed after transaction {}", points[j]),
            None => label,
        };
        let (incarnation, ended) = incarnations.get(i).copied().unwrap_or((None, false));
        out.push(Fault {
            id: out.len(),
            kind: Kind::Step { index: i, heal },
            package,
            label: format!("{label}, after transaction {}", points[i]),
            at: points[i],
            incarnation,
            ends: if ended { incarnation } else { None },
            nodes,
        });
    }
    let record_at = |pick: &dyn Fn(&HEvent) -> bool, n: usize| -> usize {
        entries
            .iter()
            .filter(|e| pick(&e.event))
            .nth(n)
            .and_then(|e| timeline.before.get(&e.index).copied())
            .unwrap_or(0)
    };
    let disk_at: Vec<usize> = entries
        .iter()
        .filter(|e| match &e.event {
            HEvent::Fault { action, .. } => action.decode::<disk::policy::FaultRecord>().is_ok(),
            HEvent::Kill { cause: history::KillCause::Timer, anchor, .. } => anchor.is_some(),
            _ => false,
        })
        .map(|e| timeline.before.get(&e.index).copied().unwrap_or(0))
        .collect();
    for (i, (inc, key, action)) in plan.recorded.faults.iter().enumerate() {
        let at = disk_at.get(i).copied().unwrap_or(0);
        out.push(Fault {
            id: out.len(),
            kind: Kind::Disk { index: i },
            package: disk_package(*action).to_string(),
            label: format!(
                "{action:?} at {:?} {} #{} in incarnation {inc}",
                key.op, key.path, key.nth
            ),
            at,
            incarnation: u32::try_from(*inc).ok(),
            ends: if action.kills() { u32::try_from(*inc).ok() } else { None },
            nodes: vec![NodeId(0)],
        });
    }
    let crashes: Vec<(NodeId, Incarnation)> = plan.recorded.node_crashes.keys().copied().collect();
    for (n, (node, inc)) in crashes.iter().enumerate() {
        let embedded = plan.acts() == 0;
        if !embedded {
            break;
        }
        out.push(Fault {
            id: out.len(),
            kind: Kind::Power { node: *node, incarnation: inc.0 },
            package: "power".into(),
            label: format!("a power loss after incarnation {}'s kill", inc.0),
            at: record_at(&|e| matches!(e, HEvent::PowerLoss { .. }), n),
            incarnation: Some(inc.0),
            ends: None,
            nodes: vec![*node],
        });
    }
    for (i, d) in plan.recorded.damage.iter().enumerate() {
        if d.anchor.is_some() {
            continue;
        }
        out.push(Fault {
            id: out.len(),
            kind: Kind::Damage { index: i },
            package: "rot".into(),
            label: format!(
                "{:?} damage to {} at {}+{} after incarnation {}'s kill",
                d.how, d.path, d.offset, d.len, d.incarnation
            ),
            at: record_at(&|e| matches!(e, HEvent::Damage { .. }), i),
            incarnation: u32::try_from(d.incarnation).ok(),
            ends: None,
            nodes: vec![d.node],
        });
    }
    out
}
fn merged(mut plan: Plan, marks: Vec<bool>, ended: u64, counts: &Counts) -> (Plan, Vec<bool>) {
    let down = |i: u64| if i > ended { i - 1 } else { i };
    let place = |i: u64, k: &FaultKey| -> Option<(u64, FaultKey)> {
        let mut k = k.clone();
        if i == ended + 1 {
            let recovery = counts.recovery(i, k.op, &k.path);
            k.nth = k.nth.checked_sub(recovery)? + counts.get(ended, k.op, &k.path);
        }
        Some((down(i), k))
    };
    let (faults, marks): (Vec<_>, Vec<bool>) = plan
        .recorded
        .faults
        .into_iter()
        .zip(marks)
        .filter_map(|((i, k, a), m)| {
            let shifted = i == ended + 1;
            let (i, k) = place(i, &k)?;
            Some(((i, k, a), m || shifted))
        })
        .unzip();
    plan.recorded.faults = faults;
    plan.recorded.scores = plan
        .recorded
        .scores
        .into_iter()
        .filter_map(|((i, k), s)| Some((place(i, &k)?, s)))
        .collect();
    let e = u32::try_from(ended).unwrap_or(u32::MAX);
    plan.recorded.crashes = plan
        .recorded
        .crashes
        .into_iter()
        .filter(|(i, _)| i.0 != e)
        .map(|(i, c)| (Incarnation(if i.0 > e { i.0 - 1 } else { i.0 }), c))
        .collect();
    plan.recorded.node_crashes = plan
        .recorded
        .node_crashes
        .into_iter()
        .filter(|((_, i), _)| i.0 != e)
        .map(|((n, i), c)| ((n, Incarnation(if i.0 > e { i.0 - 1 } else { i.0 })), c))
        .collect();
    plan.recorded.damage = plan
        .recorded
        .damage
        .into_iter()
        .filter(|d| d.anchor.is_some() || d.incarnation != ended)
        .filter_map(|mut d| {
            if let Some(k) = &d.anchor {
                d.anchor = Some(place(d.incarnation, k)?.1);
            }
            d.incarnation = down(d.incarnation);
            Some(d)
        })
        .collect();
    plan.builds = plan
        .builds
        .into_iter()
        .filter(|(i, _)| u64::from(*i) != ended + 1)
        .map(|(i, b)| (if u64::from(i) > ended { i - 1 } else { i }, b))
        .collect();
    plan.incarnations = plan.incarnations.saturating_sub(1);
    (plan, marks)
}
#[must_use]
pub fn without(plan: &Plan, f: &Fault, counts: &Counts) -> Plan {
    removing(plan, std::iter::once(f), counts)
}
#[must_use]
pub fn keeping(plan: &Plan, faults: &[Fault], keep: &BTreeSet<usize>, counts: &Counts) -> Plan {
    removing(plan, faults.iter().filter(|f| !keep.contains(&f.id)), counts)
}
#[must_use]
pub fn removing<'a>(
    plan: &Plan,
    gone: impl IntoIterator<Item = &'a Fault>,
    counts: &Counts,
) -> Plan {
    removing_placed(plan, gone, counts).0
}
#[must_use]
pub fn removing_placed<'a>(
    plan: &Plan,
    gone: impl IntoIterator<Item = &'a Fault>,
    counts: &Counts,
) -> (Plan, Vec<(u64, FaultKey)>) {
    let mut steps: BTreeSet<usize> = BTreeSet::new();
    let mut disk: BTreeSet<usize> = BTreeSet::new();
    let mut damage: BTreeSet<usize> = BTreeSet::new();
    let mut power: BTreeSet<(NodeId, u32)> = BTreeSet::new();
    let mut ended: BTreeSet<u64> = BTreeSet::new();
    let embedded = plan.acts() == 0;
    for f in gone {
        match &f.kind {
            Kind::Step { index, heal } => {
                steps.extend(std::iter::once(*index).chain(*heal));
            }
            Kind::Disk { index } => {
                disk.insert(*index);
            }
            Kind::Power { node, incarnation } => {
                power.insert((*node, *incarnation));
            }
            Kind::Damage { index } => {
                damage.insert(*index);
            }
        }
        if embedded && let Some(e) = f.ends {
            ended.insert(u64::from(e));
        }
    }
    let mut p = plan.clone();
    p.steps = plan
        .steps
        .iter()
        .enumerate()
        .filter(|(i, _)| !steps.contains(i))
        .map(|(_, s)| s.clone())
        .collect();
    let removed: BTreeSet<(u64, types::FaultKey)> = disk
        .iter()
        .filter_map(|&i| plan.recorded.faults.get(i))
        .map(|(inc, key, _)| (*inc, key.clone()))
        .collect();
    p.recorded.faults = plan
        .recorded
        .faults
        .iter()
        .enumerate()
        .filter(|(i, _)| !disk.contains(i))
        .map(|(_, f)| f.clone())
        .collect();
    for k in &removed {
        p.recorded.scores.remove(k);
    }
    p.recorded.damage = plan
        .recorded
        .damage
        .iter()
        .enumerate()
        .filter(|(i, d)| {
            !damage.contains(i)
                && !d.anchor.as_ref().is_some_and(|k| removed.contains(&(d.incarnation, k.clone())))
        })
        .map(|(_, d)| d.clone())
        .collect();
    for (node, inc) in &power {
        p.recorded.node_crashes.remove(&(*node, Incarnation(*inc)));
        p.recorded.crashes.remove(&Incarnation(*inc));
    }
    let marks = vec![false; p.recorded.faults.len()];
    let (p, marks) = ended.iter().rev().fold((p, marks), |(p, m), &e| merged(p, m, e, counts));
    let placed = p
        .recorded
        .faults
        .iter()
        .zip(marks)
        .filter(|(_, m)| *m)
        .map(|((i, k, _), _)| (*i, k.clone()))
        .collect();
    (p, placed)
}
#[must_use]
pub fn shifted_without_txns(
    plan: &Plan,
    gone: &BTreeSet<usize>,
    counts: &Counts,
) -> (Plan, Counts, BTreeSet<usize>) {
    let made = counts.made_by(gone);
    if made.is_empty() {
        return (plan.clone(), counts.clone(), BTreeSet::new());
    }
    let place = |inc: u64, k: &FaultKey| -> Option<FaultKey> {
        let Some(ops) = made.get(&(inc, k.op, k.path.clone())) else { return Some(k.clone()) };
        if ops.contains(&k.nth) {
            return None;
        }
        let below = u64::try_from(ops.range(..k.nth).count()).unwrap_or(u64::MAX);
        Some(FaultKey { nth: k.nth - below, ..k.clone() })
    };
    let place_or_nowhere =
        |inc: u64, k: &FaultKey| -> FaultKey { place(inc, k).unwrap_or_else(|| nowhere(k)) };
    let mut p = plan.clone();
    let mut dropped = BTreeSet::new();
    for (i, (inc, k, _)) in p.recorded.faults.iter_mut().enumerate() {
        if place(*inc, k).is_none() {
            dropped.insert(i);
        }
        *k = place_or_nowhere(*inc, k);
    }
    p.recorded.scores = plan
        .recorded
        .scores
        .iter()
        .map(|((i, k), s)| ((*i, place_or_nowhere(*i, k)), *s))
        .collect();
    for d in &mut p.recorded.damage {
        if let Some(k) = &d.anchor {
            d.anchor = Some(place_or_nowhere(d.incarnation, k));
        }
    }
    let mut c = counts.clone();
    for ((inc, op, path), ops) in &made {
        let n = c.get(*inc, *op, path);
        c.all.insert((*inc, *op, path.clone()), n.saturating_sub(ops.len() as u64));
    }
    (p, c, dropped)
}
#[must_use]
pub fn nowhere(k: &FaultKey) -> FaultKey {
    FaultKey { nth: u64::MAX - k.nth, ..k.clone() }
}
#[must_use]
pub fn keeping_placed(
    plan: &Plan,
    faults: &[Fault],
    keep: &BTreeSet<usize>,
    counts: &Counts,
) -> (Plan, Vec<(u64, FaultKey)>) {
    removing_placed(plan, faults.iter().filter(|f| !keep.contains(&f.id)), counts)
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    Point(usize),
    Nth(u64),
}
#[must_use]
pub fn destinations(
    f: &Fault,
    plan: &Plan,
    timeline: &Timeline,
    counts: &Counts,
) -> Vec<Destination> {
    match f.kind {
        Kind::Step { .. } => {
            let screen = acts_admitted(plan);
            (0..=timeline.transactions())
                .filter(|&k| f.incarnation.is_none() || timeline.running_at(k) == f.incarnation)
                .filter(|&k| k != f.at)
                .filter(|&k| {
                    !screen || moved(plan, f, k, timeline).is_some_and(|p| acts_admitted(&p))
                })
                .map(Destination::Point)
                .collect()
        }
        Kind::Disk { index } => {
            let Some((inc, key, _)) = plan.recorded.faults.get(index) else { return Vec::new() };
            let reached = counts.get(*inc, key.op, &key.path);
            (0..reached)
                .filter(|&x| x != key.nth)
                .filter(|&x| replaced(plan, *inc, key, x, counts).is_some())
                .map(Destination::Nth)
                .collect()
        }
        Kind::Power { .. } | Kind::Damage { .. } => Vec::new(),
    }
}
#[must_use]
pub fn acts_admitted(plan: &Plan) -> bool {
    let acts: Vec<&faults::Act> = plan
        .steps
        .iter()
        .filter_map(|s| match s {
            Step::Act { resolved, .. } => Some(&resolved.act),
            _ => None,
        })
        .collect();
    let nodes: BTreeSet<NodeId> = acts.iter().flat_map(|a| a.nodes().iter().copied()).collect();
    let m = faults::Members {
        nodes: nodes.iter().copied().collect(),
        clocked: nodes,
        ..faults::Members::default()
    };
    let mut in_force = faults::InForce::default();
    for a in acts {
        if faults::admitted(a, &m, &in_force).is_err() {
            return false;
        }
        in_force.applied(a);
        if matches!(
            a,
            faults::Act::Kill { .. } | faults::Act::PowerLoss { .. } | faults::Act::Replace { .. }
        ) {
            for n in a.nodes() {
                in_force.ready(*n);
            }
        }
    }
    true
}
fn replaced(
    plan: &Plan,
    inc: u64,
    key: &FaultKey,
    nth: u64,
    counts: &Counts,
) -> Option<Vec<(usize, u64)>> {
    let mut out = Vec::new();
    for (i, d) in plan.recorded.damage.iter().enumerate() {
        if d.read.is_none() || d.incarnation != inc || d.anchor.as_ref() != Some(key) {
            continue;
        }
        if key.op != FsOpKind::Read {
            return None;
        }
        let from = counts.read(inc, &key.path, key.nth)?;
        let to = counts.read(inc, &key.path, nth)?;
        let rel = d.offset.checked_sub(from.start)?;
        let at = to.start + rel;
        if at + d.len > to.end {
            return None;
        }
        out.push((i, at));
    }
    Some(out)
}
#[must_use]
pub fn read_places(f: &Fault, plan: &Plan, counts: &Counts, sector: u64) -> Vec<u64> {
    let Kind::Disk { index } = f.kind else { return Vec::new() };
    let Some((inc, key, Action::Corrupt(_))) = plan.recorded.faults.get(index) else {
        return Vec::new();
    };
    let Some(read) = counts.read(*inc, &key.path, key.nth) else { return Vec::new() };
    let mut ds =
        plan.recorded.damage.iter().filter(|d| {
            d.read.is_some() && d.incarnation == *inc && d.anchor.as_ref() == Some(key)
        });
    let (Some(d), None) = (ds.next(), ds.next()) else { return Vec::new() };
    if d.len != 1 || sector == 0 {
        return Vec::new();
    }
    let start = d.offset / sector * sector;
    (start.max(read.start)..(start + sector).min(read.end)).filter(|&o| o != d.offset).collect()
}
#[must_use]
pub fn read_moved(plan: &Plan, f: &Fault, offset: u64) -> Option<Plan> {
    let Kind::Disk { index } = f.kind else { return None };
    let (inc, key, _) = plan.recorded.faults.get(index)?;
    let mut p = plan.clone();
    let mut ds =
        p.recorded.damage.iter_mut().filter(|d| {
            d.read.is_some() && d.incarnation == *inc && d.anchor.as_ref() == Some(key)
        });
    let (Some(d), None) = (ds.next(), ds.next()) else { return None };
    d.offset = offset;
    Some(p)
}
#[must_use]
pub fn moved_to(
    plan: &Plan,
    f: &Fault,
    to: Destination,
    timeline: &Timeline,
    counts: &Counts,
) -> Option<Plan> {
    match to {
        Destination::Point(k) => moved(plan, f, k, timeline),
        Destination::Nth(n) => moved_disk(plan, f, n, counts),
    }
}
#[must_use]
pub fn moved(plan: &Plan, f: &Fault, to: usize, timeline: &Timeline) -> Option<Plan> {
    let Kind::Step { index, heal } = f.kind else { return None };
    let n = timeline.transactions();
    if to > n {
        return None;
    }
    let points = step_points(plan);
    let shift = |at: usize| -> usize {
        let delta = to as i64 - points[index] as i64;
        (at as i64 + delta).clamp(0, n as i64) as usize
    };
    let mut moving: Vec<(usize, Step)> = std::iter::once(index)
        .chain(heal)
        .map(|i| (shift(points[i]), plan.steps[i].clone()))
        .collect();
    let rest: Vec<Step> = plan
        .steps
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != index && Some(*i) != heal)
        .map(|(_, s)| s.clone())
        .collect();
    for (at, s) in &mut moving {
        let after = timeline.completed_at(*at);
        match s {
            Step::Kill { after: a, .. }
            | Step::Lifecycle { after: a, .. }
            | Step::Act { after: a, .. } => {
                *a = after;
            }
            Step::Txn { .. } => {}
        }
    }
    let mut steps = Vec::with_capacity(plan.steps.len());
    let mut txns = 0usize;
    let mut moving = moving.into_iter().peekable();
    for s in rest {
        if matches!(s, Step::Txn { .. }) {
            while let Some((_, m)) = moving.next_if(|(at, _)| *at <= txns) {
                steps.push(m);
            }
            txns += 1;
        }
        steps.push(s);
    }
    steps.extend(moving.map(|(_, m)| m));
    Some(Plan { steps, ..plan.clone() })
}
#[must_use]
pub fn moved_disk(plan: &Plan, f: &Fault, nth: u64, counts: &Counts) -> Option<Plan> {
    let Kind::Disk { index } = f.kind else { return None };
    let mut p = plan.clone();
    let (inc, key, a) = plan.recorded.faults[index].clone();
    for (i, at) in replaced(plan, inc, &key, nth, counts)? {
        p.recorded.damage[i].offset = at;
    }
    let mut to = key.clone();
    to.nth = nth;
    p.recorded.faults[index] = (inc, to.clone(), a);
    if let Some(s) = p.recorded.scores.remove(&(inc, key.clone())) {
        p.recorded.scores.insert((inc, to.clone()), s);
    }
    for d in &mut p.recorded.damage {
        if d.incarnation == inc && d.anchor.as_ref() == Some(&key) {
            d.anchor = Some(to.clone());
        }
    }
    Some(p)
}
#[must_use]
pub fn with_kill(
    plan: &Plan,
    faults: &[Fault],
    at: usize,
    timeline: &Timeline,
) -> (Plan, Vec<usize>) {
    let mut steps = Vec::with_capacity(plan.steps.len() + 1);
    let mut txns = 0usize;
    let mut placed = false;
    let kill = Step::Kill { after: timeline.completed_at(at), serving: [NodeId(0)].into() };
    for s in &plan.steps {
        if !placed && matches!(s, Step::Txn { .. }) && txns == at {
            steps.push(kill.clone());
            placed = true;
        }
        if matches!(s, Step::Txn { .. }) {
            txns += 1;
        }
        steps.push(s.clone());
    }
    if !placed {
        steps.push(kill);
    }
    let killed = u64::from(timeline.running_at(at).unwrap_or(0));
    let late: BTreeMap<usize, usize> = faults
        .iter()
        .filter_map(|f| match f.kind {
            Kind::Disk { index } if f.at >= at => Some((index, f.id)),
            _ => None,
        })
        .filter(|(index, _)| plan.recorded.faults.get(*index).is_some_and(|(i, _, _)| *i == killed))
        .collect();
    let gone: BTreeSet<(u64, FaultKey)> = late
        .keys()
        .filter_map(|&i| plan.recorded.faults.get(i))
        .map(|(i, k, _)| (*i, k.clone()))
        .collect();
    let up = |i: u64| if i > killed { i + 1 } else { i };
    let end_up = |i: u64| if i >= killed { i + 1 } else { i };
    let inc = |i: Incarnation, f: &dyn Fn(u64) -> u64| {
        Incarnation(u32::try_from(f(u64::from(i.0))).unwrap_or(u32::MAX))
    };
    let mut p = Plan { steps, ..plan.clone() };
    p.recorded.faults = plan
        .recorded
        .faults
        .iter()
        .enumerate()
        .filter(|(i, _)| !late.contains_key(i))
        .map(|(_, (i, k, a))| (up(*i), k.clone(), *a))
        .collect();
    p.recorded.scores = plan
        .recorded
        .scores
        .iter()
        .filter(|(k, _)| !gone.contains(k))
        .map(|((i, k), s)| ((up(*i), k.clone()), *s))
        .collect();
    p.recorded.crashes =
        plan.recorded.crashes.iter().map(|(i, c)| (inc(*i, &end_up), c.clone())).collect();
    p.recorded.node_crashes = plan
        .recorded
        .node_crashes
        .iter()
        .map(|((n, i), c)| ((*n, inc(*i, &end_up)), c.clone()))
        .collect();
    p.recorded.damage = plan
        .recorded
        .damage
        .iter()
        .filter(|d| !d.anchor.as_ref().is_some_and(|k| gone.contains(&(d.incarnation, k.clone()))))
        .cloned()
        .map(|mut d| {
            d.incarnation =
                if d.anchor.is_some() { up(d.incarnation) } else { end_up(d.incarnation) };
            d
        })
        .collect();
    p.builds = plan
        .builds
        .iter()
        .map(|(i, b)| (if u64::from(*i) > killed { i + 1 } else { *i }, *b))
        .collect();
    p.incarnations += 1;
    (p, late.into_values().collect())
}
