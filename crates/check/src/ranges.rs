use crate::verdict::Finding;
use history::{Entry, Event, Key, KeyRange, Mop, Outcome, VersionRef};
use std::collections::{BTreeMap, BTreeSet};
use types::{ClassFamily, Fingerprint};
type Id = Option<(types::TxnId, u32)>;
fn id(v: Option<&VersionRef>) -> Id {
    v.map(|v| (v.writer, v.seq))
}
fn finding(clause: &str, class: &str, at: u64, detail: String) -> Finding {
    Finding::invalid(Fingerprint::new("ranges", clause, class, ClassFamily::Direct), at, detail)
}
fn show(k: &Key) -> String {
    String::from_utf8_lossy(&k.0).into_owned()
}
fn within<'u>(universe: &'u BTreeSet<Key>, range: &KeyRange) -> Vec<&'u Key> {
    universe.iter().filter(|k| range.contains(k)).collect()
}
fn shape(
    at: u64,
    range: &KeyRange,
    limit: Option<u32>,
    reverse: bool,
    rows: &[(Key, VersionRef)],
    out: &mut Vec<Finding>,
) {
    if let Some((k, _)) = rows.iter().find(|(k, _)| !range.contains(k)) {
        out.push(finding(
            "scan",
            "scan-out-of-range",
            at,
            format!("the scan of {at} returned {}, outside its range", show(k)),
        ));
    }
    let mut seen = BTreeSet::new();
    if let Some((k, _)) = rows.iter().find(|(k, _)| !seen.insert(k)) {
        out.push(finding(
            "scan",
            "scan-repeated",
            at,
            format!("the scan of {at} returned {} twice", show(k)),
        ));
    } else if let Some(w) =
        rows.windows(2).find(|w| if reverse { w[0].0 < w[1].0 } else { w[0].0 > w[1].0 })
    {
        out.push(finding(
            "scan",
            "scan-misordered",
            at,
            format!(
                "the {} scan of {at} returned {} before {}",
                if reverse { "reverse" } else { "forward" },
                show(&w[0].0),
                show(&w[1].0)
            ),
        ));
    }
    let distinct = rows.iter().map(|(k, _)| k).collect::<BTreeSet<_>>().len();
    if let Some(l) = limit
        && distinct > l as usize
    {
        out.push(finding(
            "scan",
            "scan-over-limit",
            at,
            format!("the scan of {at} returned {distinct} keys, over its limit of {l}"),
        ));
    }
}
#[must_use]
pub fn check(
    entries: &[Entry],
    snapshot: bool,
    clause: &str,
    survived: &BTreeSet<u64>,
) -> Vec<Finding> {
    let mut records: Vec<(u64, Outcome, &[Mop])> = Vec::new();
    for e in entries {
        if let Event::Complete { invoke, completion, observed } = &e.event {
            records.push((*invoke, completion.outcome, &observed.mops));
        }
    }
    let universe: BTreeSet<Key> = records
        .iter()
        .flat_map(|(_, _, m)| m.iter())
        .flat_map(|m| match m {
            Mop::Scan { rows, .. } => rows.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
            m => m.key().cloned().into_iter().collect(),
        })
        .collect();
    let read_by_others: BTreeSet<(types::TxnId, u64)> = records
        .iter()
        .filter(|(_, o, _)| *o != Outcome::Fail)
        .flat_map(|&(at, _, mops)| {
            mops.iter().flat_map(move |m| {
                let versions: Vec<&VersionRef> = match m {
                    Mop::Read { version, elements, .. } => version.iter().chain(elements).collect(),
                    Mop::Scan { rows, .. } => rows.iter().map(|(_, v)| v).collect(),
                    _ => Vec::new(),
                };
                versions.into_iter().map(move |v| (v.writer, at))
            })
        })
        .collect();
    let writer = |mops: &[Mop]| {
        mops.iter().find_map(|m| match m {
            Mop::Write { version, .. } | Mop::Cas { version, applied: true, .. } => {
                Some(version.writer)
            }
            _ => None,
        })
    };
    let committed = |at: u64, outcome: Outcome, mops: &[Mop]| match outcome {
        Outcome::Ok => true,
        Outcome::Fail => false,
        Outcome::Info => {
            survived.contains(&at)
                || writer(mops).is_some_and(|w| {
                    read_by_others.range((w, 0)..=(w, u64::MAX)).any(|&(_, by)| by != at)
                })
        }
    };
    let mut out = Vec::new();
    for &(at, outcome, mops) in &records {
        for m in mops {
            if let Mop::Scan { range, limit, reverse, rows } = m {
                shape(at, range, *limit, *reverse, rows, &mut out);
            }
        }
        if committed(at, outcome, mops) {
            transaction(at, mops, &universe, snapshot, clause, &mut out);
        }
    }
    out.sort_by_key(|f| f.at);
    out
}
fn transaction(
    at: u64,
    mops: &[Mop],
    universe: &BTreeSet<Key>,
    snapshot: bool,
    clause: &str,
    out: &mut Vec<Finding>,
) {
    let mut known: BTreeMap<&Key, Id> = BTreeMap::new();
    let mut removed: BTreeSet<&Key> = BTreeSet::new();
    let mut inconsistent = false;
    let mut incomplete = false;
    let mut miscounted = false;
    let differs =
        |k: &Key, got: Id, known: &BTreeMap<&Key, Id>| known.get(k).is_some_and(|&had| had != got);
    for (i, m) in mops.iter().enumerate() {
        match m {
            Mop::Read { key, version, .. } => {
                if removed.contains(key) && version.is_some() && !incomplete {
                    incomplete = true;
                    out.push(finding(
                        "scan",
                        "range-delete-incomplete",
                        at,
                        format!("{at} read {} after its range delete removed it", show(key)),
                    ));
                }
                if snapshot
                    && !inconsistent
                    && differs(key, id(version.as_ref()), &known)
                    && scanned(mops, i, key)
                {
                    inconsistent = true;
                    out.push(finding(
                        clause,
                        "scan-inconsistent",
                        at,
                        format!("{at} read {} other than its scan before showed", show(key)),
                    ));
                }
                known.insert(key, id(version.as_ref()));
            }
            Mop::Scan { rows, .. } => {
                let got: BTreeMap<&Key, Id> = rows.iter().map(|(k, v)| (k, id(Some(v)))).collect();
                for k in universe.iter().filter(|k| m.covers(k)) {
                    let v = got.get(k).copied().unwrap_or(None);
                    if removed.contains(k) && v.is_some() && !incomplete {
                        incomplete = true;
                        out.push(finding(
                            "scan",
                            "range-delete-incomplete",
                            at,
                            format!(
                                "the scan of {at} returned {} after its range delete removed it",
                                show(k)
                            ),
                        ));
                    }
                    if snapshot && !inconsistent && differs(k, v, &known) {
                        inconsistent = true;
                        out.push(finding(
                            clause,
                            "scan-inconsistent",
                            at,
                            format!(
                                "the scan of {at} showed {} other than {at} read or wrote before",
                                show(k)
                            ),
                        ));
                    }
                    known.insert(k, v);
                }
            }
            Mop::Count { range, count } => {
                let keys = within(universe, range);
                if snapshot && !miscounted && keys.iter().all(|k| known.contains_key(*k)) {
                    let present = keys.iter().filter(|k| known[**k].is_some()).count() as u64;
                    if present != *count {
                        miscounted = true;
                        out.push(finding(
                            clause,
                            "count-mismatch",
                            at,
                            format!("{at} counted {count} keys where it holds {present} present"),
                        ));
                    }
                }
            }
            Mop::Write { key, version } | Mop::Cas { key, version, applied: true, .. } => {
                removed.remove(key);
                known.insert(key, id(Some(version)));
            }
            Mop::Cas { key, .. } => {
                known.remove(key);
            }
            Mop::Delete { key } => {
                known.insert(key, None);
            }
            Mop::DeleteRange { range } => {
                for k in within(universe, range) {
                    removed.insert(k);
                    known.insert(k, None);
                }
            }
            Mop::Stamp { .. } => {}
        }
    }
}
fn scanned(mops: &[Mop], i: usize, key: &Key) -> bool {
    mops[..i].iter().any(|m| m.covers(key))
}
