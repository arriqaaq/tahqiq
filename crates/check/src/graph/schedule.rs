use history::certificate::{
    ConformanceWitness, InfoChoice, OpRef, OrderRequirements, Schedule, SnapStep, ViewWitness,
};
use history::{Entry, Event, Key, KeyRange, Mop, VersionRef};
use std::collections::{BTreeMap, BTreeSet};
use types::ProcessId;
type Id = (types::TxnId, u32);
struct Ops<'a> {
    mops: BTreeMap<u64, &'a [Mop]>,
    process: BTreeMap<u64, ProcessId>,
    completed_ok: BTreeMap<u64, u64>,
}
impl<'a> Ops<'a> {
    fn of(entries: &'a [Entry]) -> Ops<'a> {
        let mut mops: BTreeMap<u64, (u8, &[Mop])> = BTreeMap::new();
        let mut process = BTreeMap::new();
        let mut completed_ok = BTreeMap::new();
        for e in entries {
            let (invoke, m, rank) = match &e.event {
                Event::Invoke { process: p, .. } => {
                    process.insert(e.index, *p);
                    continue;
                }
                Event::Complete { invoke, completion, observed } => {
                    if completion.outcome == history::Outcome::Ok {
                        completed_ok.insert(*invoke, e.index);
                    }
                    (*invoke, &observed.mops[..], 2)
                }
                Event::Late { invoke, observed, .. } => (*invoke, &observed.mops[..], 1),
                Event::Abandon { invoke, recorded, .. } => (*invoke, &recorded[..], 0),
                _ => continue,
            };
            if mops.get(&invoke).is_none_or(|(r, _)| rank >= *r) {
                mops.insert(invoke, (rank, m));
            }
        }
        Ops { mops: mops.into_iter().map(|(k, (_, m))| (k, m)).collect(), process, completed_ok }
    }
    fn mops(&self, o: OpRef) -> &'a [Mop] {
        self.mops.get(&o.0).copied().unwrap_or(&[])
    }
}
fn id(v: &VersionRef) -> Id {
    (v.writer, v.seq)
}
type Writes = Vec<(Key, Option<Id>)>;
#[derive(Default)]
struct Versions {
    keys: BTreeMap<Key, Vec<(usize, Option<Id>)>>,
}
impl Versions {
    const NOW: usize = usize::MAX;
    fn at(&self, key: &Key, before: usize) -> Option<Id> {
        let h = self.keys.get(key)?;
        let n = h.partition_point(|(s, _)| *s < before);
        n.checked_sub(1).and_then(|i| h[i].1)
    }
    fn present<'s>(
        &'s self,
        range: &'s KeyRange,
        before: usize,
    ) -> impl Iterator<Item = (&'s Key, Id)> + 's {
        self.keys
            .keys()
            .filter(|k| range.contains(k))
            .filter_map(move |k| self.at(k, before).map(|v| (k, v)))
    }
    fn install(&mut self, step: usize, writes: &Writes) {
        for (k, v) in writes {
            self.keys.entry(k.clone()).or_default().push((step, *v));
        }
    }
    fn undo(&mut self, writes: &Writes) {
        for (k, _) in writes.iter().rev() {
            if let Some(h) = self.keys.get_mut(k) {
                h.pop();
                if h.is_empty() {
                    self.keys.remove(k);
                }
            }
        }
    }
}
fn replay(mops: &[Mop], v: &Versions, before: usize, scans: bool) -> Option<Writes> {
    let mut own: BTreeMap<Key, Option<Id>> = BTreeMap::new();
    let mut writes = Vec::new();
    let now = |own: &BTreeMap<Key, Option<Id>>, k: &Key| match own.get(k) {
        Some(x) => *x,
        None => v.at(k, before),
    };
    for m in mops {
        match m {
            Mop::Read { key, version, .. } => {
                if now(&own, key) != version.as_ref().map(id) {
                    return None;
                }
            }
            Mop::Write { key, version } => {
                own.insert(key.clone(), Some(id(version)));
                writes.push((key.clone(), Some(id(version))));
            }
            Mop::Delete { key } => {
                own.insert(key.clone(), None);
                writes.push((key.clone(), None));
            }
            Mop::Cas { key, expected, version, applied } => {
                if (now(&own, key) == expected.as_ref().map(id)) != *applied {
                    return None;
                }
                if *applied {
                    own.insert(key.clone(), Some(id(version)));
                    writes.push((key.clone(), Some(id(version))));
                }
            }
            Mop::DeleteRange { range } => {
                let keys: BTreeSet<Key> = v
                    .present(range, before)
                    .map(|(k, _)| k)
                    .chain(own.keys().filter(|k| range.contains(k)))
                    .cloned()
                    .collect();
                for k in keys {
                    writes.push((k.clone(), None));
                    own.insert(k, None);
                }
            }
            Mop::Scan { range, limit, reverse, rows } if scans => {
                let mut all: BTreeMap<&Key, Id> = v.present(range, before).collect();
                for (k, x) in &own {
                    if range.contains(k) {
                        match x {
                            Some(x) => {
                                all.insert(k, *x);
                            }
                            None => {
                                all.remove(k);
                            }
                        }
                    }
                }
                let mut want: Vec<(&Key, Id)> = all.into_iter().collect();
                if *reverse {
                    want.reverse();
                }
                if let Some(l) = limit {
                    want.truncate(*l as usize);
                }
                let got: Vec<(&Key, Id)> = rows.iter().map(|(k, x)| (k, id(x))).collect();
                if got != want {
                    return None;
                }
            }
            Mop::Scan { .. } | Mop::Stamp { .. } | Mop::Count { .. } => {}
        }
    }
    Some(writes)
}
fn keys_of(writes: &Writes) -> BTreeSet<Key> {
    writes.iter().map(|(k, _)| k.clone()).collect()
}
#[derive(Debug, Clone)]
struct Required {
    prev: Vec<Option<usize>>,
    next: Vec<Option<usize>>,
    rank: Vec<Option<usize>>,
    needs: Vec<usize>,
    by_needs: Vec<(usize, usize)>,
}
impl Required {
    fn new(
        ops: &Ops<'_>,
        members: &[OpRef],
        info: &[(OpRef, InfoChoice)],
        r: OrderRequirements,
    ) -> Required {
        let n = members.len();
        let ret = |o: OpRef| -> Option<u64> {
            ops.completed_ok.get(&o.0).copied().or_else(|| {
                info.iter().find(|(x, _)| *x == o).and_then(|(_, c)| match c {
                    InfoChoice::Committed { returned } => {
                        returned.as_ref().map(history::certificate::Return::index)
                    }
                    InfoChoice::Aborted => None,
                })
            })
        };
        let (mut prev, mut next) = (vec![None; n], vec![None; n]);
        if r.process {
            let mut by_process: BTreeMap<Option<ProcessId>, Vec<(u64, usize)>> = BTreeMap::new();
            for (i, o) in members.iter().enumerate() {
                by_process.entry(ops.process.get(&o.0).copied()).or_default().push((o.0, i));
            }
            for chain in by_process.values_mut() {
                chain.sort_unstable();
                for w in chain.windows(2) {
                    prev[w[1].1] = Some(w[0].1);
                    next[w[0].1] = Some(w[1].1);
                }
            }
        }
        let mut rank = vec![None; n];
        let mut needs = vec![0; n];
        if r.realtime {
            let mut returns: Vec<(u64, usize)> =
                members.iter().enumerate().filter_map(|(i, o)| ret(*o).map(|r| (r, i))).collect();
            returns.sort_unstable();
            for (k, &(_, i)) in returns.iter().enumerate() {
                rank[i] = Some(k);
            }
            for (i, o) in members.iter().enumerate() {
                needs[i] = returns.partition_point(|&(r, _)| r < o.0);
            }
        }
        let mut by_needs: Vec<(usize, usize)> = needs.iter().copied().zip(0..n).collect();
        by_needs.sort_unstable();
        Required { prev, next, rank, needs, by_needs }
    }
}
#[derive(Debug, Clone)]
struct Frontier {
    req: Required,
    done: Vec<bool>,
    pending: BTreeSet<usize>,
    ready: BTreeSet<usize>,
}
impl Frontier {
    fn new(req: Required) -> Frontier {
        let n = req.prev.len();
        let pending = req.rank.iter().flatten().copied().collect();
        let mut f = Frontier { req, done: vec![false; n], pending, ready: BTreeSet::new() };
        f.ready = (0..n).filter(|&i| f.met(i)).collect();
        f
    }
    fn floor(&self) -> usize {
        self.pending.first().copied().unwrap_or(usize::MAX)
    }
    fn met(&self, i: usize) -> bool {
        self.req.prev[i].is_none_or(|p| self.done[p]) && self.req.needs[i] <= self.floor()
    }
    fn needing(&self, lo: usize, hi: usize) -> Vec<usize> {
        let b = &self.req.by_needs;
        let from = b.partition_point(|&(nd, _)| nd <= lo);
        let to = b.partition_point(|&(nd, _)| nd <= hi);
        b[from..to].iter().map(|&(_, i)| i).collect()
    }
    fn finish(&mut self, i: usize) {
        let old = self.floor();
        self.done[i] = true;
        self.ready.remove(&i);
        if let Some(r) = self.req.rank[i] {
            self.pending.remove(&r);
        }
        let new = self.floor();
        if let Some(n) = self.req.next[i]
            && !self.done[n]
            && self.met(n)
        {
            self.ready.insert(n);
        }
        if new > old {
            for j in self.needing(old, new) {
                if !self.done[j] && self.met(j) {
                    self.ready.insert(j);
                }
            }
        }
    }
    fn unfinish(&mut self, i: usize) {
        let old = self.floor();
        if let Some(r) = self.req.rank[i] {
            self.pending.insert(r);
        }
        self.done[i] = false;
        let new = self.floor();
        if new < old {
            for j in self.needing(new, old) {
                self.ready.remove(&j);
            }
        }
        if let Some(n) = self.req.next[i] {
            self.ready.remove(&n);
        }
        self.ready.insert(i);
    }
    fn ready_from(&self, from: usize) -> Option<usize> {
        self.ready.range(from..).next().copied()
    }
}
trait Moves {
    type Move;
    fn done(&self) -> bool;
    fn candidate(&self, from: usize) -> Option<usize>;
    fn try_move(&self, i: usize) -> Option<Self::Move>;
    fn apply(&mut self, m: &Self::Move);
    fn undo(&mut self, m: &Self::Move);
}
fn search<M: Moves>(moves: &mut M, budget: &mut usize) -> bool {
    let mut next = vec![0usize];
    let mut made: Vec<M::Move> = Vec::new();
    while !moves.done() {
        let Some(&from) = next.last() else { return false };
        let mut at = from;
        let mut chosen = None;
        while let Some(i) = moves.candidate(at) {
            if *budget == 0 {
                return false;
            }
            *budget -= 1;
            if let Some(m) = moves.try_move(i) {
                chosen = Some((i, m));
                break;
            }
            at = i + 1;
        }
        match chosen {
            Some((i, m)) => {
                if let Some(n) = next.last_mut() {
                    *n = i + 1;
                }
                moves.apply(&m);
                made.push(m);
                next.push(0);
            }
            None => {
                next.pop();
                let Some(m) = made.pop() else { return false };
                moves.undo(&m);
            }
        }
    }
    true
}
fn serial(
    ops: &Ops<'_>,
    req: &Required,
    scans: bool,
    members: &[OpRef],
    budget: &mut usize,
) -> Option<Vec<OpRef>> {
    let mut m = Serial::new(ops, req.clone(), scans, members);
    search(&mut m, budget).then_some(m.out)
}
struct Serial<'s, 'a> {
    ops: &'s Ops<'a>,
    members: &'s [OpRef],
    scans: bool,
    frontier: Frontier,
    state: Versions,
    out: Vec<OpRef>,
}
impl<'s, 'a> Serial<'s, 'a> {
    fn new(ops: &'s Ops<'a>, req: Required, scans: bool, members: &'s [OpRef]) -> Self {
        Serial {
            ops,
            members,
            scans,
            frontier: Frontier::new(req),
            state: Versions::default(),
            out: Vec::new(),
        }
    }
}
impl Moves for Serial<'_, '_> {
    type Move = (usize, Writes);
    fn done(&self) -> bool {
        self.out.len() == self.members.len()
    }
    fn candidate(&self, from: usize) -> Option<usize> {
        self.frontier.ready_from(from)
    }
    fn try_move(&self, i: usize) -> Option<Self::Move> {
        replay(self.ops.mops(self.members[i]), &self.state, Versions::NOW, self.scans)
            .map(|w| (i, w))
    }
    fn apply(&mut self, (i, w): &Self::Move) {
        self.state.install(self.out.len(), w);
        self.frontier.finish(*i);
        self.out.push(self.members[*i]);
    }
    fn undo(&mut self, (i, w): &Self::Move) {
        self.state.undo(w);
        self.frontier.unfinish(*i);
        self.out.pop();
    }
}
#[derive(Debug, Default)]
struct Commits {
    by_key: BTreeMap<Key, Vec<usize>>,
}
impl Commits {
    fn overwritten(&self, began: usize, keys: &BTreeSet<Key>) -> bool {
        keys.iter().any(|k| self.by_key.get(k).and_then(|s| s.last()).is_some_and(|&at| at > began))
    }
    fn push(&mut self, at: usize, keys: &BTreeSet<Key>) {
        for k in keys {
            self.by_key.entry(k.clone()).or_default().push(at);
        }
    }
    fn pop(&mut self, keys: &BTreeSet<Key>) {
        for k in keys {
            if let Some(s) = self.by_key.get_mut(k) {
                s.pop();
                if s.is_empty() {
                    self.by_key.remove(k);
                }
            }
        }
    }
}
struct Snapshot<'s, 'a> {
    ops: &'s Ops<'a>,
    members: &'s [OpRef],
    scans: bool,
    frontier: Frontier,
    state: Versions,
    begun: BTreeMap<usize, usize>,
    committed: usize,
    commits: Commits,
    steps: Vec<SnapStep>,
}
enum SnapMove {
    Begin(usize),
    Commit { i: usize, began: usize, writes: Writes, keys: BTreeSet<Key> },
}
impl<'s, 'a> Snapshot<'s, 'a> {
    fn new(ops: &'s Ops<'a>, req: Required, scans: bool, members: &'s [OpRef]) -> Self {
        Snapshot {
            ops,
            members,
            scans,
            frontier: Frontier::new(req),
            state: Versions::default(),
            begun: BTreeMap::new(),
            committed: 0,
            commits: Commits::default(),
            steps: Vec::new(),
        }
    }
}
impl Moves for Snapshot<'_, '_> {
    type Move = SnapMove;
    fn done(&self) -> bool {
        self.committed == self.members.len()
    }
    fn candidate(&self, from: usize) -> Option<usize> {
        let begin = self.frontier.ready_from(from);
        let commit = self.begun.range(from..).next().map(|(&i, _)| i);
        match (begin, commit) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
    fn try_move(&self, i: usize) -> Option<SnapMove> {
        let Some(&began) = self.begun.get(&i) else { return Some(SnapMove::Begin(i)) };
        let writes = replay(self.ops.mops(self.members[i]), &self.state, began, self.scans)?;
        let keys = keys_of(&writes);
        (!self.commits.overwritten(began, &keys)).then_some(SnapMove::Commit {
            i,
            began,
            writes,
            keys,
        })
    }
    fn apply(&mut self, m: &SnapMove) {
        let at = self.steps.len();
        match m {
            SnapMove::Begin(i) => {
                self.begun.insert(*i, at);
                self.frontier.ready.remove(i);
                self.steps.push(SnapStep::Begin(self.members[*i]));
            }
            SnapMove::Commit { i, writes, keys, .. } => {
                self.state.install(at, writes);
                self.begun.remove(i);
                self.frontier.ready.insert(*i);
                self.frontier.finish(*i);
                self.committed += 1;
                self.commits.push(at, keys);
                self.steps.push(SnapStep::Commit(self.members[*i]));
            }
        }
    }
    fn undo(&mut self, m: &SnapMove) {
        self.steps.pop();
        match m {
            SnapMove::Begin(i) => {
                self.begun.remove(i);
                self.frontier.ready.insert(*i);
            }
            SnapMove::Commit { i, began, writes, keys } => {
                self.state.undo(writes);
                self.commits.pop(keys);
                self.committed -= 1;
                self.frontier.unfinish(*i);
                self.frontier.ready.remove(i);
                self.begun.insert(*i, *began);
            }
        }
    }
}
fn replays(ops: &Ops<'_>, w: &ViewWitness, scans: bool) -> bool {
    let mut state = Versions::default();
    match &w.schedule {
        Schedule::Serial { order } => order.iter().enumerate().all(|(i, o)| {
            match replay(ops.mops(*o), &state, Versions::NOW, scans) {
                Some(writes) => {
                    state.install(i, &writes);
                    true
                }
                None => false,
            }
        }),
        Schedule::Snapshot { steps } => {
            let mut begun: BTreeMap<OpRef, usize> = BTreeMap::new();
            let mut commits = Commits::default();
            for (i, s) in steps.iter().enumerate() {
                match s {
                    SnapStep::Begin(o) => {
                        begun.insert(*o, i);
                    }
                    SnapStep::Commit(o) => {
                        let Some(began) = begun.remove(o) else { return false };
                        let Some(w) = replay(ops.mops(*o), &state, began, scans) else {
                            return false;
                        };
                        let keys = keys_of(&w);
                        if commits.overwritten(began, &keys) {
                            return false;
                        }
                        state.install(i, &w);
                        commits.push(i, &keys);
                    }
                }
            }
            true
        }
        Schedule::Dependency { .. } => true,
    }
}
pub fn repair(entries: &[Entry], w: &mut ConformanceWitness) -> Result<(), String> {
    let ops = Ops::of(entries);
    let scans = w.scope.scans;
    for v in &mut w.views {
        if replays(&ops, v, scans) {
            continue;
        }
        let members: Vec<OpRef> = match &v.schedule {
            Schedule::Serial { order } => order.clone(),
            Schedule::Snapshot { steps } => steps
                .iter()
                .filter_map(|s| match s {
                    SnapStep::Commit(o) => Some(*o),
                    SnapStep::Begin(_) => None,
                })
                .collect(),
            Schedule::Dependency { .. } => continue,
        };
        let req = Required::new(&ops, &members, &v.info, v.require);
        let mut budget = 2_000 * members.len().max(1);
        let found = match &v.schedule {
            Schedule::Serial { .. } => serial(&ops, &req, scans, &members, &mut budget)
                .map(|order| Schedule::Serial { order }),
            Schedule::Snapshot { .. } => serial(&ops, &req, scans, &members, &mut budget)
                .map(|order| Schedule::Snapshot {
                    steps: order
                        .iter()
                        .flat_map(|&o| [SnapStep::Begin(o), SnapStep::Commit(o)])
                        .collect(),
                })
                .or_else(|| {
                    let mut m = Snapshot::new(&ops, req.clone(), scans, &members);
                    search(&mut m, &mut budget).then_some(Schedule::Snapshot { steps: m.steps })
                }),
            Schedule::Dependency { .. } => None,
        };
        match found {
            Some(s) => v.schedule = s,
            None => {
                return Err(format!(
                    "era {}: no schedule replays within the search budget",
                    v.view.era
                ));
            }
        }
    }
    Ok(())
}
