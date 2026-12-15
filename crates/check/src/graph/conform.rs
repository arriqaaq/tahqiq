use super::absent::{self, Absences, Dynamic, Nodes, Order};
use super::cert::{CertContext, view_cut};
use super::csr::Graph;
use super::labels::LabelSet;
use super::txn::TxnIx;
use history::Outcome;
use history::certificate::{InfoChoice, OrderRequirements, Schedule, SnapStep, ViewWitness};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoWitness {
    Violated,
    NotRequested,
    Cycle(String),
    Undecided { why: String, blame: Vec<TxnIx> },
}
impl std::fmt::Display for NoWitness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoWitness::Violated => write!(f, "a view has a violation"),
            NoWitness::NotRequested => write!(f, "no witness was requested"),
            NoWitness::Cycle(e) | NoWitness::Undecided { why: e, .. } => write!(f, "{e}"),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WitnessKind {
    Serial,
    Snapshot,
    Dependency { reads_from_earlier: bool },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WitnessSpec {
    pub kind: WitnessKind,
    pub require: OrderRequirements,
    pub scans: bool,
}
fn order_labels(r: OrderRequirements) -> LabelSet {
    if r.realtime {
        LabelSet::ORDER
    } else if r.process {
        LabelSet::PROCESS
    } else {
        LabelSet::EMPTY
    }
}
fn topological(
    n: usize,
    present: &[bool],
    edges: &[(usize, usize)],
    rank: &[u64],
) -> Option<Vec<usize>> {
    let mut indeg = vec![0u32; n];
    let mut out: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(a, b) in edges {
        out[a].push(b);
        indeg[b] += 1;
    }
    let mut ready: BinaryHeap<Reverse<(u64, usize)>> =
        (0..n).filter(|&v| present[v] && indeg[v] == 0).map(|v| Reverse((rank[v], v))).collect();
    let total = present.iter().filter(|&&p| p).count();
    let mut order = Vec::with_capacity(total);
    while let Some(Reverse((_, v))) = ready.pop() {
        order.push(v);
        for &w in &out[v] {
            indeg[w] -= 1;
            if indeg[w] == 0 {
                ready.push(Reverse((rank[w], w)));
            }
        }
    }
    (order.len() == total).then_some(order)
}
const ABSENCE_BUDGET: usize = 1 << 20;
type Edges = Vec<(usize, usize)>;
struct SerialNodes<'a>(&'a [bool]);
impl Nodes for SerialNodes<'_> {
    fn edge(&self, o: Order) -> (usize, usize) {
        (o.from.ix(), o.to.ix())
    }
    fn scheduled(&self, t: TxnIx) -> bool {
        self.0[t.ix()]
    }
    fn txn(&self, node: usize) -> TxnIx {
        TxnIx(u32::try_from(node).expect("fits"))
    }
}
struct SnapshotNodes<'a>(&'a [bool]);
impl Nodes for SnapshotNodes<'_> {
    fn edge(&self, o: Order) -> (usize, usize) {
        let (u, v) = (o.from.ix(), o.to.ix());
        if o.anti { (2 * u, 2 * v + 1) } else { (2 * u + 1, 2 * v) }
    }
    fn scheduled(&self, t: TxnIx) -> bool {
        self.0[t.ix()]
    }
    fn txn(&self, node: usize) -> TxnIx {
        TxnIx(u32::try_from(node / 2).expect("fits"))
    }
}
fn with_absences(
    n: usize,
    present: &[bool],
    mut edges: Edges,
    order: &[usize],
    absences: &Absences,
    nodes: &dyn Nodes,
) -> Result<Edges, NoWitness> {
    if absences.is_empty() {
        return Ok(edges);
    }
    let all: Vec<usize> = order.iter().copied().chain((0..n).filter(|&v| !present[v])).collect();
    let mut graph = Dynamic::new(&all, &edges);
    let chosen = absent::choose(&mut graph, absences, nodes, ABSENCE_BUDGET)
        .map_err(|r| NoWitness::Undecided { why: r.why, blame: r.blame })?;
    edges.extend(chosen);
    Ok(edges)
}
fn edges_with(graph: &Graph, keep: LabelSet, present: &[bool]) -> Vec<(usize, usize)> {
    graph
        .edges()
        .filter(|&(u, v, l)| l.meets(keep) && present[u as usize] && present[v as usize])
        .map(|(u, v, _)| (u as usize, v as usize))
        .collect()
}
pub fn view_witness(
    ctx: &CertContext<'_>,
    spec: &WitnessSpec,
    absences: &Absences,
) -> Result<ViewWitness, NoWitness> {
    let view = ctx.view;
    let g = &view.graph;
    let n = g.vertices() as usize;
    let txns = view.txns();
    let data = LabelSet::DEPENDENCY.union(LabelSet::ANTI);
    let mut has_data = vec![false; n];
    for (u, v, l) in g.edges() {
        if l.meets(data) {
            has_data[u as usize] = true;
            has_data[v as usize] = true;
        }
    }
    let at = |v: usize| txns.get(TxnIx(u32::try_from(v).expect("fits")));
    let commits: Vec<u64> = (0..n).map(|v| at(v).complete.unwrap_or(u64::MAX)).collect();
    let snapshot_rank: Vec<u64> =
        (0..2 * n).map(|x| if x % 2 == 0 { at(x / 2).op.0 } else { commits[x / 2] }).collect();
    let mut effective = vec![false; n];
    for &m in &view.members {
        let t = txns.get(TxnIx(m));
        let chosen = ctx.chosen && super::choosable(t, view.era);
        effective[m as usize] = match t.outcome {
            Outcome::Ok => true,
            Outcome::Info => has_data[m as usize] || chosen,
            Outcome::Fail => false,
        };
    }
    let order = order_labels(spec.require);
    let in_view = &view.in_view;
    let ops = |ixs: &[usize], effective: &[bool]| -> Vec<history::certificate::OpRef> {
        ixs.iter()
            .filter(|&&v| effective[v])
            .map(|&v| txns.get(TxnIx(u32::try_from(v).expect("fits"))).op)
            .collect()
    };
    let schedule = match spec.kind {
        WitnessKind::Serial => {
            let anti = if spec.scans { LabelSet::ANTI } else { LabelSet::ANTI_ITEM };
            let keep = LabelSet::DEPENDENCY.union(anti).union(order);
            let cycle = || {
                NoWitness::Cycle(
                    "the graph of dependencies, anti-dependencies and order edges has a cycle"
                        .into(),
                )
            };
            let edges = edges_with(g, keep, in_view);
            let t = topological(n, in_view, &edges, &commits).ok_or_else(cycle)?;
            let edges = with_absences(n, in_view, edges, &t, absences, &SerialNodes(&effective))?;
            let t = topological(n, in_view, &edges, &commits).ok_or_else(cycle)?;
            Schedule::Serial { order: ops(&t, &effective) }
        }
        WitnessKind::Dependency { reads_from_earlier } => {
            let base =
                if reads_from_earlier { LabelSet::DEPENDENCY } else { LabelSet::WRITE_WRITE };
            let t = topological(n, in_view, &edges_with(g, base.union(order), in_view), &commits)
                .ok_or_else(|| NoWitness::Cycle("the dependency graph has a cycle".into()))?;
            Schedule::Dependency { order: ops(&t, &effective), reads_from_earlier }
        }
        WitnessKind::Snapshot => {
            let mut present = vec![false; 2 * n];
            let mut edges: Vec<(usize, usize)> = Vec::new();
            for v in 0..n {
                if in_view[v] {
                    present[2 * v] = true;
                    present[2 * v + 1] = true;
                    edges.push((2 * v, 2 * v + 1));
                }
            }
            let dep = LabelSet::DEPENDENCY.union(order);
            let anti = if spec.scans { LabelSet::ANTI } else { LabelSet::ANTI_ITEM };
            for (u, v, l) in g.edges() {
                let (u, v) = (u as usize, v as usize);
                if !(in_view[u] && in_view[v]) {
                    continue;
                }
                if l.meets(dep) {
                    edges.push((2 * u + 1, 2 * v));
                }
                if l.meets(anti) {
                    edges.push((2 * u, 2 * v + 1));
                }
            }
            let cycle = || NoWitness::Cycle("the begin/commit graph has a cycle".into());
            let t = topological(2 * n, &present, &edges, &snapshot_rank).ok_or_else(cycle)?;
            let edges =
                with_absences(2 * n, &present, edges, &t, absences, &SnapshotNodes(&effective))?;
            let t = topological(2 * n, &present, &edges, &snapshot_rank).ok_or_else(cycle)?;
            let steps = t
                .into_iter()
                .filter(|&x| effective[x / 2])
                .map(|x| {
                    let op = txns.get(TxnIx(u32::try_from(x / 2).expect("fits"))).op;
                    if x % 2 == 0 { SnapStep::Begin(op) } else { SnapStep::Commit(op) }
                })
                .collect();
            Schedule::Snapshot { steps }
        }
    };
    let info = view
        .members
        .iter()
        .filter(|&&m| txns.get(TxnIx(m)).outcome == Outcome::Info)
        .map(|&m| {
            let t = txns.get(TxnIx(m));
            let choice = if effective[m as usize] {
                InfoChoice::Committed { returned: t.returned.clone() }
            } else {
                InfoChoice::Aborted
            };
            (t.op, choice)
        })
        .collect();
    let members: Vec<TxnIx> =
        (0..n).filter(|&v| effective[v]).map(|v| TxnIx(u32::try_from(v).expect("fits"))).collect();
    Ok(ViewWitness { view: view_cut(ctx, &members), info, require: spec.require, schedule })
}
