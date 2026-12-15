use crate::site::{Kind, SiteRecord};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "kebab-case")]
pub enum Record {
    Site(SiteRecord),
    Catalog {
        sites: u64,
        #[serde(default)]
        errors: Vec<String>,
    },
    Pass(Hit),
    Fail(Hit),
    Totals {
        message: String,
        file: String,
        line: u32,
        column: u32,
        passes: u64,
        fails: u64,
    },
    End,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hit {
    pub message: String,
    pub file: String,
    pub line: u32,
    pub column: u32,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub details: serde_json::Value,
}
#[derive(Debug)]
pub struct Writer<W: Write> {
    out: W,
}
impl<W: Write> Writer<W> {
    pub fn new(out: W) -> Writer<W> {
        Writer { out }
    }
    pub fn write(&mut self, r: &Record) -> std::io::Result<()> {
        let mut line = serde_json::to_string(r).map_err(std::io::Error::other)?;
        line.push('\n');
        self.out.write_all(line.as_bytes())?;
        self.out.flush()
    }
    pub fn catalog(&mut self, sites: &[SiteRecord], errors: &[String]) -> std::io::Result<()> {
        for s in sites {
            self.write(&Record::Site(s.clone()))?;
        }
        self.write(&Record::Catalog { sites: sites.len() as u64, errors: errors.to_vec() })
    }
    pub fn into_inner(self) -> W {
        self.out
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Outcomes {
    pub passed: bool,
    pub failed: bool,
    pub passes: u64,
    pub fails: u64,
    pub exact: bool,
}
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Read {
    pub sites: Vec<SiteRecord>,
    pub catalog: Option<(u64, Vec<String>)>,
    pub outcomes: BTreeMap<String, Outcomes>,
    pub uncatalogued: BTreeMap<String, Outcomes>,
    pub torn: u64,
    pub ended: bool,
}
impl Read {
    #[must_use]
    pub fn catalog_whole(&self) -> bool {
        self.catalog.as_ref().is_some_and(|(n, _)| *n == self.sites.len() as u64)
    }
    #[must_use]
    pub fn kinds(&self) -> BTreeMap<&str, Kind> {
        let mut out = BTreeMap::new();
        for s in &self.sites {
            out.entry(s.message.as_str()).or_insert(s.kind);
        }
        out
    }
}
#[must_use]
pub fn read(bytes: &[u8]) -> Read {
    let mut r = Read::default();
    let mut totals: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut lines = bytes.split(|b| *b == b'\n').peekable();
    while let Some(line) = lines.next() {
        if line.is_empty() && lines.peek().is_none() {
            break;
        }
        let Ok(rec) = serde_json::from_slice::<Record>(line) else {
            r.torn += 1;
            continue;
        };
        match rec {
            Record::Site(s) => r.sites.push(s),
            Record::Catalog { sites, errors } => r.catalog = Some((sites, errors)),
            Record::Pass(h) => r.outcomes.entry(h.message).or_default().passed = true,
            Record::Fail(h) => r.outcomes.entry(h.message).or_default().failed = true,
            Record::Totals { message, passes, fails, .. } => {
                let t = totals.entry(message).or_default();
                t.0 += passes;
                t.1 += fails;
            }
            Record::End => r.ended = true,
        }
    }
    for (m, o) in &mut r.outcomes {
        o.passes = u64::from(o.passed);
        o.fails = u64::from(o.failed);
        if r.ended
            && let Some(&(p, f)) = totals.get(m)
        {
            o.passes = o.passes.max(p);
            o.fails = o.fails.max(f);
        }
        o.exact = r.ended;
    }
    let catalogued: std::collections::BTreeSet<String> =
        r.sites.iter().map(|s| s.message.clone()).collect();
    let (inside, outside): (BTreeMap<_, _>, BTreeMap<_, _>) =
        std::mem::take(&mut r.outcomes).into_iter().partition(|(m, _)| catalogued.contains(m));
    r.outcomes = inside;
    r.uncatalogued = outside;
    r
}
