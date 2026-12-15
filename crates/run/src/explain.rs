use crate::checker::{self, Inputs};
use check::graph::{Attempt, Survivors};
use history::certificate::{Attestation, OpRef};
use history::{Entry, Event, Mop, Outcome};
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub era: u32,
    pub attempts: Vec<Attempt>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    NotCrossed,
    Survived,
    Unknown,
    Lost,
    ByAcknowledgement,
}
#[derive(Debug, Clone, PartialEq)]
pub struct OpStory {
    pub op: u64,
    pub outcome: Option<Outcome>,
    pub completed: Option<u64>,
    pub era: u32,
    pub mops: Vec<Mop>,
    pub value: Option<String>,
    pub windows: Vec<(u64, Fate)>,
    pub attest: Vec<(u32, Attestation)>,
}
pub type Sightings = Vec<(OpRef, Option<(types::TxnId, u32)>)>;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyStory {
    pub key: history::Key,
    pub recovered: Vec<(usize, Sightings)>,
    pub deleters: Vec<OpRef>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Explanation {
    pub views: Vec<View>,
    pub replay: Option<String>,
    pub ops: Vec<OpStory>,
    pub keys: Vec<KeyStory>,
}
pub fn explain(
    entries: &[Entry],
    inputs: &Inputs,
    ops: &[u64],
    keys: &[history::Key],
) -> Result<Explanation, String> {
    let Some(checked) = checker::checked(entries, inputs) else {
        return Ok(Explanation {
            views: Vec::new(),
            replay: None,
            ops: Vec::new(),
            keys: Vec::new(),
        });
    };
    let checked = checked.map_err(|e| format!("{e:?}"))?;
    let views = checked
        .report
        .views
        .iter()
        .map(|v| View { era: v.era, attempts: v.attempts.clone() })
        .collect();
    let replay = checked.report.conformance().ok().and_then(|w| {
        validate::witness(entries, &w, &inputs.lifecycle.contract)
            .err()
            .map(|r| format!("{}: {}", r.rule, r.detail))
    });
    let stories = ops.iter().map(|&op| story(entries, &checked, op)).collect();
    let s = &checked.survival;
    let keys = keys
        .iter()
        .map(|k| KeyStory {
            key: k.clone(),
            recovered: s
                .recovered
                .iter()
                .filter_map(|(&w, by)| by.get(k).map(|rs| (w, rs.clone())))
                .collect(),
            deleters: s.deleters.get(k).cloned().unwrap_or_default(),
        })
        .collect();
    Ok(Explanation { views, replay, ops: stories, keys })
}
fn value_text(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    match ciborium::from_reader::<ciborium::Value, _>(bytes) {
        Ok(v) => Some(serde_json::to_string(&json(v)).unwrap_or_default()),
        Err(e) => Some(format!("(not CBOR: {e})")),
    }
}
fn json(v: ciborium::Value) -> serde_json::Value {
    use ciborium::Value as C;
    use serde_json::Value as J;
    match v {
        C::Integer(i) => {
            let i = i128::from(i);
            u64::try_from(i)
                .map(J::from)
                .or_else(|_| i64::try_from(i).map(J::from))
                .unwrap_or_else(|_| J::String(i.to_string()))
        }
        C::Bytes(b) => J::String(b.iter().map(|x| format!("{x:02x}")).collect()),
        C::Float(f) => J::from(f),
        C::Text(t) => J::String(t),
        C::Bool(b) => J::Bool(b),
        C::Null => J::Null,
        C::Tag(_, v) => json(*v),
        C::Array(a) => J::Array(a.into_iter().map(json).collect()),
        C::Map(m) => J::Object(
            m.into_iter()
                .map(|(k, v)| {
                    let k = match json(k) {
                        J::String(s) => s,
                        other => other.to_string(),
                    };
                    (k, json(v))
                })
                .collect(),
        ),
        _ => J::Null,
    }
}
type Record = (Option<Outcome>, Option<u64>, Vec<Mop>, Option<String>);
fn record(entries: &[Entry], op: u64) -> Record {
    let mut found = (None, None, Vec::new(), None);
    for e in entries {
        match &e.event {
            Event::Complete { invoke, completion, observed } if *invoke == op => {
                return (
                    Some(completion.outcome),
                    Some(e.index),
                    observed.mops.clone(),
                    value_text(&completion.value.0),
                );
            }
            Event::Late { invoke, observed, .. } if *invoke == op => {
                found = (Some(Outcome::Info), None, observed.mops.clone(), None);
            }
            Event::Abandon { invoke, recorded, .. } if *invoke == op && found.0.is_none() => {
                found = (Some(Outcome::Info), None, recorded.clone(), None);
            }
            _ => {}
        }
    }
    found
}
fn story(entries: &[Entry], checked: &check::pipeline::Checked, op: u64) -> OpStory {
    let (outcome, completed, mops, value) = record(entries, op);
    let Some(t) = checked.txns.by_op(OpRef(op)) else {
        return OpStory {
            op,
            outcome: None,
            completed,
            era: 0,
            mops,
            value,
            windows: vec![],
            attest: vec![],
        };
    };
    let windows = checked
        .survival
        .windows
        .iter()
        .map(|j| {
            let open = j.window.window.open;
            let fate = if op > open {
                Fate::NotCrossed
            } else {
                match &j.window.survivors {
                    Survivors::Acknowledged => Fate::ByAcknowledgement,
                    Survivors::Listed { survived, .. } if survived.contains(&t) => Fate::Survived,
                    Survivors::Listed { unknown, .. } if unknown.contains(&t) => Fate::Unknown,
                    Survivors::Listed { .. } => Fate::Lost,
                }
            };
            (open, fate)
        })
        .collect();
    let attest = checked
        .survival
        .attest
        .iter()
        .filter_map(|(&era, a)| a.get(&t).map(|x| (era, x.clone())))
        .collect();
    OpStory { op, outcome, completed, era: checked.txns.get(t).era, mops, value, windows, attest }
}
#[must_use]
pub fn firings(stderr: &str) -> std::collections::BTreeMap<String, u64> {
    let mut out = std::collections::BTreeMap::new();
    for line in stderr.lines() {
        let Some(rest) = line.strip_prefix(wire::BUGGIFY_FIRED) else { continue };
        let mut words = rest.split_whitespace();
        let (Some(name), Some(n)) =
            (words.next(), words.next().and_then(|n| n.parse::<u64>().ok()))
        else {
            continue;
        };
        let e = out.entry(name.to_string()).or_insert(0);
        *e = (*e).max(n);
    }
    out
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Firings {
    pub total: u64,
    pub processes: usize,
}
pub fn defect_firings(
    dir: &std::path::Path,
) -> Result<(std::collections::BTreeMap<String, Firings>, usize), String> {
    let mut out: std::collections::BTreeMap<String, Firings> = std::collections::BTreeMap::new();
    let mut processes = 0;
    let nodes = dir.join("nodes");
    let mut logs: Vec<std::path::PathBuf> = Vec::new();
    let mut seats: Vec<std::path::PathBuf> = std::fs::read_dir(&nodes)
        .map_err(|e| format!("{}: {e}", nodes.display()))?
        .map(|n| n.map(|n| n.path()).map_err(|e| e.to_string()))
        .collect::<Result<_, _>>()?;
    seats.extend(
        std::fs::read_dir(dir.join("clients")).into_iter().flatten().flatten().map(|c| c.path()),
    );
    for seat in seats {
        for inc in std::fs::read_dir(seat.join("incarnations")).into_iter().flatten().flatten() {
            for name in ["stderr", "log"] {
                let log = inc.path().join(name);
                if log.is_file() {
                    logs.push(log);
                }
            }
        }
    }
    logs.sort();
    for log in logs {
        processes += 1;
        let text = std::fs::read_to_string(&log).map_err(|e| format!("{}: {e}", log.display()))?;
        for (name, n) in firings(&text) {
            let f = out.entry(name).or_default();
            f.total += n;
            f.processes += 1;
        }
    }
    Ok((out, processes))
}
pub fn ballast_alone(dir: &std::path::Path) -> Result<Vec<check::verdict::Finding>, String> {
    let manifest = crate::Manifest::read(dir)?;
    let inputs = crate::inputs(&manifest)?;
    let entries =
        history::file::read_path(dir.join("history.wh")).map_err(|e| e.to_string())?.entries;
    let contract = &inputs.lifecycle.contract;
    let damage = check::damage::Active::from_history(&entries, contract);
    Ok(check::ballast::check(&entries, contract, &damage, inputs.embedded))
}
#[must_use]
pub fn touches(m: &history::Mop, key: &history::Key) -> bool {
    match m {
        history::Mop::Scan { .. } => m.covers(key),
        history::Mop::DeleteRange { range } | history::Mop::Count { range, .. } => {
            range.contains(key)
        }
        m => m.key() == Some(key),
    }
}
