use crate::known::{Anomaly, MODELS, ReadList, Reads};
use history::{Entry, Event, Mop, Outcome};
use std::collections::{BTreeMap, BTreeSet};
use types::{Model, TxnId, Validity};
type Ver = (TxnId, u32);
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Analysis {
    pub anomalies: Vec<Anomaly>,
    pub by_model: BTreeMap<Model, Validity>,
}
struct Txn {
    era: usize,
    invoke_ns: u64,
    ret_ns: Option<u64>,
    outcome: Outcome,
    mops: Vec<Mop>,
    lists: Vec<ReadList>,
}
#[derive(Default)]
struct Flags {
    g0: bool,
    g1c: bool,
    si: bool,
    ssi: bool,
    ser: bool,
    strict: bool,
    g1a: bool,
    g1b: bool,
    internal: bool,
    lost: bool,
    incompat: bool,
}
#[must_use]
pub fn analyze(entries: &[Entry]) -> Analysis {
    let txns = collect(entries);
    let ctx = Context::new(&txns);
    let eras = txns.iter().map(|t| t.era).max().map_or(0, |e| e + 1);
    let mut flags = Flags::default();
    let mut anomalies = BTreeSet::new();
    for era in 0..eras {
        era_analysis(&txns, &ctx, era, &mut flags, &mut anomalies);
    }
    let f = &flags;
    let ru = !(f.g0 || f.incompat);
    let rc = ru && !(f.g1a || f.g1b || f.g1c || f.internal);
    let si = rc && !(f.lost || f.si);
    let ssi = si && !f.ssi;
    let ser = rc && !(f.ser || f.lost);
    let strict = ser && !f.strict;
    let verdict = |ok: bool| if ok { Validity::Valid } else { Validity::Invalid };
    let by_model = MODELS
        .iter()
        .map(|&m| {
            let ok = match m {
                Model::ReadUncommitted => ru,
                Model::ReadCommitted => rc,
                Model::SnapshotIsolation => si,
                Model::StrongSnapshotIsolation => ssi,
                Model::Serializable => ser,
                _ => strict,
            };
            (m, verdict(ok))
        })
        .collect();
    Analysis { anomalies: anomalies.into_iter().collect(), by_model }
}
fn collect(entries: &[Entry]) -> Vec<Txn> {
    let mut era = 0;
    let mut launches = 0;
    let mut txns: Vec<Txn> = Vec::new();
    let mut by_invoke: BTreeMap<u64, usize> = BTreeMap::new();
    for e in entries {
        match &e.event {
            Event::Launch { .. } => {
                launches += 1;
                if launches > 1 {
                    era += 1;
                }
            }
            Event::Invoke { .. } => {
                by_invoke.insert(e.index, txns.len());
                txns.push(Txn {
                    era,
                    invoke_ns: e.time_ns,
                    ret_ns: None,
                    outcome: Outcome::Info,
                    mops: Vec::new(),
                    lists: Vec::new(),
                });
            }
            Event::Complete { invoke, completion, observed } => {
                if let Some(&i) = by_invoke.get(invoke) {
                    let t = &mut txns[i];
                    t.outcome = completion.outcome;
                    t.ret_ns = Some(e.time_ns);
                    t.mops.clone_from(&observed.mops);
                    t.lists = Reads::decode(completion).map(|r| r.reads).unwrap_or_default();
                }
            }
            Event::Late { invoke, completion, observed } => {
                if let Some(&i) = by_invoke.get(invoke) {
                    let t = &mut txns[i];
                    if t.mops.is_empty() {
                        t.mops.clone_from(&observed.mops);
                        t.lists = Reads::decode(completion).map(|r| r.reads).unwrap_or_default();
                    }
                }
            }
            _ => {}
        }
    }
    txns
}
struct Context {
    writer: BTreeMap<TxnId, (usize, usize)>,
    failed: BTreeSet<TxnId>,
    pseudo: BTreeMap<TxnId, usize>,
    observed: BTreeSet<TxnId>,
}
impl Context {
    fn new(txns: &[Txn]) -> Context {
        let mut writer = BTreeMap::new();
        let mut failed = BTreeSet::new();
        for (i, t) in txns.iter().enumerate() {
            for m in &t.mops {
                if let Mop::Write { version, .. } = m {
                    writer.entry(version.writer).or_insert((t.era, i));
                    if t.outcome == Outcome::Fail {
                        failed.insert(version.writer);
                    }
                }
            }
        }
        let mut observed = BTreeSet::new();
        let mut pseudo = BTreeMap::new();
        for t in txns.iter().filter(|t| t.outcome == Outcome::Ok) {
            let ids = t.mops.iter().filter_map(|m| match m {
                Mop::Read { version: Some(v), .. } => Some(v.writer),
                _ => None,
            });
            let listed = t.lists.iter().flat_map(|r| r.list.iter().flatten().map(|e| e.writer));
            for id in ids.chain(listed) {
                observed.insert(id);
                if !writer.contains_key(&id) {
                    pseudo
                        .entry(id)
                        .and_modify(|e: &mut usize| *e = (*e).min(t.era))
                        .or_insert(t.era);
                }
            }
        }
        Context { writer, failed, pseudo, observed }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Who {
    Vertex(usize),
    Failed,
    Init,
}
struct Era<'a> {
    ctx: &'a Context,
    era: usize,
    vertex_of: BTreeMap<usize, usize>,
    pseudo_vertex: BTreeMap<TxnId, usize>,
}
impl Era<'_> {
    fn who(&self, id: TxnId) -> Who {
        if self.ctx.failed.contains(&id) {
            return Who::Failed;
        }
        if let Some(&(era, i)) = self.ctx.writer.get(&id) {
            if era == self.era
                && let Some(&v) = self.vertex_of.get(&i)
            {
                return Who::Vertex(v);
            }
            return Who::Init;
        }
        self.pseudo_vertex.get(&id).map_or(Who::Init, |&v| Who::Vertex(v))
    }
}
#[derive(Default)]
struct Edges {
    ww: BTreeSet<(usize, usize)>,
    wr: BTreeSet<(usize, usize)>,
    rw: BTreeSet<(usize, usize)>,
    rt: BTreeSet<(usize, usize)>,
}
fn era_analysis(
    txns: &[Txn],
    ctx: &Context,
    era: usize,
    flags: &mut Flags,
    anomalies: &mut BTreeSet<Anomaly>,
) {
    let mut vertex_of = BTreeMap::new();
    let mut n = 0;
    let mut times: Vec<(Option<u64>, Option<u64>)> = Vec::new();
    for (i, t) in txns.iter().enumerate().filter(|(_, t)| t.era == era) {
        let wrote: Vec<TxnId> = t
            .mops
            .iter()
            .filter_map(|m| {
                if let Mop::Write { version, .. } = m { Some(version.writer) } else { None }
            })
            .collect();
        let included = match t.outcome {
            Outcome::Ok => true,
            Outcome::Info => wrote.iter().any(|w| ctx.observed.contains(w)),
            Outcome::Fail => false,
        };
        if included {
            vertex_of.insert(i, n);
            n += 1;
            times.push((Some(t.invoke_ns), t.ret_ns));
        }
    }
    let mut pseudo_vertex = BTreeMap::new();
    for (&id, &e) in &ctx.pseudo {
        if e == era {
            pseudo_vertex.insert(id, n);
            n += 1;
            times.push((None, None));
        }
    }
    let view = Era { ctx, era, vertex_of, pseudo_vertex };
    let mut edges = Edges::default();
    let mut keys = BTreeSet::new();
    for t in txns.iter().filter(|t| t.era == era) {
        for m in &t.mops {
            if let Some(k) = m.key() {
                keys.insert(k.clone());
            }
        }
    }
    let deleted: BTreeSet<_> = txns
        .iter()
        .filter(|t| t.era == era)
        .flat_map(|t| t.mops.iter())
        .filter_map(|m| if let Mop::Delete { key } = m { Some(key.clone()) } else { None })
        .collect();
    for key in keys.iter().filter(|k| !deleted.contains(*k)) {
        key_edges(txns, &view, key, &mut edges, flags, anomalies);
    }
    for (a, &(_, ret)) in times.iter().enumerate() {
        let Some(ret) = ret else { continue };
        for (b, &(invoke, _)) in times.iter().enumerate() {
            if a != b && invoke.is_some_and(|inv| ret < inv) {
                edges.rt.insert((a, b));
            }
        }
    }
    let union = |sets: &[&BTreeSet<(usize, usize)>]| -> Vec<Vec<usize>> {
        let mut adj = vec![Vec::new(); n];
        for s in sets {
            for &(a, b) in *s {
                adj[a].push(b);
            }
        }
        adj
    };
    let mut a_rel = edges.ww.clone();
    a_rel.extend(&edges.wr);
    let mut a_rt = a_rel.clone();
    a_rt.extend(&edges.rt);
    let si_graph = |a: &BTreeSet<(usize, usize)>| -> Vec<Vec<usize>> {
        let mut adj = union(&[a]);
        for &(x, y) in a {
            for &(y2, z) in &edges.rw {
                if y2 == y {
                    adj[x].push(z);
                }
            }
        }
        adj
    };
    let g0 = has_cycle(&union(&[&edges.ww]));
    let g1c = has_cycle(&union(&[&a_rel]));
    let si = has_cycle(&si_graph(&a_rel));
    let ssi = has_cycle(&si_graph(&a_rt));
    let ser = has_cycle(&union(&[&a_rel, &edges.rw]));
    let strict = has_cycle(&union(&[&a_rt, &edges.rw]));
    flags.g0 |= g0;
    flags.g1c |= g1c;
    flags.si |= si;
    flags.ssi |= ssi;
    flags.ser |= ser;
    flags.strict |= strict;
    let reaches = |from: usize, to: usize, rel: &BTreeSet<(usize, usize)>| -> bool {
        let adj = union(&[rel]);
        let mut seen = vec![false; n];
        let mut stack = vec![from];
        while let Some(x) = stack.pop() {
            if x == to {
                return true;
            }
            if std::mem::replace(&mut seen[x], true) {
                continue;
            }
            stack.extend(adj[x].iter().copied());
        }
        false
    };
    let single = |rel: &BTreeSet<(usize, usize)>| edges.rw.iter().any(|&(b, c)| reaches(c, b, rel));
    let class = if g0 {
        Some(Anomaly::G0)
    } else if g1c {
        Some(Anomaly::G1c)
    } else if si {
        Some(if single(&a_rel) { Anomaly::GSingle } else { Anomaly::GNonadjacent })
    } else if ser {
        Some(Anomaly::G2Item)
    } else if strict || ssi {
        Some(if has_cycle(&union(&[&a_rt])) {
            Anomaly::G1cRealtime
        } else if single(&a_rt) {
            Anomaly::GSingleRealtime
        } else {
            Anomaly::G2ItemRealtime
        })
    } else {
        None
    };
    anomalies.extend(class);
}
fn key_edges(
    txns: &[Txn],
    view: &Era<'_>,
    key: &history::Key,
    edges: &mut Edges,
    flags: &mut Flags,
    anomalies: &mut BTreeSet<Anomaly>,
) {
    let in_era: Vec<(usize, &Txn)> =
        txns.iter().enumerate().filter(|(_, t)| t.era == view.era).collect();
    let mut flag = |f: &mut bool, a: Anomaly| {
        *f = true;
        anomalies.insert(a);
    };
    let mut reads: Vec<(usize, Option<Ver>)> = Vec::new();
    let mut lists: Vec<Vec<Ver>> = Vec::new();
    for &(i, t) in &in_era {
        if t.outcome != Outcome::Ok {
            continue;
        }
        let Some(&r) = view.vertex_of.get(&i) else { continue };
        for m in &t.mops {
            if let Mop::Read { key: k, version, .. } = m
                && k == key
            {
                reads.push((r, version.map(|v| (v.writer, v.seq))));
            }
        }
        for l in t.lists.iter().filter(|l| &l.key == key) {
            lists.push(l.list.iter().flatten().map(|e| (e.writer, e.seq)).collect());
        }
    }
    let mut g1a = false;
    for (_, v) in &reads {
        if v.is_some_and(|v| view.ctx.failed.contains(&v.0)) {
            g1a = true;
        }
    }
    for l in &lists {
        if l.iter().any(|v| view.ctx.failed.contains(&v.0)) {
            g1a = true;
        }
    }
    if g1a {
        flag(&mut flags.g1a, Anomaly::G1a);
    }
    for &(i, t) in &in_era {
        if t.outcome != Outcome::Ok {
            continue;
        }
        let mut own: Option<Ver> = None;
        for m in &t.mops {
            match m {
                Mop::Write { key: k, version } if k == key => {
                    own = Some((version.writer, version.seq));
                }
                Mop::Read { key: k, version, .. } if k == key => {
                    if let Some(o) = own
                        && version.map(|v| (v.writer, v.seq)) != Some(o)
                    {
                        flag(&mut flags.internal, Anomaly::Internal);
                    }
                }
                _ => {}
            }
        }
        let _ = i;
    }
    for (r, v) in &reads {
        let Some((w, s)) = *v else { continue };
        let Some(&(_, wi)) = view.ctx.writer.get(&w) else { continue };
        let later = txns[wi].mops.iter().any(|m| {
            matches!(
                m, Mop::Write { key : k, version } if k == key && version.writer == w
                && version.seq > s
            )
        });
        let reader_is_writer = matches!(view.who(w), Who::Vertex(x) if x == * r);
        if later && !reader_is_writer {
            flag(&mut flags.g1b, Anomaly::G1b);
        }
    }
    let mut by_prev: BTreeMap<Option<Ver>, BTreeSet<TxnId>> = BTreeMap::new();
    for &(_, t) in &in_era {
        if t.outcome != Outcome::Ok {
            continue;
        }
        for m in &t.mops {
            if let Mop::Write { key: k, version } = m
                && k == key
            {
                by_prev.entry(version.prev).or_default().insert(version.writer);
            }
        }
    }
    if by_prev.values().any(|w| w.len() > 1) {
        flag(&mut flags.lost, Anomaly::LostUpdate);
    }
    let mut pred: BTreeMap<Ver, Option<Ver>> = BTreeMap::new();
    let mut incompat = false;
    if lists.iter().any(|l| !l.is_empty()) {
        lists.sort_by_key(Vec::len);
        for pair in lists.windows(2) {
            if !pair[1].starts_with(&pair[0]) {
                incompat = true;
            }
        }
        if incompat {
            flag(&mut flags.incompat, Anomaly::IncompatibleOrder);
        } else if let Some(longest) = lists.last() {
            for (i, &v) in longest.iter().enumerate() {
                if matches!(view.who(v.0), Who::Vertex(_)) {
                    let p = i
                        .checked_sub(1)
                        .map(|j| longest[j])
                        .filter(|p| matches!(view.who(p.0), Who::Vertex(_)));
                    pred.insert(v, p);
                }
            }
        }
    } else {
        for &(_, t) in &in_era {
            if !matches!(t.outcome, Outcome::Ok | Outcome::Info) {
                continue;
            }
            for m in &t.mops {
                if let Mop::Write { key: k, version } = m {
                    let v = (version.writer, version.seq);
                    if k == key && matches!(view.who(v.0), Who::Vertex(_)) {
                        let p = version.prev.filter(|p| matches!(view.who(p.0), Who::Vertex(_)));
                        pred.insert(v, p);
                    }
                }
            }
        }
    }
    let mut children: BTreeMap<Option<Ver>, Vec<Ver>> = BTreeMap::new();
    for (&c, &p) in &pred {
        children.entry(p).or_default().push(c);
        if let (Who::Vertex(wc), Some(p)) = (view.who(c.0), p)
            && let Who::Vertex(wp) = view.who(p.0)
            && wp != wc
        {
            edges.ww.insert((wp, wc));
        }
    }
    for (r, v) in reads {
        let effective = match v.map(|v| (v, view.who(v.0))) {
            Some((v, Who::Vertex(w))) => {
                if w != r {
                    edges.wr.insert((w, r));
                }
                Some(v)
            }
            Some((_, Who::Failed)) => continue,
            _ => None,
        };
        if incompat {
            continue;
        }
        for &c in children.get(&effective).into_iter().flatten() {
            if let Who::Vertex(w) = view.who(c.0)
                && w != r
            {
                edges.rw.insert((r, w));
            }
        }
    }
}
fn has_cycle(adj: &[Vec<usize>]) -> bool {
    let mut state = vec![0u8; adj.len()];
    for root in 0..adj.len() {
        if state[root] != 0 {
            continue;
        }
        let mut stack = vec![(root, 0usize)];
        state[root] = 1;
        while let Some(&mut (x, ref mut next)) = stack.last_mut() {
            if let Some(&y) = adj[x].get(*next) {
                *next += 1;
                match state[y] {
                    1 => return true,
                    0 => {
                        state[y] = 1;
                        stack.push((y, 0));
                    }
                    _ => {}
                }
            } else {
                state[x] = 2;
                stack.pop();
            }
        }
    }
    false
}
