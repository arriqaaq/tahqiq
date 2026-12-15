use std::collections::BTreeMap;
use std::fmt;
use types::{Contract, Weakness};
use wire::{Capabilities, Hello, Lack, Version, VersionMismatch};
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Needs {
    pub capabilities: Capabilities,
    pub buggify: BTreeMap<String, f64>,
    pub contract: Option<Contract>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Accepted {
    pub wire: Version,
    pub contract: Contract,
    pub pinned: bool,
}
#[derive(Debug, Clone, PartialEq)]
pub enum Rejection {
    Version(VersionMismatch),
    Lacks(Vec<Lack>),
    Weaker(Vec<Weakness>),
    UnknownBuggify(Vec<String>),
    BadRate { name: String, rate: f64 },
}
impl Rejection {
    #[must_use]
    pub fn rule(&self) -> &'static str {
        match self {
            Rejection::Version(_) => "version",
            Rejection::Lacks(_) => "capabilities",
            Rejection::Weaker(_) => "contract",
            Rejection::UnknownBuggify(_) => "hello-buggify-known",
            Rejection::BadRate { .. } => "buggify-rate",
        }
    }
}
impl fmt::Display for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.rule())?;
        match self {
            Rejection::Version(m) => write!(f, "{m}"),
            Rejection::Lacks(lacks) => {
                f.write_str("the driver does not serve ")?;
                list(f, lacks.iter().map(describe_lack))
            }
            Rejection::Weaker(ws) => {
                f.write_str("the driver's contract is weaker than the pinned one: ")?;
                list(f, ws.iter().map(describe_weakness))
            }
            Rejection::UnknownBuggify(names) => {
                f.write_str("the driver does not know the planted defects ")?;
                list(f, names.iter().map(|n| format!("{n:?}")))
            }
            Rejection::BadRate { name, rate } => {
                write!(f, "buggify {name:?} has rate {rate}, outside [0, 1]")
            }
        }
    }
}
fn list(f: &mut fmt::Formatter<'_>, items: impl Iterator<Item = String>) -> fmt::Result {
    for (i, item) in items.enumerate() {
        if i > 0 {
            f.write_str("; ")?;
        }
        f.write_str(&item)?;
    }
    Ok(())
}
fn describe_lack(l: &Lack) -> String {
    match l {
        Lack::Op { op } => format!("{op} inside a transaction"),
        Lack::Autocommit { op } => format!("{op} outside a transaction"),
        Lack::Mode { mode } => format!("mode {mode:?}"),
        Lack::Control { control } => format!("control {control:?}"),
    }
}
#[must_use]
pub fn describe_weakness(w: &Weakness) -> String {
    let name = |v: &dyn erased::Named| v.kebab();
    match w {
        Weakness::Consistency { mode, pinned, declared } => {
            format!(
                "consistency of mode {mode:?}: pinned {}, declared {}",
                name(pinned),
                declared.as_ref().map_or_else(|| "nothing".to_string(), |d| name(d))
            )
        }
        Weakness::Survival { pinned, declared } => {
            let clause = |c: &types::SurvivalClause| {
                format!(
                    "{}{}",
                    name(&c.level),
                    if c.may_refuse_open { " (may refuse to open)" } else { "" }
                )
            };
            format!(
                "survival of {} at scope {}: pinned {}, declared {}",
                name(&pinned.fault),
                name(&pinned.scope),
                clause(pinned),
                declared.as_ref().map_or_else(|| "nothing".to_string(), clause)
            )
        }
        Weakness::Damage { damage, pinned, declared } => {
            format!("damage {}: pinned {}, declared {}", name(damage), name(pinned), name(declared))
        }
        Weakness::Timestamps { pinned, declared } => {
            format!("timestamps: pinned {}, declared {}", name(pinned), name(declared))
        }
        Weakness::Progress { pinned_ms, declared_ms } => {
            format!(
                "progress: pinned {pinned_ms} ms, declared {}",
                declared_ms.map_or_else(|| "none".to_string(), |d| format!("{d} ms"))
            )
        }
    }
}
mod erased {
    use serde::Serialize;
    pub(super) trait Named {
        fn kebab(&self) -> String;
    }
    impl<T: Serialize> Named for T {
        fn kebab(&self) -> String {
            match toml::Value::try_from(self) {
                Ok(toml::Value::String(s)) => s,
                _ => "?".to_string(),
            }
        }
    }
}
pub fn check_hello(
    harness: Version,
    hello: &Hello,
    needs: &Needs,
) -> Result<Accepted, Vec<Rejection>> {
    let wire = match wire::negotiate(harness, hello.wire) {
        Ok(v) => v,
        Err(m) => return Err(vec![Rejection::Version(m)]),
    };
    let mut out = Vec::new();
    let lacks = hello.capabilities.lacks(&needs.capabilities);
    if !lacks.is_empty() {
        out.push(Rejection::Lacks(lacks));
    }
    if let Some(pinned) = &needs.contract {
        let weak = hello.contract.weaknesses_against(pinned);
        if !weak.is_empty() {
            out.push(Rejection::Weaker(weak));
        }
    }
    let unknown: Vec<String> =
        needs.buggify.keys().filter(|n| !hello.buggify.contains(n)).cloned().collect();
    if !unknown.is_empty() {
        out.push(Rejection::UnknownBuggify(unknown));
    }
    for (name, &rate) in &needs.buggify {
        if !(0.0..=1.0).contains(&rate) {
            out.push(Rejection::BadRate { name: name.clone(), rate });
        }
    }
    if !out.is_empty() {
        return Err(out);
    }
    Ok(match &needs.contract {
        Some(pinned) => Accepted { wire, contract: pinned.clone(), pinned: true },
        None => Accepted { wire, contract: hello.contract.clone(), pinned: false },
    })
}
