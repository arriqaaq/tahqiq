use crate::damage::Active;
use crate::lattice;
use crate::survival::clause_name;
use crate::survival::windows::{RawWindow, members, windows};
use crate::verdict::Finding;
use history::{Entry, Event, Outcome};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use types::{ClassFamily, Contract, Fingerprint, Survival};
pub const STREAM: &str = "ballast";
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Put {
    pub entry: u64,
    pub version: u64,
    pub bytes: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "found", rename_all = "kebab-case")]
pub enum Found {
    Absent,
    Version { version: u64 },
    Damaged { why: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "record", rename_all = "kebab-case")]
pub enum Record {
    Write { worker: u32, mode: Option<String>, entries: Vec<Put> },
    Read { worker: u32, mode: Option<String>, entry: u64 },
    Done { op: u64, outcome: Outcome, found: Option<Found> },
}
pub fn records(entries: &[Entry]) -> impl Iterator<Item = (u64, Record)> + '_ {
    entries.iter().filter_map(|e| match &e.event {
        Event::Decision { stream, value: history::DecisionValue::Data(p) }
            if stream.0 == STREAM =>
        {
            p.decode::<Record>().ok().map(|r| (e.index, r))
        }
        _ => None,
    })
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Fact {
    entry: u64,
    version: u64,
    window: u64,
}
enum Judged {
    InWindow(Fact),
    Lost(Fact),
    Other,
}
struct Reading {
    entry: u64,
    mode: Option<String>,
    floor: Option<(u64, u64)>,
}
#[must_use]
pub fn check(
    entries: &[Entry],
    contract: &Contract,
    damage: &Active,
    embedded: bool,
) -> Vec<Finding> {
    let ws = windows(entries, damage);
    let n = members(entries);
    let seats = crate::survival::windows::Seats::of(entries);
    let keeps = |w: &RawWindow| -> Option<String> {
        if w.wiped.is_some() {
            return None;
        }
        let classes = w.classes();
        let clause = contract.combined(&classes, seats.count(&w.nodes()), n)?;
        (clause.level == Survival::Synced).then(|| clause_name(&clause))
    };
    let mut out = Vec::new();
    let mut writes: BTreeMap<u64, (Vec<Put>, Option<Outcome>)> = BTreeMap::new();
    let mut version_of: BTreeMap<(u64, u64), u64> = BTreeMap::new();
    let mut reads: BTreeMap<u64, Reading> = BTreeMap::new();
    let mut floor: BTreeMap<u64, (u64, u64)> = BTreeMap::new();
    let mut next_window = 0;
    let mut facts: Vec<Judged> = Vec::new();
    let mut seen: Vec<(u64, u64, u64)> = Vec::new();
    for (at, r) in records(entries) {
        while let Some(w) = ws.get(next_window).filter(|w| w.open <= at) {
            if keeps(w).is_none() {
                floor.retain(|_, (_, acked)| *acked > w.open);
            }
            next_window += 1;
        }
        match r {
            Record::Write { entries: puts, .. } => {
                for p in &puts {
                    version_of.insert((p.entry, p.version), at);
                }
                writes.insert(at, (puts, None));
            }
            Record::Read { entry, mode, .. } => {
                reads.insert(at, Reading { entry, mode, floor: floor.get(&entry).copied() });
            }
            Record::Done { op, outcome, found } => {
                if let Some((puts, end)) = writes.get_mut(&op) {
                    *end = Some(outcome);
                    if outcome == Outcome::Ok {
                        for p in puts.iter() {
                            let f = floor.entry(p.entry).or_insert((p.version, at));
                            if p.version >= f.0 {
                                *f = (p.version, at);
                            }
                        }
                    }
                } else if let Some(read) = reads.remove(&op)
                    && outcome == Outcome::Ok
                    && let Some(found) = found
                {
                    if let Found::Version { version } = found {
                        seen.push((op, read.entry, version));
                    }
                    let judged = Judging {
                        contract,
                        embedded,
                        ws: &ws,
                        writes: &writes,
                        version_of: &version_of,
                    };
                    if let Some((f, fact)) = judged.read(op, at, &read, &found, &keeps) {
                        out.push(f);
                        facts.push(fact);
                    }
                }
            }
        }
    }
    confirm_losses(&mut out, &facts, &seen, &ws, &version_of);
    damage.attribute(out)
}
fn confirm_losses(
    out: &mut [Finding],
    facts: &[Judged],
    seen: &[(u64, u64, u64)],
    ws: &[RawWindow],
    version_of: &BTreeMap<(u64, u64), u64>,
) {
    let lost: BTreeMap<Fact, usize> = facts
        .iter()
        .enumerate()
        .filter_map(|(i, f)| match f {
            Judged::Lost(fact) => Some((*fact, i)),
            _ => None,
        })
        .fold(BTreeMap::new(), |mut m, (f, i)| {
            m.entry(f).or_insert(i);
            m
        });
    for (i, f) in facts.iter().enumerate() {
        let Judged::InWindow(fact) = f else { continue };
        let Some(&by) = lost.get(fact) else { continue };
        let Some(w) = ws.iter().find(|w| w.open == fact.window) else { continue };
        let survived = seen.iter().any(|&(op, entry, v)| {
            op > w.recovery
                && entry == fact.entry
                && v >= fact.version
                && version_of.get(&(entry, v)).is_some_and(|&written| written < w.open)
        });
        if survived {
            continue;
        }
        let confirmed = out[by].clone();
        let finding = &mut out[i];
        finding.fingerprint = confirmed.fingerprint;
        finding.detail = format!(
            "{}; confirmed lost across it at {} ({})",
            finding.detail, confirmed.at, confirmed.detail
        );
    }
}
struct Judging<'a> {
    contract: &'a Contract,
    embedded: bool,
    ws: &'a [RawWindow],
    writes: &'a BTreeMap<u64, (Vec<Put>, Option<Outcome>)>,
    version_of: &'a BTreeMap<(u64, u64), u64>,
}
impl Judging<'_> {
    fn read(
        &self,
        op: u64,
        at: u64,
        read: &Reading,
        found: &Found,
        keeps: &dyn Fn(&RawWindow) -> Option<String>,
    ) -> Option<(Finding, Judged)> {
        let other = |f: Finding| Some((f, Judged::Other));
        let n = read.entry;
        let fp =
            |clause: &str, class: &str, family| Fingerprint::new("ballast", clause, class, family);
        let seen = match found {
            Found::Damaged { why } => {
                return other(Finding::invalid(
                    fp("values", "corrupt-value", ClassFamily::Value),
                    at,
                    format!("ballast read {op} of entry {n} found a damaged value: {why}"),
                ));
            }
            Found::Absent => None,
            Found::Version { version } => {
                let Some(w) = self.version_of.get(&(n, *version)) else {
                    return other(Finding::invalid(
                        fp("values", "garbage", ClassFamily::Value),
                        at,
                        format!(
                            "ballast read {op} of entry {n} found version {version}, which no write wrote"
                        ),
                    ));
                };
                if self.writes.get(w).and_then(|x| x.1) == Some(Outcome::Fail) {
                    return other(Finding::invalid(
                        fp("values", "aborted-survived", ClassFamily::Survival),
                        at,
                        format!(
                            "ballast read {op} of entry {n} found version {version}, whose write {w} failed"
                        ),
                    ));
                }
                Some(*version)
            }
        };
        let (fv, acked) = read.floor?;
        if seen >= Some(fv) {
            return None;
        }
        let shown = seen.map_or_else(|| "absent".to_string(), |v| format!("version {v}"));
        let detail = |why: &str| {
            format!(
                "ballast read {op} of entry {n} found it {shown}, below version {fv} acknowledged at {acked}, {why}"
            )
        };
        let between: Vec<&RawWindow> = self
            .ws
            .iter()
            .filter(|w| w.spans.iter().any(|s| s.opens && s.start > acked && s.start < op))
            .collect();
        let mut kept = Vec::new();
        for w in &between {
            kept.push((*w, keeps(w)?));
        }
        let mode = read.mode.as_deref().unwrap_or("autocommit");
        let model = self.contract.model(mode);
        let realtime = model.is_some_and(lattice::realtime);
        let lost = kept.iter().find(|(w, _)| self.embedded || (realtime && w.recovery < op));
        if let Some((w, clause)) = lost {
            let fact = Fact { entry: n, version: fv, window: w.open };
            return Some((
                Finding::invalid(
                    fp(clause, "lost-write", ClassFamily::Survival),
                    at,
                    detail(&format!("across the loss window opened at {}", w.open)),
                ),
                Judged::Lost(fact),
            ));
        }
        let model = model.filter(|_| realtime)?;
        let open =
            kept.iter().find(|(w, _)| !self.embedded && w.recovery >= op).map(|(w, _)| w.open);
        let (why, judged) = match open {
            None if kept.is_empty() => ("with no fault between", Judged::Other),
            None => ("while a loss window was still open", Judged::Other),
            Some(window) => (
                "while a loss window was still open",
                Judged::InWindow(Fact { entry: n, version: fv, window }),
            ),
        };
        Some((
            Finding::invalid(
                fp(lattice::name(model), "stale-read", ClassFamily::Direct),
                at,
                detail(why),
            ),
            judged,
        ))
    }
}
