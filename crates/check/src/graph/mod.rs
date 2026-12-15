use history::Key;
use history::certificate::{
    Attestation, Certificate, ConformanceWitness, CycleCertificate, CycleClass, FORMAT, Finding,
    OpRef, ReplayScope, ViewCut, ViewWitness,
};
use std::collections::{BTreeMap, BTreeSet};
pub mod absent;
pub mod cert;
pub mod class;
pub mod conform;
pub mod csr;
pub mod data;
pub mod decide;
pub mod labels;
pub mod order;
pub mod returns;
pub mod scc;
pub mod schedule;
pub mod search;
pub mod survival;
pub mod txn;
pub mod view;
pub use absent::Absences;
pub use cert::{CertContext, explain};
pub use class::{all_classes, classify, implies};
pub use conform::{NoWitness, WitnessKind, WitnessSpec};
pub use csr::Graph;
pub use data::{DataEdge, DataEdges};
pub use decide::{Decision, Found, Seed, close_forbidden, decide, needed, snapshot_violation};
pub use labels::{Label, LabelSet};
pub use returns::resolve_returns;
pub use search::{Budget, Witness, witness};
pub use survival::{LossWindow, Survivors, UnknownPolicy, apply_windows};
pub use txn::{BuildError, Txn, TxnIx, Txns};
pub use view::ViewGraph;
#[derive(Debug, Clone, Copy)]
pub struct Core<'a> {
    pub txns: &'a Txns,
    pub data: &'a DataEdges,
    pub windows: &'a [LossWindow],
    pub attest: &'a Attestations,
    pub absences: &'a Absences,
}
pub type Attestations = BTreeMap<u32, BTreeMap<TxnIx, Attestation>>;
#[derive(Debug, Clone)]
pub struct Spec {
    pub forbid: BTreeSet<CycleClass>,
    pub budget: Budget,
    pub unknown: UnknownPolicy,
    pub embedded: bool,
    pub dirty_keys: BTreeSet<Key>,
    pub witness: Option<WitnessSpec>,
}
impl Spec {
    #[must_use]
    pub fn forbidding(forbid: BTreeSet<CycleClass>) -> Spec {
        Spec {
            forbid,
            budget: Budget::default(),
            unknown: UnknownPolicy::default(),
            embedded: false,
            dirty_keys: BTreeSet::new(),
            witness: None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CycleFinding {
    pub class: CycleClass,
    pub witness: Witness,
    pub certificate: Certificate,
    pub explanation: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewReport {
    pub era: u32,
    pub members: usize,
    pub data_edges: usize,
    pub decision: Decision,
    pub violated: bool,
    pub cycles: Vec<CycleFinding>,
    pub conformance: Option<Result<ViewWitness, NoWitness>>,
    pub attempts: Vec<Attempt>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    pub policy: UnknownPolicy,
    pub without: Vec<OpRef>,
    pub refused: Option<(String, Vec<OpRef>)>,
}
impl Attempt {
    fn of(
        txns: &Txns,
        policy: UnknownPolicy,
        without: &BTreeSet<u32>,
        r: &Result<ViewWitness, NoWitness>,
    ) -> Attempt {
        let op = |t: TxnIx| txns.get(t).op;
        let refused = r.as_ref().err().map(|e| {
            let blame = match e {
                NoWitness::Undecided { blame, .. } => blame.iter().map(|&t| op(t)).collect(),
                _ => Vec::new(),
            };
            (e.to_string(), blame)
        });
        Attempt { policy, without: without.iter().map(|&t| op(TxnIx(t))).collect(), refused }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub views: Vec<ViewReport>,
    pub no_dependencies: bool,
    scans: bool,
    embedded: bool,
}
impl Report {
    #[must_use]
    pub fn violated(&self) -> bool {
        self.views.iter().any(|v| v.violated)
    }
    #[must_use]
    pub fn classes(&self) -> Vec<CycleClass> {
        let found: BTreeSet<CycleClass> =
            self.views.iter().flat_map(|v| v.decision.found.iter().map(|f| f.class)).collect();
        all_classes().into_iter().filter(|c| found.contains(c)).collect()
    }
    pub fn certificates(&self) -> impl Iterator<Item = &Certificate> {
        self.views.iter().flat_map(|v| v.cycles.iter().map(|c| &c.certificate))
    }
    pub fn conformance(&self) -> Result<ConformanceWitness, NoWitness> {
        if self.violated() {
            return Err(NoWitness::Violated);
        }
        let mut views = Vec::new();
        for v in &self.views {
            match &v.conformance {
                Some(Ok(w)) => views.push(w.clone()),
                Some(Err(NoWitness::Cycle(e))) => {
                    return Err(NoWitness::Cycle(format!("era {}: {e}", v.era)));
                }
                Some(Err(NoWitness::Undecided { why, blame })) => {
                    return Err(NoWitness::Undecided {
                        why: format!("era {}: {why}", v.era),
                        blame: blame.clone(),
                    });
                }
                Some(Err(e)) => return Err(e.clone()),
                None => return Err(NoWitness::NotRequested),
            }
        }
        Ok(ConformanceWitness {
            format: FORMAT,
            embedded: self.embedded,
            scope: ReplayScope { scans: self.scans },
            views,
        })
    }
}
fn choosable(t: &txn::Txn, era: u32) -> bool {
    t.unknown_in.is_some_and(|k| k < era)
        || (t.outcome == history::Outcome::Info && t.writer.is_none() && !t.read_only)
}
#[must_use]
pub fn commit_cuts(core: &Core<'_>, embedded: bool, ops: &[OpRef]) -> Vec<ViewCut> {
    let none = BTreeSet::new();
    let mut out = Vec::new();
    for &o in ops {
        let Some(t) = core.txns.by_op(o) else { continue };
        let tx = core.txns.get(t);
        if tx.outcome != history::Outcome::Info {
            continue;
        }
        let Some((&era, attest)) =
            core.attest.range(tx.era + 1..).find(|(_, a)| a.contains_key(&t))
        else {
            continue;
        };
        let view = ViewGraph::build(core.txns, core.data, era, UnknownPolicy::Exclude);
        let ctx = CertContext {
            view: &view,
            windows: core.windows,
            attest,
            embedded,
            dirty_keys: &none,
            chosen: false,
        };
        out.push(cert::view_cut(&ctx, &[t]));
    }
    out
}
const CHOSEN_BUDGET: usize = 64;
fn chosen_witness(
    core: &Core<'_>,
    ctx: &CertContext<'_>,
    ws: &WitnessSpec,
    era: u32,
    attempts: &mut Vec<Attempt>,
) -> Option<ViewWitness> {
    for policy in [UnknownPolicy::IncludeDeletes, UnknownPolicy::Include] {
        let mut stack: Vec<BTreeSet<u32>> = vec![BTreeSet::new()];
        let mut tried: BTreeSet<BTreeSet<u32>> = BTreeSet::new();
        while let Some(without) = stack.pop() {
            if tried.len() >= CHOSEN_BUDGET {
                break;
            }
            if !tried.insert(without.clone()) {
                continue;
            }
            let all = ViewGraph::build_without(core.txns, core.data, era, policy, &without);
            let chosen = CertContext { view: &all, chosen: true, ..*ctx };
            let r = conform::view_witness(&chosen, ws, core.absences);
            attempts.push(Attempt::of(core.txns, policy, &without, &r));
            let blame = match r {
                Ok(w) => return Some(w),
                Err(NoWitness::Undecided { blame, .. }) => blame,
                Err(_) => continue,
            };
            let undecided = |t: &&TxnIx| all.in_view[t.ix()] && choosable(core.txns.get(**t), era);
            for t in blame.iter().filter(undecided).rev() {
                let mut next = without.clone();
                next.insert(t.0);
                stack.push(next);
            }
        }
    }
    None
}
#[must_use]
pub fn check(core: &Core<'_>, spec: &Spec) -> Report {
    let eras = core.windows.len() + 1;
    let forbid = decide::close_forbidden(&spec.forbid);
    let none = BTreeMap::new();
    let mut views = Vec::with_capacity(eras);
    for era in 0..eras {
        let era = u32::try_from(era).expect("fits");
        let view = ViewGraph::build(core.txns, core.data, era, spec.unknown);
        let decision = decide(&view.graph, &forbid);
        let violated = decision.violates(&forbid);
        debug_assert!(violated || decision.hidden(&forbid).is_empty());
        let ctx = CertContext {
            view: &view,
            windows: core.windows,
            attest: core.attest.get(&era).unwrap_or(&none),
            embedded: spec.embedded,
            dirty_keys: &spec.dirty_keys,
            chosen: false,
        };
        let cycles = decision
            .found
            .iter()
            .map(|f| {
                let w = witness(&view.graph, f, spec.budget);
                let certificate = cert::cycle_certificate(&ctx, &w);
                let explanation = match &certificate.finding {
                    Finding::Cycle(c) => explain(c),
                    Finding::Direct(_) => String::new(),
                };
                CycleFinding { class: f.class, witness: w, certificate, explanation }
            })
            .collect();
        let mut attempts = Vec::new();
        let conformance = match (&spec.witness, violated) {
            (Some(ws), false) => {
                let first = conform::view_witness(&ctx, ws, core.absences);
                attempts.push(Attempt::of(core.txns, spec.unknown, &BTreeSet::new(), &first));
                Some(match first {
                    Err(e @ NoWitness::Undecided { .. })
                        if spec.unknown == UnknownPolicy::Exclude =>
                    {
                        chosen_witness(core, &ctx, ws, era, &mut attempts).ok_or(e)
                    }
                    other => other,
                })
            }
            _ => None,
        };
        let conformance = conformance.map(|c| {
            c.map_err(|e| match e {
                NoWitness::Undecided { why, blame } if !blame.is_empty() => {
                    let ops: Vec<String> =
                        blame.iter().map(|&t| core.txns.get(t).op.0.to_string()).collect();
                    NoWitness::Undecided {
                        why: format!("{why} (naming operations {})", ops.join(", ")),
                        blame,
                    }
                }
                other => other,
            })
        });
        views.push(ViewReport {
            era,
            members: view.members.len(),
            data_edges: view.data_edges,
            decision,
            violated,
            cycles,
            conformance,
            attempts,
        });
    }
    Report {
        views,
        no_dependencies: !core.data.has_dependencies(),
        scans: spec.witness.is_some_and(|w| w.scans),
        embedded: spec.embedded,
    }
}
#[must_use]
pub fn as_cycle(c: &Certificate) -> Option<&CycleCertificate> {
    match &c.finding {
        Finding::Cycle(c) => Some(c),
        Finding::Direct(_) => None,
    }
}
