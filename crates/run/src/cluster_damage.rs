use crate::config::ClusterRot;
use crate::replay::RecordedDamage;
use crate::rot::{Between, RecordedBetween, RecordedRot};
use crate::runner::{DiskNote, Recorder};
use disk::classes::FileClasses;
use faults::rot::{Ledger, RotPackage, Spread};
use history::Event;
use random::Stream;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::mpsc;
use types::{Contract, Incarnation, NodeId};
pub(crate) enum Source {
    Drawn(ClusterRot),
    Recorded(Vec<RecordedDamage>),
}
pub(crate) struct ClusterDamage {
    source: Source,
    root: Stream,
    nodes: u32,
    disks: BTreeMap<NodeId, Arc<disk::serve::Disk>>,
    packages: BTreeMap<NodeId, Arc<Mutex<RotPackage>>>,
    between: BTreeMap<NodeId, RecordedBetween>,
    replayed: BTreeMap<NodeId, Arc<Mutex<RecordedRot>>>,
    ledger: Arc<Mutex<Ledger>>,
    armed: Option<(Contract, FileClasses)>,
    tx: mpsc::UnboundedSender<(NodeId, DiskNote)>,
    active: BTreeMap<NodeId, BTreeSet<u64>>,
    lagging: BTreeSet<NodeId>,
    ended: BTreeMap<NodeId, Incarnation>,
    nodes_dir: PathBuf,
}
pub(crate) struct NodeChannel(
    pub(crate) NodeId,
    pub(crate) mpsc::UnboundedSender<(NodeId, DiskNote)>,
);
impl disk::serve::Observer for NodeChannel {
    fn fault(&self, incarnation: u64, key: &types::FaultKey, action: disk::policy::Action) {
        let _ = self.1.send((self.0, DiskNote::Fault(incarnation, key.clone(), action)));
    }
    fn damaged(&self, damaged: &disk::rot::Damaged) {
        let _ = self.1.send((self.0, DiskNote::Damaged(damaged.clone())));
    }
    fn cleared(&self, incarnation: u64, id: u64) {
        let _ = self.1.send((self.0, DiskNote::Cleared(incarnation, id)));
    }
}
impl ClusterDamage {
    pub(crate) fn new(
        source: Source,
        root: &Stream,
        nodes: u32,
        nodes_dir: PathBuf,
        tx: mpsc::UnboundedSender<(NodeId, DiskNote)>,
    ) -> ClusterDamage {
        let cap = match &source {
            Source::Drawn(c) => c.nodes,
            Source::Recorded(_) => None,
        };
        let between = match &source {
            Source::Recorded(recorded) => {
                let mut by: BTreeMap<NodeId, BTreeSet<u64>> = BTreeMap::new();
                for d in recorded.iter().filter(|d| d.anchor.is_none()) {
                    by.entry(d.node).or_default().insert(d.incarnation);
                }
                by.into_iter().map(|(n, incs)| (n, RecordedBetween(incs))).collect()
            }
            Source::Drawn(_) => BTreeMap::new(),
        };
        ClusterDamage {
            source,
            root: root.clone(),
            nodes: nodes.max(1),
            disks: BTreeMap::new(),
            packages: BTreeMap::new(),
            between,
            replayed: BTreeMap::new(),
            ledger: Arc::new(Mutex::new(Ledger::new(cap))),
            armed: None,
            tx,
            active: BTreeMap::new(),
            lagging: BTreeSet::new(),
            ended: BTreeMap::new(),
            nodes_dir,
        }
    }
    pub(crate) fn disk(&mut self, node: NodeId, disk: Arc<disk::serve::Disk>) {
        disk.set_observer(Box::new(NodeChannel(node, self.tx.clone())));
        if self.armed.is_some() {
            self.arm_one(node, &disk);
        }
        self.disks.insert(node, disk);
    }
    pub(crate) fn arm(&mut self, contract: &Contract, classes: &FileClasses) {
        self.armed = Some((contract.clone(), classes.clone()));
        let disks: Vec<(NodeId, Arc<disk::serve::Disk>)> =
            self.disks.iter().map(|(n, d)| (*n, Arc::clone(d))).collect();
        for (node, disk) in disks {
            self.arm_one(node, &disk);
        }
    }
    fn arm_one(&mut self, node: NodeId, disk: &disk::serve::Disk) {
        let Some((contract, classes)) = &self.armed else { return };
        disk.set_classes(classes.clone());
        match &self.source {
            Source::Drawn(c) => {
                let spread = Spread {
                    at: node.0 % self.nodes,
                    of: self.nodes,
                    helical: c.helical,
                    per_item: c.per_item,
                    ledger: Arc::clone(&self.ledger),
                };
                let stream = self.root.fork(&format!("faults/rot/{}", node.0));
                let pkg =
                    RotPackage::new(c.settings.package.clone(), contract, stream).spread(spread);
                let shared = Arc::new(Mutex::new(pkg));
                disk.set_damager(Box::new(disk::rot::SharedDamager(Arc::clone(&shared))));
                self.packages.insert(node, shared);
            }
            Source::Recorded(recorded) => {
                let mine: Vec<RecordedDamage> =
                    recorded.iter().filter(|d| d.node == node).cloned().collect();
                let rot = Arc::new(Mutex::new(RecordedRot::new(&mine)));
                disk.set_damager(Box::new(disk::rot::SharedDamager(Arc::clone(&rot))));
                self.replayed.insert(node, rot);
            }
        }
    }
    pub(crate) fn faulted(&mut self, nodes: impl IntoIterator<Item = NodeId>) {
        self.lagging = nodes.into_iter().collect();
    }
    pub(crate) fn after_death(&mut self, node: NodeId, inc: Incarnation) -> Result<(), String> {
        self.ended.insert(node, inc);
        let Some(disk) = self.disks.get(&node).cloned() else { return Ok(()) };
        let damage = match &self.source {
            Source::Drawn(c) => {
                let lags = c.lag && self.lagging.contains(&node);
                let pkg = self.packages.get(&node);
                !lags
                    && pkg.is_some_and(|p| p.lock().unwrap_or_else(PoisonError::into_inner).down())
            }
            Source::Recorded(_) => self.between.get_mut(&node).is_some_and(|b| b.after_kill(inc)),
        };
        self.lagging = [node].into_iter().collect();
        if !damage {
            return Ok(());
        }
        disk.damage_at_rest().map(|_| ())
    }
    pub(crate) fn note(&mut self, rec: &mut Recorder, node: NodeId, note: DiskNote) {
        match note {
            DiskNote::Damaged(d) => {
                self.active.entry(node).or_default().insert(d.id);
                let intact = self.intact_elsewhere(node, &d);
                rec.append(crate::runner::damage_event(node, d, Some(intact)));
            }
            DiskNote::Cleared(i, id) => {
                if self.active.get_mut(&node).is_some_and(|a| a.remove(&id)) {
                    rec.append(Event::DamageCleared { node, incarnation: inc(i), id });
                }
            }
            note @ DiskNote::Fault(..) => record(rec, node, note),
        }
    }
    fn intact_elsewhere(&self, node: NodeId, d: &disk::rot::Damaged) -> u32 {
        use std::os::unix::fs::FileExt;
        let holds = |n: &NodeId| {
            let path = self.nodes_dir.join(n.0.to_string()).join("backing").join(&d.path);
            let Ok(f) = std::fs::File::open(path) else { return false };
            let mut buf = vec![0; d.before.len()];
            d.before.is_empty() || (f.read_exact_at(&mut buf, d.offset).is_ok() && buf == d.before)
        };
        let n = self.disks.keys().filter(|n| **n != node).filter(|n| holds(n)).count();
        u32::try_from(n).unwrap_or(u32::MAX)
    }
    pub(crate) fn matches(&self) -> Option<disk::policy::Matches> {
        let Source::Recorded(recorded) = &self.source else { return None };
        let mut m = disk::policy::Matches { exact: 0, by_class: 0, unmatched: 0 };
        for r in self.replayed.values() {
            let x = r.lock().unwrap_or_else(PoisonError::into_inner).matches();
            m.exact += x.exact;
            m.by_class += x.by_class;
        }
        m.unmatched = (recorded.len() as u64).saturating_sub(m.exact + m.by_class);
        Some(m)
    }
    pub(crate) fn replaced(&mut self, rec: &mut Recorder, old: NodeId) {
        let inc = self.ended.get(&old).copied().unwrap_or(Incarnation(0));
        for id in self.active.remove(&old).unwrap_or_default() {
            rec.append(Event::DamageCleared { node: old, incarnation: inc, id });
        }
        self.disks.remove(&old);
        self.packages.remove(&old);
    }
}
fn inc(i: u64) -> Incarnation {
    Incarnation(u32::try_from(i).unwrap_or(u32::MAX))
}
pub(crate) fn record(rec: &mut Recorder, node: NodeId, note: DiskNote) {
    match note {
        DiskNote::Fault(i, key, action) => {
            rec.append(crate::runner::fault_event(node, i, key, action, None));
        }
        DiskNote::Damaged(d) => {
            rec.append(crate::runner::damage_event(node, d, None));
        }
        DiskNote::Cleared(i, id) => {
            rec.append(Event::DamageCleared { node, incarnation: inc(i), id });
        }
    }
}
