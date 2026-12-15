use crate::policy::Action;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use types::{FaultKey, NodePhase};
pub const MAGIC: &[u8; 4] = b"TQJ\x01";
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Record {
    Op(Entry),
    Crash { seq: u64, incarnation: u64, report: crate::model::CrashReport },
    Damage { seq: u64, damaged: crate::rot::Damaged },
    DamageCleared { seq: u64, incarnation: u64, id: u64 },
    Call { at: u64, incarnation: u64, invoke: u64, end: bool },
    Wipe { seq: u64, incarnation: u64 },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub seq: u64,
    pub incarnation: u64,
    pub key: FaultKey,
    pub size: u64,
    #[serde(default)]
    pub offset: u64,
    pub action: Action,
    pub phase: NodePhase,
    pub changed: bool,
    pub errno: Option<i32>,
}
#[derive(Debug)]
pub struct Writer<W: Write> {
    out: W,
}
impl<W: Write> Writer<W> {
    pub fn new(mut out: W) -> io::Result<Writer<W>> {
        out.write_all(MAGIC)?;
        Ok(Writer { out })
    }
    pub fn append(&mut self, e: &Record) -> io::Result<()> {
        let mut bytes = Vec::new();
        ciborium::into_writer(e, &mut bytes).map_err(io::Error::other)?;
        let len = u32::try_from(bytes.len()).map_err(io::Error::other)?;
        self.out.write_all(&len.to_le_bytes())?;
        self.out.write_all(&crc32c::crc32c(&bytes).to_le_bytes())?;
        self.out.write_all(&bytes)
    }
    pub fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
    pub fn into_inner(self) -> W {
        self.out
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tail {
    Clean,
    Torn,
}
pub fn read(mut input: impl Read) -> io::Result<(Vec<Record>, Tail)> {
    let mut all = Vec::new();
    input.read_to_end(&mut all)?;
    if all.len() < MAGIC.len() || &all[..MAGIC.len()] != MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a journal"));
    }
    let mut at = MAGIC.len();
    let mut out = Vec::new();
    while at < all.len() {
        let Some(head) = all.get(at..at + 8) else { return Ok((out, Tail::Torn)) };
        let len = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let crc = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
        let Some(bytes) = all.get(at + 8..at + 8 + len) else { return Ok((out, Tail::Torn)) };
        if crc32c::crc32c(bytes) != crc {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("journal record at byte {at} fails its CRC"),
            ));
        }
        out.push(ciborium::from_reader(bytes).map_err(|e| {
            io::Error::new(io::ErrorKind::InvalidData, format!("record at byte {at}: {e}"))
        })?);
        at += 8 + len;
    }
    Ok((out, Tail::Clean))
}
