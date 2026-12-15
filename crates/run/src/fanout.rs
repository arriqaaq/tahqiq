use disk::classes::FileClasses;
use disk::model::{CrashRecord, ORPHANS};
use history::{Entry, Event, KillCause};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use types::{FsProfile, Incarnation, NodeId, Validity};
pub const CHILDREN: &str = "children";
pub const IMAGE: &str = "image";
pub const BRANCHES: &str = "branches";
pub const BRANCH: &str = "branch.cbor";
pub const PEERS: &str = "peers";
pub const PEER_STOPPED: &str = "fan-out-peer";
pub const EXEMPLARS: usize = 3;
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Branch {
    pub child: u64,
    pub incarnation: Incarnation,
    pub seed: u64,
    pub sector: u32,
    pub fs: FsProfile,
    pub record: CrashRecord,
    #[serde(default)]
    pub node: NodeId,
    #[serde(default)]
    pub cluster: bool,
    #[serde(default)]
    pub role: String,
}
impl Branch {
    pub fn write(&self, dir: &Path) -> Result<(), String> {
        let at = dir.join(BRANCH);
        let mut bytes = Vec::new();
        ciborium::into_writer(self, &mut bytes).map_err(|e| format!("{}: {e}", at.display()))?;
        std::fs::write(&at, bytes).map_err(|e| format!("{}: {e}", at.display()))
    }
    pub fn read(dir: &Path) -> Result<Branch, String> {
        let at = dir.join(BRANCH);
        let bytes = std::fs::read(&at).map_err(|e| format!("{}: {e}", at.display()))?;
        let b: Branch = ciborium::from_reader(bytes.as_slice())
            .map_err(|e| format!("{}: {e}", at.display()))?;
        b.fs.usable().map_err(|e| format!("{}: {e}", at.display()))?;
        Ok(b)
    }
}
pub fn choose(
    run: &Path,
    parent: &[Entry],
    fails: impl Fn(&[Entry]) -> bool,
) -> Result<Vec<Incarnation>, String> {
    let dir = run.join(BRANCHES);
    let Ok(rd) = std::fs::read_dir(&dir) else { return Ok(Vec::new()) };
    let mut crashes: Vec<(usize, String)> = Vec::new();
    for e in rd {
        let e = e.map_err(|e| e.to_string())?;
        let name = e.file_name().to_string_lossy().into_owned();
        let (node, inc) =
            crash_of(&name).ok_or_else(|| format!("{}: not a crash", e.path().display()))?;
        let at = parent
            .iter()
            .position(|e| {
                matches!(
                    & e.event, Event::PowerLoss { node : n, incarnation, .. } if * n ==
                    node && * incarnation == inc
                )
            })
            .unwrap_or(usize::MAX);
        crashes.push((at, name));
    }
    crashes.sort_unstable();
    let owes = |pre: &[Entry]| {
        pre.iter().any(|e| {
            matches!(
                & e.event, Event::Complete { completion, observed, .. } if completion
                .outcome == history::Outcome::Ok && observed.mops.iter()
                .any(history::Mop::is_write)
            )
        })
    };
    let mut chosen: Vec<(String, Incarnation)> = Vec::new();
    let mut roles: BTreeSet<String> = BTreeSet::new();
    for (_, name) in crashes {
        let first = dir.join(&name).join("0");
        let branch = Branch::read(&first)?;
        if roles.contains(&branch.role) {
            continue;
        }
        let pre = prefix(parent, &branch)?;
        if owes(&pre) && !fails(&pre) {
            roles.insert(branch.role.clone());
            chosen.push((name, branch.incarnation));
        }
    }
    let children = run.join(CHILDREN);
    let mut next = 0u64;
    for (name, _) in &chosen {
        let at = dir.join(name);
        let peers = at.join(PEERS);
        let mut ks: Vec<(u64, PathBuf)> = Vec::new();
        for k in std::fs::read_dir(&at).map_err(|e| e.to_string())? {
            let k = k.map_err(|e| e.to_string())?.path();
            if k == peers {
                continue;
            }
            let n = k
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.parse::<u64>().ok())
                .ok_or_else(|| format!("{}: not a child", k.display()))?;
            ks.push((n, k));
        }
        ks.sort_unstable();
        for (_, k) in ks {
            if peers.is_dir() {
                disk::serve::copy_tree(&peers, &k.join(PEERS))
                    .map_err(|e| format!("{}: {e}", k.display()))?;
            }
            let mut branch = Branch::read(&k)?;
            branch.child = next;
            branch.write(&k)?;
            std::fs::create_dir_all(&children).map_err(|e| e.to_string())?;
            let to = children.join(next.to_string());
            std::fs::rename(&k, &to)
                .map_err(|e| format!("keeping crash {name}'s image {}: {e}", k.display()))?;
            next += 1;
        }
    }
    std::fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(chosen.into_iter().map(|(_, inc)| inc).collect())
}
#[must_use]
pub fn crash_dir(node: Option<NodeId>, incarnation: Incarnation) -> String {
    match node {
        None => incarnation.0.to_string(),
        Some(n) => format!("{}-{}", n.0, incarnation.0),
    }
}
#[must_use]
pub fn crash_of(name: &str) -> Option<(NodeId, Incarnation)> {
    match name.split_once('-') {
        None => name.parse().ok().map(|i| (NodeId(0), Incarnation(i))),
        Some((n, i)) => Some((NodeId(n.parse().ok()?), Incarnation(i.parse().ok()?))),
    }
}
pub fn child_stream(child: u64) -> String {
    format!("fanout/child/{child}")
}
pub fn made(prefix: &[Entry]) -> Vec<history::Bytes> {
    prefix
        .iter()
        .filter_map(|e| match &e.event {
            Event::Invoke { intent, phase: types::Phase::Drive, .. } => Some(intent.clone()),
            _ => None,
        })
        .collect()
}
pub fn children(run: &Path) -> Result<Vec<(u64, PathBuf)>, String> {
    let dir = run.join(CHILDREN);
    let Ok(rd) = std::fs::read_dir(&dir) else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    for e in rd {
        let e = e.map_err(|e| e.to_string())?;
        let name = e.file_name().to_string_lossy().into_owned();
        let k: u64 = name.parse().map_err(|_| format!("{}: not a child", e.path().display()))?;
        out.push((k, e.path()));
    }
    out.sort();
    Ok(out)
}
pub fn prefix(parent: &[Entry], branch: &Branch) -> Result<Vec<Entry>, String> {
    let node = branch.node;
    let at = parent
        .iter()
        .position(|e| {
            matches!(
                & e.event, Event::PowerLoss { node : n, incarnation, .. } if * n == node
                && * incarnation == branch.incarnation
            )
        })
        .ok_or_else(|| {
            format!("the parent has no power loss of incarnation {}", branch.incarnation.0)
        })?;
    let mut out: Vec<Entry> = parent[..at].to_vec();
    let mut open: BTreeSet<u64> = BTreeSet::new();
    for e in &out {
        match &e.event {
            Event::Invoke { .. } => {
                open.insert(e.index);
            }
            Event::FaultOp { op, .. } if op.step == history::FaultStep::Invoke => {
                open.insert(e.index);
            }
            Event::Complete { invoke, .. }
            | Event::Abandon { invoke, .. }
            | Event::FaultOp {
                op: history::FaultOp { step: history::FaultStep::Complete { invoke }, .. },
                ..
            } => {
                open.remove(invoke);
            }
            _ => {}
        }
    }
    out.push(Entry {
        index: parent[at].index,
        time_ns: parent[at].time_ns,
        event: Event::PowerLoss {
            node,
            incarnation: branch.incarnation,
            seed: branch.seed,
            sector: u64::from(branch.sector),
            fs: branch.fs,
            image: crate::runner::encode(&branch.record),
        },
    });
    for e in &parent[at + 1..] {
        let resolved = match &e.event {
            Event::Launch { node: n, .. } if *n == node => break,
            Event::Complete { .. } | Event::Abandon { .. } | Event::FaultOp { .. }
                if branch.cluster =>
            {
                false
            }
            Event::Complete { invoke, .. }
            | Event::Abandon { invoke, .. }
            | Event::FaultOp {
                op: history::FaultOp { step: history::FaultStep::Complete { invoke }, .. },
                ..
            } => open.remove(invoke),
            Event::Exit { node: n, incarnation, .. } => {
                *n == node && *incarnation == branch.incarnation
            }
            Event::Note { node: Some(n), .. } => *n == node,
            _ => false,
        };
        if resolved {
            let index = out.len() as u64;
            out.push(Entry { index, time_ns: e.time_ns, event: e.event.clone() });
        }
    }
    if branch.cluster {
        abandon_open(&mut out, parent, &open);
    }
    Ok(out)
}
#[must_use]
pub fn writes_of(entries: &[Entry], invoke: u64) -> Vec<history::Mop> {
    record_of(entries, invoke).into_iter().filter(history::Mop::is_write).collect()
}
#[must_use]
pub fn record_of(entries: &[Entry], invoke: u64) -> Vec<history::Mop> {
    entries
        .iter()
        .find_map(|e| match &e.event {
            Event::Complete { invoke: i, observed, .. } if *i == invoke => {
                Some(observed.mops.clone())
            }
            Event::Abandon { invoke: i, recorded, .. } if *i == invoke => Some(recorded.clone()),
            _ => None,
        })
        .unwrap_or_default()
}
fn abandon_open(out: &mut Vec<Entry>, parent: &[Entry], open: &BTreeSet<u64>) {
    let calls: BTreeSet<u64> = out
        .iter()
        .filter(|e| open.contains(&e.index) && matches!(e.event, Event::Invoke { .. }))
        .map(|e| e.index)
        .collect();
    let time_ns = out.last().map_or(0, |e| e.time_ns);
    for invoke in calls {
        let recorded = writes_of(parent, invoke);
        let index = out.len() as u64;
        out.push(Entry {
            index,
            time_ns,
            event: Event::Abandon { invoke, deadline_ns: 0, recorded },
        });
    }
}
pub fn image_hash(dir: &Path) -> io::Result<String> {
    let mut h = blake3::Hasher::new();
    h.update(b"tahqiq/image/1\0");
    walk(dir, "", &mut h)?;
    Ok(h.finalize().to_hex().to_string())
}
fn walk(dir: &Path, rel: &str, h: &mut blake3::Hasher) -> io::Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<io::Result<_>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        if rel.is_empty() && name == ORPHANS {
            continue;
        }
        let path = if rel.is_empty() { name } else { format!("{rel}/{name}") };
        let meta = std::fs::symlink_metadata(e.path())?;
        h.update(path.as_bytes());
        h.update(b"\0");
        if meta.file_type().is_symlink() {
            h.update(b"l");
            h.update(std::fs::read_link(e.path())?.as_os_str().as_encoded_bytes());
            h.update(b"\0");
        } else if meta.is_dir() {
            h.update(b"d");
            walk(&e.path(), &path, h)?;
            h.update(b"\0end\0");
        } else {
            let bytes = std::fs::read(e.path())?;
            h.update(b"f");
            h.update(&(bytes.len() as u64).to_le_bytes());
            h.update(&bytes);
        }
    }
    Ok(())
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Bucket {
    pub config: String,
    pub shape: String,
    pub losses: BTreeSet<String>,
    pub pages: String,
    pub cause: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub role: String,
}
#[must_use]
pub fn pages_class(n: u64) -> &'static str {
    match n {
        0 => "0",
        1 => "1",
        2..=7 => "2-7",
        _ => "8+",
    }
}
#[must_use]
pub fn bucket(
    config: &str,
    record: &CrashRecord,
    classes: Option<&FileClasses>,
    cause: &str,
) -> Bucket {
    let class =
        |p: &str| classes.and_then(|c| c.class_of(p)).map_or_else(|| "other".to_string(), |c| c.0);
    let r = &record.report;
    let mut losses = BTreeSet::new();
    let mut pages = 0u64;
    for f in &r.files {
        let name = f.before.first().or(f.after.first()).map_or("", String::as_str);
        pages += (f.kept.len() + f.lost.len() + f.torn.len() + f.failed.len()) as u64;
        let lost = !f.lost.is_empty()
            || !f.torn.is_empty()
            || !f.failed.is_empty()
            || f.image_size < f.size
            || (f.after.is_empty() && !f.before.is_empty());
        if lost {
            losses.insert(class(name));
        }
    }
    for u in &r.undone {
        losses.insert(class(&u.path));
    }
    Bucket {
        config: config.to_string(),
        shape: r.shape.name().to_string(),
        losses,
        pages: pages_class(pages).to_string(),
        cause: cause.to_string(),
        role: String::new(),
    }
}
#[must_use]
pub fn cause(prefix: &[Entry], incarnation: Incarnation) -> String {
    cause_of(prefix, None, incarnation)
}
#[must_use]
pub fn cause_on(prefix: &[Entry], node: NodeId, incarnation: Incarnation) -> String {
    cause_of(prefix, Some(node), incarnation)
}
fn cause_of(prefix: &[Entry], node: Option<NodeId>, incarnation: Incarnation) -> String {
    prefix
        .iter()
        .rev()
        .find_map(|e| match &e.event {
            Event::Kill { node: n, incarnation: i, cause, .. }
                if *i == incarnation && node.is_none_or(|x| x == *n) =>
            {
                Some(match cause {
                    KillCause::Timer => "timer".to_string(),
                    KillCause::DiskOp => "disk-op".into(),
                    KillCause::ReadyTimeout => "ready-timeout".into(),
                    KillCause::Heal => "heal".into(),
                    KillCause::Abandon => "abandon".into(),
                    KillCause::Maintain => "maintain".into(),
                    KillCause::Shutdown => "shutdown".into(),
                    KillCause::Other(o) => o.clone(),
                })
            }
            _ => None,
        })
        .unwrap_or_else(|| "none".into())
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChildResult {
    pub child: u64,
    pub image: String,
    pub bucket: Bucket,
    pub validity: Option<Validity>,
    pub fingerprint: Option<types::Fingerprint>,
    pub error: Option<String>,
    #[serde(default)]
    pub properties: crate::properties::Ledger,
    #[serde(default)]
    pub coverage: crate::coverage::Coverage,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Buckets {
    pub buckets: BTreeMap<String, Counted>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counted {
    pub key: Option<Bucket>,
    pub children: u64,
    pub images: BTreeSet<String>,
    pub invalid: u64,
    pub exemplars: Vec<String>,
    #[serde(skip)]
    ranked: BTreeMap<(u64, u64), String>,
}
impl Buckets {
    pub fn add(&mut self, run: &str, index: u64, child: &ChildResult) {
        let name = serde_json::to_string(&child.bucket).unwrap_or_default();
        let b = self.buckets.entry(name).or_default();
        b.key = Some(child.bucket.clone());
        b.children += 1;
        b.images.insert(child.image.clone());
        if child.validity == Some(Validity::Invalid) {
            b.invalid += 1;
        }
        b.ranked.insert((index, child.child), format!("{run}/{}", child.child));
        while b.ranked.len() > EXEMPLARS {
            b.ranked.pop_last();
        }
        b.exemplars = b.ranked.values().cloned().collect();
    }
}
