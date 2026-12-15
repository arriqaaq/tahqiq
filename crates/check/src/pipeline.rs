use crate::analyzer::{self, Lists, Registers, VersionOrder};
use crate::damage;
use crate::graph::{self, Budget, Core, Spec, Txns, apply_windows, resolve_returns};
use crate::lattice;
use crate::simple;
use crate::survival;
use crate::verdict::{self, Finding, Property, Validation, Verdict};
use history::certificate::{Certificate, ConformanceWitness, OpRef};
use history::{Entry, PairIndex};
use std::collections::BTreeSet;
use types::{ClassFamily, Contract, Fingerprint, Model, TxnId};
#[derive(Debug, Clone)]
pub struct Config<'a> {
    pub contract: &'a Contract,
    pub model: Model,
    pub embedded: bool,
    pub budget: Budget,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unusable {
    Malformed(String),
    Writers(String),
}
impl std::fmt::Display for Unusable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unusable::Malformed(e) => write!(f, "the history is malformed: {e}"),
            Unusable::Writers(e) => write!(f, "the writer ids are inconsistent: {e}"),
        }
    }
}
#[derive(Debug, Clone)]
pub struct Checked {
    pub findings: Vec<(Finding, Option<Certificate>)>,
    pub properties: Vec<Property>,
    pub witness: Option<ConformanceWitness>,
    pub report: graph::Report,
    pub survival: survival::Report,
    pub analysis: analyzer::Analysis,
    pub txns: graph::Txns,
    pub damage: damage::Active,
}
impl Checked {
    pub fn verdict(
        &self,
        certificate: impl Fn(&Certificate) -> Validation,
        witness: impl Fn(&ConformanceWitness) -> Validation,
    ) -> Verdict {
        self.verdict_with(Vec::new(), certificate, witness)
    }
    pub fn verdict_with(
        &self,
        extra: Vec<Finding>,
        certificate: impl Fn(&Certificate) -> Validation,
        witness: impl Fn(&ConformanceWitness) -> Validation,
    ) -> Verdict {
        let mut findings: Vec<Finding> = self
            .findings
            .iter()
            .map(|(f, c)| match c {
                Some(c) => f.clone().certified(c, certificate(c)),
                None => f.clone(),
            })
            .collect();
        findings.extend(extra);
        let findings = self.damage.attribute(findings);
        let w = self.witness.as_ref().map(witness);
        verdict::merge(findings, self.properties.clone(), w.as_ref())
    }
}
pub fn list_append(entries: &[Entry], cfg: &Config<'_>) -> Result<Checked, Unusable> {
    check(entries, cfg, &Lists)
}
pub fn register(entries: &[Entry], cfg: &Config<'_>) -> Result<Checked, Unusable> {
    check(entries, cfg, &Registers)
}
pub fn check(
    entries: &[Entry],
    cfg: &Config<'_>,
    order: &dyn VersionOrder,
) -> Result<Checked, Unusable> {
    let Prepared { txns, analysis, surv, windows, damage } =
        prepare(entries, cfg.embedded, cfg.contract, order)?;
    let row = lattice::row(cfg.model);
    let forbid = lattice::forbidden_cycles(cfg.model);
    let mut spec = Spec::forbidding(forbid.clone());
    spec.budget = cfg.budget;
    spec.embedded = cfg.embedded;
    spec.dirty_keys = analysis.dirty_keys.clone();
    spec.witness = row.witness;
    let core = Core {
        txns: &txns,
        data: &analysis.edges,
        windows: &windows,
        attest: &surv.attest,
        absences: &analysis.absences,
    };
    let report = graph::check(&core, &spec);
    let clause = lattice::name(cfg.model);
    let mut findings: Vec<(Finding, Option<Certificate>)> =
        verdict::isolation_findings(&report, &forbid, clause)
            .into_iter()
            .map(|(f, c)| (f, Some(c)))
            .collect();
    findings.extend(analysis.findings(cfg.model, cfg.embedded).into_iter().map(|(f, mut c)| {
        if let Some(Certificate { finding: history::certificate::Finding::Direct(d), .. }) = &mut c
        {
            let ops: Vec<OpRef> = std::iter::once(d.op).chain(d.other).collect();
            d.commits = graph::commit_cuts(&core, cfg.embedded, &ops);
        }
        (f, c)
    }));
    findings.extend(surv.findings.iter().cloned().map(|f| (f, None)));
    findings.extend(simple::values(entries).into_iter().map(|f| (f, None)));
    let mut witness = None;
    let invalid = findings.iter().any(|(f, _)| f.validity == types::Validity::Invalid);
    if !report.violated() && !invalid {
        if report.no_dependencies {
            findings.push((
                Finding::unknown(
                    Fingerprint::new(
                        "isolation",
                        clause,
                        types::verdict::NO_DEPENDENCIES,
                        ClassFamily::Harness,
                    ),
                    0,
                    "no transaction depends on another: the history says nothing about isolation",
                ),
                None,
            ));
        } else if let Some((key, why)) = analysis.undecided.first() {
            findings.push((
                Finding::unknown(
                    Fingerprint::new("isolation", clause, "undecided-order", ClassFamily::Harness),
                    0,
                    format!("{}: {why}", String::from_utf8_lossy(&key.0)),
                ),
                None,
            ));
        } else if let Some(at) = analysis.unrecorded_read {
            findings
                .push((
                    Finding::unknown(
                        Fingerprint::new(
                            "isolation",
                            clause,
                            "unrecorded-write",
                            ClassFamily::Harness,
                        ),
                        at,
                        format!(
                            "{at} read a write of a call that left no record of its writes, so no witness can replay it"
                        ),
                    ),
                    None,
                ));
        } else if row.witness.is_none() {
            findings.push((
                Finding::unknown(
                    Fingerprint::new("isolation", clause, "no-witness", ClassFamily::Harness),
                    0,
                    format!(
                        "no witness states {clause}, so its absence of violations is unconfirmed"
                    ),
                ),
                None,
            ));
        } else {
            let not_found = |e: String| {
                Finding::unknown(
                    Fingerprint::new(
                        "isolation",
                        clause,
                        "witness-not-found",
                        ClassFamily::Harness,
                    ),
                    0,
                    format!("the values leave the order open and no schedule was found: {e}"),
                )
            };
            match report.conformance() {
                Ok(mut w) => match graph::schedule::repair(entries, &mut w) {
                    Ok(()) => witness = Some(w),
                    Err(e) => findings.push((not_found(e), None)),
                },
                Err(graph::NoWitness::Undecided { why, .. }) => {
                    findings.push((not_found(why), None));
                }
                Err(e) => {
                    findings.push((
                        Finding::unknown(
                            verdict::checker_error("isolation"),
                            0,
                            format!("no witness: {e}"),
                        ),
                        None,
                    ));
                }
            }
        }
    }
    Ok(Checked {
        findings,
        properties: surv.properties.clone(),
        witness,
        report,
        survival: surv,
        analysis,
        txns,
        damage,
    })
}
#[derive(Debug, Clone)]
pub struct Prepared {
    pub txns: Txns,
    pub analysis: analyzer::Analysis,
    pub surv: survival::Report,
    pub windows: Vec<graph::LossWindow>,
    pub damage: damage::Active,
}
pub fn survived_info(
    entries: &[Entry],
    embedded: bool,
    contract: &Contract,
) -> Result<BTreeSet<u64>, Unusable> {
    let p = prepare(entries, embedded, contract, &analyzer::Registers)?;
    Ok(p.windows
        .iter()
        .filter_map(|w| match &w.survivors {
            graph::Survivors::Listed { survived, .. } => Some(survived.iter().copied()),
            graph::Survivors::Acknowledged => None,
        })
        .flatten()
        .filter(|&t| p.txns.get(t).outcome == history::Outcome::Info)
        .map(|t| p.txns.get(t).op.0)
        .collect())
}
pub fn prepare(
    entries: &[Entry],
    embedded: bool,
    contract: &Contract,
    order: &dyn VersionOrder,
) -> Result<Prepared, Unusable> {
    let pairs = PairIndex::build(entries).map_err(|e| Unusable::Malformed(format!("{e:?}")))?;
    let mut txns =
        Txns::from_history(entries, &pairs).map_err(|e| Unusable::Writers(format!("{e:?}")))?;
    bind_unrecorded(&mut txns, entries);
    resolve_returns(&mut txns, entries, embedded);
    let damage = damage::Active::from_history(entries, contract);
    let opens: Vec<u64> =
        survival::windows::windows(entries, &damage).iter().map(|w| w.open).collect();
    let mut analysis = analyzer::analyze(entries, &txns, &opens, order);
    let surv = survival::check(
        entries,
        &survival::Inputs {
            txns: &txns,
            contract,
            order: Some(&analysis.order),
            damage: &damage,
            embedded,
        },
    );
    let shown: BTreeSet<graph::TxnIx> = surv
        .windows
        .iter()
        .filter_map(|j| match &j.window.survivors {
            graph::Survivors::Listed { survived, .. } => Some(survived.iter().copied()),
            graph::Survivors::Acknowledged => None,
        })
        .flatten()
        .filter(|&t| txns.get(t).outcome == history::Outcome::Info)
        .collect();
    if !shown.is_empty() {
        analysis = analyzer::analyze_knowing(entries, &txns, &opens, order, &shown);
    }
    let windows = surv.loss_windows();
    apply_windows(&mut txns, &windows, &analysis.edges);
    Ok(Prepared { txns, analysis, surv, windows, damage })
}
fn bind_unrecorded(txns: &mut Txns, entries: &[Entry]) {
    let recorded: BTreeSet<u64> = entries
        .iter()
        .filter_map(|e| match &e.event {
            history::Event::Complete { invoke, .. } => Some(*invoke),
            _ => None,
        })
        .collect();
    let used: BTreeSet<TxnId> = txns.ids().filter_map(|t| txns.get(t).writer).collect();
    let unbound: Vec<(graph::TxnIx, OpRef)> = txns
        .ids()
        .map(|t| (t, txns.get(t).op))
        .filter(|(_, op)| !recorded.contains(&op.0) && !used.contains(&TxnId(op.0)))
        .collect();
    for (t, op) in unbound {
        txns.bind_writer(t, TxnId(op.0));
    }
}
