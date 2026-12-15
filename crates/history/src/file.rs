use crate::event::Entry;
use crate::fold::Fold;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
pub const MAGIC: [u8; 8] = [0x89, b'T', b'Q', b'H', b'\r', b'\n', 0x1a, b'\n'];
pub const ROOT_SLOT_LEN: usize = 256;
pub const PREAMBLE_LEN: usize = MAGIC.len() + 2 * ROOT_SLOT_LEN;
pub const SCHEMA: u32 = 1;
pub const BLOCK_HEADER_LEN: usize = 9;
pub const MAX_BLOCK_LEN: u32 = 64 << 20;
pub mod block {
    pub const HEADER: u8 = 0x01;
    pub const ENTRY: u8 = 0x02;
    pub const ANCILLARY: u8 = 0x80;
    pub const INDEX: u8 = 0x81;
    pub const RESULT_HEAD: u8 = 0x82;
    pub const RESULT_BODY: u8 = 0x83;
}
pub const CHUNK: u64 = 16384;
#[derive(Debug, Serialize, Deserialize)]
struct FileHeader {
    schema: u32,
    #[serde(default)]
    writer: String,
}
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error("history write: {0}")]
    Io(#[from] io::Error),
    #[error("history encode: {0}")]
    Encode(String),
    #[error("history write: entry has index {found}, the next is {expected}")]
    NotDense { expected: u64, found: u64 },
    #[error("history write: entry {index} is {len} bytes, over the block limit")]
    TooLarge { index: u64, len: usize },
    #[error("history write: an earlier write failed; the writer appends nothing more")]
    Poisoned,
}
#[derive(Debug)]
pub struct Writer<W: Write> {
    out: W,
    buf: Vec<u8>,
    next: u64,
    poisoned: bool,
    offset: u64,
    chunks: Vec<crate::chunks::ChunkRef>,
    roots: Option<(File, crate::root::Root)>,
    sealed: Option<u64>,
}
impl<W: Write> Writer<W> {
    pub fn new(out: W) -> Result<Writer<W>, WriteError> {
        let mut w = Writer {
            out,
            buf: Vec::with_capacity(512),
            next: 0,
            poisoned: false,
            offset: 0,
            chunks: Vec::new(),
            roots: None,
            sealed: None,
        };
        let mut preamble = vec![0u8; PREAMBLE_LEN];
        preamble[..MAGIC.len()].copy_from_slice(&MAGIC);
        w.write(&preamble)?;
        let header = FileHeader {
            schema: SCHEMA,
            writer: concat!("tahqiq-history ", env!("CARGO_PKG_VERSION")).to_string(),
        };
        w.encode_block(block::HEADER, &header, 0)?;
        w.write_buf()?;
        Ok(w)
    }
    pub fn append(&mut self, entry: &Entry) -> Result<(), WriteError> {
        if self.poisoned {
            return Err(WriteError::Poisoned);
        }
        if entry.index != self.next {
            return Err(WriteError::NotDense { expected: self.next, found: entry.index });
        }
        if self.next.is_multiple_of(CHUNK) {
            self.chunks.push(crate::chunks::ChunkRef { first: self.next, offset: self.offset });
        }
        self.encode_block(block::ENTRY, entry, entry.index)?;
        self.write_buf()?;
        self.next += 1;
        if self.next.is_multiple_of(CHUNK) && self.roots.is_some() {
            self.seal()?;
        }
        Ok(())
    }
    fn seal(&mut self) -> Result<(), WriteError> {
        if self.poisoned {
            return Err(WriteError::Poisoned);
        }
        let Some((_, last)) = &self.roots else { return Ok(()) };
        let index = crate::chunks::Index { entries: self.next, chunks: self.chunks.clone() };
        let at = self.offset;
        let result = last.result;
        let generation = last.generation + 1;
        self.encode_block(block::INDEX, &index, self.next)?;
        self.write_buf()?;
        let root = crate::root::Root { generation, index: at, result };
        self.write_root(root)?;
        self.sealed = Some(self.next);
        Ok(())
    }
    fn write_root(&mut self, root: crate::root::Root) -> Result<(), WriteError> {
        use std::os::unix::fs::FileExt;
        let poison = |w: &mut Self, e: io::Error| {
            w.poisoned = true;
            WriteError::Io(e)
        };
        if let Err(e) = self.out.flush() {
            return Err(poison(self, e));
        }
        let Some((file, last)) = &mut self.roots else { return Ok(()) };
        let r = file
            .sync_data()
            .and_then(|()| {
                file.write_all_at(&root.encode(), crate::root::Root::slot_offset(root.slot()))
            })
            .and_then(|()| file.sync_data());
        match r {
            Ok(()) => {
                *last = root;
                Ok(())
            }
            Err(e) => Err(poison(self, e)),
        }
    }
    #[must_use]
    pub fn next_index(&self) -> u64 {
        self.next
    }
    pub fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
    pub fn get_ref(&self) -> &W {
        &self.out
    }
    pub fn into_inner(self) -> W {
        self.out
    }
    fn encode_block<T: Serialize>(
        &mut self,
        kind: u8,
        value: &T,
        index: u64,
    ) -> Result<(), WriteError> {
        self.buf.clear();
        self.buf.extend_from_slice(&[0; BLOCK_HEADER_LEN]);
        ciborium::into_writer(value, &mut self.buf)
            .map_err(|e| WriteError::Encode(e.to_string()))?;
        let len = self.buf.len() - BLOCK_HEADER_LEN;
        let len32 = u32::try_from(len)
            .ok()
            .filter(|&l| l <= MAX_BLOCK_LEN)
            .ok_or(WriteError::TooLarge { index, len })?;
        self.buf[0..4].copy_from_slice(&len32.to_le_bytes());
        self.buf[8] = kind;
        let crc = block_crc(len32, kind, &self.buf[BLOCK_HEADER_LEN..]);
        self.buf[4..8].copy_from_slice(&crc.to_le_bytes());
        Ok(())
    }
    fn write_buf(&mut self) -> Result<(), WriteError> {
        let buf = std::mem::take(&mut self.buf);
        let r = self.write(&buf);
        self.buf = buf;
        r
    }
    fn write(&mut self, bytes: &[u8]) -> Result<(), WriteError> {
        self.out.write_all(bytes).map_err(|e| {
            self.poisoned = true;
            WriteError::Io(e)
        })?;
        self.offset += bytes.len() as u64;
        Ok(())
    }
}
impl Writer<File> {
    pub fn create(path: impl AsRef<Path>) -> Result<Writer<File>, WriteError> {
        let file = File::options().write(true).create_new(true).open(path)?;
        let again = file.try_clone()?;
        let mut w = Writer::new(file)?;
        w.roots = Some((again, crate::root::Root::default()));
        Ok(w)
    }
    pub fn sync(&mut self) -> io::Result<()> {
        let r = if self.sealed.is_none_or(|s| self.next > s) { self.seal() } else { Ok(()) };
        r.map_err(|e| match e {
            WriteError::Io(e) => e,
            other => io::Error::other(other.to_string()),
        })?;
        self.out.sync_data()
    }
}
fn block_crc(len: u32, kind: u8, payload: &[u8]) -> u32 {
    let crc = crc32c::crc32c(&len.to_le_bytes());
    let crc = crc32c::crc32c_append(crc, &[kind]);
    crc32c::crc32c_append(crc, payload)
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tail {
    Clean,
    Torn { offset: u64, bytes: u64, reason: TornReason },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TornReason {
    Preamble,
    Header,
    Payload,
    Checksum,
}
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error("history read: {0}")]
    Io(#[from] io::Error),
    #[error("not a history file")]
    NotAHistory,
    #[error("history schema {found} is newer than {supported}")]
    UnsupportedSchema { found: u32, supported: u32 },
    #[error("history block at {offset}: expected the header first and only there")]
    Header { offset: u64 },
    #[error("history block at {offset}: unknown critical type {kind:#04x}")]
    UnknownBlock { offset: u64, kind: u8 },
    #[error("history block at {offset}: corrupt")]
    Corrupt { offset: u64 },
    #[error("history block at {offset}: {message}")]
    Decode { offset: u64, message: String },
}
#[derive(Debug)]
pub struct Reader<R: Read> {
    inner: R,
    offset: u64,
    schema: Option<u32>,
    tail: Option<Tail>,
    payload: Vec<u8>,
    scratch: Vec<u8>,
}
enum Block {
    End,
    Torn,
    Whole { kind: u8, offset: u64 },
}
impl<R: Read> Reader<R> {
    pub fn new(mut inner: R) -> Result<Reader<R>, ReadError> {
        let mut preamble = vec![0u8; PREAMBLE_LEN];
        let n = read_full(&mut inner, &mut preamble)?;
        let m = n.min(MAGIC.len());
        if preamble[..m] != MAGIC[..m] {
            return Err(ReadError::NotAHistory);
        }
        let mut r = Reader {
            inner,
            offset: n as u64,
            schema: None,
            tail: None,
            payload: Vec::new(),
            scratch: vec![0; 4096],
        };
        if n < PREAMBLE_LEN {
            r.tail = Some(Tail::Torn { offset: 0, bytes: n as u64, reason: TornReason::Preamble });
            return Ok(r);
        }
        match r.block()? {
            Block::End => {
                r.tail = Some(Tail::Torn {
                    offset: 0,
                    bytes: PREAMBLE_LEN as u64,
                    reason: TornReason::Preamble,
                });
            }
            Block::Torn => {}
            Block::Whole { kind: block::HEADER, offset } => {
                let header: FileHeader = decode(&r.payload, &mut r.scratch, offset)?;
                if header.schema > SCHEMA {
                    return Err(ReadError::UnsupportedSchema {
                        found: header.schema,
                        supported: SCHEMA,
                    });
                }
                r.schema = Some(header.schema);
            }
            Block::Whole { offset, .. } => return Err(ReadError::Header { offset }),
        }
        Ok(r)
    }
    pub(crate) fn at(inner: R, offset: u64) -> Reader<R> {
        Reader {
            inner,
            offset,
            schema: Some(SCHEMA),
            tail: None,
            payload: Vec::new(),
            scratch: vec![0; 4096],
        }
    }
    pub(crate) fn next_block(&mut self) -> Result<Option<(u8, u64)>, ReadError> {
        if self.tail.is_some() {
            return Ok(None);
        }
        match self.block()? {
            Block::End => {
                self.tail = Some(Tail::Clean);
                Ok(None)
            }
            Block::Torn => Ok(None),
            Block::Whole { kind, offset } => Ok(Some((kind, offset))),
        }
    }
    pub(crate) fn decode_payload<T: serde::de::DeserializeOwned>(
        &mut self,
        offset: u64,
    ) -> Result<T, ReadError> {
        decode(&self.payload, &mut self.scratch, offset)
    }
    #[must_use]
    pub fn schema(&self) -> Option<u32> {
        self.schema
    }
    #[must_use]
    pub fn tail(&self) -> Option<Tail> {
        self.tail
    }
    pub fn next_entry(&mut self) -> Result<Option<Entry>, ReadError> {
        match self.next_raw()? {
            Some(offset) => decode(&self.payload, &mut self.scratch, offset).map(Some),
            None => Ok(None),
        }
    }
    fn next_raw(&mut self) -> Result<Option<u64>, ReadError> {
        loop {
            if self.tail.is_some() {
                return Ok(None);
            }
            match self.block()? {
                Block::End => {
                    self.tail = Some(Tail::Clean);
                    return Ok(None);
                }
                Block::Torn => return Ok(None),
                Block::Whole { kind: block::ENTRY, offset } => return Ok(Some(offset)),
                Block::Whole { kind: block::HEADER, offset } => {
                    return Err(ReadError::Header { offset });
                }
                Block::Whole { kind, offset } if kind < block::ANCILLARY => {
                    return Err(ReadError::UnknownBlock { offset, kind });
                }
                Block::Whole { .. } => {}
            }
        }
    }
    fn each_entry(&mut self, threads: usize, mut each: impl FnMut(Entry)) -> Result<(), ReadError> {
        let threads = threads.max(1);
        if threads == 1 {
            while let Some(e) = self.next_entry()? {
                each(e);
            }
            return Ok(());
        }
        let mut batch = Vec::new();
        let mut blocks: Vec<(u64, usize, usize)> = Vec::new();
        loop {
            batch.clear();
            blocks.clear();
            while blocks.len() < BATCH {
                let Some(offset) = self.next_raw()? else { break };
                let start = batch.len();
                batch.extend_from_slice(&self.payload);
                blocks.push((offset, start, batch.len()));
            }
            if blocks.is_empty() {
                return Ok(());
            }
            let per = blocks.len().div_ceil(threads);
            let batch = &batch;
            let decoded: Vec<Vec<Result<Entry, ReadError>>> = std::thread::scope(|scope| {
                let workers: Vec<_> = blocks
                    .chunks(per)
                    .map(|part| {
                        scope.spawn(move || {
                            let mut scratch = vec![0u8; 4096];
                            part.iter()
                                .map(|&(offset, a, b)| decode(&batch[a..b], &mut scratch, offset))
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect();
                workers
                    .into_iter()
                    .map(|w| w.join().unwrap_or_else(|p| std::panic::resume_unwind(p)))
                    .collect()
            });
            for e in decoded.into_iter().flatten() {
                each(e?);
            }
        }
    }
    fn block(&mut self) -> Result<Block, ReadError> {
        let start = self.offset;
        let mut header = [0u8; BLOCK_HEADER_LEN];
        let n = read_full(&mut self.inner, &mut header)?;
        self.offset += n as u64;
        if n == 0 {
            return Ok(Block::End);
        }
        if n < BLOCK_HEADER_LEN {
            return Ok(self.torn(start, TornReason::Header));
        }
        let len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
        let crc = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        let kind = header[8];
        if len > MAX_BLOCK_LEN || kind == 0 {
            return self.bad(start);
        }
        let want = len as usize;
        let mut got = 0;
        while got < want {
            let step = (want - got).min(1 << 20);
            self.payload.resize(got + step, 0);
            let n = read_full(&mut self.inner, &mut self.payload[got..])?;
            got += n;
            if n < step {
                break;
            }
        }
        self.payload.truncate(got);
        self.offset += got as u64;
        if got < want {
            return Ok(self.torn(start, TornReason::Payload));
        }
        if block_crc(len, kind, &self.payload) != crc {
            return self.bad(start);
        }
        Ok(Block::Whole { kind, offset: start })
    }
    fn bad(&mut self, start: u64) -> Result<Block, ReadError> {
        let mut rest = Vec::new();
        self.inner.read_to_end(&mut rest)?;
        self.offset += rest.len() as u64;
        if rest.iter().all(|&b| b == 0) {
            Ok(self.torn(start, TornReason::Checksum))
        } else {
            Err(ReadError::Corrupt { offset: start })
        }
    }
    fn torn(&mut self, start: u64, reason: TornReason) -> Block {
        self.tail = Some(Tail::Torn { offset: start, bytes: self.offset - start, reason });
        Block::Torn
    }
}
impl<R: Read> Iterator for Reader<R> {
    type Item = Result<Entry, ReadError>;
    fn next(&mut self) -> Option<Self::Item> {
        self.next_entry().transpose()
    }
}
fn decode<T: serde::de::DeserializeOwned>(
    payload: &[u8],
    scratch: &mut [u8],
    offset: u64,
) -> Result<T, ReadError> {
    ciborium::de::from_reader_with_buffer(payload, scratch)
        .map_err(|e| ReadError::Decode { offset, message: e.to_string() })
}
fn read_full(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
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
#[derive(Debug, Clone, PartialEq)]
pub struct History {
    pub schema: Option<u32>,
    pub entries: Vec<Entry>,
    pub tail: Tail,
}
const BATCH: usize = 16384;
fn default_threads() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
}
pub fn read(input: impl Read) -> Result<History, ReadError> {
    read_with(input, default_threads())
}
pub fn read_with(input: impl Read, threads: usize) -> Result<History, ReadError> {
    let mut r = Reader::new(input)?;
    let mut entries = Vec::new();
    r.each_entry(threads, |e| entries.push(e))?;
    Ok(History { schema: r.schema, entries, tail: r.tail.unwrap_or(Tail::Clean) })
}
pub fn read_path(path: impl AsRef<Path>) -> Result<History, ReadError> {
    read(io::BufReader::with_capacity(1 << 20, File::open(path)?))
}
pub fn fold_reader<F: Fold>(input: impl Read, fold: F) -> Result<(F::Output, Tail), ReadError> {
    fold_reader_with(input, fold, default_threads())
}
pub fn fold_reader_with<F: Fold>(
    input: impl Read,
    mut fold: F,
    threads: usize,
) -> Result<(F::Output, Tail), ReadError> {
    let mut r = Reader::new(input)?;
    r.each_entry(threads, |e| fold.step(&e))?;
    Ok((fold.finish(), r.tail.unwrap_or(Tail::Clean)))
}
