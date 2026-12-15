use crate::lifecycle::{self, Stats};
use check::graph::Budget;
use check::pipeline::{self, Config};
use check::verdict::{Finding, Validation, Verdict};
use history::Entry;
use history::certificate::{Certificate, ConformanceWitness};
use serde::{Deserialize, Serialize};
use types::{ClassFamily, Contract, Fingerprint, Model, Validity};
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub fingerprint: Fingerprint,
    pub at: u64,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validity: Option<Validity>,
    #[serde(default, skip_serializing_if = "is_not_applicable")]
    pub validation: Validation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<Certificate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linear: Option<Box<check::linear::Account>>,
}
fn is_not_applicable(v: &Validation) -> bool {
    *v == Validation::NotApplicable
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub validity: Validity,
    pub fingerprint: Option<Fingerprint>,
    pub failures: Vec<Failure>,
    pub stats: Stats,
    #[serde(default)]
    pub checked: Vec<check::verdict::Property>,
    #[serde(default)]
    pub properties: crate::properties::Ledger,
}
pub const MAX_FAILURES: usize = 256;
#[derive(Debug, Clone)]
pub struct Inputs {
    pub lifecycle: lifecycle::Inputs,
    pub model: Model,
    pub embedded: bool,
    pub analysis: workloads::Analysis,
}
trait Judge {
    fn verdict(
        &self,
        entries: &[Entry],
        cfg: &Config<'_>,
        extra: Vec<Finding>,
    ) -> Result<Verdict, pipeline::Unusable>;
    fn checked(
        &self,
        _: &[Entry],
        _: &Config<'_>,
    ) -> Option<Result<pipeline::Checked, pipeline::Unusable>> {
        None
    }
}
struct Transactional(fn(&[Entry], &Config<'_>) -> Result<pipeline::Checked, pipeline::Unusable>);
impl Judge for Transactional {
    fn verdict(
        &self,
        entries: &[Entry],
        cfg: &Config<'_>,
        extra: Vec<Finding>,
    ) -> Result<Verdict, pipeline::Unusable> {
        let checked = (self.0)(entries, cfg)?;
        Ok(checked.verdict_with(
            extra,
            |c| certificate(entries, c),
            |w| witness(entries, w, cfg.contract),
        ))
    }
    fn checked(
        &self,
        entries: &[Entry],
        cfg: &Config<'_>,
    ) -> Option<Result<pipeline::Checked, pipeline::Unusable>> {
        Some((self.0)(entries, cfg))
    }
}
struct Linearizable;
impl Judge for Linearizable {
    fn verdict(
        &self,
        entries: &[Entry],
        cfg: &Config<'_>,
        extra: Vec<Finding>,
    ) -> Result<Verdict, pipeline::Unusable> {
        if !cfg.model.implies(Model::Linearizable) {
            return Transactional(pipeline::register).verdict(entries, cfg, extra);
        }
        let lcfg = check::linear::Config {
            contract: cfg.contract,
            embedded: cfg.embedded,
            budget: check::linear::DEFAULT_BUDGET,
        };
        let l = check::linear::check(entries, &lcfg)?;
        Ok(l.verdict_with(
            extra,
            |c| certificate(entries, c),
            |w| witness(entries, w, cfg.contract),
        ))
    }
    fn checked(
        &self,
        entries: &[Entry],
        cfg: &Config<'_>,
    ) -> Option<Result<pipeline::Checked, pipeline::Unusable>> {
        if cfg.model.implies(Model::Linearizable) {
            return None;
        }
        Transactional(pipeline::register).checked(entries, cfg)
    }
}
trait Beside {
    fn findings(&self, entries: &[Entry], inputs: &Inputs) -> Vec<Finding>;
}
struct Timestamps;
impl Beside for Timestamps {
    fn findings(&self, entries: &[Entry], inputs: &Inputs) -> Vec<Finding> {
        check::timestamps::check(entries, inputs.lifecycle.contract.timestamps)
    }
}
struct Scans;
impl Beside for Scans {
    fn findings(&self, entries: &[Entry], inputs: &Inputs) -> Vec<Finding> {
        let model = inputs.model;
        let snapshot =
            model.implies(Model::SnapshotIsolation) || model.implies(Model::Serializable);
        let survived =
            pipeline::survived_info(entries, inputs.embedded, &inputs.lifecycle.contract)
                .unwrap_or_default();
        check::ranges::check(entries, snapshot, check::lattice::name(model), &survived)
    }
}
struct Bank;
impl Beside for Bank {
    fn findings(&self, entries: &[Entry], inputs: &Inputs) -> Vec<Finding> {
        let model = inputs.model;
        let rules = workloads::bank::Rules {
            snapshot: model.implies(Model::SnapshotIsolation) || model.implies(Model::Serializable),
            no_write_skew: model.implies(Model::Serializable),
        };
        let clause = check::lattice::name(model);
        workloads::bank::check(entries, rules)
            .into_iter()
            .map(|v| {
                let fp = Fingerprint::new("bank", clause, v.class, ClassFamily::Direct);
                Finding::invalid(fp, v.at, v.detail)
            })
            .collect()
    }
}
struct Internal;
impl Beside for Internal {
    fn findings(&self, entries: &[Entry], inputs: &Inputs) -> Vec<Finding> {
        let model = inputs.model;
        let rules = workloads::internal::Rules {
            snapshot: model.implies(Model::SnapshotIsolation) || model.implies(Model::Serializable),
        };
        let clause = check::lattice::name(model);
        workloads::internal::check(entries, rules)
            .into_iter()
            .map(|v| {
                let fp = Fingerprint::new("internal", clause, v.class, ClassFamily::Direct);
                Finding::invalid(fp, v.at, v.detail)
            })
            .collect()
    }
}
struct ModelOracle;
impl Beside for ModelOracle {
    fn findings(&self, entries: &[Entry], inputs: &Inputs) -> Vec<Finding> {
        let model = inputs.model;
        let realtime = check::lattice::realtime(model);
        let clause = check::lattice::name(model);
        let fp = |class: &str, family| Fingerprint::new("model", clause, class, family);
        if !realtime || !inputs.embedded {
            let why = if realtime { "an embedded target's" } else { "real-time order's" };
            return vec![Finding::unknown(
                fp("not-judged", ClassFamily::Harness),
                0,
                format!("the model oracle judges {why} histories only; this run's is not one"),
            )];
        }
        let contract = &inputs.lifecycle.contract;
        let damage = check::damage::Active::from_history(entries, contract);
        match check::model::check(entries, contract, &damage) {
            check::model::Verdict::Agrees => vec![],
            check::model::Verdict::Diverged { at, detail } => {
                vec![Finding::invalid(
                    fp(check::model::DIVERGENCE, ClassFamily::Direct),
                    at,
                    detail,
                )]
            }
            check::model::Verdict::Unjudged(why) => {
                vec![Finding::unknown(fp("not-judged", ClassFamily::Harness), 0, why)]
            }
        }
    }
}
struct Probes;
impl Beside for Probes {
    fn findings(&self, entries: &[Entry], inputs: &Inputs) -> Vec<Finding> {
        let model = inputs.model;
        let damage = check::damage::Active::from_history(entries, &inputs.lifecycle.contract);
        let lossy: Vec<(u64, u64)> = check::survival::windows::windows(entries, &damage)
            .iter()
            .map(|w| (w.open, w.close))
            .collect();
        let clause = check::lattice::name(model);
        workloads::probes::check(entries, &lossy)
            .observations
            .into_iter()
            .filter_map(|o| {
                let (anomaly, family) = match o.shown {
                    workloads::probes::Shown::Cycle(c) => {
                        (check::lattice::Anomaly::Cycle(c), ClassFamily::Cycle)
                    }
                    workloads::probes::Shown::Direct(d) => (
                        check::lattice::Anomaly::Direct(check::lattice::direct(d)?),
                        ClassFamily::Direct,
                    ),
                };
                check::lattice::violates(anomaly, model).then(|| {
                    let fp = Fingerprint::new("probes", clause, anomaly.name(), family);
                    Finding::invalid(fp, o.at, o.detail)
                })
            })
            .collect()
    }
}
fn beside(name: &str) -> Option<Box<dyn Beside>> {
    match name {
        "timestamps" => Some(Box::new(Timestamps)),
        "scans" => Some(Box::new(Scans)),
        "bank" => Some(Box::new(Bank)),
        "internal" => Some(Box::new(Internal)),
        "model" => Some(Box::new(ModelOracle)),
        "probes" => Some(Box::new(Probes)),
        _ => None,
    }
}
fn judge(name: &str) -> Option<Box<dyn Judge>> {
    match name {
        "list-append" => Some(Box::new(Transactional(pipeline::list_append))),
        "register" => Some(Box::new(Transactional(pipeline::register))),
        "linearizability" => Some(Box::new(Linearizable)),
        _ => None,
    }
}
#[must_use]
pub fn model(contract: &Contract, mode: &str) -> Model {
    contract.model(mode).unwrap_or_else(|| {
        let declared: Vec<Model> = contract.consistency.iter().map(|(_, m)| *m).collect();
        declared
            .iter()
            .copied()
            .find(|m| declared.iter().all(|o| m.implies(*o)))
            .unwrap_or(Model::ReadUncommitted)
    })
}
fn certificate(entries: &[Entry], c: &Certificate) -> Validation {
    match validate::certificate(entries, c) {
        Ok(()) => Validation::Accepted,
        Err(r) => Validation::Rejected { reason: format!("{}: {}", r.rule, r.detail) },
    }
}
fn witness(entries: &[Entry], w: &ConformanceWitness, contract: &Contract) -> Validation {
    match validate::witness(entries, w, contract) {
        Ok(()) => Validation::Accepted,
        Err(r) => Validation::Rejected { reason: format!("{}: {}", r.rule, r.detail) },
    }
}
#[must_use]
pub fn checked(
    entries: &[Entry],
    inputs: &Inputs,
) -> Option<Result<pipeline::Checked, pipeline::Unusable>> {
    let cfg = Config {
        contract: &inputs.lifecycle.contract,
        model: inputs.model,
        embedded: inputs.embedded,
        budget: Budget::default(),
    };
    judge(inputs.analysis.analyzers.first().map_or("", String::as_str))?.checked(entries, &cfg)
}
#[must_use]
pub fn check(entries: &[Entry], inputs: &Inputs) -> Report {
    check_with(entries, inputs, Vec::new())
}
#[must_use]
pub fn check_with(entries: &[Entry], inputs: &Inputs, extra: Vec<Finding>) -> Report {
    let (verdict, stats) = verdict_with(entries, inputs, extra);
    report(verdict, stats)
}
#[must_use]
pub fn verdict(entries: &[Entry], inputs: &Inputs) -> Verdict {
    verdict_with(entries, inputs, Vec::new()).0
}
fn verdict_with(entries: &[Entry], inputs: &Inputs, extra: Vec<Finding>) -> (Verdict, Stats) {
    let mut life = lifecycle::check(entries, &inputs.lifecycle);
    life.findings.extend(extra);
    let cfg = Config {
        contract: &inputs.lifecycle.contract,
        model: inputs.model,
        embedded: inputs.embedded,
        budget: Budget::default(),
    };
    let name = inputs.analysis.analyzers.first().map_or("", String::as_str);
    let Some(j) = judge(name) else {
        let mut findings = life.findings;
        findings.push(Finding::unknown(
            Fingerprint::new("history", "analysis", "no-analyzer", ClassFamily::Harness),
            0,
            format!("no analyzer named {name:?} judges this history"),
        ));
        return (check::verdict::merge(findings, Vec::new(), None), life.stats);
    };
    let mut extra = life.findings.clone();
    for &m in inputs.analysis.check_models.iter().filter(|&&m| m != inputs.model) {
        let also = Config { model: m, ..cfg };
        if let Ok(v) = j.verdict(entries, &also, Vec::new()) {
            let clause = check::lattice::name(m);
            extra.extend(v.findings.into_iter().filter(|f| {
                f.validity == Validity::Invalid
                    && f.fingerprint.source == "isolation"
                    && f.fingerprint.clause == clause
            }));
        }
        let under = Inputs { model: m, ..inputs.clone() };
        for name in inputs.analysis.analyzers.iter().skip(1) {
            if let Some(b) = beside(name) {
                let clause = check::lattice::name(m);
                extra.extend(
                    b.findings(entries, &under).into_iter().filter(|f| {
                        f.validity == Validity::Invalid && f.fingerprint.clause == clause
                    }),
                );
            }
        }
    }
    for name in inputs.analysis.analyzers.iter().skip(1) {
        if let Some(b) = beside(name) {
            extra.extend(b.findings(entries, inputs));
        }
    }
    let contract = &inputs.lifecycle.contract;
    let damage = check::damage::Active::from_history(entries, contract);
    extra.extend(check::ballast::check(entries, contract, &damage, inputs.embedded));
    let verdict: Verdict = match j.verdict(entries, &cfg, extra) {
        Ok(mut v) => {
            for n in inputs.analysis.analyzers.iter().filter(|n| *n == name || beside(n).is_some())
            {
                if let Some(s) = ran(n) {
                    let mut p = check::verdict::Property::of(s);
                    p.evaluate(true);
                    v.properties.push(p);
                }
            }
            v
        }
        Err(e) => {
            let mut findings = life.findings;
            findings.push(Finding::unknown(
                Fingerprint::new("history", "format", "unusable", ClassFamily::Harness),
                0,
                e.to_string(),
            ));
            check::verdict::merge(findings, Vec::new(), None)
        }
    };
    (verdict, life.stats)
}
fn ran(name: &str) -> Option<&'static assert::Site> {
    Some(match name {
        "list-append" => assert::site!(Reachable, "the list-append checker ran"),
        "register" => assert::site!(Reachable, "the register checker ran"),
        "linearizability" => {
            assert::site!(Reachable, "the linearizability checker ran")
        }
        "timestamps" => assert::site!(Reachable, "the timestamps checker ran"),
        "scans" => assert::site!(Reachable, "the scans checker ran"),
        "bank" => assert::site!(Reachable, "the bank checker ran"),
        "internal" => assert::site!(Reachable, "the internal checker ran"),
        "model" => assert::site!(Reachable, "the model checker ran"),
        "probes" => assert::site!(Reachable, "the probes checker ran"),
        _ => return None,
    })
}
fn report(verdict: Verdict, mut stats: Stats) -> Report {
    stats.findings = Some(verdict.findings.len() as u64);
    Report {
        checked: verdict.properties.clone(),
        properties: crate::properties::Ledger::default(),
        validity: verdict.validity,
        fingerprint: verdict.fingerprint,
        failures: verdict
            .findings
            .into_iter()
            .take(MAX_FAILURES)
            .map(|f| Failure {
                fingerprint: f.fingerprint,
                at: f.at,
                detail: f.detail,
                validity: Some(f.validity),
                validation: f.validation,
                certificate: f.certificate,
                linear: f.linear,
            })
            .collect(),
        stats,
    }
}
