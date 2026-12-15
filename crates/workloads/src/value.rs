use history::VersionRef;
use serde::{Deserialize, Serialize};
use types::TxnId;
pub const MAGIC: [u8; 2] = *b"tq";
pub const FORMAT: u8 = 1;
pub const HEADER_LEN: usize = 49;
pub const TRAILER_LEN: usize = 16;
pub const OVERHEAD: usize = HEADER_LEN + TRAILER_LEN;
const PAD_CONTEXT: &str = "tahqiq 2026 value padding v1";
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkloadCode(pub u8);
impl WorkloadCode {
    pub const LIST_APPEND: WorkloadCode = WorkloadCode(1);
    pub const REGISTER: WorkloadCode = WorkloadCode(2);
    pub const RANGES: WorkloadCode = WorkloadCode(3);
    pub const JUNK: WorkloadCode = WorkloadCode(4);
    pub const BANK: WorkloadCode = WorkloadCode(5);
    pub const INTERNAL: WorkloadCode = WorkloadCode(6);
    pub const MODEL: WorkloadCode = WorkloadCode(7);
    pub const PROBES: WorkloadCode = WorkloadCode(8);
    pub const ACKS: WorkloadCode = WorkloadCode(9);
    pub const BALLAST: WorkloadCode = WorkloadCode(10);
    pub const KNOWN: [WorkloadCode; 10] = [
        WorkloadCode::LIST_APPEND,
        WorkloadCode::REGISTER,
        WorkloadCode::RANGES,
        WorkloadCode::JUNK,
        WorkloadCode::BANK,
        WorkloadCode::INTERNAL,
        WorkloadCode::MODEL,
        WorkloadCode::PROBES,
        WorkloadCode::ACKS,
        WorkloadCode::BALLAST,
    ];
    #[must_use]
    pub fn name(self) -> Option<&'static str> {
        match self {
            WorkloadCode::LIST_APPEND => Some("list-append"),
            WorkloadCode::REGISTER => Some("register"),
            WorkloadCode::RANGES => Some("ranges"),
            WorkloadCode::JUNK => Some("list-append junk"),
            WorkloadCode::BANK => Some("bank"),
            WorkloadCode::INTERNAL => Some("internal"),
            WorkloadCode::MODEL => Some("model"),
            WorkloadCode::PROBES => Some("probes"),
            WorkloadCode::ACKS => Some("acks"),
            WorkloadCode::BALLAST => Some("ballast"),
            _ => None,
        }
    }
    #[must_use]
    pub fn is_known(self) -> bool {
        WorkloadCode::KNOWN.contains(&self)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Learnt {
    Cas,
    InTxn,
    Earlier,
}
impl Learnt {
    fn code(self) -> u8 {
        match self {
            Learnt::Cas => 1,
            Learnt::InTxn => 2,
            Learnt::Earlier => 3,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Prev {
    pub writer: TxnId,
    pub seq: u32,
    pub how: Learnt,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Header {
    pub workload: WorkloadCode,
    pub key: u64,
    pub writer: TxnId,
    pub seq: u32,
    pub prev: Option<Prev>,
}
impl Header {
    #[must_use]
    pub fn version(&self) -> VersionRef {
        VersionRef {
            writer: self.writer,
            seq: self.seq,
            prev: self.prev.map(|p| (p.writer, p.seq)),
        }
    }
    fn bytes(&self, body: u32, pad: u32) -> [u8; HEADER_LEN] {
        let mut h = [0u8; HEADER_LEN];
        h[0..2].copy_from_slice(&MAGIC);
        h[2] = FORMAT;
        h[3] = self.workload.0;
        h[4..12].copy_from_slice(&self.key.to_le_bytes());
        h[12..20].copy_from_slice(&self.writer.0.to_le_bytes());
        h[20..24].copy_from_slice(&self.seq.to_le_bytes());
        if let Some(p) = self.prev {
            h[24] = p.how.code();
            h[25..33].copy_from_slice(&p.writer.0.to_le_bytes());
            h[33..37].copy_from_slice(&p.seq.to_le_bytes());
        }
        h[37..41].copy_from_slice(&body.to_le_bytes());
        h[41..45].copy_from_slice(&pad.to_le_bytes());
        let crc = crc32c::crc32c(&h[..45]);
        h[45..49].copy_from_slice(&crc.to_le_bytes());
        h
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Corrupt {
    #[error("truncated: {len} bytes of {need}")]
    Truncated { len: u64, need: u64 },
    #[error("overlong: {len} bytes of {need}")]
    Overlong { len: u64, need: u64 },
    #[error("not a value")]
    NotAValue,
    #[error("header checksum mismatch")]
    HeaderChecksum,
    #[error("unknown format {format}")]
    UnknownFormat { format: u8 },
    #[error("unknown workload {code}")]
    UnknownWorkload { code: u8 },
    #[error("written by workload {code}")]
    WrongWorkload { code: u8 },
    #[error("malformed header")]
    BadHeader,
    #[error("written for key {found}")]
    WrongKey { found: u64 },
    #[error("splice: trailer names writer {writer} seq {seq}")]
    Splice { writer: TxnId, seq: u32 },
    #[error("padding mismatch at byte {offset}")]
    Padding { offset: u64 },
    #[error("body checksum mismatch")]
    BodyChecksum,
    #[error("malformed body")]
    BadBody,
}
impl Corrupt {
    pub const CLASS: &'static str = "corrupt-value";
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Corrupt::Truncated { .. } => "truncated",
            Corrupt::Overlong { .. } => "overlong",
            Corrupt::NotAValue => "not-a-value",
            Corrupt::HeaderChecksum => "header-checksum",
            Corrupt::UnknownFormat { .. } => "unknown-format",
            Corrupt::UnknownWorkload { .. } => "unknown-workload",
            Corrupt::WrongWorkload { .. } => "wrong-workload",
            Corrupt::BadHeader => "bad-header",
            Corrupt::WrongKey { .. } => "wrong-key",
            Corrupt::Splice { .. } => "splice",
            Corrupt::Padding { .. } => "padding-mismatch",
            Corrupt::BodyChecksum => "body-checksum",
            Corrupt::BadBody => "bad-body",
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorruptRead {
    pub key: history::Key,
    pub corrupt: Corrupt,
    pub len: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expect {
    pub workload: WorkloadCode,
    pub key: Option<u64>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decoded<'a> {
    pub header: Header,
    pub body: &'a [u8],
}
#[must_use]
pub fn encode(header: &Header, body: &[u8], pad: u32) -> Vec<u8> {
    let body_len = u32::try_from(body.len()).expect("a body under 4 GiB");
    let h = header.bytes(body_len, pad);
    let mut out = Vec::with_capacity(OVERHEAD + body.len() + pad as usize);
    out.extend_from_slice(&h);
    out.extend_from_slice(body);
    let crc = crc32c::crc32c(&out);
    let start = out.len();
    out.resize(start + pad as usize, 0);
    fill_padding(&h, &mut out[start..]);
    out.extend_from_slice(&header.writer.0.to_le_bytes());
    out.extend_from_slice(&header.seq.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out
}
fn fill_padding(header: &[u8; HEADER_LEN], out: &mut [u8]) {
    if out.is_empty() {
        return;
    }
    let mut hasher = blake3::Hasher::new_derive_key(PAD_CONTEXT);
    hasher.update(header);
    hasher.finalize_xof().fill(out);
}
fn u32_at(b: &[u8], at: usize) -> u32 {
    let mut a = [0u8; 4];
    a.copy_from_slice(&b[at..at + 4]);
    u32::from_le_bytes(a)
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(a)
}
pub fn decode(bytes: &[u8], expect: Expect) -> Result<Decoded<'_>, Corrupt> {
    let len = bytes.len() as u64;
    let magic = bytes.len().min(MAGIC.len());
    if bytes[..magic] != MAGIC[..magic] {
        return Err(Corrupt::NotAValue);
    }
    if bytes.len() < HEADER_LEN {
        return Err(Corrupt::Truncated { len, need: HEADER_LEN as u64 });
    }
    let h = &bytes[..HEADER_LEN];
    if crc32c::crc32c(&h[..45]) != u32_at(h, 45) {
        return Err(Corrupt::HeaderChecksum);
    }
    if h[2] != FORMAT {
        return Err(Corrupt::UnknownFormat { format: h[2] });
    }
    let workload = WorkloadCode(h[3]);
    if !workload.is_known() {
        return Err(Corrupt::UnknownWorkload { code: workload.0 });
    }
    if workload != expect.workload {
        return Err(Corrupt::WrongWorkload { code: workload.0 });
    }
    let how = match h[24] {
        0 => None,
        1 => Some(Learnt::Cas),
        2 => Some(Learnt::InTxn),
        3 => Some(Learnt::Earlier),
        _ => return Err(Corrupt::BadHeader),
    };
    let (prev_writer, prev_seq) = (u64_at(h, 25), u32_at(h, 33));
    if how.is_none() && (prev_writer != 0 || prev_seq != 0) {
        return Err(Corrupt::BadHeader);
    }
    let header = Header {
        workload,
        key: u64_at(h, 4),
        writer: TxnId(u64_at(h, 12)),
        seq: u32_at(h, 20),
        prev: how.map(|how| Prev { writer: TxnId(prev_writer), seq: prev_seq, how }),
    };
    if let Some(key) = expect.key
        && key != header.key
    {
        return Err(Corrupt::WrongKey { found: header.key });
    }
    let body_len = u32_at(h, 37) as usize;
    let pad_len = u32_at(h, 41) as usize;
    let need = (OVERHEAD + body_len + pad_len) as u64;
    if len < need {
        return Err(Corrupt::Truncated { len, need });
    }
    if len > need {
        return Err(Corrupt::Overlong { len, need });
    }
    let pad_at = HEADER_LEN + body_len;
    let trailer = pad_at + pad_len;
    let (writer, seq) = (TxnId(u64_at(bytes, trailer)), u32_at(bytes, trailer + 8));
    if writer != header.writer || seq != header.seq {
        return Err(Corrupt::Splice { writer, seq });
    }
    let mut hdr = [0u8; HEADER_LEN];
    hdr.copy_from_slice(h);
    let mut expected = vec![0u8; pad_len];
    fill_padding(&hdr, &mut expected);
    if let Some(i) = expected.iter().zip(&bytes[pad_at..trailer]).position(|(a, b)| a != b) {
        return Err(Corrupt::Padding { offset: (pad_at + i) as u64 });
    }
    if crc32c::crc32c(&bytes[..pad_at]) != u32_at(bytes, trailer + 12) {
        return Err(Corrupt::BodyChecksum);
    }
    Ok(Decoded { header, body: &bytes[HEADER_LEN..pad_at] })
}
