use super::class::{all_classes, allowed_labels, anti_labels, implies};
use super::csr::Graph;
use super::labels::LabelSet;
use super::scc::{Components, Filtered, Succ, tarjan};
use history::certificate::{CycleBase, CycleClass, Label, OrderKind};
use std::collections::{BTreeMap, BTreeSet};
pub const SEED_CAP: usize = 4096;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Seed {
    pub from: u32,
    pub to: u32,
    pub label: Label,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub class: CycleClass,
    pub seeds: Vec<Seed>,
    pub cost: usize,
}
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Decision {
    pub found: Vec<Found>,
    pub existing: BTreeSet<CycleClass>,
    pub masked: Vec<CycleClass>,
    pub decided: BTreeSet<CycleClass>,
}
impl Decision {
    #[must_use]
    pub fn hidden(&self, forbidden: &BTreeSet<CycleClass>) -> Vec<CycleClass> {
        self.masked.iter().copied().filter(|&m| forbidden.iter().any(|&f| implies(m, f))).collect()
    }
    #[must_use]
    pub fn violates(&self, forbidden: &BTreeSet<CycleClass>) -> bool {
        self.existing.iter().any(|&e| forbidden.iter().any(|&f| implies(e, f)))
    }
}
#[must_use]
pub fn needed(want: &BTreeSet<CycleClass>) -> BTreeSet<CycleClass> {
    let all = all_classes();
    let mut n: BTreeSet<CycleClass> =
        all.iter().copied().filter(|&y| want.iter().any(|&x| implies(y, x))).collect();
    let orders: Vec<OrderKind> = n
        .iter()
        .filter(|c| matches!(c.base, CycleBase::GNonadjacent | CycleBase::G2))
        .map(|c| c.order)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    for o in orders {
        let g1c = CycleClass { base: CycleBase::G1c, item: false, order: o };
        n.extend(all.iter().copied().filter(|&y| implies(y, g1c)));
    }
    n
}
#[must_use]
pub fn prefer(labels: LabelSet) -> Option<Label> {
    const ORDER: [Label; 8] = [
        Label::Ww,
        Label::Wr,
        Label::Wwp,
        Label::Wrp,
        Label::Process,
        Label::Realtime,
        Label::Rw,
        Label::Rwp,
    ];
    ORDER.into_iter().find(|l| labels.contains(*l))
}
#[derive(Debug, Clone, Copy)]
pub struct NonAdjacent<'a> {
    pub graph: &'a Graph,
    pub dependency: LabelSet,
    pub anti: LabelSet,
}
impl Succ for NonAdjacent<'_> {
    fn nodes(&self) -> usize {
        self.graph.vertices() as usize * 2
    }
    fn slots(&self, v: usize) -> usize {
        self.graph.range(u32::try_from(v / 2).expect("fits")).len() * 2
    }
    fn nth(&self, v: usize, slot: usize) -> Option<usize> {
        let u = u32::try_from(v / 2).expect("fits");
        let i = self.graph.range(u).start + slot / 2;
        let l = self.graph.labels(i);
        let w = self.graph.target(i) as usize;
        if slot.is_multiple_of(2) {
            l.meets(self.dependency).then_some(w * 2)
        } else {
            (v.is_multiple_of(2) && l.meets(self.anti)).then_some(w * 2 + 1)
        }
    }
}
struct Scc {
    comps: Components,
    members: Vec<u32>,
    off: Vec<usize>,
}
impl Scc {
    fn new(comps: Components) -> Scc {
        let (members, off) = comps.members();
        Scc { comps, members, off }
    }
    fn of(&self, c: u32) -> &[u32] {
        &self.members[self.off[c as usize]..self.off[c as usize + 1]]
    }
}
struct Decider<'g> {
    g: &'g Graph,
    cache: BTreeMap<u8, Scc>,
}
impl<'g> Decider<'g> {
    fn scc(&mut self, keep: LabelSet) -> &Scc {
        let g = self.g;
        self.cache
            .entry(keep.bits())
            .or_insert_with(|| Scc::new(tarjan(&Filtered { graph: g, keep })))
    }
    fn intra_edges(&mut self, keep: LabelSet, seed_on: LabelSet) -> Vec<Seed> {
        let g = self.g;
        let s = self.scc(keep);
        let mut out = Vec::new();
        'outer: for u in 0..g.vertices() {
            let cu = s.comps.comp[u as usize];
            if !s.comps.is_cyclic(cu) {
                continue;
            }
            for (v, l) in g.out(u) {
                let l = l.intersect(keep).intersect(seed_on);
                if s.comps.comp[v as usize] == cu
                    && let Some(label) = prefer(l)
                {
                    out.push(Seed { from: u, to: v, label });
                    if out.len() >= SEED_CAP {
                        break 'outer;
                    }
                }
            }
        }
        out
    }
    fn cost(&mut self, keep: LabelSet, v: u32) -> usize {
        let g = self.g;
        let s = self.scc(keep);
        let c = s.comps.comp[v as usize];
        s.of(c).iter().map(|&x| 1 + g.range(x).len()).sum()
    }
    fn found(&mut self, class: CycleClass, keep: LabelSet, seeds: Vec<Seed>) -> Option<Found> {
        let first = seeds.first()?;
        let cost = self.cost(keep, first.from);
        Some(Found { class, seeds, cost })
    }
    fn cyclic(&mut self, class: CycleClass) -> Option<Found> {
        let keep = allowed_labels(class);
        let seeds = self.intra_edges(keep, keep);
        self.found(class, keep, seeds)
    }
    fn anti_in_scc(&mut self, class: CycleClass) -> Option<Found> {
        let keep = allowed_labels(class);
        let seeds = self.intra_edges(keep, anti_labels(class));
        self.found(class, keep, seeds)
    }
    fn nonadjacent(&mut self, class: CycleClass) -> Option<Found> {
        let keep = allowed_labels(class);
        let anti = anti_labels(class);
        let product = NonAdjacent { graph: self.g, dependency: keep.minus(anti), anti };
        let comps = tarjan(&product);
        let mut seeds = Vec::new();
        'outer: for u in 0..self.g.vertices() {
            for (v, l) in self.g.out(u) {
                let l = l.intersect(anti);
                let (a, b) = (2 * u as usize, 2 * v as usize + 1);
                if !l.is_empty()
                    && comps.comp[a] == comps.comp[b]
                    && comps.is_cyclic(comps.comp[a])
                    && let Some(label) = prefer(l)
                {
                    seeds.push(Seed { from: u, to: v, label });
                    if seeds.len() >= SEED_CAP {
                        break 'outer;
                    }
                }
            }
        }
        let first = *seeds.first()?;
        let c = comps.comp[2 * first.from as usize];
        let (flat, off) = comps.members();
        let cost = flat[off[c as usize]..off[c as usize + 1]]
            .iter()
            .map(|&x| 1 + self.g.range(x / 2).len() * 2)
            .sum();
        Some(Found { class, seeds, cost })
    }
    fn single(&mut self, class: CycleClass) -> Option<Found> {
        let keep = allowed_labels(class);
        let anti = anti_labels(class);
        let dep = keep.minus(anti);
        let g = self.g;
        let candidates = {
            let s = self.scc(keep);
            let mut v: Vec<(u32, u32, Label)> = Vec::new();
            for u in 0..g.vertices() {
                let cu = s.comps.comp[u as usize];
                if !s.comps.is_cyclic(cu) {
                    continue;
                }
                for (w, l) in g.out(u) {
                    if s.comps.comp[w as usize] == cu
                        && let Some(label) = prefer(l.intersect(anti))
                    {
                        v.push((u, w, label));
                    }
                }
            }
            v
        };
        if candidates.is_empty() {
            return None;
        }
        let d = self.scc(dep);
        let mut positive: Vec<Seed> = Vec::new();
        let mut hard: Vec<(u32, u32, Label)> = Vec::new();
        for &(u, v, label) in &candidates {
            let (cu, cv) = (d.comps.comp[u as usize], d.comps.comp[v as usize]);
            if cu == cv {
                positive.push(Seed { from: u, to: v, label });
            } else if cv > cu {
                hard.push((u, v, label));
            }
        }
        if positive.is_empty() {
            hard.sort_by_key(|&(u, v, _)| {
                (core::cmp::Reverse(d.comps.comp[v as usize]), d.comps.comp[u as usize], u, v)
            });
            let mut mask = vec![0u64; d.comps.count as usize];
            for batch in hard.chunks(64) {
                let comp = |x: u32| d.comps.comp[x as usize] as usize;
                let hi = batch.iter().map(|&(_, v, _)| comp(v)).max().unwrap_or(0);
                let lo = batch.iter().map(|&(u, _, _)| comp(u)).min().unwrap_or(0);
                for (j, &(_, v, _)) in batch.iter().enumerate() {
                    mask[comp(v)] |= 1u64 << j;
                }
                for c in (lo..=hi).rev() {
                    let m = mask[c];
                    if m == 0 {
                        continue;
                    }
                    for &x in d.of(u32::try_from(c).expect("fits")) {
                        for (y, l) in g.out(x) {
                            let cy = comp(y);
                            if cy != c && cy >= lo && l.meets(dep) {
                                mask[cy] |= m;
                            }
                        }
                    }
                }
                for (j, &(u, v, label)) in batch.iter().enumerate() {
                    if mask[comp(u)] >> j & 1 == 1 {
                        positive.push(Seed { from: u, to: v, label });
                    }
                }
                mask[lo..=hi].fill(0);
                if !positive.is_empty() {
                    break;
                }
            }
        }
        positive.sort_unstable();
        positive.truncate(SEED_CAP);
        let first = *positive.first()?;
        let cost = self.cost(keep, first.from);
        Some(Found { class, seeds: positive, cost })
    }
    fn raw(&mut self, class: CycleClass) -> Option<Found> {
        match class.base {
            CycleBase::G0 | CycleBase::G1c => self.cyclic(class),
            CycleBase::GSingle => self.single(class),
            CycleBase::GNonadjacent => self.nonadjacent(class),
            CycleBase::G2 => self.anti_in_scc(class),
        }
    }
}
#[must_use]
pub fn snapshot_violation(graph: &Graph, order: OrderKind) -> bool {
    let dependency = LabelSet::DEPENDENCY.union(super::class::order_labels(order));
    tarjan(&NonAdjacent { graph, dependency, anti: LabelSet::ANTI }).any_cycle()
}
#[must_use]
pub fn close_forbidden(forbid: &BTreeSet<CycleClass>) -> BTreeSet<CycleClass> {
    let mut out = forbid.clone();
    for f in forbid {
        if matches!(f.base, CycleBase::GSingle | CycleBase::GNonadjacent | CycleBase::G2) {
            for base in [CycleBase::G0, CycleBase::G1c] {
                out.insert(CycleClass { base, item: false, order: f.order });
            }
        }
    }
    out
}
#[must_use]
pub fn decide(graph: &Graph, want: &BTreeSet<CycleClass>) -> Decision {
    let decided = needed(want);
    let mut d = Decider { g: graph, cache: BTreeMap::new() };
    let mut out = Decision { decided: decided.clone(), ..Decision::default() };
    for class in all_classes() {
        if !decided.contains(&class) {
            continue;
        }
        if out.existing.iter().any(|&y| implies(y, class)) {
            out.existing.insert(class);
            continue;
        }
        if matches!(class.base, CycleBase::GNonadjacent | CycleBase::G2) {
            let g1c = CycleClass { base: CycleBase::G1c, item: false, order: class.order };
            if out.existing.contains(&g1c) {
                out.masked.push(class);
                continue;
            }
        }
        if let Some(f) = d.raw(class) {
            out.existing.insert(class);
            out.found.push(f);
        }
    }
    out
}
