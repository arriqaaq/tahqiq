use super::class::{allowed_labels, anti_labels, classify};
use super::csr::Graph;
use super::decide::{Found, Seed, prefer};
use super::labels::LabelSet;
use history::certificate::{CycleClass, Label};
use std::collections::BTreeMap;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Budget {
    Factor(usize),
    Steps(usize),
}
impl Default for Budget {
    fn default() -> Budget {
        Budget::Factor(4)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CycleStep {
    pub from: u32,
    pub to: u32,
    pub label: Label,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Witness {
    pub steps: Vec<CycleStep>,
    pub class: CycleClass,
    pub as_decided: bool,
    pub spent: usize,
}
#[derive(Debug, Clone, Copy)]
enum Mode {
    Plain { keep: LabelSet },
    Product { dependency: LabelSet, anti: LabelSet },
}
type Path = Vec<(u32, u32, Label)>;
struct Bfs {
    stamp: Vec<u32>,
    epoch: u32,
    parent: Vec<(u32, Label)>,
    dist: Vec<u32>,
    queue: Vec<u32>,
}
impl Bfs {
    fn new(nodes: usize) -> Bfs {
        Bfs {
            stamp: vec![0; nodes],
            epoch: 0,
            parent: vec![(0, Label::Ww); nodes],
            dist: vec![0; nodes],
            queue: Vec::new(),
        }
    }
    fn path(
        &mut self,
        g: &Graph,
        mode: Mode,
        start: u32,
        goal: u32,
        limit: Option<usize>,
        max_len: Option<usize>,
    ) -> (Option<Path>, usize) {
        self.epoch += 1;
        let e = self.epoch;
        self.queue.clear();
        self.queue.push(start);
        self.stamp[start as usize] = e;
        self.dist[start as usize] = 0;
        let mut head = 0;
        let mut steps = 0usize;
        while head < self.queue.len() {
            let node = self.queue[head];
            head += 1;
            let d = self.dist[node as usize];
            if max_len.is_some_and(|m| d as usize >= m) {
                continue;
            }
            let (v, state) = match mode {
                Mode::Plain { .. } => (node, 0),
                Mode::Product { .. } => (node / 2, node % 2),
            };
            for i in g.range(v) {
                steps += 1;
                if limit.is_some_and(|l| steps > l) {
                    return (None, steps);
                }
                let labels = g.labels(i);
                let w = g.target(i);
                let mut moves: [Option<(u32, Label)>; 2] = [None, None];
                match mode {
                    Mode::Plain { keep } => {
                        moves[0] = prefer(labels.intersect(keep)).map(|l| (w, l));
                    }
                    Mode::Product { dependency, anti } => {
                        moves[0] = prefer(labels.intersect(dependency)).map(|l| (w * 2, l));
                        if state == 0 {
                            moves[1] = prefer(labels.intersect(anti)).map(|l| (w * 2 + 1, l));
                        }
                    }
                }
                for (next, label) in moves.into_iter().flatten() {
                    if self.stamp[next as usize] == e {
                        continue;
                    }
                    self.stamp[next as usize] = e;
                    self.dist[next as usize] = d + 1;
                    self.parent[next as usize] = (node, label);
                    if next == goal {
                        let mut path = Vec::new();
                        let mut cur = goal;
                        while cur != start {
                            let (p, l) = self.parent[cur as usize];
                            path.push((p, cur, l));
                            cur = p;
                        }
                        path.reverse();
                        return (Some(path), steps);
                    }
                    self.queue.push(next);
                }
            }
        }
        (None, steps)
    }
}
#[must_use]
pub fn split_walk(walk: &[CycleStep]) -> Vec<Vec<CycleStep>> {
    let Some(first) = walk.first() else { return Vec::new() };
    let mut parts = Vec::new();
    let mut stack: Vec<CycleStep> = Vec::new();
    let mut vertices: Vec<u32> = vec![first.from];
    let mut at: BTreeMap<u32, usize> = BTreeMap::new();
    at.insert(first.from, 0);
    for &s in walk {
        stack.push(s);
        vertices.push(s.to);
        if let Some(&i) = at.get(&s.to) {
            let cycle = stack.split_off(i);
            for v in vertices.drain(i + 1..) {
                if v != s.to {
                    at.remove(&v);
                }
            }
            parts.push(cycle);
        } else {
            at.insert(s.to, vertices.len() - 1);
        }
    }
    parts
}
fn plan(class: CycleClass, seed: Seed) -> (Mode, u32, u32) {
    let keep = allowed_labels(class);
    let anti = anti_labels(class);
    match class.base {
        history::certificate::CycleBase::GNonadjacent => {
            (Mode::Product { dependency: keep.minus(anti), anti }, seed.to * 2 + 1, seed.from * 2)
        }
        history::certificate::CycleBase::GSingle => {
            (Mode::Plain { keep: keep.minus(anti) }, seed.to, seed.from)
        }
        _ => (Mode::Plain { keep }, seed.to, seed.from),
    }
}
fn through(class: CycleClass, seed: Seed, path: &[(u32, u32, Label)]) -> Vec<CycleStep> {
    let product = class.base == history::certificate::CycleBase::GNonadjacent;
    let vtx = |n: u32| if product { n / 2 } else { n };
    let mut walk = vec![CycleStep { from: seed.from, to: seed.to, label: seed.label }];
    walk.extend(path.iter().map(|&(a, b, l)| CycleStep { from: vtx(a), to: vtx(b), label: l }));
    walk
}
fn simple_cycle(walk: &[CycleStep], class: CycleClass) -> (Vec<CycleStep>, CycleClass) {
    let mut best: Option<(Vec<CycleStep>, CycleClass)> = None;
    for part in split_walk(walk) {
        let labels: Vec<Label> = part.iter().map(|s| s.label).collect();
        let Some(c) = classify(&labels) else { continue };
        let better = match &best {
            None => true,
            Some((b, bc)) => {
                let (pm, bm) = (c == class, *bc == class);
                (pm && !bm)
                    || (pm == bm && ((!pm && c.base < bc.base) || (pm && part.len() < b.len())))
            }
        };
        if better {
            best = Some((part, c));
        }
    }
    best.unwrap_or_else(|| (walk.to_vec(), class))
}
#[must_use]
pub fn witness(graph: &Graph, found: &Found, budget: Budget) -> Witness {
    let class = found.class;
    let product = class.base == history::certificate::CycleBase::GNonadjacent;
    let nodes = graph.vertices() as usize * if product { 2 } else { 1 };
    let mut bfs = Bfs::new(nodes);
    let allowance = match budget {
        Budget::Factor(k) => k.saturating_mul(found.cost),
        Budget::Steps(n) => n,
    };
    let mut spent = 0usize;
    let mut best: Option<(Vec<CycleStep>, CycleClass)> = None;
    for (i, &seed) in found.seeds.iter().enumerate() {
        let (mode, start, goal) = plan(class, seed);
        let limit = (i > 0).then(|| allowance.saturating_sub(spent));
        if limit == Some(0) {
            break;
        }
        let max_len = match &best {
            Some((b, _)) if b.len() <= 2 => break,
            Some((b, _)) => Some(b.len() - 2),
            None => None,
        };
        let (path, steps) = bfs.path(graph, mode, start, goal, limit, max_len);
        if i > 0 {
            spent += steps;
        }
        let Some(path) = path else { continue };
        let (cycle, c) = simple_cycle(&through(class, seed, &path), class);
        if best.as_ref().is_none_or(|(b, _)| cycle.len() < b.len()) {
            best = Some((cycle, c));
        }
    }
    let (steps, exact) = best.expect("a decided class has a seed with a cycle through it");
    Witness { as_decided: exact == class, class: exact, steps, spent }
}
