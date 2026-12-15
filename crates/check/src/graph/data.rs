use super::txn::TxnIx;
use history::certificate::{Evidence, Label};
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataEdge {
    pub from: TxnIx,
    pub to: TxnIx,
    pub label: Label,
    pub evidence: Option<Box<Evidence>>,
}
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DataEdges {
    edges: Vec<DataEdge>,
}
impl DataEdges {
    #[must_use]
    pub fn new() -> DataEdges {
        DataEdges::default()
    }
    pub fn push(&mut self, from: TxnIx, to: TxnIx, label: Label, evidence: Option<Evidence>) {
        assert!(
            !matches!(label, Label::Process | Label::Realtime),
            "order edges are built by the core, not added"
        );
        if from == to {
            return;
        }
        self.edges.push(DataEdge { from, to, label, evidence: evidence.map(Box::new) });
    }
    #[must_use]
    pub fn len(&self) -> usize {
        self.edges.len()
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.edges.is_empty()
    }
    #[must_use]
    pub fn as_slice(&self) -> &[DataEdge] {
        &self.edges
    }
    #[must_use]
    pub fn has_dependencies(&self) -> bool {
        !self.edges.is_empty()
    }
}
