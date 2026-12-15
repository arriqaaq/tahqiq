use super::{Inner, Intent, Step, Via};
use generators::{Ctx, Event, Gen, Next, Op};
use random::Choices;
use std::sync::Arc;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Slot {
    key: u64,
    appends: u32,
}
#[derive(Debug, Clone)]
pub(crate) struct ListAppendGen {
    inner: Arc<Inner>,
    slots: Vec<Slot>,
    next_key: u64,
    retired: Vec<u64>,
}
impl ListAppendGen {
    pub(crate) fn new(inner: Arc<Inner>) -> ListAppendGen {
        let n = u64::from(inner.settings.keys);
        let slots = (0..n).map(|key| Slot { key, appends: 0 }).collect();
        ListAppendGen { inner, slots, next_key: n, retired: Vec::new() }
    }
    pub(crate) fn resumed(inner: Arc<Inner>, made: &[Intent]) -> Option<ListAppendGen> {
        let mut g = ListAppendGen::new(inner);
        for intent in made {
            g.absorb(intent)?;
        }
        Some(g)
    }
    fn absorb(&mut self, intent: &Intent) -> Option<()> {
        if !self.retired.is_empty() {
            return match intent.steps.as_slice() {
                [Step::Delete { key }] if *key == self.retired[0] => {
                    self.retired.remove(0);
                    Some(())
                }
                _ => None,
            };
        }
        for step in &intent.steps {
            match *step {
                Step::Append { key, .. } => {
                    let i = self.slots.iter().position(|s| s.key == key)?;
                    self.slots[i].appends += 1;
                    if self.slots[i].appends >= self.inner.settings.appends_per_key {
                        if self.inner.settings.delete_retired {
                            self.retired.push(key);
                        }
                        self.slots[i] = Slot { key: self.next_key, appends: 0 };
                        self.next_key += 1;
                    }
                }
                Step::Read { key, .. }
                | Step::JunkPut { key, .. }
                | Step::JunkDelete { key }
                | Step::JunkScan { key } => {
                    self.slots.iter().position(|s| s.key == key)?;
                }
                Step::Delete { .. } | Step::ScanAll => return None,
            }
        }
        Some(())
    }
    fn via(&self, rng: &mut Choices) -> Via {
        let s = &self.inner.settings;
        let paths = self.inner.paths;
        if paths.locked && rng.chance(s.locked) {
            Via::Locked
        } else if paths.scan && rng.chance(s.scans) {
            if rng.chance(0.5) { Via::ScanReverse } else { Via::Scan }
        } else {
            Via::Get
        }
    }
    fn draw(&mut self, rng: &mut Choices) -> Intent {
        if !self.retired.is_empty() {
            let key = self.retired.remove(0);
            return Intent { steps: vec![Step::Delete { key }] };
        }
        let s = &self.inner.settings;
        let [lo, hi] = s.ops;
        let n = rng.range(u64::from(lo), u64::from(hi));
        let mut steps = Vec::new();
        for _ in 0..n {
            let junk = s.junk > 0 && self.inner.paths.scan && rng.chance(s.junk_share);
            let write = !junk && rng.chance(s.writes);
            let i = if self.slots.len() == 1 { 0 } else { rng.weighted(&self.inner.weights) };
            let key = self.slots[i].key;
            if junk {
                let u = rng.unit();
                steps.push(if u < 0.5 {
                    let n = u32::try_from(rng.range(0, u64::from(s.junk) - 1)).unwrap_or(0);
                    let [plo, phi] = s.pad_bytes;
                    let pad =
                        u32::try_from(rng.range(u64::from(plo), u64::from(phi))).unwrap_or(phi);
                    Step::JunkPut { key, n, pad }
                } else if u < 0.75 {
                    Step::JunkDelete { key }
                } else {
                    Step::JunkScan { key }
                });
                continue;
            }
            let via = self.via(rng);
            if write {
                let [plo, phi] = self.inner.settings.pad_bytes;
                let pad = rng.range(u64::from(plo), u64::from(phi));
                let pad = u32::try_from(pad).unwrap_or(phi);
                steps.push(Step::Append { key, via, pad });
                self.slots[i].appends += 1;
                if self.slots[i].appends >= self.inner.settings.appends_per_key {
                    if self.inner.settings.delete_retired {
                        self.retired.push(self.slots[i].key);
                    }
                    self.slots[i] = Slot { key: self.next_key, appends: 0 };
                    self.next_key += 1;
                }
            } else {
                steps.push(Step::Read { key, via });
            }
        }
        Intent { steps }
    }
}
impl Gen for ListAppendGen {
    type Call = Intent;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let Some(worker) = ctx.some_free(rng) else { return Next::Pending(self.clone()) };
        let mut next = self.clone();
        let intent = next.draw(rng);
        Next::Op(Op::call(ctx.time(), worker, intent), next)
    }
    fn update(self, _: &Ctx, _: &Event<Intent>) -> Option<Self> {
        Some(self)
    }
}
