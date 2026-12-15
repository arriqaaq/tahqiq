use super::csr::Graph;
use super::data::DataEdges;
use super::labels::LabelSet;
use super::order::{process_edges, realtime_edges};
use super::survival::UnknownPolicy;
use super::txn::{TxnIx, Txns};
use history::certificate::{Evidence, Label};
use std::collections::BTreeSet;
#[derive(Debug)]
pub struct ViewGraph<'a> {
    pub era: u32,
    pub members: Vec<u32>,
    pub in_view: Vec<bool>,
    pub graph: Graph,
    pub data_edges: usize,
    txns: &'a Txns,
    data: &'a DataEdges,
    index: Vec<(u32, u32, u8, u32)>,
}
fn evidence_key(e: &Evidence) -> (u32, u32) {
    match e {
        Evidence::Ww { from_mop, to_mop, .. } => (*from_mop, *to_mop),
        Evidence::Wr { write_mop, read_mop, .. } => (*write_mop, *read_mop),
        Evidence::Rw { read_mop, write_mop, .. } => (*read_mop, *write_mop),
        Evidence::WwDeleted { from_mop, delete_mop, .. } => (*from_mop, *delete_mop),
        Evidence::RwDeleted { read_mop, delete_mop, .. } => (*read_mop, *delete_mop),
        Evidence::Predicate { scan_mop, .. } => (*scan_mop, 0),
        Evidence::Process { .. } | Evidence::Realtime { .. } => (0, 0),
    }
}
impl<'a> ViewGraph<'a> {
    #[must_use]
    pub fn build(
        txns: &'a Txns,
        data: &'a DataEdges,
        era: u32,
        policy: UnknownPolicy,
    ) -> ViewGraph<'a> {
        ViewGraph::build_without(txns, data, era, policy, &BTreeSet::new())
    }
    #[must_use]
    pub fn build_without(
        txns: &'a Txns,
        data: &'a DataEdges,
        era: u32,
        policy: UnknownPolicy,
        without: &BTreeSet<u32>,
    ) -> ViewGraph<'a> {
        let n = txns.vertices();
        let mut members = txns.members(era, policy);
        members.retain(|m| !without.contains(m));
        let mut in_view = vec![false; n as usize];
        for &m in &members {
            in_view[m as usize] = true;
        }
        let mut edges: Vec<(u32, u32, LabelSet)> = Vec::new();
        let mut index = Vec::new();
        let mut data_edges = 0usize;
        for (pos, e) in data.as_slice().iter().enumerate() {
            if in_view[e.from.ix()] && in_view[e.to.ix()] {
                edges.push((e.from.0, e.to.0, LabelSet::of(e.label)));
                index.push((
                    e.from.0,
                    e.to.0,
                    e.label as u8,
                    u32::try_from(pos).expect("fewer than 2^32 data edges"),
                ));
                data_edges += 1;
            }
        }
        for (a, b) in realtime_edges(txns, &members) {
            edges.push((a, b, LabelSet::of(Label::Realtime)));
        }
        for (a, b) in process_edges(txns, &members) {
            edges.push((a, b, LabelSet::of(Label::Process)));
        }
        index.sort_unstable();
        ViewGraph {
            era,
            members,
            in_view,
            graph: Graph::new(n, edges),
            data_edges,
            txns,
            data,
            index,
        }
    }
    #[must_use]
    pub fn txns(&self) -> &'a Txns {
        self.txns
    }
    #[must_use]
    pub fn data_slice(&self) -> &'a [super::data::DataEdge] {
        self.data.as_slice()
    }
    #[must_use]
    pub fn evidence(&self, from: u32, to: u32, label: Label) -> Option<Evidence> {
        match label {
            Label::Process => {
                Some(Evidence::Process { process: self.txns.get(TxnIx(from)).process })
            }
            Label::Realtime => {
                let returned = self.txns.get(TxnIx(from)).returned.clone()?;
                Some(Evidence::Realtime { returned, invoked: self.txns.get(TxnIx(to)).op.0 })
            }
            _ => {
                let key = (from, to, label as u8);
                let lo = self.index.partition_point(|e| (e.0, e.1, e.2) < key);
                self.index[lo..]
                    .iter()
                    .take_while(|e| (e.0, e.1, e.2) == key)
                    .filter_map(|e| {
                        self.data.as_slice()[e.3 as usize]
                            .evidence
                            .as_deref()
                            .map(|ev| (evidence_key(ev), e.3, ev))
                    })
                    .min_by_key(|(k, pos, _)| (*k, *pos))
                    .map(|(_, _, ev)| ev.clone())
            }
        }
    }
}
