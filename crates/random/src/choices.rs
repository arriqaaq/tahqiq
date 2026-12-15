use crate::Stream;
use crate::regen::Published;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum Decision {
    Bits { value: u64 },
    Choose { n: u64, value: u64 },
    Chance { p_bits: u64, value: bool },
    Unit { bits: u64 },
}
impl Decision {
    fn answers(&self, asked: &Decision) -> bool {
        match (self, asked) {
            (Decision::Bits { .. }, Decision::Bits { .. })
            | (Decision::Unit { .. }, Decision::Unit { .. }) => true,
            (Decision::Choose { n, .. }, Decision::Choose { n: m, .. }) => n == m,
            (Decision::Chance { p_bits, .. }, Decision::Chance { p_bits: q, .. }) => p_bits == q,
            _ => false,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "reason")]
pub enum Divergence {
    Mismatch { at: usize, recorded: Decision, asked: Decision },
    Exhausted { at: usize },
}
#[derive(Debug, Clone)]
struct Replay {
    log: Vec<Decision>,
    at: usize,
    divergence: Option<Divergence>,
    taken: Option<Vec<Decision>>,
}
#[derive(Debug, Clone)]
enum Mode {
    Live,
    Recording(Vec<Decision>),
    Replaying(Box<Replay>),
}
#[derive(Debug, Clone)]
pub struct Choices {
    stream: Stream,
    mode: Mode,
    published: Option<Published>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    position: [u64; 4],
    at: usize,
    divergence: Option<Divergence>,
    taken: usize,
    published: usize,
}
impl Choices {
    #[must_use]
    pub fn live(stream: Stream) -> Choices {
        let Some(r) = stream.regeneration().cloned() else {
            return Choices { stream, mode: Mode::Live, published: None };
        };
        let published = Some(r.open(stream.name(), Vec::new()));
        match r.given(stream.name()) {
            Some(log) => Choices { published, ..Choices::replaying(&stream, log.to_vec()) },
            None => Choices { stream, mode: Mode::Live, published },
        }
    }
    #[must_use]
    pub fn recording(stream: Stream) -> Choices {
        Choices { stream, mode: Mode::Recording(Vec::new()), published: None }
    }
    #[must_use]
    pub fn replaying(stream: &Stream, log: Vec<Decision>) -> Choices {
        let fallback = stream.fork("replay");
        Choices {
            stream: fallback,
            mode: Mode::Replaying(Box::new(Replay { log, at: 0, divergence: None, taken: None })),
            published: None,
        }
    }
    #[must_use]
    pub fn regenerating(stream: &Stream, log: Vec<Decision>) -> Choices {
        let fallback = stream.fork("replay");
        Choices {
            stream: fallback,
            mode: Mode::Replaying(Box::new(Replay {
                log,
                at: 0,
                divergence: None,
                taken: Some(Vec::new()),
            })),
            published: None,
        }
    }
    #[must_use]
    pub fn taken(&self) -> &[Decision] {
        match &self.mode {
            Mode::Recording(log) => log,
            Mode::Replaying(r) => r.taken.as_deref().unwrap_or(&[]),
            Mode::Live => &[],
        }
    }
    #[must_use]
    pub fn name(&self) -> &str {
        self.stream.name()
    }
    #[must_use]
    pub fn recorded(&self) -> &[Decision] {
        match &self.mode {
            Mode::Recording(log) => log,
            _ => &[],
        }
    }
    pub fn take_recorded(&mut self) -> Vec<Decision> {
        match &mut self.mode {
            Mode::Recording(log) => std::mem::take(log),
            _ => Vec::new(),
        }
    }
    #[must_use]
    pub fn divergence(&self) -> Option<&Divergence> {
        match &self.mode {
            Mode::Replaying(r) => r.divergence.as_ref(),
            _ => None,
        }
    }
    #[must_use]
    pub fn replayed(&self) -> usize {
        match &self.mode {
            Mode::Replaying(r) => r.at,
            _ => 0,
        }
    }
    #[must_use]
    pub fn checkpoint(&self) -> Checkpoint {
        let (at, divergence, taken) = match &self.mode {
            Mode::Live => (0, None, 0),
            Mode::Recording(log) => (log.len(), None, 0),
            Mode::Replaying(r) => {
                (r.at, r.divergence.clone(), r.taken.as_ref().map_or(0, Vec::len))
            }
        };
        let published = self.published.as_ref().map_or(0, Published::len);
        Checkpoint { position: self.stream.position(), at, divergence, taken, published }
    }
    pub fn rollback(&mut self, checkpoint: &Checkpoint) {
        self.stream.set_position(checkpoint.position);
        if let Some(p) = &self.published {
            p.truncate(checkpoint.published);
        }
        match &mut self.mode {
            Mode::Live => {}
            Mode::Recording(log) => log.truncate(checkpoint.at),
            Mode::Replaying(r) => {
                r.at = checkpoint.at;
                r.divergence.clone_from(&checkpoint.divergence);
                if let Some(t) = &mut r.taken {
                    t.truncate(checkpoint.taken);
                }
            }
        }
    }
    pub fn bits(&mut self) -> u64 {
        let live = |s: &mut Stream| Decision::Bits { value: s.next_u64() };
        match self.decide(Decision::Bits { value: 0 }, live) {
            Decision::Bits { value } => value,
            _ => unreachable!("a bits request is answered with bits"),
        }
    }
    pub fn choose(&mut self, n: u64) -> u64 {
        assert!(n > 0, "choose(0): nothing to choose from");
        let live = |s: &mut Stream| Decision::Choose { n, value: uniform_below(s, n) };
        match self.decide(Decision::Choose { n, value: 0 }, live) {
            Decision::Choose { value, .. } => value.min(n - 1),
            _ => unreachable!("a choose request is answered with a choice"),
        }
    }
    pub fn chance(&mut self, p: f64) -> bool {
        let p_bits = p.to_bits();
        let live = |s: &mut Stream| Decision::Chance { p_bits, value: unit(s) < p };
        match self.decide(Decision::Chance { p_bits, value: false }, live) {
            Decision::Chance { value, .. } => value,
            _ => unreachable!("a chance request is answered with a coin"),
        }
    }
    pub fn unit(&mut self) -> f64 {
        let live = |s: &mut Stream| Decision::Unit { bits: unit(s).to_bits() };
        match self.decide(Decision::Unit { bits: 0 }, live) {
            Decision::Unit { bits } => {
                let v = f64::from_bits(bits);
                if (0.0..1.0).contains(&v) { v } else { 0.0 }
            }
            _ => unreachable!("a unit request is answered with a unit"),
        }
    }
    pub fn range(&mut self, lo: u64, hi: u64) -> u64 {
        assert!(lo <= hi, "range({lo}, {hi}): empty");
        match (hi - lo).checked_add(1) {
            Some(n) => lo + self.choose(n),
            None => self.bits(),
        }
    }
    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        assert!(!items.is_empty(), "pick from an empty slice");
        &items[self.index(items.len())]
    }
    pub fn weighted(&mut self, weights: &[u64]) -> usize {
        let total =
            weights.iter().try_fold(0u64, |a, &w| a.checked_add(w)).expect("weights overflow");
        assert!(total > 0, "weighted choice with no weight");
        let mut x = self.choose(total);
        for (i, &w) in weights.iter().enumerate() {
            if x < w {
                return i;
            }
            x -= w;
        }
        unreachable!("x < total")
    }
    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = self.index(i + 1);
            items.swap(i, j);
        }
    }
    pub fn log_uniform(&mut self, lo: u64, hi: u64) -> u64 {
        assert!(lo > 0 && lo <= hi, "log_uniform({lo}, {hi})");
        #[allow(clippy::cast_precision_loss)]
        let (a, b) = ((lo as f64).ln(), (hi as f64).ln());
        let x = (a + self.unit() * (b - a)).exp();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let v = x.round() as u64;
        v.clamp(lo, hi)
    }
    pub fn favouring_edges(&mut self, lo: u64, hi: u64, limits: &[u64], edge: f64) -> u64 {
        assert!(lo <= hi, "favouring_edges({lo}, {hi}): empty");
        let mut candidates =
            BTreeSet::from([lo, hi, lo.saturating_add(1).min(hi), hi.saturating_sub(1).max(lo)]);
        for &n in limits {
            for v in [n.checked_sub(1), Some(n), n.checked_add(1), n.checked_mul(2)]
                .into_iter()
                .flatten()
            {
                if (lo..=hi).contains(&v) {
                    candidates.insert(v);
                }
            }
        }
        if self.chance(edge) {
            let c: Vec<u64> = candidates.into_iter().collect();
            *self.pick(&c)
        } else {
            self.range(lo, hi)
        }
    }
    fn index(&mut self, len: usize) -> usize {
        let i = self.choose(len as u64);
        usize::try_from(i).unwrap_or(0)
    }
    fn decide(&mut self, asked: Decision, live: impl FnOnce(&mut Stream) -> Decision) -> Decision {
        let d = self.answer(asked, live);
        if let Some(p) = &self.published {
            p.push(d);
        }
        d
    }
    fn answer(&mut self, asked: Decision, live: impl FnOnce(&mut Stream) -> Decision) -> Decision {
        match &mut self.mode {
            Mode::Live => live(&mut self.stream),
            Mode::Recording(log) => {
                let d = live(&mut self.stream);
                log.push(d);
                d
            }
            Mode::Replaying(r) => {
                let Replay { log, at, divergence, taken } = &mut **r;
                let d = if divergence.is_none() {
                    match log.get(*at) {
                        Some(recorded) if recorded.answers(&asked) => {
                            *at += 1;
                            *recorded
                        }
                        Some(recorded) => {
                            let d = live(&mut self.stream);
                            *divergence = Some(Divergence::Mismatch {
                                at: *at,
                                recorded: *recorded,
                                asked: d,
                            });
                            d
                        }
                        None => {
                            *divergence = Some(Divergence::Exhausted { at: *at });
                            live(&mut self.stream)
                        }
                    }
                } else {
                    live(&mut self.stream)
                };
                if let Some(t) = taken {
                    t.push(d);
                }
                d
            }
        }
    }
}
fn uniform_below(s: &mut Stream, n: u64) -> u64 {
    let mut m = u128::from(s.next_u64()) * u128::from(n);
    #[allow(clippy::cast_possible_truncation)]
    let mut low = m as u64;
    if low < n {
        let threshold = n.wrapping_neg() % n;
        while low < threshold {
            m = u128::from(s.next_u64()) * u128::from(n);
            #[allow(clippy::cast_possible_truncation)]
            {
                low = m as u64;
            }
        }
    }
    #[allow(clippy::cast_possible_truncation)]
    let high = (m >> 64) as u64;
    high
}
fn unit(s: &mut Stream) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let v = (s.next_u64() >> 11) as f64;
    v * (1.0 / (1u64 << 53) as f64)
}
