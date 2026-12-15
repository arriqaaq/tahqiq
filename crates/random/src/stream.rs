use crate::Regeneration;
use std::sync::Arc;
const DOMAIN: &[u8] = b"tahqiq-rand stream v1";
#[derive(Debug, Clone)]
pub struct Stream {
    seed: u64,
    name: String,
    state: Xoshiro256,
    regeneration: Option<Arc<Regeneration>>,
}
impl Stream {
    #[must_use]
    pub fn root(seed: u64) -> Stream {
        Stream::derive(seed, String::new())
    }
    #[must_use]
    pub fn fork(&self, name: &str) -> Stream {
        let full =
            if self.name.is_empty() { name.to_string() } else { format!("{}/{name}", self.name) };
        let mut child = Stream::derive(self.seed, full);
        child.regeneration.clone_from(&self.regeneration);
        child
    }
    #[must_use]
    pub fn regenerating(mut self, regeneration: Arc<Regeneration>) -> Stream {
        self.regeneration = Some(regeneration);
        self
    }
    #[must_use]
    pub fn regeneration(&self) -> Option<&Arc<Regeneration>> {
        self.regeneration.as_ref()
    }
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
    #[must_use]
    pub fn seed(&self) -> u64 {
        self.seed
    }
    pub fn next_u64(&mut self) -> u64 {
        self.state.next()
    }
    pub(crate) fn position(&self) -> [u64; 4] {
        self.state.s
    }
    pub(crate) fn set_position(&mut self, s: [u64; 4]) {
        self.state.s = s;
    }
    fn derive(seed: u64, name: String) -> Stream {
        let mut key_input = Vec::with_capacity(DOMAIN.len() + 8);
        key_input.extend_from_slice(DOMAIN);
        key_input.extend_from_slice(&seed.to_le_bytes());
        let key = blake3::hash(&key_input);
        let out = blake3::keyed_hash(key.as_bytes(), name.as_bytes());
        let b = out.as_bytes();
        let word = |i: usize| {
            let mut w = [0u8; 8];
            w.copy_from_slice(&b[i * 8..i * 8 + 8]);
            u64::from_le_bytes(w)
        };
        Stream {
            seed,
            name,
            state: Xoshiro256::new([word(0), word(1), word(2), word(3)]),
            regeneration: None,
        }
    }
}
#[derive(Debug, Clone)]
struct Xoshiro256 {
    s: [u64; 4],
}
impl Xoshiro256 {
    fn new(mut s: [u64; 4]) -> Self {
        if s == [0; 4] {
            s[0] = 1;
        }
        Xoshiro256 { s }
    }
    fn next(&mut self) -> u64 {
        let s = &mut self.s;
        let result = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        result
    }
}
