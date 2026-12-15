use crate::core::{Entry, Hard};
use driver::buggify::Buggify;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[derive(Debug)]
pub enum Recovery {
    Corrupt(String),
    Io(io::Error),
}
pub struct Files {
    dir: PathBuf,
    log: File,
    entries: u64,
    sync: bool,
    defects: Option<Arc<Buggify>>,
}
fn record(json: &str) -> String {
    format!("{:08x} {json}\n", crc32c::crc32c(json.as_bytes()))
}
fn parse(line: &str, check: bool) -> Option<&str> {
    let (crc, json) = line.split_once(' ')?;
    let crc = u32::from_str_radix(crc, 16).ok()?;
    (!check || crc32c::crc32c(json.as_bytes()) == crc).then_some(json)
}
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}
impl Files {
    pub fn open(
        dir: &Path,
        sync: bool,
        defects: Option<Arc<Buggify>>,
    ) -> Result<(Files, Hard), Recovery> {
        fs::create_dir_all(dir).map_err(Recovery::Io)?;
        let check = !defects.as_ref().is_some_and(|b| b.fire("skip-crc"));
        let mut hard = Hard::default();
        match fs::read(dir.join("hard")) {
            Ok(bytes) => {
                let text = String::from_utf8(bytes)
                    .map_err(|_| Recovery::Corrupt("hard state is not text".into()))?;
                let json = parse(text.trim_end(), check)
                    .ok_or_else(|| Recovery::Corrupt("hard state fails its crc".into()))?;
                let (term, voted_for): (u64, Option<u32>) = serde_json::from_str(json)
                    .map_err(|e| Recovery::Corrupt(format!("hard state: {e}")))?;
                hard.term = term;
                hard.voted_for = voted_for;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(Recovery::Io(e)),
        }
        let path = dir.join("log");
        if path.exists() {
            let text = fs::read(&path).map_err(Recovery::Io)?;
            let complete = text.ends_with(b"\n");
            let mut lines: Vec<&[u8]> = text.split(|b| *b == b'\n').collect();
            if complete {
                lines.pop();
            }
            for (i, line) in lines.iter().enumerate() {
                let last = i + 1 == lines.len();
                let line = std::str::from_utf8(line).ok();
                match line
                    .and_then(|l| parse(l, check))
                    .and_then(|j| serde_json::from_str::<Entry>(j).ok())
                {
                    Some(e) if !(last && !complete) => hard.log.push(e),
                    _ if last => {}
                    _ => {
                        return Err(Recovery::Corrupt(format!(
                            "log record {} fails its crc",
                            i + 1
                        )));
                    }
                }
            }
        }
        let mut files = Files {
            dir: dir.to_path_buf(),
            log: OpenOptions::new().create(true).append(true).open(&path).map_err(Recovery::Io)?,
            entries: 0,
            sync,
            defects,
        };
        let entries = hard.log.clone();
        files.rewrite(&entries).map_err(Recovery::Io)?;
        Ok((files, hard))
    }
    fn syncs(&self) -> bool {
        self.sync && !self.defects.as_ref().is_some_and(|b| b.fire("skip-fsync"))
    }
    pub fn hard(&mut self, term: u64, voted_for: Option<u32>) -> io::Result<()> {
        let json = serde_json::to_string(&(term, voted_for)).map_err(io::Error::other)?;
        let tmp = self.dir.join("hard.tmp");
        let mut f = File::create(&tmp)?;
        f.write_all(record(&json).as_bytes())?;
        if self.syncs() {
            f.sync_all()?;
        }
        fs::rename(&tmp, self.dir.join("hard"))?;
        if self.syncs() {
            sync_dir(&self.dir)?;
        }
        Ok(())
    }
    pub fn log(&mut self, after: u64, entries: &[Entry], all: &[Entry]) -> io::Result<()> {
        if after == self.entries {
            let mut buf = String::new();
            for e in entries {
                buf.push_str(&record(&serde_json::to_string(e).map_err(io::Error::other)?));
            }
            self.log.write_all(buf.as_bytes())?;
            if self.syncs() {
                self.log.sync_data()?;
            }
            self.entries += entries.len() as u64;
            return Ok(());
        }
        self.rewrite(all)
    }
    fn rewrite(&mut self, all: &[Entry]) -> io::Result<()> {
        let tmp = self.dir.join("log.tmp");
        let mut f = File::create(&tmp)?;
        for e in all {
            f.write_all(record(&serde_json::to_string(e).map_err(io::Error::other)?).as_bytes())?;
        }
        if self.syncs() {
            f.sync_all()?;
        }
        fs::rename(&tmp, self.dir.join("log"))?;
        if self.syncs() {
            sync_dir(&self.dir)?;
        }
        self.log = OpenOptions::new().append(true).open(self.dir.join("log"))?;
        self.entries = all.len() as u64;
        Ok(())
    }
}
