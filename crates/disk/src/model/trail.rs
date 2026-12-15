use std::hash::{Hash, Hasher};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Trail(u64);
const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const PRIME: u64 = 0x0100_0000_01b3;
impl Trail {
    pub(crate) const fn new() -> Trail {
        Trail(OFFSET)
    }
    pub(crate) fn then(self, x: &impl Hash) -> Trail {
        let mut h = Fnv(self.0);
        x.hash(&mut h);
        Trail(h.0)
    }
    pub(crate) const fn value(self) -> u64 {
        self.0
    }
}
struct Fnv(u64);
impl Hasher for Fnv {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 ^= u64::from(*b);
            self.0 = self.0.wrapping_mul(PRIME);
        }
    }
}
