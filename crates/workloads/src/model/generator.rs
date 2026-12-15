use super::{Inner, Intent, Step};
use generators::{Ctx, Event, Gen, Next, Op};
use random::Choices;
use std::sync::Arc;
use wire::OpKind;
#[derive(Debug, Clone)]
pub(crate) struct ModelGen {
    inner: Arc<Inner>,
}
const NEEDS: [Option<OpKind>; 13] = [
    Some(OpKind::Get),
    Some(OpKind::GetMany),
    Some(OpKind::GetLocked),
    Some(OpKind::Put),
    Some(OpKind::Insert),
    Some(OpKind::Cas),
    Some(OpKind::Delete),
    Some(OpKind::Scan),
    Some(OpKind::Scan),
    Some(OpKind::Count),
    None,
    None,
    None,
];
impl ModelGen {
    pub(crate) fn new(inner: Arc<Inner>) -> ModelGen {
        ModelGen { inner }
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
        (lo, (lo + rng.range(1, u64::from(s.span))).min(u64::from(s.keys)))
    }
    fn step(&self, rng: &mut Choices, open: usize) -> Step {
        let s = &self.inner.settings;
        let mut w = s.weights.all();
        for (x, need) in w.iter_mut().zip(NEEDS) {
            let served = need.map_or(self.inner.savepoints, |k| self.inner.serves(k));
            if !served {
                *x = 0.0;
            }
        }
        if !self.inner.serves(OpKind::DeleteRange) && !self.inner.serves(OpKind::Delete) {
            w[7] = 0.0;
        }
        if open == 0 {
            w[11] = 0.0;
            w[12] = 0.0;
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
                let n = rng.range(1, u64::from(s.span));
                Step::GetMany { keys: (0..n).map(|_| self.key(rng)).collect() }
            }
            2 => Step::GetLocked { key: self.key(rng) },
            3 => Step::Put { key: self.key(rng), pad: self.pad(rng) },
            4 => Step::Insert { key: self.key(rng), pad: self.pad(rng) },
            5 => Step::Cas { key: self.key(rng), pad: self.pad(rng) },
            6 => Step::Delete { key: self.key(rng) },
            7 => {
                let (lo, hi) = self.range(rng);
                Step::DeleteRange { lo, hi }
            }
            8 => {
                let (lo, hi) = self.range(rng);
                let limit = rng
                    .chance(s.limited)
                    .then(|| u32::try_from(rng.range(1, hi - lo)).unwrap_or(1));
                Step::Scan { lo, hi, limit, reverse: rng.chance(s.reverse) }
            }
            9 => {
                let (lo, hi) = self.range(rng);
                Step::Count { lo, hi }
            }
            10 => Step::Savepoint,
            11 => Step::RollbackTo,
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
impl Gen for ModelGen {
    type Call = Intent;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let Some(worker) = ctx.workers().first_member().filter(|w| ctx.is_free(*w)) else {
            return Next::Pending(self.clone());
        };
        let intent = self.transaction(rng);
        Next::Op(Op::call(ctx.time(), worker, intent), self.clone())
    }
    fn update(self, _: &Ctx, _: &Event<Intent>) -> Option<Self> {
        Some(self)
    }
}
