use crate::html::Html;
use crate::sections::{Cell, note, table};
use crate::svg;
use crate::{Part, Rendered};
use run::campaign::{LEDGER, LedgerFile, Line, RUNS};
use run::coverage::Growth;
use run::properties::Report as Ledger;
use run::swarm_yield::{self, Feature};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
const COVERAGE_STEPS: usize = 300;
#[derive(Debug, Clone, Default)]
pub struct CampaignRecords {
    pub name: String,
    pub runs: Vec<Line>,
    pub ledger: Option<Ledger>,
    pub coverage: Option<Growth>,
    pub rates: BTreeMap<String, Rate>,
    pub shrunk: BTreeMap<String, (u64, String)>,
    pub packages: BTreeSet<String>,
    pub problems: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Rate {
    pub anchor: f64,
    pub replays: u32,
    pub in_range: bool,
}
impl CampaignRecords {
    pub fn read(dir: &Path) -> Result<CampaignRecords, String> {
        let at = dir.join(RUNS);
        let text = std::fs::read_to_string(&at).map_err(|e| format!("{}: {e}", at.display()))?;
        let runs: Vec<Line> =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", at.display()))?;
        let mut r = CampaignRecords {
            name: dir.file_name().map_or_else(|| ".".into(), |n| n.to_string_lossy().into_owned()),
            ..CampaignRecords::default()
        };
        let mut runs = runs;
        runs.sort_by_key(|l| l.index);
        match std::fs::read_to_string(dir.join(LEDGER)) {
            Ok(t) => match serde_json::from_str::<LedgerFile>(&t) {
                Ok(l) => {
                    let mut fold = run::properties::Campaign::default();
                    fold.merge(&l.campaign);
                    r.ledger = Some(fold.report(&l.required));
                }
                Err(e) => r.problems.push(format!("{LEDGER}: {e}")),
            },
            Err(_) => match std::fs::read_to_string(dir.join("properties.json")) {
                Ok(t) => match serde_json::from_str::<Ledger>(&t) {
                    Ok(l) => r.ledger = Some(l),
                    Err(e) => r.problems.push(format!("properties.json: {e}")),
                },
                Err(e) => {
                    r.problems.push(format!("{LEDGER} and properties.json: {e}"));
                }
            },
        }
        match std::fs::read_to_string(dir.join("coverage.json")) {
            Ok(t) => match serde_json::from_str::<Growth>(&t) {
                Ok(g) => r.coverage = Some(g),
                Err(e) => r.problems.push(format!("coverage.json: {e}")),
            },
            Err(e) => r.problems.push(format!("coverage.json: {e}")),
        }
        for l in &runs {
            if let Some(d) = &l.swarm {
                r.packages.extend(d.on.keys().cloned());
            }
            let Some(rel) = &l.dir else { continue };
            if l.validity == Some(types::Validity::Valid) {
                continue;
            }
            let run = dir.join(rel);
            let witness = run::regress::shrunk_or_run(&run);
            let w = witness
                .strip_prefix(dir)
                .map_or_else(|_| witness.display().to_string(), |p| p.display().to_string());
            if witness != run {
                match run::manifest::RunResult::read(&witness) {
                    Ok(res) => {
                        r.shrunk.insert(rel.clone(), (res.stats.invoked, w.clone()));
                    }
                    Err(e) => r.problems.push(format!("{w}/result.json: {e}")),
                }
            }
            match rate_of(&witness) {
                Ok(Some(rate)) => {
                    r.rates.insert(w, rate);
                }
                Ok(None) => {}
                Err(e) => r.problems.push(format!("{w}: {e}")),
            }
        }
        r.runs = runs;
        Ok(r)
    }
}
pub trait CampaignSection {
    fn id(&self) -> &'static str;
    fn title(&self) -> &'static str;
    fn build(&self, r: &CampaignRecords) -> Option<Part>;
}
#[must_use]
pub fn sections() -> Vec<Box<dyn CampaignSection>> {
    vec![
        Box::new(Summary),
        Box::new(Controls),
        Box::new(Failures),
        Box::new(LedgerSection),
        Box::new(Coverage),
        Box::new(Swarm),
    ]
}
#[must_use]
pub fn render(r: &CampaignRecords) -> Rendered {
    let built: Vec<(Box<dyn CampaignSection>, Part)> =
        sections().into_iter().filter_map(|s| s.build(r).map(|p| (s, p))).collect();
    let parts: Vec<(&'static str, &'static str, &Part)> =
        built.iter().map(|(s, p)| (s.id(), s.title(), p)).collect();
    let html = crate::frame(
        &format!("Tahqiq campaign {}", r.name),
        &format!("Campaign {}", r.name),
        &parts,
    );
    #[derive(Serialize)]
    struct J<'a> {
        format: u32,
        campaign: &'a str,
        sections: Vec<serde_json::Value>,
    }
    let json = J {
        format: crate::FORMAT,
        campaign: &r.name,
        sections: built
            .iter()
            .map(|(s, p)| {
                serde_json::json!(
                    { "id" : s.id(), "title" : s.title(), "data" : p.data }
                )
            })
            .collect(),
    };
    let json = serde_json::to_string_pretty(&json).unwrap_or_default() + "\n";
    Rendered { html, json }
}
#[derive(Debug, Clone)]
pub struct Written {
    pub html: std::path::PathBuf,
    pub json: std::path::PathBuf,
    pub bytes: usize,
    pub problems: Vec<String>,
}
#[must_use]
pub fn is_campaign(dir: &Path) -> bool {
    dir.join(RUNS).is_file()
}
pub fn write(dir: &Path) -> Result<Written, String> {
    let r = CampaignRecords::read(dir)?;
    let out = render(&r);
    let (html, json) = crate::persist(dir, &out)?;
    Ok(Written { html, json, bytes: out.html.len(), problems: r.problems })
}
fn rate_of(dir: &Path) -> Result<Option<Rate>, String> {
    if !dir.join(run::failure::FILE).is_file() {
        return Ok(None);
    }
    let f = run::failure::FailureFile::read(dir)?;
    if f.outcome != "reproduced" || !f.is_rate() {
        return Ok(None);
    }
    let launched = history::file::read_path(dir.join("history.wh"))
        .map_err(|e| format!("history.wh: {e}"))?
        .entries
        .iter()
        .find_map(|e| match &e.event {
            history::Event::Launch { binary, .. } => Some(binary.0.clone()),
            _ => None,
        });
    if f.binary.is_none() || f.binary != launched {
        return Ok(None);
    }
    Ok(Some(Rate {
        anchor: f.anchor.lower_bound().min(run::rate::ceiling()),
        replays: f.anchor.replays,
        in_range: f.anchor.lower_bound() >= run::rate::RANGE_FLOOR,
    }))
}
fn failed(l: &Line) -> bool {
    l.validity == Some(types::Validity::Invalid)
}
fn undecided(l: &Line) -> bool {
    l.validity == Some(types::Validity::Unknown)
}
fn capped<T>(h: &mut Html, rows: &[T], cap: usize) -> usize {
    if rows.len() > cap {
        note(
            h,
            &format!(
                "{cap} of {} rows shown (the page's cap); report.json holds every row.",
                rows.len()
            ),
        );
    }
    rows.len().min(cap)
}
fn fp(l: &Line) -> String {
    l.fingerprint.as_ref().map_or_else(|| "(no fingerprint)".into(), ToString::to_string)
}
struct Summary;
impl CampaignSection for Summary {
    fn id(&self) -> &'static str {
        "summary"
    }
    fn title(&self) -> &'static str {
        "Summary"
    }
    fn build(&self, r: &CampaignRecords) -> Option<Part> {
        #[derive(Serialize)]
        struct D {
            runs: usize,
            failed: usize,
            undecided: usize,
            as_expected: usize,
            harness_errors: usize,
            fingerprints: usize,
            problems: Vec<String>,
        }
        let d = D {
            runs: r.runs.len(),
            failed: r.runs.iter().filter(|l| failed(l)).count(),
            undecided: r.runs.iter().filter(|l| undecided(l)).count(),
            as_expected: r.runs.iter().filter(|l| l.as_expected).count(),
            harness_errors: r.runs.iter().filter(|l| l.error.is_some()).count(),
            fingerprints: r
                .runs
                .iter()
                .filter(|l| failed(l))
                .map(fp)
                .collect::<BTreeSet<_>>()
                .len(),
            problems: r.problems.clone(),
        };
        let mut h = Html::new();
        let rows = vec![
            vec!["runs".into(), Cell::Num(d.runs as u64)],
            vec!["runs that failed".into(), Cell::Num(d.failed as u64)],
            vec!["runs undecided (unknown)".into(), Cell::Num(d.undecided as u64)],
            vec!["runs as their config expected".into(), Cell::Num(d.as_expected as u64)],
            vec!["harness errors".into(), Cell::Num(d.harness_errors as u64)],
            vec!["distinct failures".into(), Cell::Num(d.fingerprints as u64)],
        ];
        table(&mut h, &["", "count"], &rows);
        for p in &r.problems {
            h.leaf("p", &[("class", "bad")], &format!("Not read: {p}"));
        }
        Some(Part { data: crate::json(&d), body: h })
    }
}
struct Controls;
impl CampaignSection for Controls {
    fn id(&self) -> &'static str {
        "controls"
    }
    fn title(&self) -> &'static str {
        "Controls"
    }
    fn build(&self, r: &CampaignRecords) -> Option<Part> {
        #[derive(Serialize)]
        struct Row {
            seed: String,
            expect: String,
            verdict: String,
            outcome: &'static str,
        }
        let mut rows: Vec<Row> = r
            .runs
            .iter()
            .filter(|l| !l.expect.is_empty() && l.expect != "valid")
            .map(|l| Row {
                seed: l.seed.clone(),
                expect: l.expect.clone(),
                verdict: l
                    .validity
                    .map_or_else(|| "not run".into(), |v| format!("{v:?}").to_lowercase()),
                outcome: match (&l.error, l.as_expected, l.validity) {
                    (Some(_), _, _) => "harness error",
                    (None, true, _) => "caught",
                    (None, false, Some(types::Validity::Valid)) => {
                        "passed: the check or the faults went blind"
                    }
                    (None, false, Some(types::Validity::Invalid)) => {
                        "failed otherwise: not the class it expects"
                    }
                    (None, false, _) => "undecided: its verdict is unknown",
                },
            })
            .collect();
        if rows.is_empty() {
            return None;
        }
        rows.sort_by_key(|row| u8::from(!row.outcome.starts_with("passed")));
        let mut h = Html::new();
        note(
            &mut h,
            "Each run of a config that plants a defect, and whether its failure was caught. A control that passed is listed first: it is the evidence of a blind check.",
        );
        let shown = capped(&mut h, &rows, crate::TABLE_ROWS);
        let cells: Vec<Vec<Cell>> = rows
            .iter()
            .take(shown)
            .map(|x| {
                vec![
                    x.seed.clone().into(),
                    x.expect.clone().into(),
                    x.verdict.clone().into(),
                    x.outcome.into(),
                ]
            })
            .collect();
        table(&mut h, &["run", "expected", "verdict", "outcome"], &cells);
        Some(Part { data: crate::json(&rows), body: h })
    }
}
struct Failures;
impl CampaignSection for Failures {
    fn id(&self) -> &'static str {
        "failures"
    }
    fn title(&self) -> &'static str {
        "Failures by fingerprint"
    }
    fn build(&self, r: &CampaignRecords) -> Option<Part> {
        #[derive(Serialize)]
        struct Row {
            fingerprint: String,
            runs: usize,
            smallest: Option<String>,
            operations: Option<u64>,
            rate: Option<Rate>,
        }
        let mut by: BTreeMap<String, Vec<&Line>> = BTreeMap::new();
        for l in r.runs.iter().filter(|l| failed(l)) {
            by.entry(fp(l)).or_default().push(l);
        }
        if by.is_empty() {
            return None;
        }
        let rows: Vec<Row> = by
            .into_iter()
            .map(|(f, ls)| {
                let smallest = ls
                    .iter()
                    .filter_map(|l| {
                        let d = l.dir.as_ref()?;
                        Some(match r.shrunk.get(d) {
                            Some((ops, w)) => (*ops, w.clone(), d.clone()),
                            None => (l.invoked, d.clone(), d.clone()),
                        })
                    })
                    .min();
                let rate = smallest.as_ref().and_then(|s| r.rates.get(&s.1)).cloned();
                Row {
                    fingerprint: f,
                    runs: ls.len(),
                    operations: smallest.as_ref().map(|s| s.0),
                    smallest: smallest.map(|s| s.1),
                    rate,
                }
            })
            .collect();
        let mut h = Html::new();
        note(
            &mut h,
            "A rate is that of the smallest run shown: the Wilson lower bound over 20 fresh replays of that run (`tahqiq reproduce --until-rate`), established on the build it ran, never a ratio of the campaign's runs nor another run's rate. Below 0.1 the interval is anti-conservative.",
        );
        let shown = capped(&mut h, &rows, crate::TABLE_ROWS);
        let cells: Vec<Vec<Cell>> = rows
            .iter()
            .take(shown)
            .map(|x| {
                vec![
                    x.fingerprint.clone().into(),
                    Cell::Num(x.runs as u64),
                    x.smallest.clone().unwrap_or_else(|| "none kept".into()).into(),
                    x.operations.map_or_else(|| "-".into(), |o| o.to_string()).into(),
                    x.rate
                        .as_ref()
                        .map_or_else(
                            || "no rate established".to_string(),
                            |r| {
                                format!(
                                    "anchor {} over {} replays{}",
                                    svg::num(r.anchor),
                                    r.replays,
                                    if r.in_range { "" } else { " (below 0.1: anti-conservative)" }
                                )
                            },
                        )
                        .into(),
                ]
            })
            .collect();
        table(&mut h, &["fingerprint", "runs", "smallest run", "operations", "rate"], &cells);
        Some(Part { data: crate::json(&rows), body: h })
    }
}
struct LedgerSection;
impl CampaignSection for LedgerSection {
    fn id(&self) -> &'static str {
        "ledger"
    }
    fn title(&self) -> &'static str {
        "Property ledger"
    }
    fn build(&self, r: &CampaignRecords) -> Option<Part> {
        let l = r.ledger.as_ref()?;
        let mut h = Html::new();
        note(
            &mut h,
            &format!(
                "{} runs folded (A2's fold). States are the ledger's: met, failed, reached but unmet, never reached.",
                l.runs
            ),
        );
        let mut rows: Vec<(u8, Vec<Cell>)> = l
            .properties
            .iter()
            .map(|(m, o)| {
                let state = crate::facts::variant(&o.state);
                let rank = match o.state {
                    run::properties::State::Failed => 0,
                    run::properties::State::Unjudged => 1,
                    run::properties::State::Unmet => 2,
                    run::properties::State::Unreached => 3,
                    run::properties::State::Met => 4,
                };
                (
                    rank,
                    vec![
                        m.clone().into(),
                        o.kind.name().into(),
                        state.into(),
                        Cell::Num(o.outcomes.passes),
                        Cell::Num(o.outcomes.fails),
                        Cell::Num(o.runs_reached),
                    ],
                )
            })
            .collect();
        rows.sort_by_key(|(rank, _)| *rank);
        let shown = capped(&mut h, &rows, crate::TABLE_ROWS);
        let cells: Vec<Vec<Cell>> = rows.into_iter().take(shown).map(|(_, c)| c).collect();
        table(&mut h, &["property", "kind", "state", "passes", "fails", "runs reached"], &cells);
        for (what, v) in [
            ("Required and not met", &l.required_unmet),
            ("Never reached by any run (gaps)", &l.gaps),
            ("Runs whose properties are missing", &l.errored),
        ] {
            if !v.is_empty() {
                h.leaf("h3", &[], what);
                let c: Vec<Vec<Cell>> = v.iter().map(|s| vec![s.clone().into()]).collect();
                table(&mut h, &[what], &c);
            }
        }
        Some(Part { data: crate::json(l), body: h })
    }
}
struct Coverage;
impl CampaignSection for Coverage {
    fn id(&self) -> &'static str {
        "coverage"
    }
    fn title(&self) -> &'static str {
        "Coverage over time"
    }
    fn build(&self, r: &CampaignRecords) -> Option<Part> {
        let g = r.coverage.as_ref()?;
        let mut h = Html::new();
        note(
            &mut h,
            &format!(
                "{} runs; {} runs since any kind of coverage last grew. Each line is a signal's cells reached so far, run by run.",
                g.runs,
                g.since_growth()
            ),
        );
        let lanes: Vec<(&str, &run::coverage::Grown)> = g
            .signals
            .iter()
            .map(|(n, gr)| (n.as_str(), gr))
            .chain(std::iter::once(("behaviours", &g.behaviours)))
            .collect();
        let width = 600.0;
        let lane = 28.0;
        let height = lane * lanes.len() as f64 + 10.0;
        let longest = lanes.iter().map(|(_, g)| g.added.len()).max().unwrap_or(0);
        if longest > COVERAGE_STEPS {
            note(
                &mut h,
                &format!(
                    "Drawn in at most {COVERAGE_STEPS} steps a line: {} runs to a step.",
                    longest.div_ceil(COVERAGE_STEPS)
                ),
            );
        }
        svg::figure(&mut h, height, "coverage over time", |h| {
            for (i, (name, grown)) in lanes.iter().enumerate() {
                let top = lane * i as f64 + 4.0;
                svg::text(h, 0.0, top + 14.0, "label", name);
                let total = grown.total.max(1);
                let runs = grown.added.len().max(1) as u64;
                let s = svg::Scale::new(0, runs);
                let mut sum = 0u64;
                let mut prev = (160.0, top + lane - 6.0);
                let per = grown.added.len().div_ceil(COVERAGE_STEPS).max(1);
                for (k, chunk) in grown.added.chunks(per).enumerate() {
                    sum += chunk.iter().sum::<u64>();
                    let end = ((k + 1) * per).min(grown.added.len());
                    let x = 160.0 + s.x(end as u64) * (width - 170.0);
                    #[allow(clippy::cast_precision_loss)]
                    let y = top + lane - 6.0 - (sum as f64 / total as f64) * (lane - 10.0);
                    svg::line(h, prev, (x, prev.1), "grow", None);
                    svg::line(h, (x, prev.1), (x, y), "grow", None);
                    prev = (x, y);
                }
            }
        });
        let cells: Vec<Vec<Cell>> = lanes
            .iter()
            .map(|(n, gr)| {
                vec![
                    (*n).into(),
                    Cell::Num(gr.total),
                    gr.last_grew.map_or_else(|| "never".into(), |l| l.to_string()).into(),
                ]
            })
            .collect();
        table(&mut h, &["signal", "reached", "last grew at run"], &cells);
        Some(Part { data: crate::json(g), body: h })
    }
}
struct Swarm;
impl CampaignSection for Swarm {
    fn id(&self) -> &'static str {
        "swarm"
    }
    fn title(&self) -> &'static str {
        "Swarm features against yield"
    }
    fn build(&self, r: &CampaignRecords) -> Option<Part> {
        let runs: Vec<swarm_yield::Run> = r
            .runs
            .iter()
            .filter(|l| l.error.is_none() && l.validity.is_some() && !undecided(l))
            .filter_map(|l| {
                let d = l.swarm.as_ref()?;
                Some(swarm_yield::Run { on: d.on.keys().cloned().collect(), failed: failed(l) })
            })
            .collect();
        if runs.is_empty() {
            return None;
        }
        let features: Vec<Feature> = swarm_yield::features(&runs, &r.packages);
        let mut h = Html::new();
        note(
            &mut h,
            &format!("{} runs that drew a swarm. Interval: {}.", runs.len(), swarm_yield::METHOD),
        );
        let cells: Vec<Vec<Cell>> = features
            .iter()
            .map(|f| {
                vec![
                    f.feature.clone().into(),
                    format!("{} of {}", f.on.failures, f.on.replays).into(),
                    format!("{} of {}", f.off.failures, f.off.replays).into(),
                    format!("[{}, {}]", svg::num(f.interval.0), svg::num(f.interval.1)).into(),
                    crate::facts::variant(&f.effect).into(),
                ]
            })
            .collect();
        table(
            &mut h,
            &["feature", "failed with it on", "failed with it off", "difference, 95 %", "reading"],
            &cells,
        );
        #[derive(Serialize)]
        struct D<'a> {
            method: &'a str,
            runs: usize,
            features: &'a [Feature],
        }
        Some(Part {
            data: crate::json(&D {
                method: swarm_yield::METHOD,
                runs: runs.len(),
                features: &features,
            }),
            body: h,
        })
    }
}
