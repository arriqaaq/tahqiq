use super::{Inner, Intent, Step};
use generators::{Ctx, Event, Gen, Next, Op};
use random::Choices;
use std::sync::Arc;
#[derive(Debug, Clone)]
pub(crate) struct RangesGen {
    inner: Arc<Inner>,
}
impl RangesGen {
    pub(crate) fn new(inner: Arc<Inner>) -> RangesGen {
        RangesGen { inner }
    }
    fn key(&self, rng: &mut Choices) -> u64 {
        rng.range(0, u64::from(self.inner.settings.keys) - 1)
    }
    fn pad(&self, rng: &mut Choices) -> u32 {
        let [lo, hi] = self.inner.settings.pad_bytes;
        u32::try_from(rng.range(u64::from(lo), u64::from(hi))).unwrap_or(hi)
    }
    fn range(&self, rng: &mut Choices) -> (u64, u64) {
        let s = &self.inner.settings;
        let lo = self.key(rng);
        let width = rng.range(1, u64::from(s.span));
        (lo, (lo + width).min(u64::from(s.keys)))
    }
    fn which(&self, rng: &mut Choices) -> usize {
        let w = self.inner.settings.weights.all();
        let total: f64 = w.iter().sum();
        let mut u = rng.unit() * total;
        for (i, x) in w.iter().enumerate() {
            if u < *x {
                return i;
            }
            u -= x;
        }
        w.iter().rposition(|&x| x > 0.0).unwrap_or(0)
    }
    fn step(&self, rng: &mut Choices) -> Step {
        let s = &self.inner.settings;
        match self.which(rng) {
            0 => Step::Get { key: self.key(rng) },
            1 => Step::Put { key: self.key(rng), pad: self.pad(rng) },
            2 => Step::Insert { key: self.key(rng), pad: self.pad(rng) },
            3 => Step::Delete { key: self.key(rng) },
            4 => {
                let (lo, hi) = self.range(rng);
                Step::DeleteRange { lo, hi }
            }
            5 => {
                let (lo, hi) = self.range(rng);
                let limit =
                    rng.chance(s.limit).then(|| u32::try_from(rng.range(1, hi - lo)).unwrap_or(1));
                Step::Scan { lo, hi, limit, reverse: rng.chance(s.reverse) }
            }
            _ => {
                let (lo, hi) = self.range(rng);
                Step::Count { lo, hi }
            }
        }
    }
    fn transaction(&self, rng: &mut Choices) -> Intent {
        let [lo, hi] = self.inner.settings.ops;
        let n = rng.range(u64::from(lo), u64::from(hi));
        Intent { steps: (0..n).map(|_| self.step(rng)).collect() }
    }
}
impl Gen for RangesGen {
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
