use super::labels::LabelSet;
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Graph {
    n: u32,
    off: Vec<u32>,
    to: Vec<u32>,
    lab: Vec<LabelSet>,
}
impl Graph {
    #[must_use]
    pub fn new(n: u32, mut edges: Vec<(u32, u32, LabelSet)>) -> Graph {
        edges.retain(|e| !e.2.is_empty());
        edges.sort_unstable_by_key(|e| (e.0, e.1));
        let mut off = vec![0u32; n as usize + 1];
        let mut to: Vec<u32> = Vec::with_capacity(edges.len());
        let mut lab: Vec<LabelSet> = Vec::with_capacity(edges.len());
        let mut last: Option<(u32, u32)> = None;
        for (u, v, l) in edges {
            assert!(u < n && v < n, "edge ({u}, {v}) outside a graph of {n} vertices");
            if last == Some((u, v)) {
                if let Some(x) = lab.last_mut() {
                    *x = x.union(l);
                }
                continue;
            }
            last = Some((u, v));
            to.push(v);
            lab.push(l);
            off[u as usize + 1] += 1;
        }
        for i in 0..n as usize {
            off[i + 1] += off[i];
        }
        assert!(u32::try_from(to.len()).is_ok(), "fewer than 2^32 edges");
        Graph { n, off, to, lab }
    }
    #[must_use]
    pub fn vertices(&self) -> u32 {
        self.n
    }
    #[must_use]
    pub fn edge_count(&self) -> usize {
        self.to.len()
    }
    #[must_use]
    pub fn range(&self, v: u32) -> core::ops::Range<usize> {
        self.off[v as usize] as usize..self.off[v as usize + 1] as usize
    }
    #[must_use]
    pub fn target(&self, i: usize) -> u32 {
        self.to[i]
    }
    #[must_use]
    pub fn labels(&self, i: usize) -> LabelSet {
        self.lab[i]
    }
    pub fn out(&self, v: u32) -> impl Iterator<Item = (u32, LabelSet)> + '_ {
        self.range(v).map(|i| (self.to[i], self.lab[i]))
    }
    pub fn edges(&self) -> impl Iterator<Item = (u32, u32, LabelSet)> + '_ {
        (0..self.n).flat_map(move |u| self.out(u).map(move |(v, l)| (u, v, l)))
    }
    #[must_use]
    pub fn edge(&self, u: u32, v: u32) -> LabelSet {
        let r = self.range(u);
        match self.to[r.clone()].binary_search(&v) {
            Ok(i) => self.lab[r.start + i],
            Err(_) => LabelSet::EMPTY,
        }
    }
    #[must_use]
    pub fn project(&self, keep: LabelSet) -> Graph {
        let edges = self
            .edges()
            .filter_map(|(u, v, l)| {
                let l = l.intersect(keep);
                (!l.is_empty()).then_some((u, v, l))
            })
            .collect();
        Graph::new(self.n, edges)
    }
    #[must_use]
    pub fn union(&self, other: &Graph) -> Graph {
        assert_eq!(self.n, other.n, "union of graphs over different vertex sets");
        Graph::new(self.n, self.edges().chain(other.edges()).collect())
    }
    #[must_use]
    pub fn has_self_loop(&self) -> bool {
        self.edges().any(|(u, v, _)| u == v)
    }
}
