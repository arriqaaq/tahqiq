use super::{Inner, Intent, Step};
use generators::{Ctx, Event, Gen, Next, Op};
use random::Choices;
use std::sync::Arc;
#[derive(Debug, Clone)]
pub(crate) struct InternalGen {
    inner: Arc<Inner>,
}
impl InternalGen {
    pub(crate) fn new(inner: Arc<Inner>) -> InternalGen {
        InternalGen { inner }
    }
    fn key(&self, rng: &mut Choices) -> u64 {
        rng.range(0, u64::from(self.inner.settings.keys) - 1)
    }
    fn range(&self, rng: &mut Choices) -> (u64, u64) {
        let s = &self.inner.settings;
        let lo = self.key(rng);
        (lo, (lo + rng.range(1, u64::from(s.span))).min(u64::from(s.keys)))
    }
    fn step(&self, rng: &mut Choices, open: usize) -> Step {
        let s = &self.inner.settings;
        let mut w = s.weights.all();
        if !self.inner.savepoints {
            w[5..].fill(0.0);
        } else if open == 0 {
            w[6] = 0.0;
            w[7] = 0.0;
        }
        let total: f64 = w.iter().sum();
        let mut u = rng.unit() * total;
        let mut which = w.iter().rposition(|&x| x > 0.0).unwrap_or(0);
        for (i, x) in w.iter().enumerate() {
            if u < *x {
                which = i;
                break;
            }
            u -= x;
        }
        match which {
            0 => Step::Get { key: self.key(rng) },
            1 => {
                let [lo, hi] = s.pad_bytes;
                let pad = u32::try_from(rng.range(u64::from(lo), u64::from(hi))).unwrap_or(hi);
                Step::Put { key: self.key(rng), pad }
            }
            2 => Step::Delete { key: self.key(rng) },
            3 => {
                let (lo, hi) = self.range(rng);
                Step::DeleteRange { lo, hi }
            }
            4 => {
                let (lo, hi) = self.range(rng);
                Step::Scan { lo, hi }
            }
            5 => Step::Savepoint,
            6 => Step::RollbackTo,
            _ => Step::Release,
        }
    }
    fn transaction(&self, rng: &mut Choices) -> Intent {
        let [lo, hi] = self.inner.settings.steps;
        let n = rng.range(u64::from(lo), u64::from(hi));
        let mut open = 0usize;
        let mut steps = Vec::new();
        for _ in 0..n {
            let s = self.step(rng, open);
            match s {
                Step::Savepoint => open += 1,
                Step::Release => open -= 1,
                _ => {}
            }
            steps.push(s);
        }
        Intent { steps }
    }
}
impl Gen for InternalGen {
    type Call = Intent;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let Some(worker) = ctx.some_free(rng) else { return Next::Pending(self.clone()) };
        let intent = self.transaction(rng);
        Next::Op(Op::call(ctx.time(), worker, intent), self.clone())
    }
    fn update(self, _: &Ctx, _: &Event<Intent>) -> Option<Self> {
        Some(self)
    }
}
