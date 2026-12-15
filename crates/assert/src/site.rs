use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Always,
    AlwaysOrUnreachable,
    Sometimes,
    Reachable,
    Unreachable,
}
impl Kind {
    pub const ALL: [Kind; 5] = [
        Kind::Always,
        Kind::AlwaysOrUnreachable,
        Kind::Sometimes,
        Kind::Reachable,
        Kind::Unreachable,
    ];
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Kind::Always => "always",
            Kind::AlwaysOrUnreachable => "always-or-unreachable",
            Kind::Sometimes => "sometimes",
            Kind::Reachable => "reachable",
            Kind::Unreachable => "unreachable",
        }
    }
    #[must_use]
    pub fn fails_run(self, passed: bool, failed: bool) -> bool {
        match self {
            Kind::Always | Kind::AlwaysOrUnreachable => failed,
            Kind::Unreachable => passed || failed,
            Kind::Sometimes | Kind::Reachable => false,
        }
    }
    #[must_use]
    pub fn met(self, passed: bool, failed: bool) -> bool {
        match self {
            Kind::Always => (passed || failed) && !failed,
            Kind::AlwaysOrUnreachable => !failed,
            Kind::Sometimes => passed,
            Kind::Reachable => passed || failed,
            Kind::Unreachable => !(passed || failed),
        }
    }
    #[must_use]
    pub fn must_reach(self) -> bool {
        matches!(self, Kind::Always | Kind::Sometimes | Kind::Reachable)
    }
}
#[derive(Debug)]
pub struct Seen {
    passes: AtomicU64,
    fails: AtomicU64,
}
impl Seen {
    #[must_use]
    pub const fn new() -> Seen {
        Seen { passes: AtomicU64::new(0), fails: AtomicU64::new(0) }
    }
    pub(crate) fn count(&self, holds: bool) -> bool {
        let c = if holds { &self.passes } else { &self.fails };
        c.fetch_add(1, Ordering::SeqCst) == 0
    }
    #[must_use]
    pub fn counts(&self) -> (u64, u64) {
        (self.passes.load(Ordering::SeqCst), self.fails.load(Ordering::SeqCst))
    }
}
impl Default for Seen {
    fn default() -> Seen {
        Seen::new()
    }
}
#[derive(Debug)]
pub struct Site {
    pub kind: Kind,
    pub message: &'static str,
    pub shared: bool,
    pub file: &'static str,
    pub line: u32,
    pub column: u32,
    pub module: &'static str,
    pub seen: Seen,
}
impl PartialEq for Site {
    fn eq(&self, other: &Site) -> bool {
        std::ptr::eq(self, other)
    }
}
impl Eq for Site {}
impl Site {
    #[must_use]
    pub fn record(&self) -> SiteRecord {
        SiteRecord {
            kind: self.kind,
            message: self.message.to_string(),
            shared: self.shared,
            file: self.file.to_string(),
            line: self.line,
            column: self.column,
            module: self.module.to_string(),
        }
    }
}
#[linkme::distributed_slice]
pub static CATALOG: [Site];
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SiteRecord {
    pub kind: Kind,
    pub message: String,
    #[serde(default)]
    pub shared: bool,
    pub file: String,
    pub line: u32,
    pub column: u32,
    #[serde(default)]
    pub module: String,
}
impl SiteRecord {
    fn key(&self) -> (&str, &str, u32, u32) {
        (&self.message, &self.file, self.line, self.column)
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalog {
    pub sites: Vec<&'static Site>,
    pub errors: Vec<String>,
}
#[must_use]
pub fn catalog() -> Catalog {
    let mut sites: Vec<&'static Site> = CATALOG.iter().collect();
    sites.sort_by(|a, b| {
        (a.message, a.file, a.line, a.column).cmp(&(b.message, b.file, b.line, b.column))
    });
    let records: Vec<SiteRecord> = sites.iter().map(|s| s.record()).collect();
    let errors = errors(&records);
    Catalog { sites, errors }
}
#[must_use]
pub fn errors(sites: &[SiteRecord]) -> Vec<String> {
    let mut by: std::collections::BTreeMap<&str, Vec<&SiteRecord>> = Default::default();
    for s in sites {
        by.entry(s.message.as_str()).or_default().push(s);
    }
    let mut out = Vec::new();
    for (message, mut group) in by {
        group.sort_by(|a, b| a.key().cmp(&b.key()));
        let at = |s: &SiteRecord| format!("{}:{}:{}", s.file, s.line, s.column);
        let places = group.iter().map(|s| at(s)).collect::<Vec<_>>().join(", ");
        if message.trim().is_empty() {
            out.push(format!("an empty message at {places}"));
            continue;
        }
        let kinds: std::collections::BTreeSet<Kind> = group.iter().map(|s| s.kind).collect();
        if kinds.len() > 1 {
            let names: Vec<&str> = kinds.iter().map(|k| k.name()).collect();
            out.push(format!("{message:?} is asserted as {} at {places}", names.join(" and ")));
        }
        if group.len() > 1 && group.iter().any(|s| !s.shared) {
            out.push(format!(
                "{message:?} has {} sites not all declared shared, at {places}",
                group.len()
            ));
        }
    }
    out
}
