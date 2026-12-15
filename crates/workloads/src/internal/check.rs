use super::{Reads, Traced, Ver};
use history::{Entry, Event};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rules {
    pub snapshot: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub class: &'static str,
    pub at: u64,
    pub detail: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expect {
    Own(Option<Ver>),
    Restored(Option<Ver>),
}
type Held = BTreeMap<u64, Option<Ver>>;
#[derive(Debug, Default)]
struct Replay {
    own: Held,
    restored: Held,
    first: Held,
    saves: Vec<(Held, Held)>,
}
impl Replay {
    fn expect(&self, key: u64) -> Option<Expect> {
        if let Some(&v) = self.restored.get(&key) {
            return Some(Expect::Restored(v));
        }
        self.own.get(&key).map(|&v| Expect::Own(v))
    }
    fn set(&mut self, key: u64, v: Option<Ver>) {
        self.own.insert(key, v);
        self.restored.remove(&key);
    }
    fn rollback(&mut self, snapshot: bool) {
        let Some((own, restored)) = self.saves.last().cloned() else { return };
        let undone: BTreeSet<u64> = self
            .own
            .keys()
            .chain(self.restored.keys())
            .filter(|k| !own.contains_key(k) && !restored.contains_key(k))
            .copied()
            .collect();
        self.restored = restored;
        self.restored.extend(own.iter().map(|(&k, &v)| (k, v)));
        for k in undone {
            if snapshot && let Some(&v) = self.first.get(&k) {
                self.restored.insert(k, v);
            }
        }
        self.own = own;
    }
}
fn show(v: Option<Ver>) -> String {
    v.map_or_else(|| "absent".into(), |v| format!("{}.{}", v.writer, v.seq))
}
#[must_use]
pub fn check(entries: &[Entry], rules: Rules) -> Vec<Violation> {
    let mut out = Vec::new();
    for e in entries {
        let Event::Complete { invoke, completion, .. } = &e.event else { continue };
        let Ok(reads) = ciborium::from_reader::<Reads, _>(&completion.value.0[..]) else {
            continue;
        };
        let mut r = Replay::default();
        let mut found =
            |key: u64, saw: Option<Ver>, how: &str, r: &mut Replay| match r.expect(key) {
                Some(Expect::Own(want)) if want != saw => {
                    out.push(Violation {
                    class: "read-your-writes",
                    at: e.index,
                    detail: format!(
                        "transaction {invoke}'s {how} of key {key} found {}, after its own write \
                         left {}",
                        show(saw), show(want)
                    ),
                });
                }
                Some(Expect::Restored(want)) if want != saw => {
                    out.push(Violation {
                    class: "rollback-not-restored",
                    at: e.index,
                    detail: format!(
                        "transaction {invoke}'s {how} of key {key} found {}, after a rollback to a \
                         savepoint that saw {}",
                        show(saw), show(want)
                    ),
                });
                }
                Some(_) => {}
                None => {
                    r.first.entry(key).or_insert(saw);
                }
            };
        for t in &reads.trace {
            match t {
                Traced::Read { key, saw } => found(*key, *saw, "read", &mut r),
                Traced::Scanned { lo, hi, rows } => {
                    for k in *lo..*hi {
                        let saw = rows.iter().find(|(rk, _)| *rk == k).map(|(_, v)| *v);
                        found(k, saw, "scan", &mut r);
                    }
                }
                Traced::Wrote { key, version } => r.set(*key, Some(*version)),
                Traced::Deleted { key } => r.set(*key, None),
                Traced::DeletedRange { lo, hi } => {
                    for k in *lo..*hi {
                        r.set(k, None);
                    }
                }
                Traced::Savepoint => r.saves.push((r.own.clone(), r.restored.clone())),
                Traced::RolledBack => r.rollback(rules.snapshot),
                Traced::Released => {
                    r.saves.pop();
                }
            }
        }
    }
    out
}
