use super::model::Model;
use std::collections::{BTreeSet, HashSet};
pub const MEMO_BYTES: usize = 512 << 20;
#[derive(Debug, Clone)]
pub struct Op<I, O> {
    pub id: u64,
    pub call: u64,
    pub ret: Option<u64>,
    pub input: I,
    pub output: Option<O>,
    pub lazy: bool,
}
impl<I, O> Op<I, O> {
    pub fn optional(&self) -> bool {
        self.output.is_none()
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Linearizable(Vec<u64>),
    NotLinearizable { partial: Vec<u64>, stuck: Vec<u64> },
    Unknown { steps: u64 },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    op: usize,
    call: bool,
    time: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Bits {
    words: Vec<u64>,
    hash: u64,
}
fn zobrist(i: usize) -> u64 {
    let mut z = (i as u64).wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}
impl Bits {
    fn new(n: usize) -> Bits {
        Bits { words: vec![0; n.div_ceil(64)], hash: 0 }
    }
    fn flip(&mut self, i: usize) {
        self.words[i / 64] ^= 1 << (i % 64);
        self.hash ^= zobrist(i);
    }
    fn get(&self, i: usize) -> bool {
        self.words[i / 64] & (1 << (i % 64)) != 0
    }
}
struct List {
    entries: Vec<Entry>,
    next: Vec<Option<usize>>,
    prev: Vec<Option<usize>>,
    head: Option<usize>,
    pos: Vec<(usize, Option<usize>)>,
    returns: BTreeSet<usize>,
}
impl List {
    fn new<I, O>(ops: &[Op<I, O>]) -> List {
        let mut entries = Vec::with_capacity(2 * ops.len());
        for (i, o) in ops.iter().enumerate() {
            entries.push(Entry { op: i, call: true, time: o.call });
            if let Some(r) = o.ret {
                entries.push(Entry { op: i, call: false, time: r });
            }
        }
        entries.sort_by_key(|e| (e.time, !e.call, e.op));
        let n = entries.len();
        let mut pos = vec![(0, None); ops.len()];
        for (k, e) in entries.iter().enumerate() {
            if e.call {
                pos[e.op].0 = k;
            } else {
                pos[e.op].1 = Some(k);
            }
        }
        let returns = pos.iter().filter_map(|p| p.1).collect();
        List {
            entries,
            next: (0..n).map(|k| (k + 1 < n).then_some(k + 1)).collect(),
            prev: (0..n).map(|k| k.checked_sub(1)).collect(),
            head: (n > 0).then_some(0),
            pos,
            returns,
        }
    }
    fn unlink(&mut self, k: usize) {
        let (p, n) = (self.prev[k], self.next[k]);
        match p {
            Some(p) => self.next[p] = n,
            None => self.head = n,
        }
        if let Some(n) = n {
            self.prev[n] = p;
        }
    }
    fn relink(&mut self, k: usize) {
        let (p, n) = (self.prev[k], self.next[k]);
        match p {
            Some(p) => self.next[p] = Some(k),
            None => self.head = Some(k),
        }
        if let Some(n) = n {
            self.prev[n] = Some(k);
        }
    }
    fn lift(&mut self, op: usize) {
        if let Some(r) = self.pos[op].1 {
            self.unlink(r);
            self.returns.remove(&r);
        }
        self.unlink(self.pos[op].0);
    }
    fn callable(&self, op: usize) -> bool {
        self.returns.first().is_none_or(|&r| self.pos[op].0 < r)
    }
    fn unlift(&mut self, op: usize) {
        self.relink(self.pos[op].0);
        if let Some(r) = self.pos[op].1 {
            self.relink(r);
            self.returns.insert(r);
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Move {
    Call,
    Enabled { lazy: usize },
    AtReturn,
    Skip,
}
struct Frame<S> {
    entry: usize,
    op: usize,
    how: Move,
    states: BTreeSet<S>,
}
impl<S> Frame<S> {
    fn placed(&self) -> impl Iterator<Item = usize> {
        let (first, second) = match self.how {
            Move::Call | Move::AtReturn => (Some(self.op), None),
            Move::Enabled { lazy } => (Some(lazy), Some(self.op)),
            Move::Skip => (None, None),
        };
        first.into_iter().chain(second)
    }
}
pub fn search<M: Model>(model: &M, ops: &[Op<M::Input, M::Output>], budget: u64) -> Outcome {
    search_with(model, ops, budget, MEMO_BYTES)
}
fn step_all<M: Model>(
    model: &M,
    states: &BTreeSet<M::State>,
    op: &Op<M::Input, M::Output>,
) -> BTreeSet<M::State> {
    let mut next = BTreeSet::new();
    for s in states {
        next.extend(model.step(s, &op.input, op.output.as_ref()));
    }
    next
}
#[allow(clippy::too_many_lines)]
pub fn search_with<M: Model>(
    model: &M,
    ops: &[Op<M::Input, M::Output>],
    budget: u64,
    memo_bytes: usize,
) -> Outcome {
    let mut list = List::new(ops);
    let mut decided = Bits::new(ops.len());
    let mut states: BTreeSet<M::State> = model.init().into_iter().collect();
    let mut seen: HashSet<(Bits, BTreeSet<M::State>)> = HashSet::new();
    let mut stack: Vec<Frame<M::State>> = Vec::new();
    let mut best: (Vec<u64>, Vec<u64>) = (Vec::new(), Vec::new());
    let mut lazy: Vec<usize> =
        (0..ops.len()).filter(|&i| ops[i].lazy && ops[i].optional()).collect();
    lazy.sort_by_key(|&i| (ops[i].ret.is_none(), ops[i].ret, i));
    let mut entry = list.head;
    let mut placed_at_return: Option<usize> = None;
    let mut steps = 0u64;
    let mut memo = 0usize;
    let entry_bytes =
        |b: &Bits, states: usize| b.words.len() * 8 + states * std::mem::size_of::<M::State>() + 64;
    let order = |stack: &[Frame<M::State>]| -> Vec<u64> {
        stack.iter().flat_map(Frame::placed).map(|i| ops[i].id).collect()
    };
    loop {
        steps += 1;
        if steps > budget || memo > memo_bytes {
            return Outcome::Unknown { steps: steps - 1 };
        }
        let Some(k) = entry else {
            return Outcome::Linearizable(order(&stack));
        };
        let e = list.entries[k];
        let op = &ops[e.op];
        if e.call {
            if op.lazy && op.optional() {
                entry = list.next[k];
                continue;
            }
            let next = step_all(model, &states, op);
            if !next.is_empty() {
                let mut d = decided.clone();
                d.flip(e.op);
                if seen.insert((d.clone(), next.clone())) {
                    memo += entry_bytes(&d, next.len());
                    stack.push(Frame {
                        entry: k,
                        op: e.op,
                        how: Move::Call,
                        states: std::mem::replace(&mut states, next),
                    });
                    decided = d;
                    list.lift(e.op);
                    entry = list.head;
                    continue;
                }
            } else if let Some(&l) = lazy.iter().find(|&&l| !decided.get(l) && list.callable(l)) {
                let next = step_all(model, &step_all(model, &states, &ops[l]), op);
                if !next.is_empty() {
                    let mut d = decided.clone();
                    d.flip(l);
                    d.flip(e.op);
                    if seen.insert((d.clone(), next.clone())) {
                        memo += entry_bytes(&d, next.len());
                        stack.push(Frame {
                            entry: k,
                            op: e.op,
                            how: Move::Enabled { lazy: l },
                            states: std::mem::replace(&mut states, next),
                        });
                        decided = d;
                        list.lift(l);
                        list.lift(e.op);
                        entry = list.head;
                        continue;
                    }
                }
            }
            entry = list.next[k];
            continue;
        }
        if op.optional() && !decided.get(e.op) {
            let mut d = decided.clone();
            d.flip(e.op);
            if op.lazy && placed_at_return != Some(e.op) {
                let next = step_all(model, &states, op);
                if !next.is_empty() && seen.insert((d.clone(), next.clone())) {
                    memo += entry_bytes(&d, next.len());
                    stack.push(Frame {
                        entry: k,
                        op: e.op,
                        how: Move::AtReturn,
                        states: std::mem::replace(&mut states, next),
                    });
                    decided = d;
                    list.lift(e.op);
                    entry = list.head;
                    continue;
                }
            }
            placed_at_return = None;
            if seen.insert((d.clone(), states.clone())) {
                memo += entry_bytes(&d, states.len());
                stack.push(Frame { entry: k, op: e.op, how: Move::Skip, states: states.clone() });
                decided = d;
                list.lift(e.op);
                entry = list.head;
                continue;
            }
        }
        placed_at_return = None;
        let placed = order(&stack);
        if placed.len() >= best.0.len() {
            best = (placed, vec![op.id]);
        }
        loop {
            let Some(f) = stack.pop() else {
                return Outcome::NotLinearizable { partial: best.0, stuck: best.1 };
            };
            list.unlift(f.op);
            decided.flip(f.op);
            if let Move::Enabled { lazy } = f.how {
                list.unlift(lazy);
                decided.flip(lazy);
            }
            states = f.states;
            match f.how {
                Move::Call | Move::Enabled { .. } => {
                    entry = list.next[f.entry];
                    break;
                }
                Move::AtReturn => {
                    placed_at_return = Some(f.op);
                    entry = Some(f.entry);
                    break;
                }
                Move::Skip => {}
            }
        }
    }
}
