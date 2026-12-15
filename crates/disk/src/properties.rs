use crate::journal::Record;
use assert::{Tally, site};
use std::collections::BTreeSet;
use types::{FsOpKind, NodePhase};
#[must_use]
pub fn evaluate(records: &[Record]) -> Tally {
    let mut t = Tally::new();
    let mut torn: BTreeSet<String> = BTreeSet::new();
    let mut read: Option<bool> = None;
    let read_torn = site!(Sometimes, "recovery read a file a power loss had torn");
    for r in records {
        match r {
            Record::Crash { report, .. } => {
                if let Some(seen) = read.take() {
                    t.evaluate(read_torn, seen);
                }
                torn = report
                    .files
                    .iter()
                    .filter(|f| !f.torn.is_empty())
                    .flat_map(|f| f.after.iter().cloned())
                    .collect();
                if !torn.is_empty() {
                    read = Some(false);
                }
            }
            Record::Op(e) => {
                if e.phase == NodePhase::Recovering
                    && e.key.op == FsOpKind::Read
                    && torn.contains(&e.key.path)
                    && let Some(seen) = read.as_mut()
                {
                    *seen = true;
                }
            }
            Record::Damage { .. }
            | Record::DamageCleared { .. }
            | Record::Wipe { .. }
            | Record::Call { .. } => {}
        }
    }
    if let Some(seen) = read {
        t.evaluate(read_torn, seen);
    }
    t
}
