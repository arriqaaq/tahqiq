use super::data::DataEdges;
use super::txn::{TxnIx, Txns};
use history::Outcome;
use history::certificate::{Label, Window};
use std::collections::BTreeSet;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Survivors {
    Acknowledged,
    Listed { survived: BTreeSet<TxnIx>, unknown: BTreeSet<TxnIx> },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LossWindow {
    pub window: Window,
    pub survivors: Survivors,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnknownPolicy {
    #[default]
    Exclude,
    Include,
    IncludeDeletes,
}
pub fn apply_windows(txns: &mut Txns, windows: &[LossWindow], data: &DataEdges) {
    let n = txns.len();
    for i in 0..n {
        let t = txns.get_mut(TxnIx(u32::try_from(i).expect("fits")));
        t.era =
            u32::try_from(windows.iter().filter(|w| w.window.open < t.op.0).count()).expect("fits");
        t.lost_in = None;
        t.unknown_in = None;
    }
    let mut sources: Vec<Vec<TxnIx>> = vec![Vec::new(); n];
    for e in data.as_slice() {
        if matches!(e.label, Label::Wr | Label::Wrp) {
            sources[e.to.ix()].push(e.from);
        }
    }
    for (k, w) in windows.iter().enumerate() {
        let k = u32::try_from(k).expect("fits");
        let Survivors::Listed { survived, unknown } = &w.survivors else { continue };
        let mut read_only: Vec<TxnIx> = Vec::new();
        for i in 0..n {
            let ix = TxnIx(u32::try_from(i).expect("fits"));
            let t = txns.get(ix);
            if t.outcome == Outcome::Fail || t.era > k || t.lost_in.is_some() {
                continue;
            }
            if survived.contains(&ix) {
                continue;
            }
            if unknown.contains(&ix) {
                txns.get_mut(ix).unknown_in.get_or_insert(k);
            } else if t.read_only && t.outcome == Outcome::Ok {
                read_only.push(ix);
            } else {
                txns.get_mut(ix).lost_in = Some(k);
            }
        }
        for ix in read_only {
            let mut lost = false;
            let mut unsure = false;
            for s in &sources[ix.ix()] {
                let src = txns.get(*s);
                lost |= src.lost_in.is_some_and(|x| x <= k);
                unsure |= src.unknown_in.is_some_and(|x| x <= k);
            }
            let t = txns.get_mut(ix);
            if lost {
                t.lost_in = Some(k);
            } else if unsure {
                t.unknown_in.get_or_insert(k);
            }
        }
    }
}
impl Txns {
    #[must_use]
    pub fn members(&self, era: u32, policy: UnknownPolicy) -> Vec<u32> {
        self.all()
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                t.outcome != Outcome::Fail
                    && t.era <= era
                    && t.lost_in.is_none_or(|k| era <= k)
                    && match policy {
                        UnknownPolicy::Include => true,
                        UnknownPolicy::IncludeDeletes => {
                            t.unknown_in.is_none_or(|k| era <= k)
                                || (t.writer.is_none() && !t.read_only)
                        }
                        UnknownPolicy::Exclude => t.unknown_in.is_none_or(|k| era <= k),
                    }
            })
            .map(|(i, _)| u32::try_from(i).expect("fits"))
            .collect()
    }
}
