pub mod account;
pub mod chain;
pub mod eras;
pub mod model;
pub mod ops;
pub mod search;
pub mod witness;
use self::model::Register;
use self::search::{Outcome, search};
use crate::analyzer::Registers;
use crate::pipeline::{self, Prepared, Unusable};
use crate::survival;
use crate::verdict::{self, Finding, Property, Validation, Verdict};
pub use account::Account;
use history::certificate::ConformanceWitness;
use history::{Entry, Key};
use std::collections::BTreeMap;
use types::{ClassFamily, Contract, Fingerprint};
pub const DEFAULT_BUDGET: u64 = 5_000_000;
#[derive(Debug, Clone, Copy)]
pub struct Config<'a> {
    pub contract: &'a Contract,
    pub embedded: bool,
    pub budget: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyResult {
    Linearizable,
    NotLinearizable { partial: Vec<u64>, stuck: Vec<u64> },
    Unknown,
    Unchecked(String),
}
#[derive(Debug, Clone)]
pub struct Linear {
    pub findings: Vec<Finding>,
    pub anomalies: Vec<(Finding, Option<history::certificate::Certificate>)>,
    pub properties: Vec<Property>,
    pub witness: Option<ConformanceWitness>,
    pub keys: BTreeMap<Key, KeyResult>,
    pub skipped: ops::Skipped,
    pub survival: survival::Report,
}
fn fp(class: &str, family: ClassFamily) -> Fingerprint {
    Fingerprint::new("linearizability", "linearizable", class, family)
}
fn decide(
    ops: &[search::Op<model::RegisterOp, model::RegisterOut>],
    budget: u64,
) -> (Outcome, account::Decided) {
    match chain::decide(ops) {
        Some(chain::Decision::Linearizable(order)) => {
            (Outcome::Linearizable(order), account::Decided::Search)
        }
        Some(chain::Decision::Violated { earlier, later }) => {
            match search(&Register, ops, budget) {
                Outcome::Unknown { .. } => (
                    Outcome::NotLinearizable { partial: Vec::new(), stuck: vec![later, earlier] },
                    account::Decided::Chain { earlier, later },
                ),
                found => (found, account::Decided::Search),
            }
        }
        None => (search(&Register, ops, budget), account::Decided::Search),
    }
}
fn reads(entries: &[Entry]) -> BTreeMap<u64, Vec<types::TxnId>> {
    let mut out: BTreeMap<u64, Vec<types::TxnId>> = BTreeMap::new();
    for e in entries {
        if let history::Event::Complete { invoke, observed, .. } = &e.event {
            for m in &observed.mops {
                if let history::Mop::Read { version: Some(v), .. } = m {
                    out.entry(*invoke).or_default().push(v.writer);
                }
            }
        }
    }
    out
}
fn show(k: &Key) -> String {
    String::from_utf8_lossy(&k.0).into_owned()
}
pub fn check(entries: &[Entry], cfg: &Config<'_>) -> Result<Linear, Unusable> {
    let Prepared { txns, analysis, surv, windows, damage } =
        pipeline::prepare(entries, cfg.embedded, cfg.contract, &Registers)?;
    let mut findings: Vec<Finding> = surv.findings.clone();
    findings.extend(crate::simple::values(entries));
    let anomalies = analysis.findings(types::Model::ReadCommitted, cfg.embedded);
    let anomalous = anomalies.iter().any(|(f, _)| f.validity == types::Validity::Invalid);
    let uncut = windows.iter().all(|w| w.window.synced);
    let (keys, skipped) =
        if uncut { ops::register_ops(entries, &txns) } else { ops::collect(entries, &txns) };
    let views = if uncut { 1 } else { windows.len() + 1 };
    let mut results = BTreeMap::new();
    let mut lins: Vec<Vec<witness::Linearization>> = vec![Vec::new(); views];
    let mut failed_era: BTreeMap<Key, usize> = BTreeMap::new();
    let mut accounts: BTreeMap<Key, account::Account> = BTreeMap::new();
    for (key, k) in &keys {
        let r = if let Some(v) = k.unrecorded.first() {
            KeyResult::Unchecked(format!(
                "{} reads version {}.{}, whose write left no record",
                show(key),
                v.0,
                v.1
            ))
        } else {
            let mut r = KeyResult::Linearizable;
            for (era, lin) in lins.iter_mut().enumerate() {
                let era32 = u32::try_from(era).expect("fits");
                let ops = if uncut { k.ops.clone() } else { eras::view(k, &txns, era32) };
                let (outcome, decided_by) = decide(&ops, cfg.budget);
                match outcome {
                    Outcome::Linearizable(order) => {
                        let call: BTreeMap<u64, u64> = ops.iter().map(|o| (o.id, o.call)).collect();
                        lin.push(order.iter().map(|id| (*id, call[id])).collect());
                    }
                    Outcome::NotLinearizable { partial, stuck } => {
                        let view = (!uncut).then_some(era32);
                        let a = account::account(
                            &Register, key, view, &ops, &partial, &stuck, decided_by,
                        );
                        accounts.insert(key.clone(), a);
                        r = KeyResult::NotLinearizable { partial, stuck };
                        failed_era.insert(key.clone(), era);
                        break;
                    }
                    Outcome::Unknown { .. } => r = KeyResult::Unknown,
                }
            }
            r
        };
        match &r {
            KeyResult::Linearizable => {}
            KeyResult::NotLinearizable { partial, stuck } => {
                let a = accounts.remove(key);
                let view = if uncut {
                    String::new()
                } else {
                    format!(" in the view of era {}", failed_era.get(key).copied().unwrap_or(0))
                };
                let detail = match a.as_ref().map(|a| a.decided_by) {
                    Some(account::Decided::Chain { earlier, later }) => {
                        format!(
                            "{}{view}: no linearization; the search ran out of its {} steps, and by \
                         the chain of its conditional writes operation {later}, of a later place, \
                         returned before operation {earlier}, of an earlier place, was invoked",
                            show(key),
                            cfg.budget
                        )
                    }
                    _ => {
                        format!(
                            "{}{view}: no linearization; the longest places {} operations ({:?}), and operation {:?} returned before any could follow",
                            show(key),
                            partial.len(),
                            partial.iter().rev().take(8).rev().collect::<Vec<_>>(),
                            stuck
                        )
                    }
                };
                let mut f = Finding::invalid(
                    fp("not-linearizable", ClassFamily::Linearizability),
                    stuck.first().copied().unwrap_or(0),
                    detail,
                );
                f.linear = a.map(Box::new);
                findings.push(f);
            }
            KeyResult::Unknown => {
                findings.push(Finding::unknown(
                    fp("budget", ClassFamily::Harness),
                    0,
                    format!("{}: the search ran out of its {} steps", show(key), cfg.budget),
                ));
            }
            KeyResult::Unchecked(why) => {
                findings.push(Finding::unknown(
                    fp("unchecked", ClassFamily::Harness),
                    0,
                    why.clone(),
                ));
            }
        }
        results.insert(key.clone(), r);
    }
    if skipped.transactions + skipped.other > 0 {
        findings.push(Finding::unknown(
            fp("unjudged-operations", ClassFamily::Harness),
            0,
            format!(
                "{} transactions of several operations and {} operations of other kinds are not \
                 single-key operations, which is all the linearizability checker judges",
                skipped.transactions, skipped.other
            ),
        ));
    }
    let mut witness = None;
    let invalid = anomalous || findings.iter().any(|f| f.validity == types::Validity::Invalid);
    let all_linear = results.values().all(|r| *r == KeyResult::Linearizable);
    if !invalid && all_linear {
        if keys.is_empty() {
            findings.push(Finding::unknown(
                fp("no-operations", ClassFamily::Harness),
                0,
                "no single-key operation to judge",
            ));
        } else {
            let built = if uncut {
                witness::build(&txns, &windows, &lins[0], cfg.embedded)
            } else {
                witness::build_eras(
                    &txns,
                    &windows,
                    &surv.attest,
                    &reads(entries),
                    &lins,
                    cfg.embedded,
                )
            };
            match built {
                Ok(w) => witness = Some(w),
                Err(e) => {
                    findings.push(Finding::unknown(
                        fp("witness-not-found", ClassFamily::Harness),
                        0,
                        e,
                    ));
                }
            }
        }
    }
    let findings = damage.attribute(findings);
    let anomalies =
        anomalies.into_iter().map(|(f, c)| (damage.attribute(vec![f]).remove(0), c)).collect();
    Ok(Linear {
        findings,
        anomalies,
        properties: surv.properties.clone(),
        witness,
        keys: results,
        skipped,
        survival: surv,
    })
}
impl Linear {
    pub fn verdict_with(
        &self,
        extra: Vec<Finding>,
        certificate: impl Fn(&history::certificate::Certificate) -> Validation,
        witness: impl Fn(&ConformanceWitness) -> Validation,
    ) -> Verdict {
        let mut findings = self.findings.clone();
        findings.extend(self.anomalies.iter().map(|(f, c)| match c {
            Some(c) => f.clone().certified(c, certificate(c)),
            None => f.clone(),
        }));
        findings.extend(extra);
        let w = self.witness.as_ref().map(witness);
        verdict::merge(findings, self.properties.clone(), w.as_ref())
    }
}
