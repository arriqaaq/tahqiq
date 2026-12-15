use crate::rate::{Bar, Evidence, Trial, discovery};
use crate::replay::{Bench, Plan};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use types::{Fingerprint, Validity};
pub const CASE: &str = "case.toml";
pub const RUN: &str = "run";
pub const REPLAYS: &str = "regress";
pub const VERSION: u32 = 1;
pub const FIXED: u32 = crate::rate::GATE;
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    #[default]
    Case,
    Control,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Case {
    pub version: u32,
    pub name: String,
    pub kind: Kind,
    pub fingerprint: Option<Fingerprint>,
    pub binary: Option<String>,
    pub hello: Vec<toml::Value>,
    pub defects: Vec<String>,
    pub source: String,
    pub tahqiq: String,
}
impl Case {
    pub fn read(dir: &Path) -> Result<Case, String> {
        let at = dir.join(CASE);
        let text = std::fs::read_to_string(&at).map_err(|e| format!("{}: {e}", at.display()))?;
        toml::from_str(&text).map_err(|e| format!("{}: {e}", at.display()))
    }
}
#[must_use]
pub fn shrunk_or_run(dir: &Path) -> PathBuf {
    let base = dir.join(crate::shrink::DIR);
    let mut ks: Vec<u32> = std::fs::read_dir(&base)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    ks.sort_unstable();
    ks.into_iter()
        .rev()
        .find_map(|k| {
            let s = crate::shrink::Summary::read(&base.join(k.to_string())).ok()?;
            let w = s.run_level?.witness?;
            let at = dir.join(w);
            at.join("history.wh").is_file().then_some(at)
        })
        .unwrap_or_else(|| dir.to_path_buf())
}
pub(crate) fn copy_run(from: &Path, to: &Path, top: bool) -> Result<(), String> {
    copy_under(from, to, top, &[])
}
fn copy_under(from: &Path, to: &Path, top: bool, rel: &[String]) -> Result<(), String> {
    const SKIP: [&str; 5] = ["shrink", "reproduce", "causes", "handoff", REPLAYS];
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    let entries = std::fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))?;
    let mut names: Vec<_> = entries.filter_map(Result::ok).collect();
    names.sort_by_key(std::fs::DirEntry::file_name);
    for e in names {
        let name = e.file_name();
        let n = name.to_string_lossy().into_owned();
        let live = top && rel.len() == 2 && rel[0] == "nodes" && n == "data";
        if (top && rel.is_empty() && SKIP.contains(&n.as_str())) || live {
            continue;
        }
        let (src, dst) = (e.path(), to.join(&name));
        let ty = e.file_type().map_err(|err| format!("{}: {err}", src.display()))?;
        if ty.is_dir() {
            let mut below = rel.to_vec();
            below.push(n);
            copy_under(&src, &dst, top, &below)?;
        } else if ty.is_file() {
            disk::serve::copy_file(&src, &dst)
                .map_err(|err| format!("{}: {err}", src.display()))?;
        }
    }
    Ok(())
}
pub fn save(run: &Path, dir: &Path, name: &str, kind: Kind) -> Result<PathBuf, String> {
    if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
        return Err(format!("{name:?}: a case is named by one plain path component"));
    }
    let from = shrunk_or_run(run);
    let result = crate::manifest::RunResult::read(&from)
        .map_err(|e| format!("{}: result.json: {e}", from.display()))?;
    let fingerprint =
        crate::replay::reproducible_verdict(result.validity, result.fingerprint.as_ref())
            .map_err(|e| format!("{}: no failure to save: {e}", from.display()))?;
    let manifest = crate::manifest::Manifest::read(&from)?;
    if kind == Kind::Case
        && manifest.parent.as_ref().is_some_and(|p| p.how.starts_with(crate::enumerate::ENUMERATE))
    {
        return Err(format!(
            "{}: an enumeration child is saved as a control only (`--control`): its crash is a \
             state at a sync boundary of the buggified build's segment, which no fixed build \
             can make again, so a case's fixed side would never crash",
            from.display()
        ));
    }
    let at = dir.join(name);
    if at.exists() {
        return Err(format!("{}: the case exists", at.display()));
    }
    copy_run(&from, &at.join(RUN), true)?;
    let entries = history::file::read_path(from.join("history.wh"))
        .map_err(|e| format!("{}: {e}", from.display()))?
        .entries;
    let binary = entries.iter().find_map(|e| match &e.event {
        history::Event::Launch { binary, .. } => Some(binary.0.clone()),
        _ => None,
    });
    let defects = manifest
        .config
        .get("buggify")
        .and_then(toml::Value::as_table)
        .map(|t| t.keys().cloned().collect())
        .unwrap_or_default();
    let case = Case {
        version: VERSION,
        name: name.to_string(),
        kind,
        fingerprint: Some(fingerprint),
        binary,
        hello: manifest.hello.clone(),
        defects,
        source: from.display().to_string(),
        tahqiq: env!("CARGO_PKG_VERSION").to_string(),
    };
    let text = toml::to_string(&case).map_err(|e| e.to_string())?;
    crate::replay::write_atomic(&at.join(CASE), text.as_bytes())?;
    Ok(at)
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Side {
    pub evidence: Evidence,
    pub not_valid: u32,
    pub held: bool,
    pub not_carried: u32,
    pub why: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Held,
    Regressed,
    Blind,
    HarnessError,
    NotCarriedOut,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaseResult {
    pub case: Case,
    pub fixed: Option<Side>,
    pub buggified: Option<Side>,
    pub outcome: Outcome,
    pub error: Option<String>,
}
#[must_use]
pub fn judge(kind: Kind, fixed: Option<&Side>, buggified: Option<&Side>) -> Outcome {
    match kind {
        Kind::Control => match buggified {
            Some(b) if b.held => Outcome::Held,
            _ => Outcome::Blind,
        },
        Kind::Case => {
            if fixed.is_some_and(|f| f.not_carried > 0) {
                Outcome::NotCarriedOut
            } else if fixed.is_none_or(|f| !f.held) {
                Outcome::Regressed
            } else if buggified.is_some_and(|b| !b.held) {
                Outcome::Blind
            } else {
                Outcome::Held
            }
        }
    }
}
pub trait Lab {
    fn replay(&mut self, buggified: bool, at: &str) -> (Trial, bool, Option<String>);
}
pub fn fixed_side(lab: &mut impl Lab) -> Result<Side, String> {
    let mut side = Side { held: true, ..Side::default() };
    for i in 0..FIXED {
        let (t, valid, not_carried) = lab.replay(false, &format!("fixed/{i}"));
        match t {
            Trial::HarnessError(e) => return Err(e),
            t => side.evidence.record(t == Trial::Failed),
        }
        if valid && let Some(why) = not_carried {
            side.not_carried += 1;
            side.why = Some(why);
            side.held = false;
            break;
        }
        if !valid {
            side.not_valid += 1;
            side.held = false;
            break;
        }
    }
    Ok(side)
}
pub fn buggified_side(lab: &mut impl Lab) -> Result<Side, String> {
    let mut side = Side::default();
    loop {
        match discovery(&side.evidence) {
            Bar::Accept => {
                side.held = true;
                return Ok(side);
            }
            Bar::Reject => return Ok(side),
            Bar::Continue => {}
        }
        let (t, valid, _) = lab.replay(true, &format!("buggified/{}", side.evidence.replays));
        match t {
            Trial::HarnessError(e) => return Err(e),
            t => side.evidence.record(t == Trial::Failed),
        }
        if !valid {
            side.not_valid += 1;
        }
    }
}
#[must_use]
pub fn run_case(case: Case, lab: &mut impl Lab) -> CaseResult {
    let fixed = match case.kind {
        Kind::Case => Some(fixed_side(lab)),
        Kind::Control => None,
    };
    let buggified =
        (case.kind == Kind::Control || !case.defects.is_empty()).then(|| buggified_side(lab));
    let err = fixed
        .as_ref()
        .and_then(|r| r.as_ref().err().cloned())
        .or_else(|| buggified.as_ref().and_then(|r| r.as_ref().err().cloned()));
    let fixed = fixed.and_then(Result::ok);
    let buggified = buggified.and_then(Result::ok);
    let outcome = if err.is_some() {
        Outcome::HarnessError
    } else {
        judge(case.kind, fixed.as_ref(), buggified.as_ref())
    };
    CaseResult { case, fixed, buggified, outcome, error: err }
}
pub fn cases(dir: &Path) -> Result<Vec<(PathBuf, Case)>, String> {
    let mut out = Vec::new();
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter(|p| !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
        .collect();
    entries.sort();
    for p in entries {
        if !p.join(CASE).is_file() {
            return Err(format!("{}: no {CASE}: not a regression case", p.display()));
        }
        let c = Case::read(&p)?;
        out.push((p, c));
    }
    if out.is_empty() {
        return Err(format!("{}: no regression case to run", dir.display()));
    }
    Ok(out)
}
struct Shell {
    buggified: Option<Bench>,
    fixed: Option<Bench>,
    plan_b: Plan,
    plan_f: Plan,
    out: PathBuf,
}
impl Lab for Shell {
    fn replay(&mut self, buggified: bool, at: &str) -> (Trial, bool, Option<String>) {
        let (bench, plan) = if buggified {
            (self.buggified.as_ref(), &self.plan_b)
        } else {
            (self.fixed.as_ref(), &self.plan_f)
        };
        let Some(bench) = bench else {
            return (Trial::HarnessError("no bench for this side".into()), false, None);
        };
        let a = bench.replay(plan, &self.out.join(at));
        let valid = a.run.result.as_ref().is_some_and(|r| r.validity == Validity::Valid);
        let not_carried = match &a.divergence {
            Some(d) => d.not_carried_out(),
            None => Some("the replay reported no divergence to check".into()),
        };
        (a.trial(), valid, not_carried)
    }
}
fn fixed_copy(run: &Path, out: &Path) -> Result<PathBuf, String> {
    let at = out.join("fixed-run");
    copy_run(run, &at, true)?;
    let mpath = at.join("manifest.toml");
    let text = std::fs::read_to_string(&mpath).map_err(|e| format!("{}: {e}", mpath.display()))?;
    let mut doc: toml::Table =
        toml::from_str(&text).map_err(|e| format!("{}: {e}", mpath.display()))?;
    if let Some(c) = doc.get_mut("config").and_then(toml::Value::as_table_mut) {
        c.remove("buggify");
    }
    if doc.remove("parent").is_some() {
        if let Some(contract) = doc.get("contract").cloned()
            && let Some(target) = doc
                .get_mut("config")
                .and_then(|c| c.get_mut("target"))
                .and_then(toml::Value::as_table_mut)
            && !target.contains_key("contract")
        {
            target.insert("contract".into(), contract);
        }
        let image = at.join(crate::fanout::IMAGE);
        if image.exists() {
            std::fs::remove_dir_all(&image).map_err(|e| format!("{}: {e}", image.display()))?;
        }
    }
    let text = toml::to_string(&doc).map_err(|e| e.to_string())?;
    crate::replay::write_atomic(&mpath, text.as_bytes())?;
    Ok(at)
}
pub fn run(dir: &Path) -> Result<Vec<CaseResult>, String> {
    let mut out = Vec::new();
    for (path, case) in cases(dir)? {
        out.push(run_one(&path, case));
    }
    Ok(out)
}
fn run_one(path: &Path, case: Case) -> CaseResult {
    let fail = |case: Case, e: String| CaseResult {
        case,
        fixed: None,
        buggified: None,
        outcome: Outcome::HarnessError,
        error: Some(e),
    };
    let out = match begin(path) {
        Ok(o) => o,
        Err(e) => return fail(case, e),
    };
    let run = path.join(RUN);
    let open = |d: &Path| Bench::as_recorded(d, true);
    let buggified = match open(&run) {
        Ok(b) => b,
        Err(e) => return fail(case, e),
    };
    let fixed = if case.kind == Kind::Case {
        match fixed_copy(&run, &out).and_then(|d| open(&d)) {
            Ok(b) => Some(b),
            Err(e) => return fail(case, e),
        }
    } else {
        None
    };
    let plan_b = Plan::from_history(buggified.entries());
    let plan_f = fixed.as_ref().map(|f| Plan::from_history(f.entries())).unwrap_or_default();
    let _guard = buggified.guard();
    let mut lab = Shell { buggified: Some(buggified), fixed, plan_b, plan_f, out };
    run_case(case, &mut lab)
}
pub fn begin(case: &Path) -> Result<PathBuf, String> {
    let base = case.join(REPLAYS);
    std::fs::create_dir_all(&base).map_err(|e| format!("{}: {e}", base.display()))?;
    for k in 0u32.. {
        let at = base.join(k.to_string());
        match std::fs::create_dir(&at) {
            Ok(()) => return Ok(at),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", at.display())),
        }
    }
    Err(format!("{}: no number left", base.display()))
}
#[must_use]
pub fn found_failure(results: &[CaseResult]) -> bool {
    results.iter().any(|r| {
        !matches!(r.outcome, Outcome::Held | Outcome::HarnessError | Outcome::NotCarriedOut)
    })
}
#[must_use]
pub fn all_held(results: &[CaseResult]) -> bool {
    results.iter().all(|r| r.outcome == Outcome::Held)
}
#[must_use]
pub fn ordered(results: &[CaseResult]) -> Vec<&CaseResult> {
    let blind_control =
        |r: &CaseResult| r.case.kind == Kind::Control && r.outcome == Outcome::Blind;
    let mut v: Vec<&CaseResult> = results.iter().collect();
    v.sort_by_key(|r| (!blind_control(r), r.case.name.clone()));
    v
}
#[must_use]
pub fn defects(results: &[CaseResult]) -> BTreeSet<String> {
    results.iter().flat_map(|r| r.case.defects.iter().cloned()).collect()
}
