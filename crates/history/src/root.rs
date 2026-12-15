use crate::file::{MAGIC, ROOT_SLOT_LEN};
const BODY: usize = 24;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Root {
    pub generation: u64,
    pub index: u64,
    pub result: u64,
}
impl Root {
    #[must_use]
    pub fn slot(&self) -> usize {
        usize::from(self.generation % 2 == 1)
    }
    #[must_use]
    pub fn slot_offset(slot: usize) -> u64 {
        (MAGIC.len() + slot * ROOT_SLOT_LEN) as u64
    }
    #[must_use]
    pub fn encode(&self) -> [u8; ROOT_SLOT_LEN] {
        let mut b = [0u8; ROOT_SLOT_LEN];
        b[0..8].copy_from_slice(&self.generation.to_le_bytes());
        b[8..16].copy_from_slice(&self.index.to_le_bytes());
        b[16..24].copy_from_slice(&self.result.to_le_bytes());
        let crc = crc32c::crc32c(&b[..BODY]);
        b[24..28].copy_from_slice(&crc.to_le_bytes());
        b
    }
    #[must_use]
    pub fn decode(slot: &[u8]) -> Option<Root> {
        if slot.len() < BODY + 4 {
            return None;
        }
        let word = |i: usize| {
            let mut w = [0u8; 8];
            w.copy_from_slice(&slot[i..i + 8]);
            u64::from_le_bytes(w)
        };
        let mut crc = [0u8; 4];
        crc.copy_from_slice(&slot[BODY..BODY + 4]);
        let root = Root { generation: word(0), index: word(8), result: word(16) };
        (root.generation > 0 && crc32c::crc32c(&slot[..BODY]) == u32::from_le_bytes(crc))
            .then_some(root)
    }
    #[must_use]
    pub fn newest(preamble: &[u8]) -> Option<Root> {
        let slot = |s: usize| {
            let start = MAGIC.len() + s * ROOT_SLOT_LEN;
            preamble.get(start..start + ROOT_SLOT_LEN).and_then(Root::decode)
        };
        [slot(0), slot(1)].into_iter().flatten().max_by_key(|r| r.generation)
    }
}
