use crate::record::{Hit, Outcomes, Record};
use crate::site::{Kind, Site};
use std::collections::BTreeMap;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Count {
    pub site: &'static Site,
    pub evaluations: u64,
    pub held: u64,
}
impl Count {
    #[must_use]
    pub fn outcomes(&self) -> Outcomes {
        Outcomes {
            passed: self.held > 0,
            failed: self.held < self.evaluations,
            passes: self.held,
            fails: self.evaluations - self.held,
            exact: true,
        }
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tally {
    counts: BTreeMap<(&'static str, &'static str, u32, u32), Count>,
}
impl Tally {
    #[must_use]
    pub fn new() -> Tally {
        Tally::default()
    }
    fn entry(&mut self, site: &'static Site) -> &mut Count {
        let key = (site.message, site.file, site.line, site.column);
        self.counts.entry(key).or_insert(Count { site, evaluations: 0, held: 0 })
    }
    pub fn evaluate(&mut self, site: &'static Site, holds: bool) {
        let c = self.entry(site);
        c.evaluations += 1;
        if holds {
            c.held += 1;
        }
    }
    pub fn add(&mut self, site: &'static Site, evaluations: u64, held: u64) {
        let c = self.entry(site);
        c.evaluations += evaluations;
        c.held += held.min(evaluations);
    }
    pub fn reach(&mut self, site: &'static Site) {
        self.evaluate(site, true);
    }
    pub fn merge(&mut self, other: &Tally) {
        for c in other.counts.values() {
            let e = self.entry(c.site);
            e.evaluations += c.evaluations;
            e.held += c.held;
        }
    }
    pub fn counts(&self) -> impl Iterator<Item = &Count> {
        self.counts.values()
    }
    #[must_use]
    pub fn get(&self, site: &'static Site) -> Option<&Count> {
        self.counts.get(&(site.message, site.file, site.line, site.column))
    }
    #[must_use]
    pub fn records(&self, catalog: &[&'static Site]) -> Vec<Record> {
        let hit = |s: &Site| Hit {
            message: s.message.to_string(),
            file: s.file.to_string(),
            line: s.line,
            column: s.column,
            details: serde_json::Value::Null,
        };
        let mut out = Vec::new();
        for c in self.counts.values() {
            if c.held > 0 {
                out.push(Record::Pass(hit(c.site)));
            }
            if c.held < c.evaluations {
                out.push(Record::Fail(hit(c.site)));
            }
        }
        let mut sites: Vec<&'static Site> = catalog.to_vec();
        for c in self.counts.values() {
            if !sites.iter().any(|s| std::ptr::eq(*s, c.site)) {
                sites.push(c.site);
            }
        }
        sites.sort_by(|a, b| {
            (a.message, a.file, a.line, a.column).cmp(&(b.message, b.file, b.line, b.column))
        });
        for s in sites {
            let (passes, fails) = self.get(s).map_or((0, 0), |c| (c.held, c.evaluations - c.held));
            out.push(Record::Totals {
                message: s.message.to_string(),
                file: s.file.to_string(),
                line: s.line,
                column: s.column,
                passes,
                fails,
            });
        }
        out.push(Record::End);
        out
    }
    #[must_use]
    pub fn failing(&self) -> Vec<&Count> {
        self.counts
            .values()
            .filter(|c| {
                let o = c.outcomes();
                c.site.kind.fails_run(o.passed, o.failed)
            })
            .collect()
    }
}
impl Kind {
    #[must_use]
    pub fn by_reaching(self) -> bool {
        matches!(self, Kind::Reachable | Kind::Unreachable)
    }
}
