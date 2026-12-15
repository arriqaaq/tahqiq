use crate::netlink::{self, Builder, Malformed};
use serde::{Deserialize, Serialize};
use std::time::Duration;
const TCA_NETEM_CORR: u16 = 1;
const TCA_NETEM_REORDER: u16 = 3;
const TCA_NETEM_LATENCY64: u16 = 10;
const TCA_NETEM_JITTER64: u16 = 11;
const TCA_NETEM_PRNG_SEED: u16 = 14;
const QOPT: usize = 24;
pub const DEFAULT_LIMIT: u32 = 1000;
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Probability(pub u32);
impl Probability {
    pub const NEVER: Probability = Probability(0);
    pub const ALWAYS: Probability = Probability(u32::MAX);
    pub fn from_f64(p: f64) -> Result<Probability, NetemError> {
        if !(0.0..=1.0).contains(&p) {
            return Err(NetemError::Probability(p));
        }
        let scaled = (p * f64::from(u32::MAX)).round();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Ok(Probability(scaled as u32))
    }
    #[must_use]
    pub fn as_f64(self) -> f64 {
        f64::from(self.0) / f64::from(u32::MAX)
    }
    #[must_use]
    pub fn is_never(self) -> bool {
        self.0 == 0
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Netem {
    pub delay: Duration,
    pub jitter: Duration,
    pub correlation: Probability,
    pub loss: Probability,
    pub duplicate: Probability,
    pub reorder: Probability,
    pub limit: u32,
    pub seed: u64,
}
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum NetemError {
    #[error("a probability must be from 0 to 1, not {0}")]
    Probability(f64),
    #[error("the spec changes nothing (no delay, loss, duplication or reordering)")]
    Empty,
    #[error("reordering needs a delay to reorder against")]
    ReorderWithoutDelay,
    #[error("{0:?} is longer than netem keeps")]
    TooLong(Duration),
    #[error("the queue limit must be at least 1")]
    Limit,
}
impl Netem {
    #[must_use]
    pub fn delay(delay: Duration, seed: u64) -> Netem {
        Netem {
            delay,
            jitter: Duration::ZERO,
            correlation: Probability::NEVER,
            loss: Probability::NEVER,
            duplicate: Probability::NEVER,
            reorder: Probability::NEVER,
            limit: DEFAULT_LIMIT,
            seed,
        }
    }
    pub fn validate(&self) -> Result<(), NetemError> {
        for d in [self.delay, self.jitter] {
            if i64::try_from(d.as_nanos()).is_err() {
                return Err(NetemError::TooLong(d));
            }
        }
        if self.limit == 0 {
            return Err(NetemError::Limit);
        }
        if !self.reorder.is_never() && self.delay.is_zero() {
            return Err(NetemError::ReorderWithoutDelay);
        }
        let changes = !self.delay.is_zero()
            || !self.jitter.is_zero()
            || !self.loss.is_never()
            || !self.duplicate.is_never()
            || !self.reorder.is_never();
        if !changes {
            return Err(NetemError::Empty);
        }
        Ok(())
    }
    fn reorder_correlation(&self) -> Probability {
        if self.reorder.is_never() { Probability::NEVER } else { self.correlation }
    }
    fn nanos(d: Duration) -> i64 {
        i64::try_from(d.as_nanos()).unwrap_or(i64::MAX)
    }
    pub(crate) fn options(&self) -> Result<Vec<u8>, NetemError> {
        self.validate()?;
        let gap: u32 = u32::from(!self.reorder.is_never());
        let mut qopt = Vec::with_capacity(QOPT);
        for v in [0, self.limit, self.loss.0, gap, self.duplicate.0, 0] {
            qopt.extend_from_slice(&v.to_ne_bytes());
        }
        let mut b = Builder::new(0, 0);
        b.fixed(&qopt);
        let c = self.correlation.0;
        let corr: Vec<u8> = [c, c, c].iter().flat_map(|v| v.to_ne_bytes()).collect();
        b.attr(TCA_NETEM_CORR, &corr);
        let r: Vec<u8> = [self.reorder.0, self.reorder_correlation().0]
            .iter()
            .flat_map(|v| v.to_ne_bytes())
            .collect();
        b.attr(TCA_NETEM_REORDER, &r);
        b.u64(TCA_NETEM_PRNG_SEED, self.seed)
            .i64(TCA_NETEM_LATENCY64, Self::nanos(self.delay))
            .i64(TCA_NETEM_JITTER64, Self::nanos(self.jitter));
        let msg = b.finish(0).ok_or(NetemError::Empty)?;
        Ok(msg[netlink::HDRLEN..].to_vec())
    }
    pub(crate) fn decode(options: &[u8]) -> Result<Reported, Malformed> {
        let q = options.get(..QOPT).ok_or(Malformed("tc_netem_qopt"))?;
        let field =
            |i: usize| u32::from_ne_bytes([q[4 * i], q[4 * i + 1], q[4 * i + 2], q[4 * i + 3]]);
        let (limit, loss, gap, duplicate) = (field(1), field(2), field(3), field(4));
        let mut delay = None;
        let mut jitter = None;
        let mut corr = [0u32; 3];
        let mut reorder = (0u32, 0u32);
        let mut seed = None;
        for a in netlink::attrs(&options[QOPT..]) {
            let (ty, v) = a?;
            match ty {
                TCA_NETEM_LATENCY64 => delay = Some(netlink::as_i64(v)?),
                TCA_NETEM_JITTER64 => jitter = Some(netlink::as_i64(v)?),
                TCA_NETEM_PRNG_SEED => seed = Some(netlink::as_u64(v)?),
                TCA_NETEM_CORR => {
                    for (i, c) in corr.iter_mut().enumerate() {
                        *c = netlink::as_u32(
                            v.get(4 * i..4 * i + 4).ok_or(Malformed("netem corr"))?,
                        )?;
                    }
                }
                TCA_NETEM_REORDER => {
                    let p = netlink::as_u32(v.get(..4).ok_or(Malformed("netem reorder"))?)?;
                    let c = netlink::as_u32(v.get(4..8).ok_or(Malformed("netem reorder"))?)?;
                    reorder = (p, c);
                }
                _ => {}
            }
        }
        let ns = |v: Option<i64>| -> Result<Duration, Malformed> {
            let v = v.ok_or(Malformed("netem without 64-bit delays (Linux before 4.15)"))?;
            u64::try_from(v)
                .map(Duration::from_nanos)
                .map_err(|_| Malformed("negative netem delay"))
        };
        Ok(Reported {
            delay: ns(delay)?,
            jitter: ns(jitter)?,
            correlation: corr.map(Probability),
            loss: Probability(loss),
            duplicate: Probability(duplicate),
            reorder: Probability(reorder.0),
            reorder_correlation: Probability(reorder.1),
            gap,
            limit,
            seed,
        })
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reported {
    pub delay: Duration,
    pub jitter: Duration,
    pub correlation: [Probability; 3],
    pub loss: Probability,
    pub duplicate: Probability,
    pub reorder: Probability,
    pub reorder_correlation: Probability,
    pub gap: u32,
    pub limit: u32,
    pub seed: Option<u64>,
}
impl Reported {
    #[must_use]
    pub fn holds(&self, spec: &Netem) -> bool {
        let c = spec.correlation;
        self.delay == spec.delay
            && self.jitter == spec.jitter
            && self.correlation == [c, c, c]
            && self.loss == spec.loss
            && self.duplicate == spec.duplicate
            && self.reorder == spec.reorder
            && self.reorder_correlation == spec.reorder_correlation()
            && self.gap == u32::from(!spec.reorder.is_never())
            && self.limit == spec.limit
            && self.seed.is_none_or(|s| s == spec.seed)
    }
}
