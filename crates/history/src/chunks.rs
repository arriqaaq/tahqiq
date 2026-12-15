use crate::event::Entry;
use crate::file::{
    BLOCK_HEADER_LEN, MAX_BLOCK_LEN, PREAMBLE_LEN, ReadError, Reader, Tail, WriteError, block,
};
use crate::root::Root;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;
use types::{Fingerprint, Validity};
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkRef {
    pub first: u64,
    pub offset: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Index {
    pub entries: u64,
    pub chunks: Vec<ChunkRef>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultHead {
    pub validity: Validity,
    pub fingerprint: Option<Fingerprint>,
    pub body: u64,
}
pub fn root(path: &Path) -> Result<Option<Root>, ReadError> {
    let mut preamble = vec![0u8; PREAMBLE_LEN];
    let mut f = File::open(path)?;
    let n = read_up_to(&mut f, &mut preamble)?;
    if n < PREAMBLE_LEN {
        return Ok(None);
    }
    Ok(Root::newest(&preamble))
}
fn block_at<T: serde::de::DeserializeOwned>(
    path: &Path,
    offset: u64,
    kind: u8,
) -> Result<T, ReadError> {
    let mut f = File::open(path)?;
    f.seek(SeekFrom::Start(offset))?;
    let mut r = Reader::at(BufReader::new(f), offset);
    match r.next_block()? {
        Some((k, at)) if k == kind => r.decode_payload(at),
        _ => Err(ReadError::Corrupt { offset }),
    }
}
pub fn index(path: &Path) -> Result<Option<Index>, ReadError> {
    match root(path)? {
        Some(r) if r.index > 0 => block_at(path, r.index, block::INDEX).map(Some),
        _ => Ok(None),
    }
}
#[derive(Debug, Clone)]
pub struct Chunked {
    path: std::path::PathBuf,
    index: Index,
}
impl Chunked {
    pub fn open(path: &Path) -> Result<Option<Chunked>, ReadError> {
        Ok(index(path)?.map(|index| Chunked { path: path.to_path_buf(), index }))
    }
    #[must_use]
    pub fn index(&self) -> &Index {
        &self.index
    }
    #[must_use]
    pub fn len(&self) -> usize {
        self.index.chunks.len()
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.index.chunks.is_empty()
    }
    pub fn read(&self, k: usize) -> Result<Vec<Entry>, ReadError> {
        let c = self.index.chunks.get(k).ok_or(ReadError::Corrupt { offset: 0 })?;
        let end = self.index.chunks.get(k + 1).map_or(self.index.entries, |n| n.first);
        let mut f = File::open(&self.path)?;
        f.seek(SeekFrom::Start(c.offset))?;
        let mut r = Reader::at(BufReader::with_capacity(1 << 20, f), c.offset);
        let mut out = Vec::with_capacity(usize::try_from(end - c.first).unwrap_or(0));
        while (out.len() as u64) < end - c.first {
            let Some(e) = r.next_entry()? else { break };
            if e.index != c.first + out.len() as u64 {
                return Err(ReadError::Corrupt { offset: c.offset });
            }
            out.push(e);
        }
        if (out.len() as u64) != end - c.first {
            return Err(ReadError::Corrupt { offset: c.offset });
        }
        Ok(out)
    }
}
pub fn result_head(path: &Path) -> Result<Option<ResultHead>, ReadError> {
    match root(path)? {
        Some(r) if r.result > 0 => block_at(path, r.result, block::RESULT_HEAD).map(Some),
        _ => Ok(None),
    }
}
pub fn result_body<T: serde::de::DeserializeOwned>(
    path: &Path,
    head: &ResultHead,
) -> Result<T, ReadError> {
    block_at(path, head.body, block::RESULT_BODY)
}
pub fn append_result<T: Serialize>(
    path: &Path,
    validity: Validity,
    fingerprint: Option<Fingerprint>,
    body: &T,
) -> Result<(), WriteError> {
    let last = root(path).map_err(read_err)?.unwrap_or_default();
    let from = index(path).map_err(read_err)?.and_then(|i| i.chunks.last().map(|c| c.offset));
    let tail = scan_tail(path, from).map_err(read_err)?;
    if tail != Tail::Clean {
        return Err(WriteError::Io(io::Error::other(format!(
            "the history ends torn ({tail:?}): a result after it would read as corruption"
        ))));
    }
    let mut f = File::options().append(true).open(path)?;
    let start = f.metadata()?.len();
    let body_block = encode(block::RESULT_BODY, body)?;
    let head = ResultHead { validity, fingerprint, body: start };
    let head_block = encode(block::RESULT_HEAD, &head)?;
    let head_at = start + body_block.len() as u64;
    f.write_all(&body_block)?;
    f.write_all(&head_block)?;
    f.sync_data()?;
    let root = Root { generation: last.generation + 1, index: last.index, result: head_at };
    {
        use std::os::unix::fs::FileExt;
        let rw = File::options().write(true).open(path)?;
        rw.write_all_at(&root.encode(), Root::slot_offset(root.slot()))?;
        rw.sync_data()?;
    }
    Ok(())
}
fn read_err(e: ReadError) -> WriteError {
    match e {
        ReadError::Io(e) => WriteError::Io(e),
        other => WriteError::Io(io::Error::other(other.to_string())),
    }
}
fn scan_tail(path: &Path, from: Option<u64>) -> Result<Tail, ReadError> {
    let f = File::open(path)?;
    let mut r = match from {
        Some(offset) => {
            let mut f = f;
            f.seek(SeekFrom::Start(offset))?;
            Reader::at(BufReader::with_capacity(1 << 20, f), offset)
        }
        None => Reader::new(BufReader::with_capacity(1 << 20, f))?,
    };
    while r.next_block()?.is_some() {}
    Ok(r.tail().unwrap_or(Tail::Clean))
}
fn encode<T: Serialize>(kind: u8, value: &T) -> Result<Vec<u8>, WriteError> {
    let mut payload = Vec::new();
    ciborium::into_writer(value, &mut payload).map_err(|e| WriteError::Encode(e.to_string()))?;
    let len = u32::try_from(payload.len())
        .ok()
        .filter(|&l| l <= MAX_BLOCK_LEN)
        .ok_or(WriteError::TooLarge { index: 0, len: payload.len() })?;
    let mut b = Vec::with_capacity(BLOCK_HEADER_LEN + payload.len());
    b.extend_from_slice(&len.to_le_bytes());
    let crc = crc32c::crc32c(&len.to_le_bytes());
    let crc = crc32c::crc32c_append(crc, &[kind]);
    let crc = crc32c::crc32c_append(crc, &payload);
    b.extend_from_slice(&crc.to_le_bytes());
    b.push(kind);
    b.extend_from_slice(&payload);
    Ok(b)
}
fn read_up_to(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}
