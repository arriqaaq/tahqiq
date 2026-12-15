use crate::causes::faults::{self, Counts, Fault};
use crate::replay::{Plan, Step};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use types::NodeId;
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct Edits {
    pub faults: BTreeSet<usize>,
    pub txns: BTreeSet<usize>,
    pub values: BTreeSet<usize>,
    pub ballast: BTreeSet<usize>,
    pub ballast_values: bool,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Size {
    pub incarnations: usize,
    pub faults: usize,
    pub txns: usize,
    pub workers: usize,
    pub values: usize,
    pub ballast: usize,
}
impl Size {
    #[must_use]
    pub fn shorter_than(&self, other: &Size) -> bool {
        let a = self.parts();
        let b = other.parts();
        a.iter().zip(&b).all(|(x, y)| x <= y) && a != b
    }
    #[must_use]
    pub fn no_longer_than(&self, other: &Size) -> bool {
        self.parts().iter().zip(&other.parts()).all(|(x, y)| x <= y)
    }
    fn parts(&self) -> [usize; 6] {
        [self.incarnations, self.faults, self.txns, self.workers, self.values, self.ballast]
    }
}
pub type Shrinker = dyn Fn(&history::Bytes) -> Option<history::Bytes>;
pub struct Recording<'a> {
    pub plan: &'a Plan,
    pub faults: &'a [Fault],
    pub counts: &'a Counts,
    pub shrink: &'a Shrinker,
    pub least_bytes: u32,
}
impl Recording<'_> {
    #[must_use]
    pub fn txns(&self) -> Vec<(usize, u32)> {
        self.plan
            .steps
            .iter()
            .filter_map(|s| match s {
                Step::Txn { ordinal, worker, .. } => Some((*ordinal, worker.0)),
                _ => None,
            })
            .collect()
    }
    #[must_use]
    pub fn incarnation_faults(&self) -> Vec<usize> {
        self.faults.iter().filter(|f| f.ends.is_some()).map(|f| f.id).collect()
    }
    #[must_use]
    pub fn other_faults(&self) -> Vec<usize> {
        self.faults.iter().filter(|f| f.ends.is_none()).map(|f| f.id).collect()
    }
    #[must_use]
    pub fn lowerable(&self) -> Vec<usize> {
        self.plan
            .steps
            .iter()
            .filter_map(|s| match s {
                Step::Txn { ordinal, intent, .. } => {
                    (self.shrink)(intent).filter(|i| i != intent).map(|_| *ordinal)
                }
                _ => None,
            })
            .collect()
    }
    #[must_use]
    pub fn faults_gone(&self, e: &Edits) -> BTreeSet<usize> {
        let (_, _, dropped) = faults::shifted_without_txns(self.plan, &e.txns, self.counts);
        let mut gone = e.faults.clone();
        gone.extend(self.faults.iter().filter_map(|f| match f.kind {
            faults::Kind::Disk { index } if dropped.contains(&index) => Some(f.id),
            _ => None,
        }));
        gone
    }
    #[must_use]
    pub fn unattributed(&self, e: &Edits) -> u64 {
        if e.txns.is_empty() {
            return 0;
        }
        let gone = self.faults_gone(e);
        let incs: BTreeSet<u64> = self.counts.incarnations_of(&e.txns);
        let kept_disk: BTreeSet<usize> = self
            .faults
            .iter()
            .filter(|f| !gone.contains(&f.id))
            .filter_map(|f| match f.kind {
                faults::Kind::Disk { index } => Some(index),
                _ => None,
            })
            .collect();
        self.plan
            .recorded
            .faults
            .iter()
            .enumerate()
            .filter(|(i, (inc, _, _))| kept_disk.contains(i) && incs.contains(inc))
            .map(|(_, (inc, key, _))| self.counts.shared_before(*inc, key))
            .sum()
    }
    #[must_use]
    pub fn size(&self, e: &Edits) -> Size {
        let gone = self.faults_gone(e);
        let txns = self.txns();
        let left: Vec<&(usize, u32)> = txns.iter().filter(|(o, _)| !e.txns.contains(o)).collect();
        let lowerable = self.lowerable();
        Size {
            incarnations: self.incarnation_faults().iter().filter(|f| !gone.contains(f)).count(),
            faults: self.other_faults().iter().filter(|f| !gone.contains(f)).count(),
            txns: left.len(),
            workers: left.iter().map(|(_, w)| *w).collect::<BTreeSet<_>>().len(),
            values: lowerable
                .iter()
                .filter(|o| !e.txns.contains(o) && !e.values.contains(o))
                .count(),
            ballast: self.plan.ballast.len() - removed_ballast(self.plan, &e.ballast).len()
                + usize::from(!e.ballast_values && self.ballast_lowerable()),
        }
    }
    fn ballast_lowerable(&self) -> bool {
        self.plan.ballast.iter().any(|r| match r {
            check::ballast::Record::Write { entries, .. } => {
                entries.iter().any(|p| p.bytes > self.least_bytes)
            }
            _ => false,
        })
    }
    #[must_use]
    pub fn apply(&self, e: &Edits) -> Plan {
        let (shifted, counts, _) = faults::shifted_without_txns(self.plan, &e.txns, self.counts);
        let gone = self.faults_gone(e);
        let keep: BTreeSet<usize> =
            self.faults.iter().map(|f| f.id).filter(|id| !gone.contains(id)).collect();
        let mut plan = if gone.is_empty() {
            shifted
        } else {
            faults::keeping(&shifted, self.faults, &keep, &counts)
        };
        for s in &mut plan.steps {
            if let Step::Txn { ordinal, intent, .. } = s
                && e.values.contains(ordinal)
                && let Some(smaller) = (self.shrink)(intent)
            {
                *intent = smaller;
            }
        }
        let plan = without_txns(&plan, &e.txns);
        let gone = removed_ballast(self.plan, &e.ballast);
        let mut plan = plan;
        plan.ballast = plan
            .ballast
            .iter()
            .enumerate()
            .filter(|(i, _)| !gone.contains(i))
            .map(|(_, r)| r.clone())
            .collect();
        if e.ballast_values {
            for r in &mut plan.ballast {
                if let check::ballast::Record::Write { entries, .. } = r {
                    for p in entries {
                        p.bytes = p.bytes.min(self.least_bytes);
                    }
                }
            }
        }
        plan
    }
}
#[must_use]
pub fn removed_ballast(plan: &Plan, gone: &BTreeSet<usize>) -> BTreeSet<usize> {
    use check::ballast::Record;
    let entries: BTreeSet<u64> = gone
        .iter()
        .filter_map(|&i| match plan.ballast.get(i) {
            Some(Record::Write { entries, .. }) => Some(entries.iter().map(|p| p.entry)),
            _ => None,
        })
        .flatten()
        .collect();
    let mut out = gone.clone();
    for (i, r) in plan.ballast.iter().enumerate() {
        if let Record::Read { entry, .. } = r
            && entries.contains(entry)
        {
            out.insert(i);
        }
    }
    out.retain(|&i| i < plan.ballast.len());
    out
}
#[must_use]
pub fn without_txns(plan: &Plan, gone: &BTreeSet<usize>) -> Plan {
    if gone.is_empty() {
        return plan.clone();
    }
    let mut map: BTreeMap<usize, usize> = BTreeMap::new();
    for s in &plan.steps {
        if let Step::Txn { ordinal, .. } = s
            && !gone.contains(ordinal)
        {
            let n = map.len();
            map.insert(*ordinal, n);
        }
    }
    let after = |a: &BTreeSet<usize>| a.iter().filter_map(|o| map.get(o).copied()).collect();
    let steps = plan
        .steps
        .iter()
        .filter_map(|s| match s {
            Step::Txn { ordinal, worker, intent } => map.get(ordinal).map(|&n| Step::Txn {
                ordinal: n,
                worker: *worker,
                intent: intent.clone(),
            }),
            Step::Kill { after: a, serving } => {
                Some(Step::Kill { after: after(a), serving: serving.clone() })
            }
            Step::Lifecycle { call, kill_ns, after: a, serving } => Some(Step::Lifecycle {
                call: call.clone(),
                kill_ns: *kill_ns,
                after: after(a),
                serving: serving.clone(),
            }),
            Step::Act { resolved, after: a, serving } => Some(Step::Act {
                resolved: resolved.clone(),
                after: after(a),
                serving: serving.clone(),
            }),
        })
        .collect();
    let mut outcomes = vec![None; map.len()];
    for (&old, &new) in &map {
        outcomes[new] = plan.outcomes.get(old).copied().flatten();
    }
    Plan { steps, outcomes, ..plan.clone() }
}
pub fn membership_holds(plan: &Plan, initial: u32) -> Result<(), String> {
    let mut members: BTreeSet<NodeId> = (0..initial).map(NodeId).collect();
    let mut next = initial;
    for s in &plan.steps {
        let Step::Act { resolved, .. } = s else { continue };
        let act = &resolved.act;
        for n in act.nodes() {
            if !members.contains(n) {
                return Err(format!("act {act:?} names node {} not a member then", n.0));
            }
        }
        if let ::faults::Act::Replace { nodes } = act {
            for n in nodes {
                members.remove(n);
                members.insert(NodeId(next));
                next += 1;
            }
        }
    }
    Ok(())
}
