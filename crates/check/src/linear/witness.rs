use crate::graph::{Attestations, LossWindow, TxnIx, Txns};
use history::Outcome;
use history::certificate::Attestation;
use history::certificate::{
    ConformanceWitness, FORMAT, InfoChoice, OpRef, OrderRequirements, ReplayScope, Schedule,
    ViewCut, ViewWitness,
};
use std::collections::{BTreeMap, BTreeSet};
use types::TxnId;
pub type Linearization = Vec<(u64, u64)>;
fn merge(keys: &[Linearization]) -> Vec<u64> {
    let mut placed: Vec<(u64, usize, usize, u64)> = Vec::new();
    for (k, lin) in keys.iter().enumerate() {
        let mut point = 0u64;
        for (i, &(id, call)) in lin.iter().enumerate() {
            point = point.max(call);
            placed.push((point, k, i, id));
        }
    }
    placed.sort_unstable();
    placed.iter().map(|p| p.3).collect()
}
pub fn build(
    txns: &Txns,
    windows: &[LossWindow],
    keys: &[Linearization],
    embedded: bool,
) -> Result<ConformanceWitness, String> {
    let order = merge(keys);
    let applied: BTreeSet<u64> = order.iter().copied().collect();
    let by_op: BTreeMap<u64, TxnIx> = txns.ids().map(|t| (txns.get(t).op.0, t)).collect();
    if let Some(o) = order.iter().find(|o| !by_op.contains_key(o)) {
        return Err(format!("operation {o} of a linearization is no transaction"));
    }
    if let Some(w) = windows.iter().find(|w| !w.window.synced) {
        return Err(format!(
            "a loss window (opened at {}) is not synced: one uncut view would claim too much",
            w.window.open
        ));
    }
    let mut members: BTreeSet<u64> = BTreeSet::new();
    let mut info = Vec::new();
    for t in txns.ids() {
        let tx = txns.get(t);
        match tx.outcome {
            Outcome::Ok => {
                members.insert(tx.op.0);
            }
            Outcome::Info if applied.contains(&tx.op.0) => {
                members.insert(tx.op.0);
                info.push((tx.op, InfoChoice::Committed { returned: tx.returned.clone() }));
            }
            _ => {}
        }
    }
    if let Some(m) = members.iter().find(|m| !applied.contains(m)) {
        return Err(format!(
            "operation {m} took effect, and no linearization places it (a transaction this checker does not judge, or a key it could not check)"
        ));
    }
    let schedule = order.iter().copied().filter(|o| members.contains(o)).map(OpRef).collect();
    let views = vec![ViewWitness {
        view: ViewCut { era: 0, windows: Vec::new(), present: Vec::new() },
        info,
        require: OrderRequirements { process: false, realtime: true },
        schedule: Schedule::Serial { order: schedule },
    }];
    Ok(ConformanceWitness { format: FORMAT, embedded, scope: ReplayScope { scans: false }, views })
}
pub fn build_eras(
    txns: &Txns,
    windows: &[LossWindow],
    attest: &Attestations,
    reads: &BTreeMap<u64, Vec<TxnId>>,
    views: &[Vec<Linearization>],
    embedded: bool,
) -> Result<ConformanceWitness, String> {
    let cuts: Vec<history::certificate::Window> = windows.iter().map(|w| w.window).collect();
    let none = BTreeMap::new();
    let mut out = Vec::with_capacity(views.len());
    let mut previous: Vec<u64> = Vec::new();
    for (era, keys) in views.iter().enumerate() {
        let era32 = u32::try_from(era).expect("fits");
        let order = merge(keys);
        let applied: BTreeSet<u64> = order.iter().copied().collect();
        let mut info = Vec::new();
        let mut present = Vec::new();
        let given = attest.get(&era32).unwrap_or(&none);
        for &o in &order {
            let Some(t) = txns.by_op(OpRef(o)) else {
                return Err(format!("operation {o} of a linearization is no transaction"));
            };
            let tx = txns.get(t);
            if tx.outcome == Outcome::Info {
                info.push((tx.op, InfoChoice::Committed { returned: tx.returned.clone() }));
            }
            if tx.era < era32 {
                present.push((tx.op, attestation(txns, t, &cuts, era32, given, reads)));
            }
        }
        for t in txns.ids() {
            let tx = txns.get(t);
            let member = tx.outcome == Outcome::Ok
                && tx.era <= era32
                && tx.lost_in.is_none_or(|w| w >= era32)
                && tx.unknown_in.is_none_or(|w| w >= era32);
            if member && !applied.contains(&tx.op.0) {
                return Err(format!(
                    "operation {} took effect in era {era}'s view, and no linearization places it \
                     (a transaction this checker does not judge, or a key it could not check)",
                    tx.op.0
                ));
            }
        }
        if era > 0 && cuts[era - 1].prefix {
            let writes = |o: u64| txns.by_op(OpRef(o)).is_some_and(|t| !txns.get(t).read_only);
            let latest = order
                .iter()
                .filter(|&&o| writes(o))
                .filter(|&&o| txns.by_op(OpRef(o)).is_some_and(|t| txns.get(t).era < era32))
                .max();
            if let Some(&latest) = latest
                && let Some(&missing) = previous.iter().find(|&&o| {
                    writes(o)
                        && !applied.contains(&o)
                        && txns.by_op(OpRef(o)).is_some_and(|t| {
                            let tx = txns.get(t);
                            tx.outcome == Outcome::Ok && tx.complete.is_some_and(|c| c < latest)
                        })
                })
            {
                return Err(format!(
                    "era {era}'s view holds the writer {latest} from before its window, and leaves \
                     out {missing}, acknowledged before it began: no prefix"
                ));
            }
        }
        previous = order.clone();
        present.sort_by_key(|(o, _)| *o);
        out.push(ViewWitness {
            view: ViewCut { era: era32, windows: cuts.clone(), present },
            info,
            require: OrderRequirements { process: false, realtime: true },
            schedule: Schedule::Serial { order: order.into_iter().map(OpRef).collect() },
        });
    }
    Ok(ConformanceWitness {
        format: FORMAT,
        embedded,
        scope: ReplayScope { scans: false },
        views: out,
    })
}
fn attestation(
    txns: &Txns,
    t: TxnIx,
    cuts: &[history::certificate::Window],
    era: u32,
    given: &BTreeMap<TxnIx, Attestation>,
    reads: &BTreeMap<u64, Vec<TxnId>>,
) -> Attestation {
    if let Some(a) = given.get(&t) {
        return a.clone();
    }
    let tx = txns.get(t);
    let crossed = &cuts[tx.era as usize..era as usize];
    let acknowledged = tx.outcome == Outcome::Ok
        && crossed.iter().all(|w| w.synced)
        && crossed.first().is_some_and(|first| tx.complete.is_some_and(|c| c < first.open));
    if acknowledged {
        return Attestation::Acknowledged;
    }
    if tx.read_only && tx.outcome == Outcome::Ok {
        let mut of: Vec<OpRef> = reads
            .get(&tx.op.0)
            .into_iter()
            .flatten()
            .filter_map(|w| txns.by_writer(*w))
            .map(|w| txns.get(w).op)
            .collect();
        of.sort();
        of.dedup();
        return Attestation::ReadOnly { of };
    }
    Attestation::Chosen
}
