use super::txn::TxnIx;
use std::collections::BTreeSet;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Order {
    pub from: TxnIx,
    pub to: TxnIx,
    pub anti: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Write {
    pub t: TxnIx,
    pub present: bool,
    pub completed: u64,
    pub saw: Saw,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Saw {
    Nothing,
    Absent,
    Left(TxnIx),
}
impl Saw {
    fn follows(self, prev: Option<Write>) -> bool {
        match self {
            Saw::Nothing => true,
            Saw::Absent => prev.is_none_or(|p| !p.present),
            Saw::Left(u) => prev.is_some_and(|p| p.present && p.t == u),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KeyAbsences {
    pub writers: Vec<Write>,
    pub readers: Vec<(TxnIx, u64)>,
}
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Absences {
    pub fixed: Vec<Order>,
    pub keys: Vec<KeyAbsences>,
}
impl Absences {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fixed.is_empty() && self.keys.is_empty()
    }
}
pub(crate) trait Nodes {
    fn edge(&self, o: Order) -> (usize, usize);
    fn scheduled(&self, t: TxnIx) -> bool;
    fn txn(&self, node: usize) -> TxnIx;
}
pub(crate) struct Dynamic {
    position: Vec<usize>,
    out: Vec<Vec<usize>>,
    into: Vec<Vec<usize>>,
    added: Vec<(usize, usize)>,
    mark: Vec<u32>,
    generation: u32,
}
impl Dynamic {
    pub(crate) fn new(order: &[usize], edges: &[(usize, usize)]) -> Dynamic {
        let n = order.len();
        let mut position = vec![0; n];
        for (i, &v) in order.iter().enumerate() {
            position[v] = i;
        }
        let mut out = vec![Vec::new(); n];
        let mut into = vec![Vec::new(); n];
        for &(a, b) in edges {
            out[a].push(b);
            into[b].push(a);
        }
        Dynamic { position, out, into, added: Vec::new(), mark: vec![0; n], generation: 0 }
    }
    pub(crate) fn len(&self) -> usize {
        self.added.len()
    }
    pub(crate) fn add(&mut self, a: usize, b: usize) -> bool {
        if a == b {
            return false;
        }
        let (lo, hi) = (self.position[b], self.position[a]);
        if lo > hi {
            self.push(a, b);
            return true;
        }
        self.generation += 1;
        let Some(forward) = self.reach(b, a, hi, true) else { return false };
        let backward = self.reach(a, usize::MAX, lo, false).unwrap_or_default();
        let mut slots: Vec<usize> =
            forward.iter().chain(&backward).map(|&v| self.position[v]).collect();
        slots.sort_unstable();
        let by_position = |v: &[usize], p: &[usize]| {
            let mut v = v.to_vec();
            v.sort_unstable_by_key(|&x| p[x]);
            v
        };
        let moved: Vec<usize> = by_position(&backward, &self.position)
            .into_iter()
            .chain(by_position(&forward, &self.position))
            .collect();
        for (v, slot) in moved.into_iter().zip(slots) {
            self.position[v] = slot;
        }
        self.push(a, b);
        true
    }
    pub(crate) fn path(&self, from: usize, to: usize) -> Option<Vec<usize>> {
        let mut prev = vec![usize::MAX; self.out.len()];
        prev[from] = from;
        let mut queue = std::collections::VecDeque::from([from]);
        while let Some(v) = queue.pop_front() {
            if v == to {
                let mut path = vec![to];
                let mut x = to;
                while x != from {
                    x = prev[x];
                    path.push(x);
                }
                path.reverse();
                return Some(path);
            }
            for &w in &self.out[v] {
                if prev[w] == usize::MAX {
                    prev[w] = v;
                    queue.push_back(w);
                }
            }
        }
        None
    }
    pub(crate) fn truncate(&mut self, len: usize) {
        while self.added.len() > len {
            let (a, b) = self.added.pop().expect("an added edge");
            self.out[a].pop();
            self.into[b].pop();
        }
    }
    fn push(&mut self, a: usize, b: usize) {
        self.out[a].push(b);
        self.into[b].push(a);
        self.added.push((a, b));
    }
    fn reach(
        &mut self,
        from: usize,
        stop: usize,
        bound: usize,
        forward: bool,
    ) -> Option<Vec<usize>> {
        let mut seen = vec![from];
        let mut stack = vec![from];
        self.mark[from] = self.generation;
        while let Some(v) = stack.pop() {
            let next = if forward { &self.out[v] } else { &self.into[v] };
            for &w in next {
                if w == stop {
                    return None;
                }
                let within =
                    if forward { self.position[w] <= bound } else { self.position[w] >= bound };
                if within && self.mark[w] != self.generation {
                    self.mark[w] = self.generation;
                    seen.push(w);
                    stack.push(w);
                }
            }
        }
        Some(seen)
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refused {
    pub(crate) why: String,
    pub(crate) blame: Vec<TxnIx>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stretch {
    from: Option<Write>,
    until: Option<Write>,
}
fn stretches(chain: &[Write]) -> Vec<Stretch> {
    let mut out = Vec::new();
    let mut open = Some(None);
    for &w in chain {
        match (open, w.present) {
            (Some(from), true) => {
                out.push(Stretch { from, until: Some(w) });
                open = None;
            }
            (None, false) => open = Some(Some(w)),
            _ => {}
        }
    }
    if let Some(from) = open {
        out.push(Stretch { from, until: None });
    }
    out
}
fn ordered(stretches: &[Stretch], at: u64) -> Vec<Stretch> {
    let opened = |s: &Stretch| s.from.map_or(0, |w| w.completed);
    let (mut before, mut after): (Vec<Stretch>, Vec<Stretch>) =
        stretches.iter().copied().partition(|s| opened(s) < at);
    before.reverse();
    after.sort_by_key(opened);
    before.into_iter().chain(after).collect()
}
fn add(graph: &mut Dynamic, nodes: &dyn Nodes, o: Order) -> bool {
    if !(nodes.scheduled(o.from) && nodes.scheduled(o.to)) {
        return true;
    }
    let (a, b) = nodes.edge(o);
    graph.add(a, b)
}
fn chain(graph: &mut Dynamic, nodes: &dyn Nodes, writers: &[Write]) -> Result<Vec<Write>, Refused> {
    let mut chain: Vec<Write> = Vec::new();
    let mut waiting: Vec<Write> = Vec::new();
    for &w in writers.iter().filter(|w| nodes.scheduled(w.t)) {
        if !place(graph, nodes, &mut chain, w) {
            waiting.push(w);
            continue;
        }
        while let Some(i) = waiting.iter().position(|&x| place(graph, nodes, &mut chain, x)) {
            waiting.remove(i);
        }
    }
    let Some(&w) = waiting.first() else { return Ok(chain) };
    let mut blame = vec![w.t];
    for i in 0..=chain.len() {
        let prev = i.checked_sub(1).map(|j| chain[j]);
        if w.saw.follows(prev) {
            blame.extend(chain.get(i).or(prev.as_ref()).map(|x| x.t));
        }
    }
    blame.extend(chain.last().map(|l| l.t));
    let mut seen = BTreeSet::new();
    blame.retain(|t| seen.insert(*t));
    Err(Refused {
        why: "a writer of a key has no place among its other writers that keeps the graph \
              acyclic and each writer reading what the one before left"
            .to_string(),
        blame,
    })
}
fn place(graph: &mut Dynamic, nodes: &dyn Nodes, chain: &mut Vec<Write>, w: Write) -> bool {
    let dep = |from: Write, to: Write| Order { from: from.t, to: to.t, anti: false };
    for i in (0..=chain.len()).rev() {
        let prev = i.checked_sub(1).map(|j| chain[j]);
        let next = chain.get(i).copied();
        if !w.saw.follows(prev) || next.is_some_and(|n| !n.saw.follows(Some(w))) {
            continue;
        }
        let before = graph.len();
        if prev.is_none_or(|p| add(graph, nodes, dep(p, w)))
            && next.is_none_or(|n| add(graph, nodes, dep(w, n)))
        {
            chain.insert(i, w);
            return true;
        }
        graph.truncate(before);
    }
    false
}
struct Variable {
    reader: TxnIx,
    candidates: Vec<Stretch>,
}
fn orders(reader: TxnIx, s: Stretch) -> Vec<Order> {
    let mut out = Vec::new();
    if let Some(w) = s.from {
        out.push(Order { from: w.t, to: reader, anti: false });
    }
    if let Some(w) = s.until {
        out.push(Order { from: reader, to: w.t, anti: true });
    }
    out
}
pub(crate) fn choose(
    graph: &mut Dynamic,
    absences: &Absences,
    nodes: &dyn Nodes,
    budget: usize,
) -> Result<Vec<(usize, usize)>, Refused> {
    for &o in &absences.fixed {
        if !add(graph, nodes, o) {
            return Err(Refused {
                why: "a delete's order, the first named before the second, closes a cycle"
                    .to_string(),
                blame: vec![o.from, o.to],
            });
        }
    }
    let mut vars: Vec<Variable> = Vec::new();
    for key in &absences.keys {
        let chain = chain(graph, nodes, &key.writers)?;
        let all = stretches(&chain);
        for &(reader, at) in key.readers.iter().filter(|(r, _)| nodes.scheduled(*r)) {
            vars.push(Variable { reader, candidates: ordered(&all, at) });
        }
    }
    vars.sort_by_key(|v| v.reader);
    let mut levels: Vec<(usize, usize)> = Vec::with_capacity(vars.len());
    let mut tried = 0usize;
    let mut next = 0;
    let mut blame: Vec<TxnIx> = Vec::new();
    while levels.len() < vars.len() {
        let v = &vars[levels.len()];
        let mut placed = false;
        while next < v.candidates.len() {
            let c = v.candidates[next];
            next += 1;
            tried += 1;
            if tried > budget {
                return Err(Refused {
                    why: format!("no choice of absences within {budget} tried"),
                    blame,
                });
            }
            let before = graph.len();
            if orders(v.reader, c).into_iter().all(|o| add(graph, nodes, o)) {
                levels.push((next, before));
                placed = true;
                break;
            }
            graph.truncate(before);
        }
        if placed {
            next = 0;
            continue;
        }
        if blame.is_empty() {
            blame.push(v.reader);
            for o in v.candidates.iter().flat_map(|&c| orders(v.reader, c)) {
                let (a, b) = nodes.edge(o);
                for x in graph.path(b, a).into_iter().flatten() {
                    let t = nodes.txn(x);
                    if !blame.contains(&t) {
                        blame.push(t);
                    }
                }
            }
        }
        let Some((resume, before)) = levels.pop() else {
            return Err(Refused {
                why: "no absence a read saw keeps the graph acyclic".to_string(),
                blame,
            });
        };
        graph.truncate(before);
        next = resume;
    }
    Ok(graph.added.clone())
}
