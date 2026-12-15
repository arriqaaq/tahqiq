use super::{Intent, Reads};
use history::{Entry, Event, Key, Mop, Outcome};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rules {
    pub snapshot: bool,
    pub no_write_skew: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub class: &'static str,
    pub at: u64,
    pub detail: String,
}
struct Opening {
    total: i64,
    pairs: Vec<[u64; 2]>,
    vault: u64,
    prefix: Vec<u8>,
}
fn decode<T: serde::de::DeserializeOwned>(b: &[u8]) -> Option<T> {
    ciborium::from_reader(b).ok()
}
#[must_use]
pub fn check(entries: &[Entry], rules: Rules) -> Vec<Violation> {
    if !rules.snapshot {
        return Vec::new();
    }
    let mut intents: BTreeMap<u64, Intent> = BTreeMap::new();
    for e in entries {
        if let Event::Invoke { intent, .. } = &e.event
            && let Some(i) = decode::<Intent>(&intent.0)
        {
            intents.insert(e.index, i);
        }
    }
    let Some(opening) = intents.values().find_map(|i| match i {
        Intent::Setup { accounts, pairs, vault, prefix } => Some(Opening {
            total: accounts.iter().flat_map(|o| o.subs.iter()).sum(),
            pairs: pairs.clone(),
            vault: *vault,
            prefix: prefix.as_bytes().to_vec(),
        }),
        _ => None,
    }) else {
        return Vec::new();
    };
    let paired: BTreeSet<u64> = opening.pairs.iter().flatten().copied().collect();
    let mut out = Vec::new();
    for e in entries {
        let Event::Complete { invoke, completion, observed } = &e.event else { continue };
        if completion.outcome != Outcome::Ok
            || !matches!(intents.get(invoke), Some(Intent::Snapshot))
        {
            continue;
        }
        let Some(reads) = decode::<Reads>(&completion.value.0) else { continue };
        let mut balances: BTreeMap<u64, i64> = BTreeMap::new();
        for r in &reads.rows {
            *balances.entry(r.account).or_default() += r.amount;
        }
        let total: i64 = balances.values().sum();
        if !reads.rows.is_empty() && total != opening.total {
            let why = explain(entries, &opening, *invoke, e.index, &observed.mops);
            out.push(Violation {
                class: "wrong-total",
                at: e.index,
                detail: format!(
                    "the snapshot invoked at {invoke} sums to {total}, not the {} opened{why}",
                    opening.total
                ),
            });
        }
        for (&a, &b) in &balances {
            if b < 0 && !paired.contains(&a) && a != opening.vault {
                out.push(Violation {
                    class: "negative-balance",
                    at: e.index,
                    detail: format!("the snapshot invoked at {invoke} holds account {a} at {b}"),
                });
            }
        }
        if rules.no_write_skew {
            for [x, y] in &opening.pairs {
                let sum = balances.get(x).unwrap_or(&0) + balances.get(y).unwrap_or(&0);
                if sum < 0 {
                    out.push(Violation {
                        class: "overdraft",
                        at: e.index,
                        detail: format!(
                            "the snapshot invoked at {invoke} holds the pair of accounts {x} and \
                             {y} at {sum} between them"
                        ),
                    });
                }
            }
        }
    }
    out
}
fn explain(entries: &[Entry], o: &Opening, invoke: u64, done: u64, mops: &[Mop]) -> String {
    let held: BTreeSet<&Key> = mops
        .iter()
        .flat_map(|m| match m {
            Mop::Scan { rows, .. } => rows.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            _ => Vec::new(),
        })
        .collect();
    let mut wrote: BTreeMap<&Key, (u64, u64)> = BTreeMap::new();
    let mut deleted: BTreeMap<&Key, Vec<(u64, u64)>> = BTreeMap::new();
    for e in entries {
        let Event::Complete { invoke: i, completion, observed } = &e.event else { continue };
        if completion.outcome == Outcome::Fail {
            continue;
        }
        let end = if completion.outcome == Outcome::Ok { e.index } else { u64::MAX };
        let mut seen: Vec<&Key> = Vec::new();
        for m in &observed.mops {
            match m {
                Mop::Write { key, .. } => {
                    wrote.insert(key, (*i, end));
                }
                Mop::Scan { rows, .. } => seen.extend(rows.iter().map(|(k, _)| k)),
                Mop::Delete { key } => deleted.entry(key).or_default().push((*i, end)),
                Mop::DeleteRange { range } => {
                    for k in seen.iter().copied().filter(|k| range.contains(k)) {
                        deleted.entry(k).or_default().push((*i, end));
                    }
                }
                _ => {}
            }
        }
    }
    let name = |k: &Key| {
        String::from_utf8_lossy(k.0.strip_prefix(&o.prefix[..]).unwrap_or(&k.0)).into_owned()
    };
    let mut took: BTreeMap<u64, BTreeSet<&Key>> = BTreeMap::new();
    for (k, d) in &deleted {
        for &(by, _) in d {
            took.entry(by).or_default().insert(*k);
        }
    }
    let writers: Vec<(&Key, u64)> =
        held.iter().filter_map(|k| wrote.get(k).map(|&(by, _)| (*k, by))).collect();
    let mut twice: Vec<String> = Vec::new();
    let mut pairs: BTreeSet<(u64, u64)> = BTreeSet::new();
    for (x, (kx, bx)) in writers.iter().enumerate() {
        for (ky, by) in &writers[x + 1..] {
            if bx == by || !pairs.insert((*bx.min(by), *bx.max(by))) {
                continue;
            }
            let (Some(a), Some(b)) = (took.get(bx), took.get(by)) else { continue };
            if let Some(z) = a.intersection(b).next() {
                twice.push(format!(
                    "{} (by {bx}) and {} (by {by}), both made from {}",
                    name(kx),
                    name(ky),
                    name(z)
                ));
            }
        }
    }
    let kept: Vec<String> = held
        .iter()
        .filter_map(|k| {
            let by = deleted.get(k)?.iter().find(|&&(_, end)| end < invoke)?;
            Some(format!("{} (deleted by {})", name(k), by.0))
        })
        .take(5)
        .collect();
    let missing: Vec<String> = wrote
        .iter()
        .filter(|(k, (_, end))| *end < invoke && !held.contains(*k))
        .filter(|(k, _)| deleted.get(*k).is_none_or(|d| d.iter().all(|&(i, _)| i > done)))
        .map(|(k, (by, _))| format!("{} (written by {by})", name(k)))
        .take(5)
        .collect();
    let mut why = String::new();
    if !twice.is_empty() {
        let shown: Vec<String> = twice.into_iter().take(3).collect();
        why.push_str(&format!("; it holds money made twice: {}", shown.join("; ")));
    }
    if !kept.is_empty() {
        why.push_str(&format!(
            "; it holds sub-accounts deleted before it began: {}",
            kept.join(", ")
        ));
    }
    if !missing.is_empty() {
        why.push_str(&format!(
            "; it misses sub-accounts written before it began and deleted by none: {}",
            missing.join(", ")
        ));
    }
    why
}
