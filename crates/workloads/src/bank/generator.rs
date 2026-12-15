use super::{Inner, Intent};
use generators::{Ctx, Event, Gen, Next, Op};
use random::Choices;
use std::sync::Arc;
#[derive(Debug, Clone)]
pub(crate) struct BankGen {
    inner: Arc<Inner>,
}
impl BankGen {
    pub(crate) fn new(inner: Arc<Inner>) -> BankGen {
        BankGen { inner }
    }
    fn intent(&self, rng: &mut Choices) -> Intent {
        let s = &self.inner.settings;
        let w = [s.weights.transfer, s.weights.withdraw, s.weights.snapshot];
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
        let amount = u32::try_from(rng.range(1, u64::from(s.max_transfer))).unwrap_or(1);
        match which {
            0 => {
                let n = u64::from(s.accounts);
                let from = rng.range(0, n - 1);
                let to = (from + rng.range(1, n - 1)) % n;
                Intent::Transfer { from, to, amount, locked: rng.chance(s.locked) }
            }
            1 => {
                let pairs = s.pair_ids();
                let p = pairs[usize::try_from(rng.range(0, pairs.len() as u64 - 1)).unwrap_or(0)];
                let side = usize::from(rng.chance(0.5));
                Intent::Withdraw { from: p[side], other: p[1 - side], amount, vault: s.vault() }
            }
            _ => Intent::Snapshot,
        }
    }
}
impl Gen for BankGen {
    type Call = Intent;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let Some(worker) = ctx.some_free(rng) else { return Next::Pending(self.clone()) };
        let intent = self.intent(rng);
        Next::Op(Op::call(ctx.time(), worker, intent), self.clone())
    }
    fn update(self, _: &Ctx, _: &Event<Intent>) -> Option<Self> {
        Some(self)
    }
}
