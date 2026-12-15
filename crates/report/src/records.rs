use history::Entry;
use run::failure::FailureFile;
use run::{Manifest, RunResult};
use std::path::Path;
#[derive(Debug, Clone, PartialEq)]
pub struct Journal {
    pub node: u32,
    pub records: Vec<disk::journal::Record>,
    pub torn: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Log {
    pub process: String,
    pub lines: u64,
    pub tail: Vec<u8>,
    pub cut: u64,
}
pub const LOG_LINES: usize = 40;
pub const LOG_BYTES: usize = 8 * 1024;
pub const SUBRUNS: usize = 256;
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Records {
    pub name: String,
    pub manifest: Option<Manifest>,
    pub result: Option<RunResult>,
    pub history: Vec<Entry>,
    pub torn: Option<String>,
    pub journals: Vec<Journal>,
    pub failure: Option<FailureFile>,
    pub logs: Vec<Log>,
    pub subruns: Vec<String>,
    pub more_subruns: u64,
    pub problems: Vec<String>,
}
fn numbered(dir: &Path, rel: &str, problems: &mut Vec<String>) -> Vec<(u32, std::path::PathBuf)> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            problems.push(format!("{rel}: cannot be listed: {e}"));
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for e in entries {
        let e = match e {
            Ok(e) => e,
            Err(e) => {
                problems.push(format!("{rel}: an entry cannot be read: {e}"));
                continue;
            }
        };
        let Some(n) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        match e.file_type() {
            Ok(t) if t.is_dir() => out.push((n, e.path())),
            Ok(_) => {}
            Err(err) => problems.push(format!("{rel}/{n}: {err}")),
        }
    }
    out.sort();
    out
}
#[derive(Debug, Default)]
struct Tail {
    total: u64,
    newlines: std::collections::VecDeque<u64>,
    count: u64,
    last: std::collections::VecDeque<u8>,
}
impl Tail {
    fn feed(&mut self, bytes: &[u8]) {
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'\n' {
                self.count += 1;
                self.newlines.push_back(self.total + i as u64);
                if self.newlines.len() > LOG_LINES + 1 {
                    self.newlines.pop_front();
                }
            }
        }
        self.total += bytes.len() as u64;
        let from = bytes.len().saturating_sub(LOG_BYTES + 1);
        self.last.extend(&bytes[from..]);
        while self.last.len() > LOG_BYTES + 1 {
            self.last.pop_front();
        }
    }
    fn finish(self) -> (u64, Vec<u8>, u64) {
        let ends_in_newline = self.newlines.back().is_some_and(|&o| o + 1 == self.total);
        let end = self.total - u64::from(ends_in_newline);
        if end == 0 {
            return (0, Vec::new(), 0);
        }
        let lines = self.count - u64::from(ends_in_newline) + 1;
        let before: Vec<u64> = self.newlines.iter().copied().filter(|&o| o < end).collect();
        let start =
            if before.len() >= LOG_LINES { before[before.len() - LOG_LINES] + 1 } else { 0 };
        let span = end - start;
        let mut last: Vec<u8> = self.last.into_iter().collect();
        if ends_in_newline {
            last.pop();
        }
        let keep = usize::try_from(span).unwrap_or(usize::MAX).min(LOG_BYTES).min(last.len());
        let mut kept = &last[last.len() - keep..];
        if (keep as u64) < span {
            while let Some((&b, rest)) = kept.split_first() {
                if b & 0xC0 != 0x80 {
                    break;
                }
                kept = rest;
            }
        }
        (lines, kept.to_vec(), span - kept.len() as u64)
    }
}
fn read_log(path: &Path) -> std::io::Result<(u64, Vec<u8>, u64)> {
    use std::io::Read as _;
    let mut f = std::fs::File::open(path)?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut t = Tail::default();
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        t.feed(&buf[..n]);
    }
    Ok(t.finish())
}
fn subruns(dir: &Path, problems: &mut Vec<String>) -> Vec<String> {
    fn kind(p: &Path) -> Result<Option<bool>, std::io::Error> {
        match std::fs::metadata(p) {
            Ok(m) => Ok(Some(m.is_dir())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn walk(at: &Path, rel: &str, depth: u32, out: &mut Vec<String>, problems: &mut Vec<String>) {
        if depth > 4 {
            return;
        }
        let entries = match std::fs::read_dir(at) {
            Ok(e) => e,
            Err(e) => {
                problems.push(format!("{rel}: cannot be listed: {e}"));
                return;
            }
        };
        let mut names: Vec<(String, std::path::PathBuf)> = Vec::new();
        for e in entries {
            match e {
                Ok(e) => match (e.file_name().into_string(), kind(&e.path())) {
                    (Ok(name), Ok(Some(true))) => names.push((name, e.path())),
                    (_, Ok(Some(false) | None)) => {}
                    (Err(name), Ok(Some(true))) => {
                        problems.push(format!(
                            "{rel}/{}: a directory whose name is not UTF-8, not read",
                            name.to_string_lossy()
                        ));
                    }
                    (name, Err(err)) => {
                        problems.push(format!(
                            "{rel}/{}: {err}",
                            name.unwrap_or_else(|n| n.to_string_lossy().into_owned())
                        ));
                    }
                },
                Err(err) => {
                    problems.push(format!("{rel}: an entry cannot be read: {err}"));
                }
            }
        }
        names.sort();
        for (name, path) in names {
            let r = format!("{rel}/{name}");
            match kind(&path.join("manifest.toml")) {
                Ok(Some(false)) => out.push(r.clone()),
                Ok(_) => {}
                Err(err) => problems.push(format!("{r}/manifest.toml: {err}")),
            }
            walk(&path, &r, depth + 1, out, problems);
        }
    }
    let mut out = Vec::new();
    for top in [run::fanout::CHILDREN, "enumerate", "reproduce", "shrink"] {
        let at = dir.join(top);
        match kind(&at) {
            Ok(Some(true)) => walk(&at, top, 1, &mut out, problems),
            Ok(_) => {}
            Err(err) => problems.push(format!("{top}: {err}")),
        }
    }
    out
}
fn read_result(dir: &Path, problems: &mut Vec<String>) -> Option<RunResult> {
    let path = dir.join("result.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            problems.push(format!("result.json: {e}"));
            return None;
        }
    };
    match serde_json::from_str::<RunResult>(&text) {
        Ok(r) => Some(r),
        Err(strict) => {
            let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&text) else {
                problems.push(format!("result.json: {strict}"));
                return None;
            };
            if let Some(fs) = v.get_mut("failures").and_then(|f| f.as_array_mut()) {
                for (i, f) in fs.iter_mut().enumerate() {
                    if serde_json::from_value::<run::checker::Failure>(f.clone()).is_ok() {
                        continue;
                    }
                    for field in ["linear", "certificate", "validation"] {
                        if f.as_object_mut().and_then(|o| o.remove(field)).is_some() {
                            problems.push(format!(
                                "result.json: finding {i}'s {field} is of a shape this build \
                                 does not read; left out"
                            ));
                        }
                        if serde_json::from_value::<run::checker::Failure>(f.clone()).is_ok() {
                            break;
                        }
                    }
                }
            }
            match serde_json::from_value::<RunResult>(v) {
                Ok(r) => Some(r),
                Err(_) => {
                    problems.push(format!("result.json: {strict}"));
                    None
                }
            }
        }
    }
}
impl Records {
    pub fn read(dir: &Path) -> Result<Records, String> {
        if !dir.is_dir() {
            return Err(format!("{}: not a run directory", dir.display()));
        }
        let mut r = Records::default();
        let canonical = dir.canonicalize().ok();
        let relative = |e: String| -> String {
            let mut e = e;
            for d in std::iter::once(dir.to_path_buf()).chain(canonical.clone()) {
                let shown = d.display().to_string();
                if !shown.is_empty() {
                    e = e.replace(&format!("{shown}/"), "").replace(&shown, ".");
                }
            }
            e
        };
        match Manifest::read(dir) {
            Ok(m) => r.manifest = Some(m),
            Err(e) => r.problems.push(relative(format!("manifest.toml: {e}"))),
        }
        let mut problems = Vec::new();
        r.result = read_result(dir, &mut problems);
        r.problems.extend(problems.into_iter().map(&relative));
        match history::file::read_path(dir.join("history.wh")) {
            Ok(h) => {
                if let history::Tail::Torn { offset, bytes, reason } = h.tail {
                    r.torn = Some(format!(
                        "torn at byte {offset} ({bytes} bytes discarded): {reason:?}"
                    ));
                }
                r.history = h.entries;
            }
            Err(e) => r.problems.push(relative(format!("history.wh: {e}"))),
        }
        if dir.join(run::failure::FILE).is_file() {
            match FailureFile::read(dir) {
                Ok(f) => r.failure = Some(f),
                Err(e) => r.problems.push(relative(e)),
            }
        }
        r.name = r
            .manifest
            .as_ref()
            .map(|m| m.seed.clone())
            .or_else(|| r.result.as_ref().map(|x| x.seed.clone()))
            .or_else(|| {
                canonical
                    .as_ref()
                    .and_then(|c| c.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_default();
        let mut problems = Vec::new();
        for (node, at) in numbered(&dir.join("nodes"), "nodes", &mut problems) {
            let path = at.join("journal.wj");
            if path.is_file() {
                match std::fs::File::open(&path).and_then(disk::journal::read) {
                    Ok((records, t)) => {
                        r.journals.push(Journal {
                            node,
                            records,
                            torn: t == disk::journal::Tail::Torn,
                        });
                    }
                    Err(e) => problems.push(format!("nodes/{node}/journal.wj: {e}")),
                }
            }
        }
        for (what, place) in [("node", "nodes"), ("client", "clients")] {
            for (n, at) in numbered(&dir.join(place), place, &mut problems) {
                let mut logs: Vec<(String, String, std::path::PathBuf)> = Vec::new();
                for name in ["stderr", "log"] {
                    logs.push((
                        format!("{what} {n} {name}"),
                        format!("{place}/{n}/{name}"),
                        at.join(name),
                    ));
                }
                let incs = format!("{place}/{n}/incarnations");
                for (i, inc) in numbered(&at.join("incarnations"), &incs, &mut problems) {
                    for name in ["stderr", "log"] {
                        logs.push((
                            format!("{what} {n} incarnation {i} {name}"),
                            format!("{incs}/{i}/{name}"),
                            inc.join(name),
                        ));
                    }
                }
                for (process, rel, path) in logs {
                    if !path.is_file() {
                        continue;
                    }
                    match read_log(&path) {
                        Ok((lines, tail, cut)) => {
                            r.logs.push(Log { process, lines, tail, cut });
                        }
                        Err(e) => problems.push(format!("{rel}: {e}")),
                    }
                }
            }
        }
        r.problems.extend(problems.into_iter().map(&relative));
        let mut problems = Vec::new();
        let mut runs = subruns(dir, &mut problems);
        r.problems.extend(problems.into_iter().map(&relative));
        if runs.len() > SUBRUNS {
            r.more_subruns = runs.len() as u64;
            runs.truncate(SUBRUNS);
        }
        r.subruns = runs;
        Ok(r)
    }
}
