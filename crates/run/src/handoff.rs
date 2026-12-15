use history::Event;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
pub const DIR: &str = "handoff";
pub const VERSION: u32 = 1;
pub const CERTIFICATE_HISTORY: &str = "certificate-history.jsonl";
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Manifest {
    pub version: u32,
    pub tahqiq: String,
    pub run: String,
    pub shrunk: bool,
    pub validity: String,
    pub fingerprint: Option<types::Fingerprint>,
    pub seed: String,
    pub binary: Option<String>,
    pub hello: Vec<toml::Value>,
    pub faults: usize,
    pub images: Vec<String>,
    pub certificate: String,
    pub validation: String,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Fault {
    pub n: usize,
    pub kind: String,
    pub node: Option<u32>,
    pub incarnation: Option<u32>,
    pub point: Point,
    pub time_ns: u64,
    pub record: serde_json::Value,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Point {
    pub after_invocation: Option<u64>,
    pub invoked_before: u64,
    pub disk: Option<DiskPoint>,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiskPoint {
    pub op: String,
    pub path: String,
    pub class: Option<String>,
    pub nth: u64,
}
#[must_use]
pub fn faults(entries: &[history::Entry]) -> Vec<Fault> {
    let mut running: BTreeMap<u32, u32> = BTreeMap::new();
    let mut invoked = 0u64;
    let mut last: Option<u64> = None;
    let mut out = Vec::new();
    for e in entries {
        let ev = &e.event;
        match ev {
            Event::Launch { node, incarnation, .. } => {
                running.insert(node.0, incarnation.0);
                continue;
            }
            Event::Invoke { .. } => {
                invoked += 1;
                last = Some(e.index);
                continue;
            }
            _ => {}
        }
        let is_fault = match ev {
            Event::FaultOp { op, .. } => matches!(op.step, history::FaultStep::Invoke),
            Event::Fault { .. }
            | Event::Kill { .. }
            | Event::Pause { .. }
            | Event::Partition { .. }
            | Event::Netem { .. }
            | Event::Clock { .. }
            | Event::PowerLoss { .. }
            | Event::Damage { .. }
            | Event::DamageCleared { .. }
            | Event::Wipe { .. }
            | Event::Replace { .. } => true,
            _ => false,
        };
        if !is_fault {
            continue;
        }
        let node = ev.node().map(|n| n.0).or_else(|| match ev {
            Event::FaultOp { op, .. } => op.nodes.first().map(|n| n.0),
            _ => None,
        });
        let incarnation = match ev {
            Event::Fault { incarnation, .. }
            | Event::Kill { incarnation, .. }
            | Event::PowerLoss { incarnation, .. } => Some(incarnation.0),
            _ => node.and_then(|n| running.get(&n).copied()),
        };
        let disk = match ev {
            Event::Fault { key, .. } => Some(DiskPoint {
                op: serde_name(&key.op),
                path: key.path.clone(),
                class: key.class.as_ref().map(serde_name),
                nth: key.nth,
            }),
            _ => None,
        };
        let kind = serde_json::to_value(ev.kind())
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| format!("{:?}", ev.kind()).to_lowercase());
        out.push(Fault {
            n: out.len(),
            kind,
            node,
            incarnation,
            point: Point { after_invocation: last, invoked_before: invoked, disk },
            time_ns: e.time_ns,
            record: crate::export::entry_json(e).unwrap_or(serde_json::Value::Null),
        });
    }
    out
}
fn serde_name(v: &impl Serialize) -> String {
    serde_json::to_value(v).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}
fn validation_name(v: &check::verdict::Validation) -> String {
    match v {
        check::verdict::Validation::Accepted => "accepted".into(),
        check::verdict::Validation::Rejected { reason } => format!("rejected: {reason}"),
        check::verdict::Validation::NotApplicable => "not-applicable".into(),
    }
}
fn shrunk_history(dir: &Path) -> Option<PathBuf> {
    let base = dir.join(crate::shrink::DIR);
    let mut ks: Vec<u32> = std::fs::read_dir(&base)
        .ok()?
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    ks.sort_unstable();
    ks.into_iter().rev().find_map(|k| {
        let at = base.join(k.to_string()).join(crate::shrink::HISTORY);
        let r = crate::manifest::RunResult::read(&at).ok()?;
        let accepted = r
            .failures
            .first()
            .is_some_and(|f| f.validation == check::verdict::Validation::Accepted);
        (accepted && at.join("history.wh").is_file()).then_some(at)
    })
}
fn launched_on_left_files(entries: &[history::Entry]) -> BTreeSet<(u32, u32)> {
    let mut left: BTreeSet<u32> = BTreeSet::new();
    let mut out = BTreeSet::new();
    for e in entries {
        match &e.event {
            Event::Exit { node, .. } => {
                left.insert(node.0);
            }
            Event::Wipe { node, .. } => {
                left.remove(&node.0);
            }
            Event::Launch { node, incarnation, .. } if left.contains(&node.0) => {
                out.insert((node.0, incarnation.0));
            }
            _ => {}
        }
    }
    out
}
fn begin(dir: &Path) -> Result<PathBuf, String> {
    let base = dir.join(DIR);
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
fn write_json(at: &Path, v: &impl Serialize) -> Result<(), String> {
    let text = serde_json::to_string_pretty(v).map_err(|e| e.to_string())?;
    crate::replay::write_atomic(at, (text + "\n").as_bytes())
}
pub fn write(dir: &Path) -> Result<(PathBuf, Manifest), String> {
    let from = crate::regress::shrunk_or_run(dir);
    let result = crate::manifest::RunResult::read(&from)
        .map_err(|e| format!("{}: result.json: {e}", from.display()))?;
    if result.validity == types::Validity::Valid || result.fingerprint.is_none() {
        return Err(format!(
            "{}: no failure to hand off (its verdict is {:?})",
            from.display(),
            result.validity
        ));
    }
    let run_manifest = crate::manifest::Manifest::read(&from)?;
    let entries = history::file::read_path(from.join("history.wh"))
        .map_err(|e| format!("{}: {e}", from.display()))?
        .entries;
    let out = begin(dir)?;
    crate::regress::copy_run(&from, &out.join("run"), true)?;
    let list = faults(&entries);
    write_json(&out.join("faults.json"), &list)?;
    let after = launched_on_left_files(&entries);
    let mut images = Vec::new();
    let nodes = from.join("nodes");
    let mut ns: Vec<_> =
        std::fs::read_dir(&nodes).into_iter().flatten().filter_map(Result::ok).collect();
    ns.sort_by_key(std::fs::DirEntry::file_name);
    for n in ns {
        let incs = n.path().join("incarnations");
        let mut is: Vec<_> =
            std::fs::read_dir(&incs).into_iter().flatten().filter_map(Result::ok).collect();
        is.sort_by_key(std::fs::DirEntry::file_name);
        for i in is {
            let image = i.path().join("image");
            let at = (
                n.file_name().to_string_lossy().parse::<u32>().ok(),
                i.file_name().to_string_lossy().parse::<u32>().ok(),
            );
            let recovered = matches!(at, (Some(n), Some(i)) if after.contains(& (n, i)));
            if image.is_dir() && recovered {
                let rel = format!(
                    "images/{}/{}",
                    n.file_name().to_string_lossy(),
                    i.file_name().to_string_lossy()
                );
                crate::regress::copy_run(&image, &out.join(&rel), false)?;
                images.push(rel);
            }
        }
    }
    let shrunk = if from == dir { shrunk_history(dir) } else { None };
    let (cert_source, cert_history, cert_result) = match &shrunk {
        Some(h) => {
            let mut buf = Vec::new();
            crate::export::jsonl(h, &mut buf)?;
            crate::replay::write_atomic(&out.join(CERTIFICATE_HISTORY), &buf)?;
            ("history-shrink", CERTIFICATE_HISTORY, crate::manifest::RunResult::read(h).ok())
        }
        None => ("run", "history.jsonl", None),
    };
    let r = cert_result.unwrap_or_else(|| result.clone());
    let first = r.failures.first();
    let validation = first.map_or_else(|| "none".into(), |f| validation_name(&f.validation));
    write_json(
        &out.join("certificate.json"),
        &serde_json::json!(
            { "source" : cert_source, "history" : cert_history, "fingerprint" : first
            .map(| f | & f.fingerprint), "at" : first.map(| f | f.at), "detail" : first
            .map(| f | & f.detail), "certificate" : first.and_then(| f | f.certificate
            .as_ref()), "validation" : validation, }
        ),
    )?;
    let mut buf = Vec::new();
    crate::export::jsonl(&from, &mut buf)?;
    crate::replay::write_atomic(&out.join("history.jsonl"), &buf)?;
    let manifest = Manifest {
        version: VERSION,
        tahqiq: env!("CARGO_PKG_VERSION").to_string(),
        run: dir.display().to_string(),
        shrunk: from != dir,
        validity: format!("{:?}", result.validity).to_lowercase(),
        fingerprint: result.fingerprint.clone(),
        seed: run_manifest.seed.clone(),
        binary: entries.iter().find_map(|e| match &e.event {
            Event::Launch { binary, .. } => Some(binary.0.clone()),
            _ => None,
        }),
        hello: run_manifest.hello.clone(),
        faults: list.len(),
        images,
        certificate: cert_source.into(),
        validation,
    };
    let text = toml::to_string(&manifest).map_err(|e| e.to_string())?;
    crate::replay::write_atomic(&out.join("handoff.toml"), text.as_bytes())?;
    Ok((out, manifest))
}
