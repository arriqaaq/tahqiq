use super::{Call, Inner, Intent, Prior, Shape, Step};
use generators::{Body, Ctx, Event, Gen, Next, Op, Outcome};
use random::Choices;
use std::collections::BTreeMap;
use std::sync::Arc;
use types::{ProcessId, WorkerId};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Plan {
    key: u64,
    kind: Kind,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Put { pad: u32 },
    Cas { pad: u32 },
    Delete,
}
impl Plan {
    fn call(self, prior: Prior) -> Call {
        match self.kind {
            Kind::Put { pad } => Call::Put { key: self.key, prior, pad },
            Kind::Cas { pad } => Call::Cas { key: self.key, prior, pad },
            Kind::Delete => Call::Delete { key: self.key },
        }
    }
}
enum Draw {
    Read,
    Blind,
    Delete,
    Write,
}
#[derive(Debug, Clone)]
pub(crate) struct RegisterGen {
    inner: Arc<Inner>,
    planned: BTreeMap<WorkerId, Plan>,
    ready: BTreeMap<WorkerId, (ProcessId, Call)>,
}
impl RegisterGen {
    pub(crate) fn new(inner: Arc<Inner>) -> RegisterGen {
        RegisterGen { inner, planned: BTreeMap::new(), ready: BTreeMap::new() }
    }
    fn key(&self, rng: &mut Choices) -> u64 {
        rng.range(0, u64::from(self.inner.settings.keys) - 1)
    }
    fn pad(&self, rng: &mut Choices) -> u32 {
        let [lo, hi] = self.inner.settings.pad_bytes;
        u32::try_from(rng.range(u64::from(lo), u64::from(hi))).unwrap_or(hi)
    }
    fn draw(&self, rng: &mut Choices) -> Draw {
        let s = &self.inner.settings;
        if !rng.chance(s.writes) {
            return Draw::Read;
        }
        let u = rng.unit();
        if u < s.blind {
            Draw::Blind
        } else if u < s.blind + s.deletes {
            Draw::Delete
        } else {
            Draw::Write
        }
    }
    fn transaction(&self, rng: &mut Choices) -> Intent {
        let [lo, hi] = self.inner.settings.ops;
        let n = rng.range(u64::from(lo), u64::from(hi));
        let steps = (0..n)
            .map(|_| {
                let key = self.key(rng);
                match self.draw(rng) {
                    Draw::Read => Step::Read { key },
                    Draw::Blind => Step::BlindWrite { key, pad: self.pad(rng) },
                    Draw::Delete => Step::Delete { key },
                    Draw::Write => Step::Write { key, pad: self.pad(rng) },
                }
            })
            .collect();
        Intent::Txn { steps }
    }
    fn call(&mut self, worker: WorkerId, rng: &mut Choices) -> Call {
        let key = self.key(rng);
        let kind = match self.draw(rng) {
            Draw::Read => return Call::Get { key, saw: None },
            Draw::Blind => {
                return Call::BlindPut { key, pad: self.pad(rng) };
            }
            Draw::Delete => Kind::Delete,
            Draw::Write if rng.chance(self.inner.cas) => Kind::Cas { pad: self.pad(rng) },
            Draw::Write => Kind::Put { pad: self.pad(rng) },
        };
        self.planned.insert(worker, Plan { key, kind });
        Call::Get { key, saw: None }
    }
}
impl Gen for RegisterGen {
    type Call = Intent;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let mut next = self.clone();
        if self.inner.shape == Shape::Autocommit {
            let due =
                self.ready.iter().find(|(w, (p, _))| ctx.is_free(**w) && ctx.process(**w) == *p);
            if let Some((&worker, (_, call))) = due {
                next.ready.remove(&worker);
                let intent = Intent::Call { call: call.clone() };
                return Next::Op(Op::call(ctx.time(), worker, intent), next);
            }
        }
        let Some(worker) = ctx.some_free(rng) else { return Next::Pending(self.clone()) };
        let intent = match self.inner.shape {
            Shape::Transactions => self.transaction(rng),
            Shape::Autocommit => {
                next.ready.remove(&worker);
                Intent::Call { call: next.call(worker, rng) }
            }
        };
        Next::Op(Op::call(ctx.time(), worker, intent), next)
    }
    fn update(mut self, _: &Ctx, event: &Event<Intent>) -> Option<Self> {
        if let Event::Completed { worker, process, outcome, body, .. } = event
            && let Some(plan) = self.planned.remove(worker)
            && *outcome == Outcome::Ok
            && let Body::Call(Intent::Call { call: Call::Get { key, saw: Some(prior) } }) = body
            && *key == plan.key
        {
            self.ready.insert(*worker, (*process, plan.call(prior.clone())));
        }
        Some(self)
    }
}
