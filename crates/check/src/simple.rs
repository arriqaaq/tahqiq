use crate::verdict::Finding;
use history::{Entry, Event, Key, Outcome};
use regex::Regex;
use std::collections::BTreeMap;
use types::{ClassFamily, Fingerprint};
pub const CORRUPT_VALUE: &str = types::verdict::CORRUPT_VALUE;
#[must_use]
pub fn values(entries: &[Entry]) -> Vec<Finding> {
    entries
        .iter()
        .filter_map(|e| match &e.event {
            Event::Complete { invoke, completion, .. }
                if completion.error.as_deref() == Some(CORRUPT_VALUE) =>
            {
                Some(Finding::invalid(
                    Fingerprint::new("values", "integrity", CORRUPT_VALUE, ClassFamily::Value),
                    e.index,
                    format!(
                        "the transaction invoked at {invoke} read a value that fails its checks"
                    ),
                ))
            }
            _ => None,
        })
        .collect()
}
pub const BUILT_IN: [&str; 4] = [
    r"panicked at",
    r"assertion `?.*`? failed|assertion failed",
    r"^fatal error:",
    r"^SIGSEGV|segmentation fault",
];
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadPattern {
    pub pattern: String,
    pub error: String,
}
pub fn logs(source: &str, stderr: &str, declared: &[String]) -> Result<Vec<Finding>, BadPattern> {
    let compile = |p: &str| {
        Regex::new(p).map_err(|e| BadPattern { pattern: p.to_string(), error: e.to_string() })
    };
    let built: Vec<Regex> =
        BUILT_IN.iter().map(|p| compile(&format!("(?m){p}"))).collect::<Result<_, _>>()?;
    let mine: Vec<(String, Regex)> =
        declared.iter().map(|p| compile(p).map(|r| (p.clone(), r))).collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (n, line) in stderr.lines().enumerate() {
        let at = n as u64;
        if built.iter().any(|r| r.is_match(line)) {
            out.push(Finding::invalid(
                Fingerprint::new("logs", "built-in", "log-crash", ClassFamily::Lifecycle),
                at,
                format!("{source}, line {}: {line}", n + 1),
            ));
        } else if let Some((p, _)) = mine.iter().find(|(_, r)| r.is_match(line)) {
            out.push(Finding::unknown(
                Fingerprint::new("logs", p, "log-pattern", ClassFamily::Lifecycle),
                at,
                format!("{source}, line {}: {line}", n + 1),
            ));
        }
    }
    Ok(out)
}
#[must_use]
pub fn operations(entries: &[Entry]) -> assert::Tally {
    let mut t = assert::Tally::new();
    for e in entries {
        if let Event::Complete { completion, observed, .. } = &e.event {
            let mut kinds: Vec<&'static assert::Site> = observed.mops.iter().map(site_of).collect();
            kinds.sort_by_key(|s| s.message);
            kinds.dedup_by_key(|s| s.message);
            for s in kinds {
                t.evaluate(s, completion.outcome == Outcome::Ok);
            }
        }
    }
    t
}
fn site_of(m: &history::Mop) -> &'static assert::Site {
    use history::Mop;
    match m {
        Mop::Read { .. } => assert::site!(Sometimes, "a read succeeded"),
        Mop::Write { .. } => assert::site!(Sometimes, "a write succeeded"),
        Mop::Delete { .. } => assert::site!(Sometimes, "a delete succeeded"),
        Mop::Scan { .. } => assert::site!(Sometimes, "a scan succeeded"),
        Mop::DeleteRange { .. } => assert::site!(Sometimes, "a range delete succeeded"),
        Mop::Cas { .. } => assert::site!(Sometimes, "a conditional write succeeded"),
        Mop::Stamp { .. } => assert::site!(Sometimes, "a timestamp was taken"),
        Mop::Count { .. } => assert::site!(Sometimes, "a count succeeded"),
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub op: u64,
    pub balances: BTreeMap<Key, i64>,
}
#[must_use]
pub fn bank(snapshots: &[Snapshot], total: i64, overdraft: bool) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut last_good: Option<&Snapshot> = None;
    for s in snapshots {
        let sum: i64 = s.balances.values().sum();
        if sum != total {
            let culprits: Vec<String> = match last_good {
                Some(g) => s
                    .balances
                    .iter()
                    .filter(|(k, v)| g.balances.get(*k) != Some(v))
                    .map(|(k, v)| {
                        format!(
                            "{} = {v} (was {})",
                            String::from_utf8_lossy(&k.0),
                            g.balances.get(k).map_or_else(|| "absent".into(), ToString::to_string)
                        )
                    })
                    .collect(),
                None => Vec::new(),
            };
            out.push(Finding::invalid(
                Fingerprint::new("bank", "total", "wrong-total", ClassFamily::Direct),
                s.op,
                format!(
                    "the snapshot of {} sums to {sum}, not {total}; changed accounts: {}",
                    s.op,
                    culprits.join(", ")
                ),
            ));
        } else {
            last_good = Some(s);
        }
        if !overdraft && let Some((k, v)) = s.balances.iter().find(|(_, v)| **v < 0) {
            out.push(Finding::invalid(
                Fingerprint::new("bank", "balance", "negative-balance", ClassFamily::Direct),
                s.op,
                format!("the snapshot of {} has {} = {v}", s.op, String::from_utf8_lossy(&k.0)),
            ));
        }
    }
    out
}
