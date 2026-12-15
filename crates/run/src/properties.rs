use assert::{Kind, Outcomes, Read, SiteRecord, Tally, site};
use check::verdict::Finding;
use history::{Entry, Event, KillCause, Outcome};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use types::{ClassFamily, Fingerprint, Incarnation, NodeId};
pub const HARNESS: &str = "harness";
#[must_use]
pub fn own(entries: &[Entry]) -> Tally {
    let mut t = Tally::new();
    let mut in_flight: BTreeMap<u64, Option<NodeId>> = BTreeMap::new();
    let mut recovering: BTreeSet<NodeId> = BTreeSet::new();
    let mut current: BTreeMap<NodeId, Incarnation> = BTreeMap::new();
    let mut crashed: BTreeSet<NodeId> = BTreeSet::new();
    let mut full: BTreeMap<(NodeId, Incarnation), (u64, bool)> = BTreeMap::new();
    let unknown = site!(Sometimes, "a transaction's outcome was unknown");
    let busy = |in_flight: &BTreeMap<u64, Option<NodeId>>, node: NodeId| {
        in_flight.values().any(|n| n.is_none_or(|n| n == node))
    };
    for e in entries {
        match &e.event {
            Event::Launch { node, incarnation, .. } => {
                recovering.insert(*node);
                current.insert(*node, *incarnation);
            }
            Event::Ready { node, incarnation } => {
                recovering.remove(node);
                if incarnation.0 > 0 {
                    t.evaluate(
                        site!(Sometimes, "an incarnation became ready after a crash"),
                        crashed.remove(node),
                    );
                }
            }
            Event::Invoke { node, .. } => {
                in_flight.insert(e.index, *node);
            }
            Event::Complete { invoke, completion, observed } => {
                let node = in_flight.remove(invoke).flatten();
                t.evaluate(
                    site!(Sometimes, "a transaction failed definitely"),
                    completion.outcome == Outcome::Fail,
                );
                t.evaluate(unknown, completion.outcome == Outcome::Info);
                let wrote = observed.mops.iter().any(|m| matches!(m, history::Mop::Write { .. }));
                if completion.outcome == Outcome::Ok && wrote {
                    for ((n, inc), (at, seen)) in &mut full {
                        if *invoke > *at
                            && node.is_none_or(|x| x == *n)
                            && current.get(n) == Some(inc)
                        {
                            *seen = true;
                        }
                    }
                }
            }
            Event::Abandon { invoke, .. } => {
                in_flight.remove(invoke);
                t.evaluate(unknown, true);
            }
            Event::Kill { node, cause, .. } => {
                let fault = match cause {
                    KillCause::Timer | KillCause::DiskOp => true,
                    KillCause::Maintain => {
                        t.reach(site!(Reachable, "a kill landed inside a maintenance action"));
                        true
                    }
                    KillCause::Shutdown => {
                        t.reach(site!(Reachable, "a kill landed inside a shutdown"));
                        true
                    }
                    KillCause::Other(c) => c.starts_with("anchored"),
                    KillCause::ReadyTimeout | KillCause::Heal | KillCause::Abandon => false,
                };
                if fault {
                    t.evaluate(
                        site!(Sometimes, "a kill landed while an operation was in flight"),
                        busy(&in_flight, *node),
                    );
                    t.evaluate(
                        site!(Sometimes, "a kill landed while its node was recovering"),
                        recovering.contains(node),
                    );
                }
                crashed.insert(*node);
            }
            Event::Exit { node, code, signal, .. } if *code != Some(0) || signal.is_some() => {
                crashed.insert(*node);
            }
            Event::Fault { node, incarnation, action, .. } => {
                use disk::policy::{Action, FaultRecord};
                let Ok(r) = action.decode::<FaultRecord>() else { continue };
                match r.action {
                    Action::KillBefore | Action::KillAfter | Action::TornWrite(_) => {
                        if let Some(s) = r.score {
                            t.evaluate(
                                site!(Sometimes, "a kill at a disk operation scored three or more"),
                                s >= 3,
                            );
                        }
                    }
                    Action::WritebackError(_) => {
                        t.evaluate(
                            site!(Sometimes, "a failed writeback met an operation in flight"),
                            busy(&in_flight, *node),
                        );
                    }
                    _ => {}
                }
                if r.action.class() == Some(types::FaultClass::DiskFull) {
                    full.entry((*node, *incarnation)).or_insert((e.index, false));
                }
            }
            Event::PowerLoss { image, .. } => {
                if let Ok(rec) = image.decode::<disk::model::CrashRecord>() {
                    crash(&rec.report, &mut t);
                }
            }
            _ => {}
        }
    }
    for (_, seen) in full.values() {
        t.evaluate(site!(Sometimes, "a write succeeded on a disk that had filled"), *seen);
    }
    t
}
fn crash(r: &disk::model::CrashReport, t: &mut Tally) {
    use disk::model::CrashShape;
    let shapes = [
        (site!(Sometimes, "a power loss drew the prefix shape"), CrashShape::Prefix),
        (
            site!(Sometimes, "a power loss drew the prefix-with-hole shape"),
            CrashShape::PrefixWithHole,
        ),
        (site!(Sometimes, "a power loss drew the near-durable shape"), CrashShape::NearDurable),
        (site!(Sometimes, "a power loss drew the near-present shape"), CrashShape::NearPresent),
    ];
    for (s, shape) in shapes {
        t.evaluate(s, r.shape == shape);
    }
    t.evaluate(
        site!(Sometimes, "a power loss drew the independent shape"),
        matches!(r.shape, CrashShape::Independent { .. }),
    );
    let any = |f: fn(&disk::model::FileReport) -> bool| r.files.iter().any(f);
    t.evaluate(
        site!(Sometimes, "a power loss dropped a changed page"),
        any(|f| !f.lost.is_empty()),
    );
    t.evaluate(site!(Sometimes, "a power loss tore a page"), any(|f| !f.torn.is_empty()));
    t.evaluate(
        site!(Sometimes, "a power loss dropped a page whose writeback had failed"),
        any(|f| !f.failed.is_empty()),
    );
    t.evaluate(site!(Sometimes, "a power loss undid a namespace operation"), !r.undone.is_empty());
}
#[must_use]
pub fn harness(
    entries: &[Entry],
    checked: &[check::verdict::Property],
    journals: &[Vec<disk::journal::Record>],
) -> Tally {
    let mut t = own(entries);
    t.merge(&faults::properties::evaluate(entries));
    t.merge(&check::simple::operations(entries));
    for j in journals {
        t.merge(&disk::properties::evaluate(j));
    }
    let catalog = assert::catalog();
    for p in checked {
        if let Some(s) = catalog.sites.iter().find(|s| s.message == p.name) {
            t.add(s, p.evaluations, p.held);
        }
    }
    t
}
#[must_use]
pub fn journals(dir: &Path) -> Vec<Vec<disk::journal::Record>> {
    node_journals(dir).into_iter().map(|(_, j)| j).collect()
}
#[must_use]
pub fn node_journals(dir: &Path) -> Vec<(u32, Vec<disk::journal::Record>)> {
    let mut nodes: Vec<(u32, PathBuf)> = std::fs::read_dir(dir.join("nodes"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|n| {
            let id = n.file_name().to_str()?.parse::<u32>().ok()?;
            Some((id, n.path().join("journal.wj")))
        })
        .filter(|(_, p)| p.is_file())
        .collect();
    nodes.sort();
    nodes
        .into_iter()
        .filter_map(|(id, p)| {
            let f = std::fs::File::open(p).ok()?;
            disk::journal::read(std::io::BufReader::new(f)).ok().map(|(records, _)| (id, records))
        })
        .collect()
}
#[must_use]
pub fn processes(dir: &Path) -> Vec<(String, Option<Read>)> {
    let mut out = Vec::new();
    for (group, what) in [("nodes", "node"), ("clients", "client")] {
        let mut seats: Vec<PathBuf> = std::fs::read_dir(dir.join(group))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        seats.sort();
        for seat in seats {
            let id = seat.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let mut incs: Vec<(u64, PathBuf)> = std::fs::read_dir(seat.join("incarnations"))
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| {
                    let n = e.file_name().to_string_lossy().parse::<u64>().ok()?;
                    Some((n, e.path()))
                })
                .collect();
            incs.sort();
            for (n, path) in incs {
                let read =
                    std::fs::read(path.join(target::PROPERTIES)).ok().map(|b| assert::read(&b));
                out.push((format!("{what} {id} incarnation {n}"), read));
            }
        }
    }
    out
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recorded {
    pub kind: Kind,
    #[serde(default)]
    pub kinds: BTreeSet<Kind>,
    pub outcomes: Outcomes,
    pub listed_in: BTreeSet<String>,
    pub reached_in: BTreeSet<String>,
    pub failed_in: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub sites: BTreeSet<SiteRecord>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub harness_sites: BTreeSet<SiteRecord>,
}
fn is_harness(process: &str) -> bool {
    process == HARNESS || process.rsplit_once('/').is_some_and(|(_, p)| p == HARNESS)
}
fn place(s: &SiteRecord) -> (&str, u32, u32) {
    (&s.file, s.line, s.column)
}
impl Recorded {
    #[must_use]
    pub fn identity_errors(&self, message: &str) -> Vec<String> {
        let mut out = Vec::new();
        if self.kinds.len() > 1 {
            let names: Vec<&str> = self.kinds.iter().map(|k| k.name()).collect();
            out.push(format!("{message:?} is asserted as {}", names.join(" and as ")));
        }
        let at = |s: &SiteRecord| format!("{}:{}:{}", s.file, s.line, s.column);
        let places: BTreeSet<(&str, u32, u32)> = self.sites.iter().map(place).collect();
        if places.len() > 1 && self.sites.iter().any(|s| !s.shared) {
            let all: BTreeSet<String> = self.sites.iter().map(at).collect();
            out.push(format!(
                "{message:?} has {} sites across processes not all declared shared, at {}",
                places.len(),
                all.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }
        if !self.harness_sites.is_empty() {
            let ours: BTreeSet<(&str, u32, u32)> = self.harness_sites.iter().map(place).collect();
            let foreign: BTreeSet<String> =
                self.sites.iter().filter(|s| !ours.contains(&place(s))).map(at).collect();
            if !foreign.is_empty() {
                out.push(format!(
                    "{message:?} is the harness's own property, also asserted at {}",
                    foreign.into_iter().collect::<Vec<_>>().join(", ")
                ));
            }
        }
        out
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Catalogued {
    Whole,
    CutShort,
    Missing,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessState {
    pub catalog: Catalogued,
    pub torn: u64,
    pub ended: bool,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    pub properties: BTreeMap<String, Recorded>,
    pub processes: BTreeMap<String, ProcessState>,
    pub errors: BTreeSet<String>,
}
fn merge_outcomes(a: Outcomes, b: Outcomes) -> Outcomes {
    Outcomes {
        passed: a.passed || b.passed,
        failed: a.failed || b.failed,
        passes: a.passes + b.passes,
        fails: a.fails + b.fails,
        exact: a.exact && b.exact,
    }
}
impl Ledger {
    #[must_use]
    pub fn of_process(name: &str, read: Option<&Read>) -> Ledger {
        let mut l = Ledger::default();
        let Some(r) = read else {
            let state = ProcessState { catalog: Catalogued::Missing, torn: 0, ended: false };
            l.processes.insert(name.to_string(), state);
            return l;
        };
        let catalog = if r.catalog_whole() { Catalogued::Whole } else { Catalogued::CutShort };
        l.processes
            .insert(name.to_string(), ProcessState { catalog, torn: r.torn, ended: r.ended });
        if let Some((_, errors)) = &r.catalog {
            l.errors.extend(errors.iter().map(|e| format!("{name}: {e}")));
        }
        for m in r.uncatalogued.keys() {
            l.errors.insert(format!("{name}: {m:?} evaluated but not in its catalog"));
        }
        let mut sites: BTreeMap<&str, Vec<SiteRecord>> = BTreeMap::new();
        for s in &r.sites {
            sites.entry(s.message.as_str()).or_default().push(s.clone());
        }
        for (message, sites) in sites {
            let o = r
                .outcomes
                .get(message)
                .copied()
                .unwrap_or(Outcomes { exact: r.ended, ..Outcomes::default() });
            l.add(message, o, name, sites);
        }
        l
    }
    #[must_use]
    pub fn of_tally(name: &str, catalog: &assert::Catalog, tally: &Tally) -> Ledger {
        let mut l = Ledger::default();
        let state = ProcessState { catalog: Catalogued::Whole, torn: 0, ended: true };
        l.processes.insert(name.to_string(), state);
        l.errors.extend(catalog.errors.iter().map(|e| format!("{name}: {e}")));
        for s in &catalog.sites {
            let o = tally
                .get(s)
                .map_or(Outcomes { exact: true, ..Outcomes::default() }, assert::Count::outcomes);
            l.add(s.message, o, name, vec![s.record()]);
        }
        for c in tally.counts() {
            if !catalog.sites.iter().any(|s| std::ptr::eq(*s, c.site)) {
                l.add(c.site.message, c.outcomes(), name, vec![c.site.record()]);
            }
        }
        l
    }
    fn add(&mut self, message: &str, o: Outcomes, process: &str, sites: Vec<SiteRecord>) {
        let kinds: BTreeSet<Kind> = sites.iter().map(|s| s.kind).collect();
        let Some(&kind) = kinds.first() else { return };
        let sites: BTreeSet<SiteRecord> = sites.into_iter().collect();
        let one = Recorded {
            kind,
            kinds,
            outcomes: o,
            listed_in: [process.to_string()].into(),
            reached_in: if o.passed || o.failed {
                [process.to_string()].into()
            } else {
                BTreeSet::new()
            },
            failed_in: if o.failed { [process.to_string()].into() } else { BTreeSet::new() },
            harness_sites: if is_harness(process) { sites.clone() } else { BTreeSet::new() },
            sites,
        };
        let mut single = Ledger::default();
        single.properties.insert(message.to_string(), one);
        self.merge(&single);
    }
    #[must_use]
    pub fn under(&self, run: &str) -> Ledger {
        let q = |p: &String| format!("{run}/{p}");
        let qs = |s: &BTreeSet<String>| s.iter().map(q).collect::<BTreeSet<_>>();
        Ledger {
            properties: self
                .properties
                .iter()
                .map(|(m, r)| {
                    let r2 = Recorded {
                        kind: r.kind,
                        kinds: r.kinds.clone(),
                        outcomes: r.outcomes,
                        listed_in: qs(&r.listed_in),
                        reached_in: qs(&r.reached_in),
                        failed_in: qs(&r.failed_in),
                        sites: r.sites.clone(),
                        harness_sites: r.harness_sites.clone(),
                    };
                    (m.clone(), r2)
                })
                .collect(),
            processes: self.processes.iter().map(|(p, s)| (q(p), s.clone())).collect(),
            errors: self.errors.iter().map(|e| format!("{run}/{e}")).collect(),
        }
    }
    pub fn merge(&mut self, other: &Ledger) {
        for (name, s) in &other.processes {
            let merged = match self.processes.get(name) {
                Some(mine) => ProcessState {
                    catalog: mine.catalog.max(s.catalog),
                    torn: mine.torn.max(s.torn),
                    ended: mine.ended && s.ended,
                },
                None => s.clone(),
            };
            self.processes.insert(name.clone(), merged);
        }
        self.errors.extend(other.errors.iter().cloned());
        for (m, e) in &other.properties {
            match self.properties.get_mut(m) {
                None => {
                    self.properties.insert(m.clone(), e.clone());
                }
                Some(mine) => {
                    mine.kinds.extend(e.kinds.iter().copied());
                    mine.kind = mine.kinds.first().copied().unwrap_or(mine.kind);
                    mine.outcomes = merge_outcomes(mine.outcomes, e.outcomes);
                    mine.listed_in.extend(e.listed_in.iter().cloned());
                    mine.reached_in.extend(e.reached_in.iter().cloned());
                    mine.failed_in.extend(e.failed_in.iter().cloned());
                    mine.sites.extend(e.sites.iter().cloned());
                    mine.harness_sites.extend(e.harness_sites.iter().cloned());
                }
            }
        }
    }
    #[must_use]
    pub fn conflicts(&self) -> Vec<String> {
        self.properties.iter().flat_map(|(m, e)| e.identity_errors(m)).collect()
    }
    #[must_use]
    pub fn unjudgeable(&self) -> BTreeSet<&str> {
        self.properties
            .iter()
            .filter(|(m, e)| !e.identity_errors(m).is_empty())
            .map(|(m, _)| m.as_str())
            .collect()
    }
    #[must_use]
    pub fn state(&self, message: &str) -> Option<State> {
        let e = self.properties.get(message)?;
        Some(if e.identity_errors(message).is_empty() {
            State::of(e.kind, &e.outcomes)
        } else {
            State::Unjudged
        })
    }
    #[must_use]
    pub fn catalog_errors(&self) -> Vec<String> {
        let mut out: Vec<String> = self.errors.iter().cloned().collect();
        out.extend(self.conflicts());
        out
    }
    #[must_use]
    pub fn gaps(&self) -> Vec<&str> {
        self.processes
            .iter()
            .filter(|(_, s)| s.catalog != Catalogued::Whole)
            .map(|(n, _)| n.as_str())
            .collect()
    }
    #[must_use]
    pub fn findings(&self) -> Vec<Finding> {
        let mut out = Vec::new();
        let unjudgeable = self.unjudgeable();
        for (m, e) in &self.properties {
            if unjudgeable.contains(m.as_str()) {
                continue;
            }
            if !e.kind.fails_run(e.outcomes.passed, e.outcomes.failed) {
                continue;
            }
            let family = if e.failed_in.iter().any(|p| is_harness(p))
                || (e.kind == Kind::Unreachable && e.reached_in.iter().any(|p| is_harness(p)))
            {
                ClassFamily::Harness
            } else {
                ClassFamily::Direct
            };
            let by: Vec<&str> = if e.kind == Kind::Unreachable {
                e.reached_in.iter().map(String::as_str).collect()
            } else {
                e.failed_in.iter().map(String::as_str).collect()
            };
            out.push(Finding::invalid(
                Fingerprint::new(check::verdict::PROPERTIES, m.clone(), "property-false", family),
                0,
                format!("{} {m:?} failed in {}", e.kind.name(), by.join(", ")),
            ));
        }
        for err in &self.catalog_errors() {
            out.push(Finding::unknown(
                Fingerprint::new(
                    check::verdict::PROPERTIES,
                    "catalog",
                    "catalog-invalid",
                    ClassFamily::Harness,
                ),
                0,
                err.clone(),
            ));
        }
        out
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Unreached,
    Met,
    Unmet,
    Failed,
    Unjudged,
}
impl State {
    #[must_use]
    pub fn of(kind: Kind, o: &Outcomes) -> State {
        if kind.fails_run(o.passed, o.failed) {
            State::Failed
        } else if kind.met(o.passed, o.failed) {
            State::Met
        } else if !o.passed && !o.failed {
            State::Unreached
        } else {
            State::Unmet
        }
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Campaign {
    pub ledger: Ledger,
    pub runs: BTreeSet<String>,
    pub errored: BTreeSet<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Over {
    pub kind: Kind,
    pub state: State,
    pub outcomes: Outcomes,
    pub runs_reached: u64,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub runs: u64,
    pub properties: BTreeMap<String, Over>,
    pub gaps: Vec<String>,
    pub never_true: Vec<String>,
    pub missing_catalogs: Vec<String>,
    pub errored: Vec<String>,
    pub required: Vec<String>,
    pub required_unmet: Vec<String>,
    pub config_errors: Vec<String>,
    pub catalog_errors: Vec<String>,
}
impl Report {
    #[must_use]
    pub fn passed(&self) -> bool {
        self.required_unmet.is_empty() && self.config_errors.is_empty()
    }
}
impl Campaign {
    pub fn add_run(&mut self, run: &str, ledger: &Ledger) {
        self.ledger.merge(&ledger.under(run));
        self.runs.insert(run.to_string());
    }
    pub fn add_errored(&mut self, run: &str) {
        self.errored.insert(run.to_string());
    }
    pub fn merge(&mut self, other: &Campaign) {
        self.ledger.merge(&other.ledger);
        self.runs.extend(other.runs.iter().cloned());
        self.errored.extend(other.errored.iter().cloned());
    }
    #[must_use]
    pub fn report(&self, required: &[String]) -> Report {
        let run_of = |p: &String| p.split('/').next().unwrap_or("").to_string();
        let mut r = Report {
            runs: self.runs.len() as u64,
            missing_catalogs: self.ledger.gaps().iter().map(|s| (*s).to_string()).collect(),
            errored: self.errored.iter().cloned().collect(),
            required: required.to_vec(),
            catalog_errors: self.ledger.catalog_errors(),
            ..Report::default()
        };
        for (m, e) in &self.ledger.properties {
            let state = self.ledger.state(m).unwrap_or(State::Unjudged);
            let runs: BTreeSet<String> = if state == State::Unjudged {
                BTreeSet::new()
            } else {
                e.reached_in.iter().map(run_of).collect()
            };
            if e.kind.must_reach() && state != State::Met {
                r.gaps.push(m.clone());
            }
            if e.kind == Kind::Sometimes && state == State::Unmet {
                r.never_true.push(m.clone());
            }
            let over =
                Over { kind: e.kind, state, outcomes: e.outcomes, runs_reached: runs.len() as u64 };
            r.properties.insert(m.clone(), over);
        }
        for name in required {
            match r.properties.get(name) {
                None => {
                    r.config_errors.push(format!(
                        "the required property {name:?} is listed by no catalog of this campaign"
                    ));
                }
                Some(o) if o.state != State::Met => {
                    r.required_unmet.push(name.clone());
                }
                Some(_) => {}
            }
        }
        r
    }
}
#[must_use]
pub fn ledger(dir: &Path, entries: &[Entry], checked: &[check::verdict::Property]) -> Ledger {
    ledger_with(dir, &harness(entries, checked, &journals(dir)))
}
#[must_use]
pub fn ledger_with(dir: &Path, tally: &Tally) -> Ledger {
    let mut l = Ledger::of_tally(HARNESS, &assert::catalog(), tally);
    for (name, read) in processes(dir) {
        l.merge(&Ledger::of_process(&name, read.as_ref()));
    }
    l
}
pub fn write_harness(dir: &Path, tally: &Tally) -> std::io::Result<()> {
    let catalog = assert::catalog();
    let mut w = assert::Writer::new(Vec::new());
    let sites: Vec<_> = catalog.sites.iter().map(|s| s.record()).collect();
    w.catalog(&sites, &catalog.errors)?;
    for r in tally.records(&catalog.sites) {
        w.write(&r)?;
    }
    std::fs::write(dir.join(target::PROPERTIES), w.into_inner())
}
