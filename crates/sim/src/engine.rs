use crate::config::Kind;
use std::collections::{BTreeMap, BTreeSet};
use types::TxnId;
pub(crate) type Ver = (TxnId, u32);
#[derive(Debug, Clone)]
pub(crate) struct Installed {
    pub(crate) txn: TxnId,
    pub(crate) key: u32,
    pub(crate) ts: u64,
    pub(crate) lineage: Vec<Ver>,
    pub(crate) dead: bool,
}
#[derive(Debug)]
pub(crate) struct Tx {
    pub(crate) snapshot: u64,
    pub(crate) writes: BTreeMap<u32, Installed>,
    pub(crate) readset: BTreeSet<u32>,
    pub(crate) stale: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Conflict {
    WriteWrite,
    Validation,
}
impl Conflict {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Conflict::WriteWrite => "write-conflict",
            Conflict::Validation => "serialization-failure",
        }
    }
}
#[derive(Debug)]
pub(crate) struct Engine {
    pub(crate) kind: Kind,
    chains: BTreeMap<u32, Vec<Installed>>,
    pub(crate) ts: u64,
    pub(crate) floor: u64,
    pub(crate) log: Vec<Installed>,
}
impl Engine {
    pub(crate) fn new(kind: Kind) -> Engine {
        Engine { kind, chains: BTreeMap::new(), ts: 0, floor: 0, log: Vec::new() }
    }
    pub(crate) fn begin(&self) -> Tx {
        Tx { snapshot: self.ts, writes: BTreeMap::new(), readset: BTreeSet::new(), stale: false }
    }
    pub(crate) fn lag(&self, tx: &mut Tx, lag: u64) {
        tx.snapshot = self.ts.saturating_sub(lag).max(self.floor);
        tx.stale = true;
    }
    pub(crate) fn read(&self, tx: &mut Tx, key: u32) -> Option<Vec<Ver>> {
        tx.readset.insert(key);
        let chain = self.chains.get(&key);
        let seen = if self.kind == Kind::NoControl {
            chain.and_then(|c| c.last())
        } else if let Some(own) = tx.writes.get(&key) {
            Some(own)
        } else {
            chain.and_then(|c| c.iter().rev().find(|i| i.ts <= tx.snapshot))
        };
        seen.filter(|i| !i.dead).map(|i| i.lineage.clone())
    }
    pub(crate) fn write(&mut self, tx: &mut Tx, mut w: Installed) {
        if self.kind == Kind::NoControl {
            self.ts += 1;
            w.ts = self.ts;
            self.chains.entry(w.key).or_default().push(w.clone());
            self.log.push(w);
        } else {
            tx.writes.insert(w.key, w);
        }
    }
    pub(crate) fn commit(&mut self, tx: Tx) -> Result<(), Conflict> {
        if self.kind == Kind::NoControl {
            return Ok(());
        }
        let changed = |chains: &BTreeMap<u32, Vec<Installed>>, k: &u32| {
            chains.get(k).and_then(|c| c.last()).is_some_and(|i| i.ts > tx.snapshot)
        };
        match self.kind {
            Kind::Snapshot if tx.writes.keys().any(|k| changed(&self.chains, k)) => {
                return Err(Conflict::WriteWrite);
            }
            Kind::Serializable | Kind::StrictSerializable
                if !tx.stale
                    && tx
                        .readset
                        .iter()
                        .chain(tx.writes.keys())
                        .any(|k| changed(&self.chains, k)) =>
            {
                return Err(Conflict::Validation);
            }
            _ => {}
        }
        if tx.writes.is_empty() {
            return Ok(());
        }
        self.ts += 1;
        for (_, mut w) in tx.writes {
            w.ts = self.ts;
            self.chains.entry(w.key).or_default().push(w.clone());
            self.log.push(w);
        }
        Ok(())
    }
    pub(crate) fn current(&self, key: u32) -> Option<&[Ver]> {
        self.chains.get(&key).and_then(|c| c.last()).filter(|i| !i.dead).map(|i| &i.lineage[..])
    }
    pub(crate) fn recover(&mut self, lose: &BTreeSet<(TxnId, u32)>) {
        let mut base: BTreeMap<u32, Installed> = BTreeMap::new();
        for i in &self.log {
            if !lose.contains(&(i.txn, i.key)) {
                base.insert(i.key, i.clone());
            }
        }
        self.start_era(base);
    }
    pub(crate) fn wipe(&mut self) {
        self.start_era(BTreeMap::new());
    }
    fn start_era(&mut self, base: BTreeMap<u32, Installed>) {
        self.floor = self.ts;
        self.chains.clear();
        self.log.clear();
        for (k, mut i) in base {
            i.ts = self.floor;
            self.chains.insert(k, vec![i.clone()]);
            self.log.push(i);
        }
    }
}
