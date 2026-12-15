use crate::graph::{Absences, DataEdges, TxnIx};
use crate::lattice::{self, Anomaly, Direct};
use crate::verdict::Finding;
use history::Key;
use history::certificate::{Certificate, DirectCertificate, FORMAT, Finding as Cert, OpRef};
use std::collections::{BTreeMap, BTreeSet};
use types::{ClassFamily, Fingerprint, Model, TxnId};
pub mod absences;
pub mod dead;
pub mod direct;
pub mod edges;
pub mod facts;
pub mod lists;
pub mod registers;
pub use facts::{Facts, Read};
pub use lists::Lists;
pub use registers::Registers;
pub type Vid = (TxnId, u32);
pub type Mopped = (TxnIx, u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    Direct(Direct),
    Garbage,
    CorruptValue,
}
impl Class {
    #[must_use]
    pub fn name(self) -> String {
        match self {
            Class::Direct(d) => Anomaly::Direct(d).name(),
            Class::Garbage => types::verdict::GARBAGE.into(),
            Class::CorruptValue => types::verdict::CORRUPT_VALUE.into(),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anomalous {
    pub class: Class,
    pub key: Key,
    pub at: u64,
    pub detail: String,
    pub certificate: Option<DirectCertificate>,
    pub realtime: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Analysis {
    pub edges: DataEdges,
    pub absences: Absences,
    pub anomalies: Vec<Anomalous>,
    pub dirty_keys: BTreeSet<Key>,
    pub order: BTreeMap<Vid, Vid>,
    pub unrecorded_read: Option<u64>,
    pub undecided: Vec<(Key, String)>,
}
impl Analysis {
    pub fn report(
        &mut self,
        class: Class,
        key: &Key,
        at: OpRef,
        detail: String,
        certificate: Option<DirectCertificate>,
    ) {
        self.dirty_keys.insert(key.clone());
        self.anomalies.push(Anomalous {
            class,
            key: key.clone(),
            at: at.0,
            detail,
            certificate,
            realtime: false,
        });
    }
    #[must_use]
    pub fn findings(&self, model: Model, embedded: bool) -> Vec<(Finding, Option<Certificate>)> {
        let mut out = Vec::new();
        let realtime = lattice::row(model).witness.is_some_and(|w| w.require.realtime);
        for a in self.anomalies.iter().filter(|a| realtime || !a.realtime) {
            let fp = match a.class {
                Class::Direct(d) => {
                    if !lattice::violates(Anomaly::Direct(d), model) {
                        continue;
                    }
                    let (weakest, _) = lattice::boundary(&[Anomaly::Direct(d)]);
                    let clause = lattice::clause(&weakest).map_or("none", lattice::name);
                    Fingerprint::new("isolation", clause, a.class.name(), ClassFamily::Direct)
                }
                Class::Garbage | Class::CorruptValue => {
                    Fingerprint::new("values", "integrity", a.class.name(), ClassFamily::Value)
                }
            };
            let cert = a.certificate.clone().map(|d| Certificate {
                format: FORMAT,
                embedded,
                finding: Cert::Direct(d),
            });
            out.push((Finding::invalid(fp, a.at, a.detail.clone()), cert));
        }
        out
    }
}
#[derive(Debug, Clone, Default)]
pub struct KeyTree {
    pub parent: BTreeMap<Vid, Option<Vid>>,
    pub listed_by: BTreeMap<Vid, Mopped>,
    pub hung: BTreeSet<Vid>,
    pub unlisted: BTreeMap<Vid, Mopped>,
    pub incompatible: Option<String>,
    pub undecided: Option<String>,
}
impl KeyTree {
    #[must_use]
    pub fn children(&self) -> BTreeMap<Option<Vid>, Vec<Vid>> {
        let mut out: BTreeMap<Option<Vid>, Vec<Vid>> = BTreeMap::new();
        for (&c, &p) in &self.parent {
            out.entry(p).or_default().push(c);
        }
        out
    }
}
pub trait VersionOrder {
    fn tree(&self, facts: &Facts<'_>, key: &Key, reads: &[Read<'_>], a: &mut Analysis) -> KeyTree;
}
#[must_use]
pub fn analyze(
    entries: &[history::Entry],
    txns: &crate::graph::Txns,
    opens: &[u64],
    order: &dyn VersionOrder,
) -> Analysis {
    analyze_knowing(entries, txns, opens, order, &BTreeSet::new())
}
#[must_use]
pub fn analyze_knowing(
    entries: &[history::Entry],
    txns: &crate::graph::Txns,
    opens: &[u64],
    order: &dyn VersionOrder,
    committed: &BTreeSet<TxnIx>,
) -> Analysis {
    let facts = Facts::gather(entries, txns, opens, committed);
    let mut a = Analysis::default();
    direct::ambiguous(&facts, &mut a);
    direct::reads(&facts, &mut a);
    direct::transactions(&facts, &mut a);
    let none = Vec::new();
    for key in facts.keys() {
        let rs = facts.reads.get(key).unwrap_or(&none);
        let tree = order.tree(&facts, key, rs, &mut a);
        if let Some(why) = &tree.undecided {
            a.undecided.push(((*key).clone(), why.clone()));
        }
        edges::add(&facts, key, rs, &tree, &mut a);
        dead::add(&facts, key, &tree, &mut a);
        absences::add(&facts, key, &tree, &mut a.absences);
        absences::info_reads(&facts, key, &tree, &mut a.absences);
    }
    a
}
pub(crate) fn name(v: Option<Vid>) -> String {
    v.map_or_else(|| "the empty list".into(), |v| format!("{}.{}", v.0, v.1))
}
pub(crate) fn show(k: &Key) -> String {
    String::from_utf8_lossy(&k.0).into_owned()
}
