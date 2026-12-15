use super::sub::{Removal, mops};
use crate::ballast::{Found, Record, records};
use history::{Entry, Event, Key, KeyBound, KeyRange, Mop};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use types::TxnId;
#[must_use]
pub fn may_overlap(a: &KeyRange, b: &KeyRange) -> bool {
    !(ends_before(&a.end, &b.start) || ends_before(&b.end, &a.start))
}
fn ends_before(end: &KeyBound, start: &KeyBound) -> bool {
    match (end, start) {
        (KeyBound::Unbounded, _) | (_, KeyBound::Unbounded) => false,
        (KeyBound::Included(e), KeyBound::Included(s)) => e < s,
        (KeyBound::Included(e) | KeyBound::Excluded(e), KeyBound::Excluded(s))
        | (KeyBound::Excluded(e), KeyBound::Included(s)) => e <= s,
    }
}
fn bound(b: &KeyBound) -> Bound<&Key> {
    match b {
        KeyBound::Unbounded => Bound::Unbounded,
        KeyBound::Included(k) => Bound::Included(k),
        KeyBound::Excluded(k) => Bound::Excluded(k),
    }
}
fn within<'a, T>(
    map: &'a BTreeMap<Key, Vec<T>>,
    range: &KeyRange,
) -> impl Iterator<Item = (&'a Key, &'a Vec<T>)> {
    let lo = bound(&range.start);
    let hi = bound(&range.end);
    let empty = match (lo, hi) {
        (Bound::Included(a), Bound::Included(b)) => a > b,
        (Bound::Included(a) | Bound::Excluded(a), Bound::Excluded(b))
        | (Bound::Excluded(a), Bound::Included(b)) => a >= b,
        _ => false,
    };
    let it = if empty { None } else { Some(map.range::<Key, _>((lo, hi))) };
    it.into_iter().flatten()
}
struct Index<T> {
    versions: BTreeMap<(TxnId, u32), Vec<T>>,
    writers: BTreeMap<TxnId, Vec<T>>,
    deletes: BTreeMap<Key, Vec<T>>,
    range_deletes: Vec<(KeyRange, T)>,
    writes: BTreeMap<Key, Vec<T>>,
    invoked: BTreeMap<T, u64>,
}
impl<T: Copy + Ord> Index<T> {
    fn new() -> Index<T> {
        Index {
            versions: BTreeMap::new(),
            writers: BTreeMap::new(),
            deletes: BTreeMap::new(),
            range_deletes: Vec::new(),
            writes: BTreeMap::new(),
            invoked: BTreeMap::new(),
        }
    }
    fn produce(&mut self, m: &Mop, t: T, invoke: u64) {
        self.invoked.entry(t).or_insert(invoke);
        match m {
            Mop::Write { key, version } | Mop::Cas { key, version, .. } => {
                self.versions.entry((version.writer, version.seq)).or_default().push(t);
                self.writes.entry(key.clone()).or_default().push(t);
            }
            Mop::Delete { key } => self.deletes.entry(key.clone()).or_default().push(t),
            Mop::DeleteRange { range } => self.range_deletes.push((range.clone(), t)),
            Mop::Read { .. } | Mop::Scan { .. } | Mop::Stamp { .. } | Mop::Count { .. } => {}
        }
    }
    fn version(&self, w: TxnId, seq: u32, out: &mut BTreeSet<T>) {
        if let Some(ts) = self.versions.get(&(w, seq)) {
            out.extend(ts.iter().copied());
        }
        if let Some(ts) = self.writers.get(&w) {
            out.extend(ts.iter().copied());
        }
    }
    fn absent(&self, key: &Key, out: &mut BTreeSet<T>) {
        if let Some(ts) = self.deletes.get(key) {
            out.extend(ts.iter().copied());
        }
        out.extend(self.range_deletes.iter().filter(|(r, _)| r.contains(key)).map(|(_, t)| *t));
    }
    fn sources(&self, m: &Mop, out: &mut BTreeSet<T>) {
        match m {
            Mop::Read { key, version, elements } => {
                for v in version.iter().chain(elements) {
                    self.version(v.writer, v.seq, out);
                }
                if version.is_none() {
                    self.absent(key, out);
                }
            }
            Mop::Write { version, .. } => {
                if let Some((w, s)) = version.prev {
                    self.version(w, s, out);
                }
            }
            Mop::Cas { key, expected, applied, .. } => {
                match expected {
                    Some(v) => self.version(v.writer, v.seq, out),
                    None => self.absent(key, out),
                }
                if !applied {
                    if let Some(ts) = self.writes.get(key) {
                        out.extend(ts.iter().copied());
                    }
                    self.absent(key, out);
                }
            }
            Mop::Scan { range, rows, .. } => {
                for (_, v) in rows {
                    self.version(v.writer, v.seq, out);
                }
                for (k, ts) in within(&self.deletes, range) {
                    if m.covers(k) && !rows.iter().any(|(r, _)| r == k) {
                        out.extend(ts.iter().copied());
                    }
                }
                out.extend(
                    self.range_deletes
                        .iter()
                        .filter(|(r, _)| may_overlap(r, range))
                        .map(|(_, t)| *t),
                );
            }
            Mop::Count { range, .. } => {
                for (_, ts) in within(&self.writes, range).chain(within(&self.deletes, range)) {
                    out.extend(ts.iter().copied());
                }
                out.extend(
                    self.range_deletes
                        .iter()
                        .filter(|(r, _)| may_overlap(r, range))
                        .map(|(_, t)| *t),
                );
            }
            Mop::Delete { .. } | Mop::DeleteRange { .. } | Mop::Stamp { .. } => {}
        }
    }
    fn alone(&self, m: &Mop, end: u64, out: &mut BTreeSet<T>) {
        let before = |ts: &Vec<T>, out: &mut BTreeSet<T>| {
            out.extend(
                ts.iter().copied().filter(|t| self.invoked.get(t).is_some_and(|&i| i < end)),
            );
        };
        let ranges = |out: &mut BTreeSet<T>, hit: &dyn Fn(&KeyRange) -> bool| {
            out.extend(
                self.range_deletes
                    .iter()
                    .filter(|(r, t)| hit(r) && self.invoked.get(t).is_some_and(|&i| i < end))
                    .map(|(_, t)| *t),
            );
        };
        match m {
            Mop::Read { key, .. } | Mop::Cas { key, .. } => {
                for map in [&self.writes, &self.deletes] {
                    if let Some(ts) = map.get(key) {
                        before(ts, out);
                    }
                }
                ranges(out, &|r| r.contains(key));
            }
            Mop::Scan { range, .. } => {
                for map in [&self.writes, &self.deletes] {
                    for (k, ts) in within(map, range) {
                        if m.covers(k) {
                            before(ts, out);
                        }
                    }
                }
                ranges(out, &|r| may_overlap(r, range));
            }
            _ => {}
        }
    }
}
fn observes(m: &Mop) -> bool {
    match m {
        Mop::Read { .. } | Mop::Scan { .. } | Mop::Count { .. } | Mop::Cas { .. } => true,
        Mop::Write { version, .. } => version.prev.is_some(),
        Mop::Delete { .. } | Mop::DeleteRange { .. } | Mop::Stamp { .. } => false,
    }
}
fn calls(entries: &[Entry]) -> BTreeMap<u64, (u64, Option<types::Phase>)> {
    let mut out: BTreeMap<u64, (u64, Option<types::Phase>)> = BTreeMap::new();
    for e in entries {
        match &e.event {
            Event::Invoke { phase, .. } => {
                out.insert(e.index, (u64::MAX, Some(*phase)));
            }
            Event::Complete { invoke, .. } | Event::Abandon { invoke, .. } => {
                if let Some(c) = out.get_mut(invoke) {
                    c.0 = c.0.min(e.index);
                }
            }
            _ => {}
        }
    }
    out
}
fn recovering(phase: Option<types::Phase>) -> bool {
    matches!(phase, Some(types::Phase::Recovery | types::Phase::Final))
}
#[derive(Debug, Clone, Default)]
struct Graph {
    dependents: Vec<BTreeSet<usize>>,
}
impl Graph {
    fn new(n: usize) -> Graph {
        Graph { dependents: vec![BTreeSet::new(); n] }
    }
    fn rests(&mut self, on: usize, by: usize) {
        if on != by {
            self.dependents[on].insert(by);
        }
    }
    fn closure(&self, seeds: impl IntoIterator<Item = usize>) -> BTreeSet<usize> {
        let mut out: BTreeSet<usize> = BTreeSet::new();
        let mut todo: Vec<usize> = seeds.into_iter().collect();
        while let Some(u) = todo.pop() {
            if out.insert(u) {
                todo.extend(self.dependents[u].iter().copied().filter(|d| !out.contains(d)));
            }
        }
        out
    }
}
#[derive(Debug, Clone)]
pub struct Operations {
    pub units: Vec<Vec<u64>>,
    graph: Graph,
}
impl Operations {
    #[must_use]
    pub fn of(entries: &[Entry]) -> Operations {
        Operations::with(entries, &[])
    }
    #[must_use]
    pub fn with(entries: &[Entry], together: &[Vec<u64>]) -> Operations {
        let mut units: Vec<Vec<u64>> = Vec::new();
        let mut by_first: BTreeMap<u64, usize> = BTreeMap::new();
        let ballast: BTreeMap<u64, Record> = records(entries).collect();
        for e in entries {
            match &e.event {
                Event::Invoke { .. } => {
                    by_first.insert(e.index, units.len());
                    units.push(vec![e.index]);
                }
                Event::Complete { invoke, .. }
                | Event::Abandon { invoke, .. }
                | Event::Late { invoke, .. } => {
                    if let Some(&u) = by_first.get(invoke) {
                        units[u].push(e.index);
                    }
                }
                _ => match ballast.get(&e.index) {
                    Some(Record::Write { .. } | Record::Read { .. }) => {
                        by_first.insert(e.index, units.len());
                        units.push(vec![e.index]);
                    }
                    Some(Record::Done { op, .. }) => {
                        if let Some(&u) = by_first.get(op) {
                            units[u].push(e.index);
                        }
                    }
                    None => {}
                },
            }
        }
        let calls = calls(entries);
        let mut index: Index<usize> = Index::new();
        let mut unrecorded: Vec<usize> = Vec::new();
        for (u, es) in units.iter().enumerate() {
            let call = matches!(entries[es[0] as usize].event, Event::Invoke { .. });
            if call {
                index.writers.entry(TxnId(es[0])).or_default().push(u);
                let completed = es[1..].iter().any(|&i| {
                    matches!(entries[i as usize].event, Event::Complete { .. } | Event::Late { .. })
                });
                let recorded =
                    es.iter().any(|&i| mops(&entries[i as usize]).is_some_and(|m| !m.is_empty()));
                if !completed && !recorded {
                    unrecorded.push(u);
                }
            }
            for &i in es {
                for m in mops(&entries[i as usize]).unwrap_or_default() {
                    index.produce(m, u, es[0]);
                }
            }
        }
        let mut puts: BTreeMap<(u64, u64), Vec<usize>> = BTreeMap::new();
        for (u, es) in units.iter().enumerate() {
            if let Some(Record::Write { entries: ps, .. }) = ballast.get(&es[0]) {
                for p in ps {
                    puts.entry((p.entry, p.version)).or_default().push(u);
                }
            }
        }
        let mut graph = Graph::new(units.len());
        for (u, es) in units.iter().enumerate() {
            let mut on = BTreeSet::new();
            let (end, phase) = calls.get(&es[0]).copied().unwrap_or((u64::MAX, None));
            let mut observed = false;
            for &i in es {
                for m in mops(&entries[i as usize]).unwrap_or_default() {
                    index.sources(m, &mut on);
                    if recovering(phase) {
                        index.alone(m, end, &mut on);
                    }
                    observed |= observes(m);
                }
            }
            if observed {
                on.extend(unrecorded.iter().copied());
            }
            if let Some(Record::Read { entry, .. }) = ballast.get(&es[0]) {
                for &i in &es[1..] {
                    if let Some(Record::Done { found: Some(Found::Version { version }), .. }) =
                        ballast.get(&i)
                        && let Some(ws) = puts.get(&(*entry, *version))
                    {
                        on.extend(ws.iter().copied());
                    }
                }
            }
            for w in on {
                graph.rests(w, u);
            }
        }
        for group in together {
            let us: Vec<usize> = group.iter().filter_map(|i| by_first.get(i).copied()).collect();
            for &a in &us {
                for &b in &us {
                    graph.rests(a, b);
                }
            }
        }
        Operations { units, graph }
    }
    #[must_use]
    pub fn removal(&self, chosen: impl IntoIterator<Item = usize>) -> Removal {
        let mut r = Removal::default();
        for u in self.graph.closure(chosen) {
            r.entries.extend(self.units[u].iter().copied());
        }
        r
    }
    #[must_use]
    pub fn dependents(&self, u: usize) -> &BTreeSet<usize> {
        &self.graph.dependents[u]
    }
}
#[derive(Debug, Clone)]
pub struct MicroOps {
    pub places: Vec<(u64, usize)>,
    pub units: Vec<usize>,
    twins: BTreeMap<usize, Vec<usize>>,
    pinned: BTreeSet<usize>,
    graph: Graph,
}
impl MicroOps {
    #[must_use]
    pub fn of(entries: &[Entry]) -> MicroOps {
        MicroOps::with(entries, false)
    }
    #[must_use]
    pub fn with(entries: &[Entry], values: bool) -> MicroOps {
        let mut places = Vec::new();
        for e in entries {
            for p in 0..mops(e).map_or(0, <[Mop]>::len) {
                places.push((e.index, p));
            }
        }
        let place: BTreeMap<(u64, usize), usize> =
            places.iter().enumerate().map(|(i, &p)| (p, i)).collect();
        let mop = |i: usize| -> &Mop {
            let (e, p) = places[i];
            &mops(&entries[e as usize]).unwrap_or_default()[p]
        };
        let mut abandon: BTreeMap<u64, u64> = BTreeMap::new();
        let mut late: BTreeMap<u64, u64> = BTreeMap::new();
        for e in entries {
            match &e.event {
                Event::Abandon { invoke, .. } => {
                    abandon.insert(*invoke, e.index);
                }
                Event::Late { invoke, .. } => {
                    late.insert(*invoke, e.index);
                }
                _ => {}
            }
        }
        let mut twins: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        let mut twinned: BTreeSet<usize> = BTreeSet::new();
        for (invoke, &l) in &late {
            let Some(&a) = abandon.get(invoke) else { continue };
            let a_len = mops(&entries[a as usize]).map_or(0, <[Mop]>::len);
            let l_len = mops(&entries[l as usize]).map_or(0, <[Mop]>::len);
            for ap in 0..a_len {
                let ai = place[&(a, ap)];
                if let Some(li) =
                    (0..l_len).map(|lp| place[&(l, lp)]).find(|&li| mop(li) == mop(ai))
                {
                    twins.entry(li).or_default().push(ai);
                    twinned.insert(ai);
                }
            }
        }
        let pinned: BTreeSet<usize> = (0..places.len())
            .filter(|&i| {
                values
                    && matches!(
                        & entries[places[i].0 as usize].event, Event::Complete {
                        completion, .. } | Event::Late { completion, .. } if ! completion
                        .value.is_empty()
                    )
            })
            .collect();
        let units: Vec<usize> =
            (0..places.len()).filter(|i| !twinned.contains(i) && !pinned.contains(i)).collect();
        let calls = calls(entries);
        let call_of = |i: usize| -> (u64, u64, Option<types::Phase>) {
            let e = &entries[places[i].0 as usize];
            let invoke = super::sub::refers_to(e).unwrap_or(e.index);
            let (end, phase) = calls.get(&invoke).copied().unwrap_or((u64::MAX, None));
            (invoke, end, phase)
        };
        let mut index: Index<usize> = Index::new();
        for i in 0..places.len() {
            index.produce(mop(i), i, call_of(i).0);
        }
        let mut graph = Graph::new(places.len());
        for (i, &(e, p)) in places.iter().enumerate() {
            let list = mops(&entries[e as usize]).unwrap_or_default();
            let sight = |q: &Mop| match (&list[p], q) {
                (Mop::Delete { key }, Mop::Read { key: k, .. }) => k == key,
                (Mop::Delete { key }, m @ Mop::Scan { .. }) => m.covers(key),
                (Mop::DeleteRange { range }, Mop::Scan { range: r, .. }) => may_overlap(r, range),
                _ => false,
            };
            if let Some(q) = (0..p).rev().find(|&q| sight(&list[q])) {
                graph.rests(place[&(e, q)], i);
            }
        }
        for i in 0..places.len() {
            let mut on = BTreeSet::new();
            index.sources(mop(i), &mut on);
            let (own, end, phase) = call_of(i);
            if recovering(phase) {
                let mut concurrent = BTreeSet::new();
                index.alone(mop(i), end, &mut concurrent);
                on.extend(concurrent.into_iter().filter(|&w| call_of(w).0 != own));
            }
            for w in on {
                graph.rests(w, i);
            }
        }
        MicroOps { places, units, twins, pinned, graph }
    }
    #[must_use]
    pub fn removal(&self, chosen: impl IntoIterator<Item = usize>) -> Removal {
        let mut seeds = Vec::new();
        for c in chosen {
            seeds.push(c);
            seeds.extend(self.twins.get(&c).into_iter().flatten().copied());
        }
        let mut all = self.graph.closure(seeds);
        let extra: Vec<usize> =
            all.iter().flat_map(|c| self.twins.get(c).into_iter().flatten().copied()).collect();
        let more = self.graph.closure(extra);
        all.extend(more);
        let mut r = Removal::default();
        if all.iter().any(|i| self.pinned.contains(i)) {
            return r;
        }
        for i in all {
            let (e, p) = self.places[i];
            r.mops.entry(e).or_default().insert(p);
        }
        r
    }
    #[must_use]
    pub fn dependents(&self, i: usize) -> &BTreeSet<usize> {
        &self.graph.dependents[i]
    }
    #[must_use]
    pub fn twins(&self, i: usize) -> &[usize] {
        self.twins.get(&i).map_or(&[], Vec::as_slice)
    }
}
#[must_use]
pub fn event_groups(entries: &[Entry]) -> Vec<BTreeSet<u64>> {
    let ballast: BTreeSet<u64> = records(entries).map(|(i, _)| i).collect();
    let mut groups: Vec<BTreeSet<u64>> = Vec::new();
    for e in entries {
        let alone = match &e.event {
            Event::Note { kind, .. } => kind != "driver-failure",
            Event::Decision { .. } => !ballast.contains(&e.index),
            Event::Verify { .. } | Event::Netem { .. } => true,
            _ => false,
        };
        if alone {
            groups.push([e.index].into_iter().collect());
        }
    }
    let n = entries.len() as u64;
    let last_op = entries
        .iter()
        .rev()
        .find(|e| {
            matches!(
                e.event,
                Event::Invoke { .. }
                    | Event::Complete { .. }
                    | Event::Abandon { .. }
                    | Event::Late { .. }
            ) || ballast.contains(&e.index)
        })
        .map_or(0, |e| e.index + 1);
    let mut start = last_op;
    loop {
        let opened = |before: u64| opener_map(&entries[..before as usize]);
        let open = opened(start);
        let closing = (start..n).find(|&j| {
            let e = &entries[j as usize].event;
            closes(e, &open) || excuses(e)
        });
        match closing {
            Some(j) => start = j + 1,
            None => break,
        }
    }
    let tail: BTreeSet<u64> = (start..n).collect();
    if !tail.is_empty() {
        groups.push(tail);
    }
    groups.sort_by_key(|g| g.first().copied());
    groups
}
#[derive(Default)]
struct Open {
    paused: BTreeSet<types::NodeId>,
    parted: Vec<history::Payload>,
    faulting: BTreeSet<u64>,
    damaged: BTreeSet<(types::NodeId, u64)>,
    killed: BTreeSet<(types::NodeId, types::Incarnation)>,
    launched: BTreeSet<(types::NodeId, types::Incarnation)>,
    clocked: BTreeSet<types::NodeId>,
}
fn reset(offset_ns: i64, rate_ppb: Option<i64>, drifted: bool) -> bool {
    offset_ns == 0 && rate_ppb.is_none() && !drifted
}
fn opener_map(entries: &[Entry]) -> Open {
    let mut o = Open::default();
    for e in entries {
        match &e.event {
            Event::Pause { node, resumed } => {
                if *resumed {
                    o.paused.remove(node);
                } else {
                    o.paused.insert(*node);
                }
            }
            Event::Partition { grudge, healed } => {
                if *healed {
                    if let Some(at) = o.parted.iter().position(|p| p == grudge) {
                        o.parted.remove(at);
                    }
                } else {
                    o.parted.push(grudge.clone());
                }
            }
            Event::FaultOp { op, .. } => match op.step {
                history::FaultStep::Invoke => {
                    o.faulting.insert(e.index);
                }
                history::FaultStep::Complete { invoke } => {
                    o.faulting.remove(&invoke);
                }
            },
            Event::Damage { node, id, .. } => {
                o.damaged.insert((*node, *id));
            }
            Event::DamageCleared { node, id, .. } => {
                o.damaged.remove(&(*node, *id));
            }
            Event::Kill { node, incarnation, .. } => {
                o.killed.insert((*node, *incarnation));
            }
            Event::Exit { node, incarnation, .. } => {
                o.killed.remove(&(*node, *incarnation));
            }
            Event::Launch { node, incarnation, .. } => {
                o.launched.insert((*node, *incarnation));
            }
            Event::Ready { node, incarnation } | Event::Refused { node, incarnation, .. } => {
                o.launched.remove(&(*node, *incarnation));
            }
            Event::Clock { node, offset_ns, rate_ppb, drifted } => {
                if reset(*offset_ns, *rate_ppb, *drifted) {
                    o.clocked.remove(node);
                } else {
                    o.clocked.insert(*node);
                }
            }
            _ => {}
        }
    }
    o
}
fn excuses(e: &Event) -> bool {
    match e {
        Event::Note { kind, .. } => kind == "driver-failure",
        Event::Fault { .. }
        | Event::FaultOp { .. }
        | Event::Damage { .. }
        | Event::DamageCleared { .. }
        | Event::Pause { .. }
        | Event::Partition { .. }
        | Event::Clock { .. }
        | Event::Restart { .. }
        | Event::Refused { .. } => true,
        _ => false,
    }
}
fn closes(e: &Event, open: &Open) -> bool {
    match e {
        Event::Pause { node, resumed: true } => open.paused.contains(node),
        Event::Partition { grudge, healed: true } => open.parted.contains(grudge),
        Event::FaultOp { op, .. } => {
            matches!(
                op.step, history::FaultStep::Complete { invoke } if open.faulting
                .contains(& invoke)
            )
        }
        Event::DamageCleared { node, id, .. } => open.damaged.contains(&(*node, *id)),
        Event::Exit { node, incarnation, .. } => open.killed.contains(&(*node, *incarnation)),
        Event::Ready { node, incarnation } | Event::Refused { node, incarnation, .. } => {
            open.launched.contains(&(*node, *incarnation))
        }
        Event::Clock { node, offset_ns, rate_ppb, drifted } => {
            reset(*offset_ns, *rate_ppb, *drifted) && open.clocked.contains(node)
        }
        _ => false,
    }
}
