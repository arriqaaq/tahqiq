use crate::campaign::Campaign;
use crate::manifest::Manifest;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planted {
    pub config: PathBuf,
    pub name: String,
    pub target: String,
    pub defects: Vec<String>,
    pub control: bool,
    pub enumerate: Option<crate::config::EnumerationControl>,
}
pub type Declared = BTreeMap<String, BTreeSet<String>>;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub planted: Planted,
    pub runs: u64,
    pub as_expected: u64,
    pub classes: BTreeMap<String, u64>,
    pub errors: (u64, Option<String>),
}
impl Row {
    #[must_use]
    pub fn met(&self) -> bool {
        self.as_expected > 0 && self.errors.0 == 0
    }
}
pub fn planted(dir: &Path) -> Result<Vec<Planted>, String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .collect();
    files.sort();
    let mut out = Vec::new();
    for f in files {
        let text = std::fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?;
        let doc: toml::Table = text.parse().map_err(|e| format!("{}: {e}", f.display()))?;
        let mut defects: Vec<String> = doc
            .get("buggify")
            .and_then(toml::Value::as_table)
            .map(|t| t.keys().cloned().collect())
            .unwrap_or_default();
        if defects.is_empty() {
            continue;
        }
        defects.sort();
        let enumerate = crate::config::EnumerationControl::of(&doc)
            .map_err(|e| format!("{}: {e}", f.display()))?;
        let control =
            enumerate.is_some() || doc.get("expect").and_then(toml::Value::as_str) != Some("valid");
        let target = doc
            .get("target")
            .and_then(|t| t.get("name"))
            .and_then(toml::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let name = f.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        out.push(Planted { config: f, name, target, defects, control, enumerate });
    }
    Ok(out)
}
#[derive(Debug, Clone)]
pub struct Options {
    pub iterations: u64,
    pub parallel: u32,
    pub seed: u64,
    pub runs: PathBuf,
    pub again: u64,
}
pub fn run(
    planted: &[Planted],
    o: &Options,
    mut each: impl FnMut(&Row),
) -> Result<(Vec<Row>, Declared), String> {
    let mut rows = Vec::new();
    let mut declared = Declared::new();
    for p in planted {
        let mut row = Row {
            planted: p.clone(),
            runs: 0,
            as_expected: 0,
            classes: BTreeMap::new(),
            errors: (0, None),
        };
        campaign(p, o.iterations, o.seed, o, &mut row, &mut declared);
        if !row.met() && row.errors.0 == 0 && o.again > 0 {
            let seed = crate::campaign::seed_of(o.seed, u64::MAX);
            campaign(p, o.again, seed, o, &mut row, &mut declared);
        }
        each(&row);
        rows.push(row);
    }
    Ok((rows, declared))
}
fn campaign(
    p: &Planted,
    iterations: u64,
    seed: u64,
    o: &Options,
    row: &mut Row,
    declared: &mut Declared,
) {
    let runs = o.runs.join(&p.name);
    let c = Campaign {
        config: p.config.clone(),
        runs: runs.clone(),
        iterations: Some(iterations),
        duration: None,
        seed: Some(seed),
        parallel: o.parallel,
        keep_going: true,
        keep_passing: true,
        failed_dir: None,
        guide: false,
    };
    match c.run(|_| {}) {
        Ok(report) => {
            row.runs += report.runs.len() as u64;
            for s in &report.runs {
                if let Some(e) = &s.error {
                    row.errors.0 += 1;
                    row.errors.1.get_or_insert_with(|| e.clone());
                }
                if let Some(en) = &p.enumerate {
                    if let (Some(dir), true) = (s.dir.as_deref(), s.as_expected()) {
                        let opts = crate::enumerate::Options {
                            ops: en.ops,
                            keep_passing: false,
                            ..crate::enumerate::Options::default()
                        };
                        match crate::enumerate::enumerate(dir, opts) {
                            Ok(r) => {
                                let class = r
                                    .first_failure()
                                    .and_then(|f| f.fingerprint.as_ref())
                                    .map(|f| f.class.clone());
                                if let Some(c) = &class {
                                    *row.classes.entry(c.clone()).or_default() += 1;
                                }
                                if class.is_some_and(|c| en.expect.contains(&c)) {
                                    row.as_expected += 1;
                                }
                            }
                            Err(e) => {
                                row.errors.0 += 1;
                                row.errors.1.get_or_insert(format!("the enumeration: {e}"));
                            }
                        }
                    }
                } else {
                    if s.as_expected() {
                        row.as_expected += 1;
                    }
                    if let Some(f) = s.result.as_ref().and_then(|r| r.overall().1) {
                        *row.classes.entry(f.class.clone()).or_default() += 1;
                    }
                }
                if let Some(m) = s.dir.as_deref().and_then(|d| Manifest::read(d).ok()) {
                    declared.entry(p.target.clone()).or_default().extend(buggify_of(&m));
                }
            }
        }
        Err(e) => {
            row.errors.0 += 1;
            row.errors.1.get_or_insert(e);
        }
    }
    let _ = std::fs::remove_dir_all(&runs);
}
fn buggify_of(m: &Manifest) -> BTreeSet<String> {
    m.hello
        .iter()
        .filter_map(|h| h.get("buggify").and_then(toml::Value::as_array))
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}
#[must_use]
pub fn render(rows: &[Row], declared: &Declared, o: &Options) -> String {
    let mut out = String::new();
    out.push_str("# Planted defects and their controls\n\n");
    out.push_str(
        &format!(
            "Generated by `tahqiq matrix` (runs per config: {}, and {} more where those were not met; \
         {} at once; seed {:#x}); do not edit by hand. A control is met when a run fails as its config \
         expects, with its fan-out's children; an enumeration control (`[enumerate]`) when `tahqiq \
         enumerate` on a run of it fails first with a class it expects; an exerciser (a defect the \
         harness must meet, not find) when a run is `Valid`. Classes are the runs' first findings, \
         or the enumerations'.\n\n",
            o.iterations, o.again, o.parallel, o.seed
        ),
    );
    out.push_str("| Target | Defects | Config | Kind | Met | Classes |\n");
    out.push_str("|---|---|---|---|---|---|\n");
    for r in rows {
        let p = &r.planted;
        let classes: Vec<String> = r.classes.iter().map(|(c, n)| format!("`{c}` {n}")).collect();
        let met = if r.met() { String::new() } else { " **not met**".to_string() };
        let errors = match &r.errors {
            (0, _) => String::new(),
            (n, why) => format!("; {n} harness errors: {}", why.as_deref().unwrap_or("")),
        };
        out.push_str(&format!(
            "| {} | {} | `{}` | {} | {} of {}{met}{errors} | {} |\n",
            p.target,
            p.defects.iter().map(|d| format!("`{d}`")).collect::<Vec<_>>().join(", "),
            p.name,
            match (&p.enumerate, p.control) {
                (Some(_), _) => "enumeration control",
                (None, true) => "control",
                (None, false) => "exerciser",
            },
            r.as_expected,
            r.runs,
            if classes.is_empty() { "—".to_string() } else { classes.join(", ") }
        ));
    }
    let covered: BTreeSet<(&str, &str)> = rows
        .iter()
        .flat_map(|r| r.planted.defects.iter().map(|d| (r.planted.target.as_str(), d.as_str())))
        .collect();
    let uncovered: Vec<String> = declared
        .iter()
        .flat_map(|(t, ds)| ds.iter().map(move |d| (t.as_str(), d.as_str())))
        .filter(|td| !covered.contains(td))
        .map(|(t, d)| format!("- {t}: `{d}`"))
        .collect();
    out.push_str("\n## Declared defects no config plants\n\n");
    if uncovered.is_empty() {
        out.push_str("None: every defect the drivers declare is planted by a config above.\n");
    } else {
        out.push_str(&uncovered.join("\n"));
        out.push('\n');
    }
    out
}
#[must_use]
pub fn met(rows: &[Row], declared: &Declared) -> bool {
    gate(rows, declared) == Gate::Met
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    Met,
    Failed,
    Harness(String),
}
#[must_use]
pub fn gate(rows: &[Row], declared: &Declared) -> Gate {
    let covered: BTreeSet<(&str, &str)> = rows
        .iter()
        .flat_map(|r| r.planted.defects.iter().map(|d| (r.planted.target.as_str(), d.as_str())))
        .collect();
    let uncovered = declared
        .iter()
        .any(|(t, ds)| ds.iter().any(|d| !covered.contains(&(t.as_str(), d.as_str()))));
    if uncovered || rows.iter().any(|r| r.runs > 0 && r.as_expected == 0) {
        return Gate::Failed;
    }
    if let Some(r) = rows.iter().find(|r| r.errors.0 > 0 || r.runs == 0) {
        return Gate::Harness(format!(
            "{}: {} run(s) the harness could not make: {}",
            r.planted.name,
            r.errors.0,
            r.errors.1.as_deref().unwrap_or("no run made")
        ));
    }
    Gate::Met
}
