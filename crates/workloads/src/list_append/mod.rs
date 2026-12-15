mod config;
mod exec;
mod generator;
use crate::keys::KeySpace;
use crate::session::Session;
pub use crate::value::CorruptRead;
use crate::value::{self, Corrupt, Expect, Header, Prev, WorkloadCode};
use crate::workload::{Analysis, ConfigError, Execution, Workload, WorkloadState};
pub use config::{Config, KeyDist, MAX_JUNK, MAX_PAD, Profile, Settings};
use generators::{BoxGen, GenExt, clients};
use history::Key;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use types::TxnId;
use wire::{Capabilities, OpKind};
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Via {
    Get,
    Locked,
    Scan,
    ScanReverse,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Step {
    Read { key: u64, via: Via },
    Append { key: u64, via: Via, pad: u32 },
    Delete { key: u64 },
    ScanAll,
    JunkPut { key: u64, n: u32, pad: u32 },
    JunkDelete { key: u64 },
    JunkScan { key: u64 },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intent {
    pub steps: Vec<Step>,
}
impl Intent {
    #[must_use]
    pub fn read_only(&self) -> bool {
        !self.steps.iter().any(|s| {
            matches!(
                s,
                Step::Append { .. }
                    | Step::Delete { .. }
                    | Step::JunkPut { .. }
                    | Step::JunkDelete { .. }
            )
        })
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Element {
    pub writer: TxnId,
    pub seq: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadList {
    pub key: Key,
    pub list: Option<Vec<Element>>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reads {
    pub reads: Vec<ReadList>,
    pub corrupt: Option<CorruptRead>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Paths {
    pub(crate) scan: bool,
    pub(crate) locked: bool,
    pub(crate) delete_range: bool,
}
#[derive(Debug)]
pub(crate) struct Inner {
    pub(crate) settings: Settings,
    pub(crate) mode: String,
    pub(crate) paths: Paths,
    pub(crate) weights: Vec<u64>,
}
#[derive(Debug, Clone)]
pub struct ListAppend {
    inner: Arc<Inner>,
}
impl ListAppend {
    #[must_use]
    pub fn settings(&self) -> &Settings {
        &self.inner.settings
    }
    #[must_use]
    pub fn mode(&self) -> &str {
        &self.inner.mode
    }
    fn space(&self) -> KeySpace<'_> {
        KeySpace { prefix: &self.inner.settings.prefix }
    }
    #[must_use]
    pub fn key(&self, id: u64) -> Vec<u8> {
        self.space().key(id)
    }
    #[must_use]
    pub fn key_id(&self, key: &[u8]) -> Option<u64> {
        self.space().id(key)
    }
    #[must_use]
    pub fn range(&self) -> (Vec<u8>, Vec<u8>) {
        self.space().range()
    }
    #[must_use]
    pub fn junk_key(&self, id: u64, n: u32) -> Vec<u8> {
        let mut k = self.key(id);
        k.extend_from_slice(format!("/j{n:04x}").as_bytes());
        k
    }
    #[must_use]
    pub fn junk_range(&self, id: u64) -> (Vec<u8>, Vec<u8>) {
        let mut lo = self.key(id);
        lo.extend_from_slice(b"/j");
        let mut hi = self.key(id);
        hi.extend_from_slice(b"/k");
        (lo, hi)
    }
    #[must_use]
    pub fn junk_of(&self, key: &[u8]) -> Option<(u64, u32)> {
        let at = key.len().checked_sub(6)?;
        let (list, tail) = key.split_at(at);
        let id = self.key_id(list)?;
        let s = std::str::from_utf8(tail.strip_prefix(b"/j")?).ok()?;
        let n = u32::from_str_radix(s, 16).ok()?;
        (self.junk_key(id, n) == key).then_some((id, n))
    }
    fn junk_code(id: u64, n: u32) -> u64 {
        (id << 16) | u64::from(n)
    }
    pub fn decode_junk(&self, key: &[u8], bytes: &[u8]) -> Result<Header, Corrupt> {
        let d = value::decode(bytes, Expect { workload: WorkloadCode::JUNK, key: None })?;
        match self.junk_of(key) {
            Some((id, n)) if ListAppend::junk_code(id, n) == d.header.key => {}
            _ => {
                return Err(Corrupt::WrongKey { found: d.header.key });
            }
        }
        if !d.body.is_empty() {
            return Err(Corrupt::BadBody);
        }
        Ok(d.header)
    }
    #[must_use]
    pub fn junk_header(id: u64, n: u32, writer: TxnId, seq: u32, prev: Option<Prev>) -> Header {
        Header {
            workload: WorkloadCode::JUNK,
            key: ListAppend::junk_code(id, n),
            writer,
            seq,
            prev,
        }
    }
    pub fn decode(&self, key: &[u8], bytes: &[u8]) -> Result<(Header, Vec<Element>), Corrupt> {
        let d = value::decode(bytes, Expect { workload: WorkloadCode::LIST_APPEND, key: None })?;
        if self.key(d.header.key) != key {
            return Err(Corrupt::WrongKey { found: d.header.key });
        }
        let list = decode_list(d.body).ok_or(Corrupt::BadBody)?;
        let own = Element { writer: d.header.writer, seq: d.header.seq };
        if list.last() != Some(&own) {
            return Err(Corrupt::BadBody);
        }
        Ok((d.header, list))
    }
    #[must_use]
    pub fn encode(&self, header: &Header, list: &[Element], pad: u32) -> Vec<u8> {
        value::encode(header, &encode_list(list), pad)
    }
}
fn encode_list(list: &[Element]) -> Vec<u8> {
    let mut b = Vec::with_capacity(4 + 12 * list.len());
    let n = u32::try_from(list.len()).unwrap_or(u32::MAX);
    b.extend_from_slice(&n.to_le_bytes());
    for e in list {
        b.extend_from_slice(&e.writer.0.to_le_bytes());
        b.extend_from_slice(&e.seq.to_le_bytes());
    }
    b
}
fn decode_list(b: &[u8]) -> Option<Vec<Element>> {
    let (n, rest) = b.split_first_chunk::<4>()?;
    let n = u32::from_le_bytes(*n) as usize;
    let (chunks, tail) = rest.as_chunks::<12>();
    if chunks.len() != n || !tail.is_empty() {
        return None;
    }
    Some(
        chunks
            .iter()
            .map(|c| {
                let (w, s) = c.split_at(8);
                Element {
                    writer: TxnId(u64::from_le_bytes(w.try_into().unwrap_or_default())),
                    seq: u32::from_le_bytes(s.try_into().unwrap_or_default()),
                }
            })
            .collect(),
    )
}
impl ListAppend {
    pub(crate) fn junk(&self) -> bool {
        self.inner.settings.junk > 0 && self.inner.paths.scan
    }
}
impl Workload for ListAppend {
    type Config = Config;
    type Intent = Intent;
    type Value = Reads;
    const NAME: &'static str = "list-append";
    fn smaller_values(config: &Config, intent: &Intent) -> Option<Intent> {
        let least = config.resolve().ok()?.pad_bytes[0];
        let mut out = intent.clone();
        for s in &mut out.steps {
            if let Step::Append { pad, .. } | Step::JunkPut { pad, .. } = s {
                *pad = (*pad).min(least);
            }
        }
        Some(out)
    }
    fn new(config: Config, offered: &Capabilities) -> Result<ListAppend, ConfigError> {
        let settings = config.resolve()?;
        let mode = settings
            .mode
            .clone()
            .or_else(|| offered.modes.iter().next().cloned())
            .unwrap_or_else(|| "rw".into());
        let paths = Paths {
            scan: offered.ops.contains(&OpKind::Scan),
            locked: offered.ops.contains(&OpKind::GetLocked),
            delete_range: offered.ops.contains(&OpKind::DeleteRange),
        };
        let weights = settings.weights().ok_or_else(|| ConfigError("key weights".into()))?;
        Ok(ListAppend { inner: Arc::new(Inner { settings, mode, paths, weights }) })
    }
    fn needs(&self) -> Capabilities {
        use OpKind::*;
        let mut ops: std::collections::BTreeSet<OpKind> =
            [Begin, Commit, Abort, Get, Put].into_iter().collect();
        if self.junk() {
            ops.insert(Scan);
            ops.insert(if self.inner.paths.delete_range { DeleteRange } else { Delete });
        }
        Capabilities {
            ops,
            autocommit: Default::default(),
            modes: [self.inner.mode.clone()].into_iter().collect(),
            controls: Default::default(),
        }
    }
    fn contract_mode(&self) -> String {
        self.inner.mode.clone()
    }
    fn clients(&self) -> Option<u32> {
        self.inner.settings.clients
    }
    fn generator(&self, _clients: u32) -> BoxGen<Intent> {
        clients(generator::ListAppendGen::new(Arc::clone(&self.inner))).boxed()
    }
    fn resumed(&self, _clients: u32, made: &[Intent]) -> Option<BoxGen<Intent>> {
        let g = generator::ListAppendGen::resumed(Arc::clone(&self.inner), made)?;
        Some(clients(g).boxed())
    }
    fn keys(&self, intent: &Intent) -> Vec<Key> {
        intent
            .steps
            .iter()
            .flat_map(|s| match *s {
                Step::Read { key, .. } | Step::Append { key, .. } | Step::Delete { key } => {
                    vec![Key(self.key(key))]
                }
                Step::JunkPut { key, n, .. } => vec![Key(self.junk_key(key, n))],
                Step::JunkDelete { key } | Step::JunkScan { key } => {
                    (0..self.inner.settings.junk).map(|n| Key(self.junk_key(key, n))).collect()
                }
                Step::ScanAll => vec![],
            })
            .collect()
    }
    fn settle(&self) -> Option<Intent> {
        Some(Intent { steps: vec![Step::Read { key: 0, via: Via::Get }] })
    }
    fn recovery(&self, state: &WorkloadState) -> Vec<Intent> {
        let ids: Vec<u64> = state.keys().iter().filter_map(|k| self.key_id(&k.0)).collect();
        let mut out: Vec<Intent> = ids
            .chunks(self.inner.settings.recovery_batch as usize)
            .map(|c| Intent {
                steps: c.iter().map(|&key| Step::Read { key, via: Via::Get }).collect(),
            })
            .collect();
        if self.inner.paths.scan {
            out.push(Intent { steps: vec![Step::ScanAll] });
        }
        out
    }
    fn read_only(&self, intent: &Intent) -> bool {
        intent.read_only()
    }
    fn execute<S: Session>(
        &self,
        session: &mut S,
        txn: TxnId,
        intent: &Intent,
    ) -> impl Future<Output = Execution<Reads>> + Send {
        exec::execute(self, session, txn, intent)
    }
    fn ballast_key(&self, n: u64) -> Option<Vec<u8>> {
        self.space().beside(n)
    }
    fn analysis(&self) -> Analysis {
        let mut analyzers: Vec<String> =
            ["list-append", "survival", "values"].map(String::from).to_vec();
        if self.junk() {
            analyzers.push("scans".into());
        }
        Analysis { analyzers, check_models: self.inner.settings.check_models.clone() }
    }
}
