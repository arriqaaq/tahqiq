use crate::graph::{self, all_classes, close_forbidden, implies};
use history::certificate::{Certificate, CycleClass};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use types::{ClassFamily, Fingerprint, Validity};
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "status")]
pub enum Validation {
    Accepted,
    Rejected {
        reason: String,
    },
    #[default]
    NotApplicable,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub fingerprint: Fingerprint,
    pub validity: Validity,
    pub at: u64,
    pub detail: String,
    #[serde(default)]
    pub validation: Validation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<Certificate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linear: Option<Box<crate::linear::Account>>,
}
impl Finding {
    pub fn invalid(fingerprint: Fingerprint, at: u64, detail: impl Into<String>) -> Finding {
        Finding {
            fingerprint,
            validity: Validity::Invalid,
            at,
            detail: detail.into(),
            validation: Validation::NotApplicable,
            certificate: None,
            linear: None,
        }
    }
    pub fn unknown(fingerprint: Fingerprint, at: u64, detail: impl Into<String>) -> Finding {
        Finding { validity: Validity::Unknown, ..Finding::invalid(fingerprint, at, detail) }
    }
    #[must_use]
    pub fn validated(mut self, v: Validation) -> Finding {
        self.validation = v;
        self
    }
    #[must_use]
    pub fn certified(mut self, c: &Certificate, v: Validation) -> Finding {
        self.certificate = Some(c.clone());
        self.validation = v;
        self
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PropertyKind {
    Always,
    Sometimes,
    Reachable,
    Unreachable,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Property {
    pub name: String,
    pub kind: PropertyKind,
    pub evaluations: u64,
    pub held: u64,
}
impl From<assert::Kind> for PropertyKind {
    fn from(k: assert::Kind) -> PropertyKind {
        match k {
            assert::Kind::Always | assert::Kind::AlwaysOrUnreachable => PropertyKind::Always,
            assert::Kind::Sometimes => PropertyKind::Sometimes,
            assert::Kind::Reachable => PropertyKind::Reachable,
            assert::Kind::Unreachable => PropertyKind::Unreachable,
        }
    }
}
impl Property {
    pub fn unreached(name: impl Into<String>, kind: PropertyKind) -> Property {
        Property { name: name.into(), kind, evaluations: 0, held: 0 }
    }
    pub fn of(site: &'static assert::Site) -> Property {
        Property::unreached(site.message, site.kind.into())
    }
    pub fn evaluate(&mut self, holds: bool) {
        self.evaluations += 1;
        if holds {
            self.held += 1;
        }
    }
    #[must_use]
    pub fn fails_run(&self) -> bool {
        match self.kind {
            PropertyKind::Always => self.held < self.evaluations,
            PropertyKind::Unreachable => self.evaluations > 0,
            PropertyKind::Sometimes | PropertyKind::Reachable => false,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub validity: Validity,
    pub fingerprint: Option<Fingerprint>,
    pub findings: Vec<Finding>,
    pub properties: Vec<Property>,
}
pub const PROPERTIES: &str = "properties";
fn rank(f: ClassFamily) -> u8 {
    match f {
        ClassFamily::Value => 0,
        ClassFamily::Direct => 1,
        ClassFamily::Survival => 2,
        ClassFamily::Cycle => 3,
        ClassFamily::Linearizability => 4,
        ClassFamily::Lifecycle => 5,
        ClassFamily::Harness => 6,
    }
}
fn class_rank(fp: &Fingerprint) -> usize {
    match fp.family {
        ClassFamily::Cycle => {
            all_classes().iter().position(|c| c.name() == fp.class).unwrap_or(usize::MAX)
        }
        ClassFamily::Survival => {
            SURVIVAL_ORDER.iter().position(|c| *c == fp.class).unwrap_or(SURVIVAL_ORDER.len())
        }
        _ => 0,
    }
}
pub const SURVIVAL_ORDER: [&str; 6] = [
    "torn-transaction",
    "aborted-survived",
    "resurrected",
    "lost-write",
    "hole",
    "lost-dependency",
];
#[must_use]
pub fn isolation_findings(
    report: &graph::Report,
    forbid: &BTreeSet<CycleClass>,
    clause: &str,
) -> Vec<(Finding, Certificate)> {
    let forbid = close_forbidden(forbid);
    let mut out = Vec::new();
    for view in &report.views {
        for c in &view.cycles {
            if !forbid.iter().any(|&f| implies(c.class, f)) {
                continue;
            }
            let at = graph::as_cycle(&c.certificate)
                .and_then(|cc| cc.edges.iter().map(|e| e.from.0).min())
                .unwrap_or(0);
            let detail = format!("era {}: {}", view.era, c.explanation);
            let fp = Fingerprint::new("isolation", clause, c.class.name(), ClassFamily::Cycle);
            out.push((Finding::invalid(fp, at, detail), c.certificate.clone()));
        }
    }
    out
}
#[must_use]
pub fn checker_error(source: &str) -> Fingerprint {
    Fingerprint::new(source, "certificate", "checker-error", ClassFamily::Harness)
}
#[must_use]
pub fn merge(
    findings: Vec<Finding>,
    mut properties: Vec<Property>,
    witness: Option<&Validation>,
) -> Verdict {
    let mut out: Vec<Finding> = findings
        .into_iter()
        .map(|f| match &f.validation {
            Validation::Rejected { reason } => Finding {
                fingerprint: checker_error(&f.fingerprint.source),
                validity: Validity::Unknown,
                at: f.at,
                detail: format!("{} (its certificate was rejected: {reason})", f.detail),
                validation: f.validation.clone(),
                certificate: f.certificate.clone(),
                linear: f.linear.clone(),
            },
            _ => f,
        })
        .collect();
    if let Some(Validation::Rejected { reason }) = witness {
        out.push(Finding::unknown(
            checker_error("isolation"),
            0,
            format!("the conformance witness was rejected: {reason}"),
        ));
    }
    for p in &properties {
        if p.fails_run() {
            out.push(Finding::invalid(
                Fingerprint::new("property", &p.name, "property-failed", ClassFamily::Lifecycle),
                0,
                format!(
                    "{} failed {} of {} evaluations",
                    p.name,
                    p.evaluations - p.held,
                    p.evaluations
                ),
            ));
        }
    }
    for f in &mut out {
        f.fingerprint.family = ClassFamily::of(&f.fingerprint.class, f.fingerprint.family);
    }
    out.sort_by(|a, b| {
        let key = |f: &Finding| {
            (
                std::cmp::Reverse(f.validity),
                f.fingerprint.source == PROPERTIES,
                rank(f.fingerprint.family),
                class_rank(&f.fingerprint),
                f.fingerprint.source.clone(),
                f.fingerprint.clause.clone(),
                f.fingerprint.class.clone(),
                f.at,
            )
        };
        key(a).cmp(&key(b)).then_with(|| a.detail.cmp(&b.detail))
    });
    out.dedup_by(|b, a| {
        (&a.fingerprint, a.validity, a.at, &a.detail, &a.validation)
            == (&b.fingerprint, b.validity, b.at, &b.detail, &b.validation)
    });
    properties.sort_by(|a, b| a.name.cmp(&b.name));
    let validity = Validity::merge_all(out.iter().map(|f| f.validity));
    let fingerprint = out.first().map(|f| f.fingerprint.clone());
    Verdict { validity, fingerprint, findings: out, properties }
}
