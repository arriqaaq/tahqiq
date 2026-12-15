use crate::Nanos;
use random::Choices;
use std::fmt;
use std::sync::Arc;
use types::{NodeId, ProcessId, WorkerId};
#[derive(Clone, Default)]
pub struct WorkerSet {
    words: Vec<u64>,
}
impl WorkerSet {
    #[must_use]
    pub fn new() -> WorkerSet {
        WorkerSet::default()
    }
    #[must_use]
    pub fn first(n: u32) -> WorkerSet {
        let mut s = WorkerSet { words: vec![0; words_for(n)] };
        for (i, w) in s.words.iter_mut().enumerate() {
            let lo = i as u64 * 64;
            let hi = u64::from(n).min(lo + 64);
            *w = if hi - lo == 64 { u64::MAX } else { (1u64 << (hi - lo)) - 1 };
        }
        s
    }
    #[must_use]
    pub fn one(w: WorkerId) -> WorkerSet {
        let mut s = WorkerSet::new();
        s.insert(w);
        s
    }
    #[must_use]
    pub fn contains(&self, w: WorkerId) -> bool {
        let (i, bit) = locate(w);
        self.words.get(i).is_some_and(|word| word & bit != 0)
    }
    pub fn insert(&mut self, w: WorkerId) {
        let (i, bit) = locate(w);
        if self.words.len() <= i {
            self.words.resize(i + 1, 0);
        }
        self.words[i] |= bit;
    }
    pub fn remove(&mut self, w: WorkerId) {
        let (i, bit) = locate(w);
        if let Some(word) = self.words.get_mut(i) {
            *word &= !bit;
        }
    }
    #[must_use]
    pub fn len(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|&w| w == 0)
    }
    #[must_use]
    pub fn intersection(&self, other: &WorkerSet) -> WorkerSet {
        WorkerSet { words: self.words.iter().zip(&other.words).map(|(a, b)| a & b).collect() }
    }
    #[must_use]
    pub fn difference(&self, other: &WorkerSet) -> WorkerSet {
        let words = self
            .words
            .iter()
            .enumerate()
            .map(|(i, a)| a & !other.words.get(i).copied().unwrap_or(0))
            .collect();
        WorkerSet { words }
    }
    #[must_use]
    pub fn is_subset(&self, other: &WorkerSet) -> bool {
        self.words
            .iter()
            .enumerate()
            .all(|(i, a)| a & !other.words.get(i).copied().unwrap_or(0) == 0)
    }
    #[must_use]
    pub fn nth(&self, i: usize) -> Option<WorkerId> {
        self.iter().nth(i)
    }
    #[must_use]
    pub fn first_member(&self) -> Option<WorkerId> {
        self.iter().next()
    }
    pub fn iter(&self) -> impl Iterator<Item = WorkerId> + '_ {
        self.words.iter().enumerate().flat_map(|(i, &word)| {
            let mut rest = word;
            std::iter::from_fn(move || {
                if rest == 0 {
                    return None;
                }
                let bit = rest.trailing_zeros();
                rest &= rest - 1;
                Some(WorkerId(u32::try_from(i * 64).unwrap_or(u32::MAX) + bit))
            })
        })
    }
}
fn words_for(n: u32) -> usize {
    (n as usize).div_ceil(64)
}
fn locate(w: WorkerId) -> (usize, u64) {
    ((w.0 / 64) as usize, 1u64 << (w.0 % 64))
}
impl PartialEq for WorkerSet {
    fn eq(&self, other: &WorkerSet) -> bool {
        self.is_subset(other) && other.is_subset(self)
    }
}
impl Eq for WorkerSet {}
impl fmt::Debug for WorkerSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter().map(|w| w.0)).finish()
    }
}
impl FromIterator<WorkerId> for WorkerSet {
    fn from_iter<I: IntoIterator<Item = WorkerId>>(iter: I) -> WorkerSet {
        let mut s = WorkerSet::new();
        for w in iter {
            s.insert(w);
        }
        s
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TopologyKind {
    Embedded,
    Cluster,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Topology {
    kind: TopologyKind,
    nodes: u32,
    binding: Option<Vec<NodeId>>,
}
impl Topology {
    #[must_use]
    pub fn embedded(nodes: u32) -> Topology {
        Topology { kind: TopologyKind::Embedded, nodes, binding: None }
    }
    #[must_use]
    pub fn cluster(nodes: u32) -> Topology {
        Topology { kind: TopologyKind::Cluster, nodes, binding: None }
    }
    #[must_use]
    pub fn with_binding(mut self, binding: Vec<NodeId>) -> Topology {
        self.binding = Some(binding);
        self
    }
    #[must_use]
    pub fn kind(&self) -> TopologyKind {
        self.kind
    }
    #[must_use]
    pub fn nodes(&self) -> u32 {
        self.nodes
    }
    pub fn node_ids(&self) -> impl Iterator<Item = NodeId> + use<> {
        (0..self.nodes).map(NodeId)
    }
    fn bind(&self, clients: u32) -> Vec<Option<NodeId>> {
        let mut out: Vec<Option<NodeId>> = match &self.binding {
            Some(b) => {
                assert_eq!(b.len(), clients as usize, "a binding names one node per client worker");
                assert!(b.iter().all(|n| n.0 < self.nodes), "a binding names a missing node");
                b.iter().copied().map(Some).collect()
            }
            None if self.nodes == 0 => vec![None; clients as usize],
            None => (0..clients).map(|w| Some(NodeId(w % self.nodes))).collect(),
        };
        out.push(None);
        out
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NodeState {
    Down,
    Launching,
    Ready,
}
#[derive(Debug, Clone)]
struct Shared {
    clients: u32,
    processes: Vec<ProcessId>,
    binding: Vec<Option<NodeId>>,
    nodes: Vec<NodeState>,
    topology: Topology,
}
#[derive(Debug, Clone)]
pub struct Ctx {
    time: Nanos,
    all: WorkerSet,
    free: WorkerSet,
    shared: Arc<Shared>,
}
impl Ctx {
    #[must_use]
    pub fn new(topology: Topology, clients: u32) -> Ctx {
        let total = clients + 1;
        let shared = Shared {
            clients,
            processes: (0..u64::from(total)).map(ProcessId).collect(),
            binding: topology.bind(clients),
            nodes: vec![NodeState::Ready; topology.nodes() as usize],
            topology,
        };
        let all = WorkerSet::first(total);
        Ctx { time: 0, free: all.clone(), all, shared: Arc::new(shared) }
    }
    #[must_use]
    pub fn time(&self) -> Nanos {
        self.time
    }
    #[must_use]
    pub fn workers(&self) -> &WorkerSet {
        &self.all
    }
    #[must_use]
    pub fn free(&self) -> &WorkerSet {
        &self.free
    }
    #[must_use]
    pub fn is_free(&self, w: WorkerId) -> bool {
        self.free.contains(w)
    }
    #[must_use]
    pub fn all_free(&self) -> bool {
        self.all.is_subset(&self.free)
    }
    pub fn some_free(&self, rng: &mut Choices) -> Option<WorkerId> {
        match self.free.len() {
            0 => None,
            1 => self.free.first_member(),
            n => self.free.nth(usize::try_from(rng.choose(n as u64)).unwrap_or(0)),
        }
    }
    #[must_use]
    pub fn clients(&self) -> u32 {
        self.shared.clients
    }
    #[must_use]
    pub fn worker_count(&self) -> u32 {
        self.shared.clients + 1
    }
    #[must_use]
    pub fn fault_worker(&self) -> WorkerId {
        WorkerId(self.shared.clients)
    }
    #[must_use]
    pub fn process(&self, w: WorkerId) -> ProcessId {
        self.shared.processes[w.0 as usize]
    }
    #[must_use]
    pub fn worker_of(&self, p: ProcessId) -> WorkerId {
        p.worker(self.worker_count())
    }
    #[must_use]
    pub fn node_of(&self, w: WorkerId) -> Option<NodeId> {
        self.shared.binding.get(w.0 as usize).copied().flatten()
    }
    #[must_use]
    pub fn node_state(&self, n: NodeId) -> NodeState {
        self.shared.nodes[n.0 as usize]
    }
    #[must_use]
    pub fn topology(&self) -> &Topology {
        &self.shared.topology
    }
    #[must_use]
    pub fn restrict(&self, keep: &WorkerSet) -> Ctx {
        Ctx {
            time: self.time,
            all: self.all.intersection(keep),
            free: self.free.intersection(keep),
            shared: Arc::clone(&self.shared),
        }
    }
    #[must_use]
    pub fn restrict_by(&self, keep: impl Fn(&Ctx, WorkerId) -> bool) -> Ctx {
        let set: WorkerSet = self.all.iter().filter(|&w| keep(self, w)).collect();
        self.restrict(&set)
    }
    #[must_use]
    pub fn at(&self, time: Nanos) -> Ctx {
        Ctx { time, ..self.clone() }
    }
}
impl Ctx {
    pub(crate) fn set_time(&mut self, time: Nanos) {
        self.time = time;
    }
    pub(crate) fn busy(&mut self, w: WorkerId) {
        self.free.remove(w);
    }
    pub(crate) fn release(&mut self, w: WorkerId) {
        if self.all.contains(w) {
            self.free.insert(w);
        }
    }
    pub(crate) fn fresh_past(&mut self, used: ProcessId) {
        let total = self.worker_count();
        let shared = Arc::make_mut(&mut self.shared);
        for p in &mut shared.processes {
            while p.0 <= used.0 {
                *p = p.renumbered(total);
            }
        }
    }
    pub(crate) fn renumber(&mut self, w: WorkerId) {
        let total = self.worker_count();
        let shared = Arc::make_mut(&mut self.shared);
        let p = &mut shared.processes[w.0 as usize];
        *p = p.renumbered(total);
    }
    pub(crate) fn set_node(&mut self, n: NodeId, state: NodeState) {
        let shared = Arc::make_mut(&mut self.shared);
        shared.nodes[n.0 as usize] = state;
    }
    pub(crate) fn replace_node(&mut self, old: NodeId, by: NodeId) {
        let shared = Arc::make_mut(&mut self.shared);
        if shared.nodes.len() <= by.0 as usize {
            shared.nodes.resize(by.0 as usize + 1, NodeState::Down);
        }
        shared.topology.nodes = shared.topology.nodes.max(by.0 + 1);
        for b in &mut shared.binding {
            if *b == Some(old) {
                *b = Some(by);
            }
        }
        shared.nodes[old.0 as usize] = NodeState::Down;
    }
}
