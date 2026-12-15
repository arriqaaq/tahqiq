use history::{Entry, Event, Key, Mop, Outcome};
use random::Choices;
use std::collections::{BTreeMap, BTreeSet};
use types::{Model, TxnId, Validity};
pub const MODELS: [Model; 5] = [
    Model::ReadCommitted,
    Model::SnapshotIsolation,
    Model::StrongSnapshotIsolation,
    Model::Serializable,
    Model::StrictSerializable,
];
type Vid = (TxnId, u32);
#[derive(Debug, Clone)]
struct Txn {
    invoke: u64,
    complete: Option<u64>,
    outcome: Outcome,
    mops: Vec<Mop>,
}
fn txns(entries: &[Entry]) -> Vec<Txn> {
    let mut out: Vec<Txn> = Vec::new();
    let mut at: BTreeMap<u64, usize> = BTreeMap::new();
    for e in entries {
        match &e.event {
            Event::Invoke { .. } => {
                at.insert(e.index, out.len());
                out.push(Txn {
                    invoke: e.index,
                    complete: None,
                    outcome: Outcome::Info,
                    mops: vec![],
                });
            }
            Event::Complete { invoke, completion, observed } => {
                if let Some(&i) = at.get(invoke) {
                    out[i].complete = Some(e.index);
                    out[i].outcome = completion.outcome;
                    out[i].mops.clone_from(&observed.mops);
                }
            }
            _ => {}
        }
    }
    out
}
type External = (Key, Option<Vid>, Option<Vec<Vid>>);
type State = BTreeMap<Key, Vec<Vid>>;
fn apply(state: &mut State, t: &Txn, lists: bool) {
    let mut read: BTreeMap<&Key, Vec<Vid>> = BTreeMap::new();
    for m in &t.mops {
        match m {
            Mop::Read { key, elements, .. } if lists => {
                let base = read
                    .entry(key)
                    .or_insert_with(|| elements.iter().map(|e| (e.writer, e.seq)).collect());
                let _ = base;
            }
            Mop::Write { key, version } | Mop::Cas { key, version, applied: true, .. } => {
                let v = (version.writer, version.seq);
                match read.get_mut(key) {
                    Some(list) if lists => {
                        list.push(v);
                        state.insert(key.clone(), list.clone());
                    }
                    _ => state.entry(key.clone()).or_default().push(v),
                }
            }
            Mop::Delete { key } => {
                state.insert(key.clone(), Vec::new());
                read.insert(key, Vec::new());
            }
            _ => {}
        }
    }
}
fn explains(list: &[Vid], version: Option<Vid>, elements: Option<&[Vid]>) -> bool {
    list.last().copied() == version && elements.is_none_or(|e| e == list)
}
fn reads(t: &Txn, lists: bool, universe: &BTreeSet<Key>) -> (Vec<External>, bool) {
    let mut own: BTreeMap<&Key, Vec<Vid>> = BTreeMap::new();
    let mut first: BTreeMap<&Key, Vec<Vid>> = BTreeMap::new();
    let mut external = Vec::new();
    let mut internal_ok = true;
    for m in &t.mops {
        match m {
            Mop::Read { key, version, elements } => {
                let v = version.map(|v| (v.writer, v.seq));
                let el: Option<Vec<Vid>> =
                    lists.then(|| elements.iter().map(|e| (e.writer, e.seq)).collect());
                if let Some(w) = own.get(key) {
                    internal_ok &= w.last().copied() == v;
                    if let Some(e) = &el {
                        match first.get(key) {
                            Some(seen) => {
                                let mut expect = seen.clone();
                                expect.extend(w);
                                internal_ok &= *e == expect;
                            }
                            None if e.len() >= w.len() && e[e.len() - w.len()..] == w[..] => {
                                let before = e[..e.len() - w.len()].to_vec();
                                first.insert(key, before.clone());
                                external.push((key.clone(), before.last().copied(), Some(before)));
                            }
                            None => internal_ok = false,
                        }
                    }
                } else {
                    first.entry(key).or_insert_with(|| el.clone().unwrap_or_default());
                    external.push((key.clone(), v, el));
                }
            }
            m @ Mop::Scan { rows, .. } => {
                for key in universe.iter().filter(|k| m.covers(k)) {
                    let v = rows.iter().find(|(k, _)| k == key).map(|(_, v)| (v.writer, v.seq));
                    match own.get(key) {
                        Some(w) => internal_ok &= w.last().copied() == v,
                        None => external.push((key.clone(), v, None)),
                    }
                }
            }
            Mop::Write { key, version } | Mop::Cas { key, version, applied: true, .. } => {
                own.entry(key).or_default().push((version.writer, version.seq));
            }
            Mop::Delete { key } => {
                own.entry(key).or_default().clear();
            }
            _ => {}
        }
    }
    (external, internal_ok)
}
fn writes(t: &Txn) -> BTreeSet<&Key> {
    t.mops.iter().filter(|m| m.is_write()).filter_map(Mop::key).collect()
}
#[must_use]
pub fn judge(entries: &[Entry], lists: bool) -> BTreeMap<Model, Validity> {
    let all = txns(entries);
    let info: Vec<usize> = (0..all.len()).filter(|&i| all[i].outcome == Outcome::Info).collect();
    let mut valid: BTreeSet<Model> = BTreeSet::new();
    for mask in 0u32..(1 << info.len()) {
        let committed: Vec<usize> = (0..all.len())
            .filter(|&i| match all[i].outcome {
                Outcome::Ok => true,
                Outcome::Fail => false,
                Outcome::Info => {
                    mask & (1 << info.iter().position(|&x| x == i).expect("an info")) != 0
                }
            })
            .collect();
        permutations(&committed, &mut |e| {
            for m in MODELS {
                if !valid.contains(&m) && satisfies(&all, e, m, lists) {
                    valid.insert(m);
                }
            }
            valid.len() == MODELS.len()
        });
        if valid.len() == MODELS.len() {
            break;
        }
    }
    MODELS
        .iter()
        .map(|&m| (m, if valid.contains(&m) { Validity::Valid } else { Validity::Invalid }))
        .collect()
}
fn permutations(xs: &[usize], f: &mut dyn FnMut(&[usize]) -> bool) -> bool {
    fn go(v: &mut Vec<usize>, k: usize, f: &mut dyn FnMut(&[usize]) -> bool) -> bool {
        if k == v.len() {
            return f(v);
        }
        for i in k..v.len() {
            v.swap(k, i);
            if go(v, k + 1, f) {
                v.swap(k, i);
                return true;
            }
            v.swap(k, i);
        }
        false
    }
    go(&mut xs.to_vec(), 0, f)
}
fn satisfies(all: &[Txn], e: &[usize], m: Model, lists: bool) -> bool {
    let completed_before = |a: usize, b: usize| {
        all[a].outcome == Outcome::Ok && all[a].complete.is_some_and(|c| c < all[b].invoke)
    };
    if m == Model::StrictSerializable {
        for (x, &a) in e.iter().enumerate() {
            if e[..x].iter().any(|&b| completed_before(a, b)) {
                return false;
            }
        }
    }
    let mut states: Vec<State> = vec![State::new()];
    for &t in e {
        let mut s = states.last().cloned().unwrap_or_default();
        apply(&mut s, &all[t], lists);
        states.push(s);
    }
    let pos: BTreeMap<usize, usize> = e.iter().enumerate().map(|(x, &t)| (t, x)).collect();
    let universe: BTreeSet<Key> = all
        .iter()
        .flat_map(|t| t.mops.iter())
        .flat_map(|m| match m {
            Mop::Scan { rows, .. } => rows.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
            m => m.key().cloned().into_iter().collect(),
        })
        .collect();
    for (p, &t) in e.iter().enumerate() {
        let (ext, internal_ok) = reads(&all[t], lists, &universe);
        if !internal_ok {
            return false;
        }
        let served = |k: usize| {
            ext.iter().all(|(key, v, el)| {
                explains(states[k].get(key).map_or(&[][..], Vec::as_slice), *v, el.as_deref())
            })
        };
        let ok = match m {
            Model::ReadCommitted => ext.iter().all(|(key, v, el)| {
                (0..=p).any(|k| {
                    explains(states[k].get(key).map_or(&[][..], Vec::as_slice), *v, el.as_deref())
                })
            }),
            Model::Serializable | Model::StrictSerializable => served(p),
            Model::SnapshotIsolation | Model::StrongSnapshotIsolation => {
                let mine = writes(&all[t]);
                let floor = if m == Model::StrongSnapshotIsolation {
                    e.iter()
                        .filter(|&&a| completed_before(a, t))
                        .map(|a| pos[a] + 1)
                        .max()
                        .unwrap_or(0)
                } else {
                    0
                };
                (floor..=p).any(|k| {
                    served(k) && e[k..p].iter().all(|&u| writes(&all[u]).is_disjoint(&mine))
                })
            }
            _ => unreachable!("not a judged model"),
        };
        if !ok {
            return false;
        }
    }
    true
}
#[must_use]
pub fn history(c: &mut Choices, n: usize, lists: bool) -> Vec<Entry> {
    use history::{Bytes, CommitInfo, Completion, Observed, VersionRef};
    use types::{NodeId, Phase, ProcessId, WorkerId};
    let keys = [history::Key(b"k0".to_vec()), history::Key(b"k1".to_vec())];
    let mut entries: Vec<Entry> = Vec::new();
    let push = |entries: &mut Vec<Entry>, event: Event| {
        let index = entries.len() as u64;
        entries.push(Entry { index, time_ns: index * 1000, event });
        index
    };
    push(
        &mut entries,
        Event::Launch {
            node: NodeId(0),
            incarnation: types::Incarnation(0),
            binary: history::BinaryId::default(),
        },
    );
    push(&mut entries, Event::Ready { node: NodeId(0), incarnation: types::Incarnation(0) });
    let mut written: BTreeMap<Key, Vec<VersionRef>> = BTreeMap::new();
    let blind_lists = c.chance(0.3);
    let mut open: Vec<(u64, Vec<Mop>)> = Vec::new();
    let mut started = 0;
    while started < n || !open.is_empty() {
        if started < n && (open.is_empty() || c.chance(0.5)) {
            let i = push(
                &mut entries,
                Event::Invoke {
                    worker: WorkerId(0),
                    process: ProcessId(started as u64),
                    node: Some(NodeId(0)),
                    intent: Bytes::default(),
                    phase: Phase::Drive,
                    scheduled_ns: None,
                },
            );
            started += 1;
            let mut mops = Vec::new();
            let mut seq = 0;
            if c.chance(0.25) {
                let mut rows = Vec::new();
                for key in &keys {
                    let options = written.get(key).cloned().unwrap_or_default();
                    if !options.is_empty() && c.chance(0.6) {
                        rows.push((key.clone(), *c.pick(&options)));
                    }
                }
                let range = history::KeyRange::half_open(b"k0".to_vec(), b"k2".to_vec());
                mops.push(Mop::Scan { range, limit: None, reverse: false, rows });
            }
            for key in &keys {
                if !c.chance(0.6) {
                    continue;
                }
                let options = written.get(key).cloned().unwrap_or_default();
                let seen = if options.is_empty() || c.chance(0.25) {
                    None
                } else {
                    Some(*c.pick(&options))
                };
                let chain = |v: Option<VersionRef>, written: &BTreeMap<Key, Vec<VersionRef>>| {
                    let mut out = Vec::new();
                    let mut at = v;
                    while let Some(x) = at {
                        out.push(x);
                        at = x.prev.and_then(|p| {
                            written
                                .get(key)
                                .and_then(|w| w.iter().find(|y| (y.writer, y.seq) == p))
                                .copied()
                        });
                    }
                    out.reverse();
                    out
                };
                let elements = if lists { chain(seen, &written) } else { vec![] };
                let blind = if lists { blind_lists } else { c.chance(0.2) };
                if !blind {
                    mops.push(Mop::Read { key: key.clone(), version: seen, elements });
                }
                if !blind && c.chance(0.15) {
                    mops.push(Mop::Delete { key: key.clone() });
                } else if blind || c.chance(0.6) {
                    let prev = if blind { None } else { seen.map(|s| (s.writer, s.seq)) };
                    let v = VersionRef { writer: TxnId(i), seq, prev };
                    seq += 1;
                    mops.push(Mop::Write { key: key.clone(), version: v });
                    written.entry(key.clone()).or_default().push(v);
                }
            }
            open.push((i, mops));
        } else {
            let (i, mops) = open.remove(c.choose(open.len() as u64) as usize);
            let outcome = *c.pick(&[
                Outcome::Ok,
                Outcome::Ok,
                Outcome::Ok,
                Outcome::Ok,
                Outcome::Info,
                Outcome::Fail,
            ]);
            push(
                &mut entries,
                Event::Complete {
                    invoke: i,
                    completion: Completion::new(outcome),
                    observed: Observed { mops, commit: CommitInfo::new(outcome) },
                },
            );
        }
    }
    entries
}
