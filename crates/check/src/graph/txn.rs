use history::certificate::{OpRef, Return};
use history::{Entry, Event, Incarnations, Outcome, PairIndex};
use std::collections::BTreeMap;
use types::{Incarnation, NodeId, ProcessId, TxnId};
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct TxnIx(pub u32);
impl TxnIx {
    #[must_use]
    pub fn ix(self) -> usize {
        self.0 as usize
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Txn {
    pub op: OpRef,
    pub complete: Option<u64>,
    pub process: ProcessId,
    pub node: Option<NodeId>,
    pub incarnation: Option<Incarnation>,
    pub outcome: Outcome,
    pub writer: Option<TxnId>,
    pub read_only: bool,
    pub returned: Option<Return>,
    pub era: u32,
    pub lost_in: Option<u32>,
    pub unknown_in: Option<u32>,
}
impl Txn {
    #[must_use]
    pub fn new(invoke: u64, complete: Option<u64>, process: u64, outcome: Outcome) -> Txn {
        Txn {
            op: OpRef(invoke),
            complete,
            process: ProcessId(process),
            node: None,
            incarnation: None,
            outcome,
            writer: None,
            read_only: false,
            returned: match (outcome, complete) {
                (Outcome::Ok, Some(index)) => Some(Return::Completion { index }),
                _ => None,
            },
            era: 0,
            lost_in: None,
            unknown_in: None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildError {
    DuplicateWriter { writer: TxnId, first: OpRef, second: OpRef },
    MixedWriters { op: OpRef, a: TxnId, b: TxnId },
}
impl std::error::Error for BuildError {}
impl core::fmt::Display for BuildError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            BuildError::DuplicateWriter { writer, first, second } => {
                write!(
                    f,
                    "duplicate-writer: operations {} and {} both install versions of writer {writer}",
                    first.0, second.0
                )
            }
            BuildError::MixedWriters { op, a, b } => {
                write!(
                    f,
                    "mixed-writers: operation {} installs versions of writers {a} and {b}",
                    op.0
                )
            }
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Txns {
    txns: Vec<Txn>,
    by_writer: BTreeMap<TxnId, TxnIx>,
}
impl Txns {
    #[must_use]
    pub fn new() -> Txns {
        Txns::default()
    }
    pub fn push(&mut self, txn: Txn) -> TxnIx {
        if let Some(last) = self.txns.last() {
            assert!(txn.op > last.op, "transactions are added in order of invocation");
        }
        let ix = TxnIx(u32::try_from(self.txns.len()).expect("fewer than 2^32 transactions"));
        if let Some(w) = txn.writer {
            assert!(self.by_writer.insert(w, ix).is_none(), "writer id {w} is already taken");
        }
        self.txns.push(txn);
        ix
    }
    #[must_use]
    pub fn len(&self) -> usize {
        self.txns.len()
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.txns.is_empty()
    }
    #[must_use]
    pub fn vertices(&self) -> u32 {
        u32::try_from(self.txns.len()).expect("fewer than 2^32 transactions")
    }
    #[must_use]
    pub fn get(&self, ix: TxnIx) -> &Txn {
        &self.txns[ix.ix()]
    }
    pub fn get_mut(&mut self, ix: TxnIx) -> &mut Txn {
        &mut self.txns[ix.ix()]
    }
    #[must_use]
    pub fn all(&self) -> &[Txn] {
        &self.txns
    }
    pub fn ids(&self) -> impl Iterator<Item = TxnIx> + use<> {
        (0..self.vertices()).map(TxnIx)
    }
    #[must_use]
    pub fn by_op(&self, op: OpRef) -> Option<TxnIx> {
        let i = self.txns.partition_point(|t| t.op < op);
        (self.txns.get(i)?.op == op).then(|| TxnIx(u32::try_from(i).expect("fits")))
    }
    #[must_use]
    pub fn by_writer(&self, writer: TxnId) -> Option<TxnIx> {
        self.by_writer.get(&writer).copied()
    }
    pub fn bind_writer(&mut self, ix: TxnIx, writer: TxnId) {
        if let Some(prev) = self.by_writer.insert(writer, ix) {
            assert_eq!(prev, ix, "writer id {writer} is already bound");
        }
        self.txns[ix.ix()].writer = Some(writer);
    }
    fn claim_writer(&mut self, w: TxnId, ix: TxnIx, invoke: u64) -> Result<(), BuildError> {
        if let Some(&first) = self.by_writer.get(&w)
            && first != ix
        {
            return Err(BuildError::DuplicateWriter {
                writer: w,
                first: self.get(first).op,
                second: OpRef(invoke),
            });
        }
        self.by_writer.insert(w, ix);
        Ok(())
    }
    pub fn from_history(entries: &[Entry], pairs: &PairIndex) -> Result<Txns, BuildError> {
        let incs = history::fold::run(Incarnations::default(), entries);
        let mut table = Txns::new();
        let mut at: BTreeMap<u64, TxnIx> = BTreeMap::new();
        for e in entries {
            match &e.event {
                Event::Invoke { process, node, .. } => {
                    let mut t = Txn::new(e.index, None, process.0, Outcome::Info);
                    t.node = *node;
                    t.incarnation = node.and_then(|n| incs.at(n, e.index)).map(|s| s.incarnation);
                    t.read_only = true;
                    let ix = table.push(t);
                    at.insert(e.index, ix);
                }
                Event::Complete { invoke, completion, observed } => {
                    let Some(&ix) = at.get(invoke) else { continue };
                    let (writer, read_only) = writes_of(&observed.mops, *invoke)?;
                    if let Some(w) = writer {
                        table.claim_writer(w, ix, *invoke)?;
                    }
                    let t = table.get_mut(ix);
                    t.outcome = completion.outcome;
                    t.complete = Some(e.index);
                    t.writer = writer;
                    t.read_only = read_only;
                    t.returned = (completion.outcome == Outcome::Ok)
                        .then_some(Return::Completion { index: e.index });
                }
                Event::Late { invoke, observed, .. } => {
                    let Some(&ix) = at.get(invoke) else { continue };
                    let (writer, read_only) = writes_of(&observed.mops, *invoke)?;
                    if let Some(w) = writer {
                        table.claim_writer(w, ix, *invoke)?;
                    }
                    let t = table.get_mut(ix);
                    t.writer = writer;
                    t.read_only = read_only;
                }
                Event::Abandon { invoke, recorded, .. } => {
                    if let Some(&ix) = at.get(invoke) {
                        let (writer, read_only) = writes_of(recorded, *invoke)?;
                        if let Some(w) = writer {
                            table.claim_writer(w, ix, *invoke)?;
                        }
                        let t = table.get_mut(ix);
                        t.outcome = Outcome::Info;
                        t.complete = Some(e.index);
                        t.writer = writer;
                        t.read_only = read_only;
                    }
                }
                _ => {}
            }
        }
        debug_assert!(pairs.open().all(|i| at.contains_key(&i)));
        Ok(table)
    }
}
fn writes_of(mops: &[history::Mop], invoke: u64) -> Result<(Option<TxnId>, bool), BuildError> {
    let mut writer: Option<TxnId> = None;
    let mut read_only = true;
    for m in mops {
        read_only &= !m.is_write();
        let w = match m {
            history::Mop::Write { version, .. } | history::Mop::Cas { version, .. } => {
                Some(version.writer)
            }
            _ => None,
        };
        if let Some(w) = w {
            match writer {
                None => writer = Some(w),
                Some(a) if a != w => {
                    return Err(BuildError::MixedWriters { op: OpRef(invoke), a, b: w });
                }
                Some(_) => {}
            }
        }
    }
    Ok((writer, read_only))
}
