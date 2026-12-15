use crate::Value;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::marker::PhantomData;
pub const MAX_FRAME: usize = 64 << 20;
pub const HEADER: usize = 4;
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    #[error(
        "truncated frame: input ended with {buffered} bytes of a frame{}",
        expected_text(*.expected)
    )]
    Truncated { buffered: usize, expected: Option<usize> },
    #[error("oversized frame: {len} bytes, more than the {max} allowed")]
    Oversized { len: u64, max: usize },
    #[error("undecodable frame: {reason}")]
    Undecodable { reason: String },
    #[error("unencodable message: {reason}")]
    Unencodable { reason: String },
}
fn expected_text(expected: Option<usize>) -> String {
    expected.map_or_else(String::new, |n| format!(" of {n}"))
}
impl FrameError {
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            FrameError::Truncated { .. } => "truncated",
            FrameError::Oversized { .. } => "oversized",
            FrameError::Undecodable { .. } => "undecodable",
            FrameError::Unencodable { .. } => "unencodable",
        }
    }
}
pub fn encode_into<M: Serialize>(msg: &M, out: &mut Vec<u8>) -> Result<(), FrameError> {
    let start = out.len();
    out.extend_from_slice(&[0; HEADER]);
    if let Err(e) = ciborium::into_writer(msg, &mut *out) {
        out.truncate(start);
        return Err(FrameError::Unencodable { reason: e.to_string() });
    }
    let len = out.len() - start - HEADER;
    if len > MAX_FRAME {
        out.truncate(start);
        return Err(FrameError::Oversized { len: len as u64, max: MAX_FRAME });
    }
    let prefix = u32::try_from(len).unwrap_or(u32::MAX).to_le_bytes();
    out[start..start + HEADER].copy_from_slice(&prefix);
    Ok(())
}
pub fn encode<M: Serialize>(msg: &M) -> Result<Vec<u8>, FrameError> {
    let mut out = Vec::new();
    encode_into(msg, &mut out)?;
    Ok(out)
}
pub fn decode<M: DeserializeOwned>(payload: &[u8]) -> Result<M, FrameError> {
    let mut rest = payload;
    let msg = ciborium::from_reader(&mut rest)
        .map_err(|e| FrameError::Undecodable { reason: e.to_string() })?;
    if rest.is_empty() {
        Ok(msg)
    } else {
        Err(FrameError::Undecodable { reason: format!("{} bytes after the message", rest.len()) })
    }
}
pub fn decode_frame<M: DeserializeOwned>(frame: &[u8]) -> Result<M, FrameError> {
    let mut d = Decoder::<M>::new();
    d.feed(frame);
    match d.next_message()? {
        Some(m) if d.buffered() == 0 => Ok(m),
        Some(_) => Err(FrameError::Undecodable { reason: "bytes after the frame".into() }),
        None => {
            d.finish()?;
            Err(FrameError::Truncated { buffered: 0, expected: None })
        }
    }
}
#[derive(Debug)]
pub struct Decoder<M> {
    buf: Vec<u8>,
    start: usize,
    poisoned: Option<FrameError>,
    _msg: PhantomData<fn() -> M>,
}
impl<M> Default for Decoder<M> {
    fn default() -> Self {
        Decoder { buf: Vec::new(), start: 0, poisoned: None, _msg: PhantomData }
    }
}
impl<M: DeserializeOwned> Decoder<M> {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    pub fn feed(&mut self, bytes: &[u8]) {
        if self.start > 0 && self.start == self.buf.len() {
            self.buf.clear();
            self.start = 0;
        } else if self.start > (1 << 16) && self.start * 2 > self.buf.len() {
            self.buf.drain(..self.start);
            self.start = 0;
        }
        self.buf.extend_from_slice(bytes);
    }
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.buf.len() - self.start
    }
    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, FrameError> {
        if let Some(e) = &self.poisoned {
            return Err(e.clone());
        }
        let avail = &self.buf[self.start..];
        let Some(header) = avail.get(..HEADER) else { return Ok(None) };
        let len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
        if len > MAX_FRAME {
            let e = FrameError::Oversized { len: len as u64, max: MAX_FRAME };
            self.poisoned = Some(e.clone());
            return Err(e);
        }
        let Some(payload) = avail.get(HEADER..HEADER + len) else { return Ok(None) };
        let payload = payload.to_vec();
        self.start += HEADER + len;
        Ok(Some(payload))
    }
    pub fn next_message(&mut self) -> Result<Option<M>, FrameError> {
        match self.next_frame()? {
            Some(payload) => decode(&payload).map(Some),
            None => Ok(None),
        }
    }
    pub fn finish(&self) -> Result<(), FrameError> {
        if let Some(e) = &self.poisoned {
            return Err(e.clone());
        }
        let buffered = self.buffered();
        if buffered == 0 {
            return Ok(());
        }
        let avail = &self.buf[self.start..];
        let expected = avail
            .get(..HEADER)
            .map(|h| HEADER + u32::from_le_bytes([h[0], h[1], h[2], h[3]]) as usize);
        Err(FrameError::Truncated { buffered, expected })
    }
}
#[must_use]
pub fn peek_type(payload: &[u8]) -> Option<String> {
    let v: Value = decode(payload).ok()?;
    map_entry(&v, "type")?.as_text().map(str::to_string)
}
#[must_use]
pub fn peek_version(payload: &[u8]) -> Option<crate::Version> {
    let v: Value = decode(payload).ok()?;
    map_entry(&v, "wire")?.deserialized().ok()
}
#[must_use]
pub fn salvage_call(payload: &[u8]) -> Option<(u64, types::SessionId)> {
    let v: Value = decode(payload).ok()?;
    if map_entry(&v, "type")?.as_text()? != "call" {
        return None;
    }
    let id = u64::try_from(map_entry(&v, "id")?.as_integer()?).ok()?;
    let session = u32::try_from(map_entry(&v, "session")?.as_integer()?).ok()?;
    Some((id, types::SessionId(session)))
}
fn map_entry<'v>(v: &'v Value, key: &str) -> Option<&'v Value> {
    v.as_map()?.iter().find(|(k, _)| k.as_text() == Some(key)).map(|(_, v)| v)
}
