use crate::verdict::Finding;
use history::{Entry, Event, Mop, Outcome};
use std::collections::BTreeMap;
use types::{ClassFamily, Fingerprint, ProcessId, TimestampOrder};
pub const REGRESSED: &str = "timestamp-regressed";
struct Stamped {
    invoke: u64,
    process: ProcessId,
    returned: Option<u64>,
    stamps: Vec<u64>,
}
fn clause(order: TimestampOrder) -> &'static str {
    match order {
        TimestampOrder::None => "none",
        TimestampOrder::PerSession => "per-session",
        TimestampOrder::Strict => "strict",
    }
}
fn finding(order: TimestampOrder, at: u64, detail: String) -> Finding {
    Finding::invalid(
        Fingerprint::new("timestamps", clause(order), REGRESSED, ClassFamily::Direct),
        at,
        detail,
    )
}
fn low(t: &Stamped) -> u64 {
    t.stamps.iter().copied().min().unwrap_or(0)
}
fn high(t: &Stamped) -> u64 {
    t.stamps.iter().copied().max().unwrap_or(0)
}
#[must_use]
pub fn check(entries: &[Entry], order: TimestampOrder) -> Vec<Finding> {
    if order == TimestampOrder::None {
        return Vec::new();
    }
    let mut txns: BTreeMap<u64, Stamped> = BTreeMap::new();
    for e in entries {
        match &e.event {
            Event::Invoke { process, .. } => {
                txns.insert(
                    e.index,
                    Stamped {
                        invoke: e.index,
                        process: *process,
                        returned: None,
                        stamps: Vec::new(),
                    },
                );
            }
            Event::Complete { invoke, completion, observed } => {
                if let Some(t) = txns.get_mut(invoke) {
                    t.stamps =
                        observed
                            .mops
                            .iter()
                            .filter_map(|m| {
                                if let Mop::Stamp { value } = m { Some(*value) } else { None }
                            })
                            .collect();
                    if completion.outcome == Outcome::Ok {
                        t.returned = Some(e.index);
                    }
                }
            }
            Event::Abandon { invoke, recorded, .. } => {
                if let Some(t) = txns.get_mut(invoke) {
                    t.stamps =
                        recorded
                            .iter()
                            .filter_map(|m| {
                                if let Mop::Stamp { value } = m { Some(*value) } else { None }
                            })
                            .collect();
                }
            }
            _ => {}
        }
    }
    let stamped: Vec<&Stamped> = txns.values().filter(|t| !t.stamps.is_empty()).collect();
    let mut out = Vec::new();
    for t in &stamped {
        if let Some(w) = t.stamps.windows(2).find(|w| w[1] <= w[0]) {
            out.push(finding(
                order,
                t.invoke,
                format!("the transaction invoked at {} took {} after {}", t.invoke, w[1], w[0]),
            ));
        }
    }
    match order {
        TimestampOrder::None => {}
        TimestampOrder::PerSession => {
            let mut last: BTreeMap<ProcessId, (u64, u64)> = BTreeMap::new();
            for t in &stamped {
                let (lo, hi) = (low(t), high(t));
                if let Some(&(at, before)) = last.get(&t.process)
                    && lo <= before
                {
                    out.push(finding(
                        order,
                        t.invoke,
                        format!(
                            "process {} took {lo} at {}, after {before} at {at}",
                            t.process.0, t.invoke
                        ),
                    ));
                }
                last.insert(t.process, (t.invoke, hi));
            }
        }
        TimestampOrder::Strict => {
            let mut returns: Vec<(u64, u64, u64)> =
                stamped.iter().filter_map(|t| t.returned.map(|r| (r, high(t), t.invoke))).collect();
            returns.sort_unstable();
            let mut next = 0;
            let mut highest: Option<(u64, u64)> = None;
            for t in &stamped {
                while next < returns.len() && returns[next].0 < t.invoke {
                    let (_, stamp, at) = returns[next];
                    if highest.is_none_or(|(h, _)| stamp > h) {
                        highest = Some((stamp, at));
                    }
                    next += 1;
                }
                if let Some((h, at)) = highest
                    && low(t) <= h
                {
                    out.push(finding(
                        order,
                        t.invoke,
                        format!(
                            "the transaction invoked at {} took {}, not above {h}, taken by the \
                             transaction invoked at {at}, which returned before",
                            t.invoke,
                            low(t)
                        ),
                    ));
                }
            }
        }
    }
    out.sort_by_key(|f| f.at);
    out
}
