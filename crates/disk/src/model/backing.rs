use super::event::{ExistingEntry, FsEvent};
use super::{ORPHANS, STAGING};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
#[derive(Debug, Clone)]
pub struct Backing {
    root: PathBuf,
    next_saved: u64,
}
impl Backing {
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Backing {
        Backing { root: root.into(), next_saved: 0 }
    }
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }
    fn at(&self, path: &str) -> PathBuf {
        if path.is_empty() { self.root.clone() } else { self.root.join(path) }
    }
    pub fn scan(&self) -> io::Result<Vec<FsEvent>> {
        let mut out = Vec::new();
        let mut seen: BTreeMap<(u64, u64), String> = BTreeMap::new();
        let mut stack = vec![String::new()];
        while let Some(dir) = stack.pop() {
            let mut names: Vec<String> = fs::read_dir(self.at(&dir))?
                .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
                .collect::<io::Result<_>>()?;
            names.sort();
            let mut subdirs = Vec::new();
            for name in names {
                if dir.is_empty() && (name == ORPHANS || name == STAGING) {
                    continue;
                }
                let path = if dir.is_empty() { name } else { format!("{dir}/{name}") };
                let meta = fs::symlink_metadata(self.at(&path))?;
                let entry = if meta.is_dir() {
                    subdirs.push(path.clone());
                    ExistingEntry::Dir
                } else if meta.is_file() {
                    match seen.get(&(meta.dev(), meta.ino())) {
                        Some(of) => ExistingEntry::Link { of: of.clone() },
                        None => {
                            seen.insert((meta.dev(), meta.ino()), path.clone());
                            ExistingEntry::File { size: meta.len() }
                        }
                    }
                } else {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        format!("{path:?} is neither a file nor a directory"),
                    ));
                };
                out.push(FsEvent::Existing { path, entry });
            }
            stack.extend(subdirs.into_iter().rev());
        }
        Ok(out)
    }
    fn save(&mut self, path: &str) -> io::Result<String> {
        let name = self.next_saved.to_string();
        self.next_saved += 1;
        fs::create_dir_all(self.root.join(ORPHANS))?;
        fs::hard_link(self.at(path), self.root.join(ORPHANS).join(&name))?;
        Ok(name)
    }
    pub fn create(&mut self, path: &str) -> io::Result<FsEvent> {
        OpenOptions::new().write(true).create_new(true).open(self.at(path))?;
        Ok(FsEvent::Create { path: path.into() })
    }
    pub fn mkdir(&mut self, path: &str) -> io::Result<FsEvent> {
        fs::create_dir(self.at(path))?;
        Ok(FsEvent::Mkdir { path: path.into() })
    }
    pub fn rmdir(&mut self, path: &str) -> io::Result<FsEvent> {
        fs::remove_dir(self.at(path))?;
        Ok(FsEvent::Rmdir { path: path.into() })
    }
    pub fn link(&mut self, from: &str, to: &str) -> io::Result<FsEvent> {
        fs::hard_link(self.at(from), self.at(to))?;
        Ok(FsEvent::Link { from: from.into(), to: to.into() })
    }
    pub fn unlink(&mut self, path: &str) -> io::Result<FsEvent> {
        if fs::symlink_metadata(self.at(path))?.is_dir() {
            return Err(io::Error::new(io::ErrorKind::IsADirectory, path.to_string()));
        }
        let saved = self.save(path)?;
        fs::remove_file(self.at(path))?;
        Ok(FsEvent::Unlink { path: path.into(), saved })
    }
    pub fn rename(&mut self, from: &str, to: &str) -> io::Result<FsEvent> {
        let src = fs::symlink_metadata(self.at(from))?;
        let saved = match fs::symlink_metadata(self.at(to)) {
            Ok(dst) if dst.is_file() && (dst.dev(), dst.ino()) != (src.dev(), src.ino()) => {
                if src.is_dir() {
                    return Err(io::Error::new(io::ErrorKind::NotADirectory, to.to_string()));
                }
                Some(self.save(to)?)
            }
            _ => None,
        };
        fs::rename(self.at(from), self.at(to))?;
        Ok(FsEvent::Rename { from: from.into(), to: to.into(), saved })
    }
    pub fn write(&mut self, path: &str, offset: u64, data: &[u8]) -> io::Result<FsEvent> {
        let mut f = OpenOptions::new().read(true).write(true).open(self.at(path))?;
        let size = f.metadata()?.len();
        let n = (data.len() as u64).min(size.saturating_sub(offset));
        let mut old = vec![0; n as usize];
        f.seek(SeekFrom::Start(offset))?;
        f.read_exact(&mut old)?;
        f.seek(SeekFrom::Start(offset))?;
        f.write_all(data)?;
        Ok(FsEvent::Write { path: path.into(), offset, data: data.to_vec(), old })
    }
    pub fn truncate(&mut self, path: &str, size: u64) -> io::Result<FsEvent> {
        let mut f = OpenOptions::new().read(true).write(true).open(self.at(path))?;
        let before = f.metadata()?.len();
        let mut cut = vec![0; before.saturating_sub(size) as usize];
        if !cut.is_empty() {
            f.seek(SeekFrom::Start(size))?;
            f.read_exact(&mut cut)?;
        }
        f.set_len(size)?;
        Ok(FsEvent::Truncate { path: path.into(), size, cut })
    }
    pub fn damage(&mut self, path: &str, offset: u64, after: &[u8]) -> io::Result<FsEvent> {
        let mut f = OpenOptions::new().read(true).write(true).open(self.at(path))?;
        let mut before = vec![0; after.len()];
        f.seek(SeekFrom::Start(offset))?;
        f.read_exact(&mut before)?;
        f.seek(SeekFrom::Start(offset))?;
        f.write_all(after)?;
        Ok(FsEvent::Damage { path: path.into(), offset, before, after: after.to_vec() })
    }
    pub fn evict(&mut self, path: &str, restore: &[(u64, Vec<u8>)]) -> io::Result<FsEvent> {
        let mut f = OpenOptions::new().write(true).open(self.at(path))?;
        for (offset, bytes) in restore {
            f.seek(SeekFrom::Start(*offset))?;
            f.write_all(bytes)?;
        }
        Ok(FsEvent::Evict { path: path.into() })
    }
    #[must_use]
    pub fn close(&self, path: &str) -> FsEvent {
        FsEvent::Release { path: path.into() }
    }
    pub fn release(&self, names: &[String]) -> io::Result<()> {
        for name in names {
            fs::remove_file(self.root.join(ORPHANS).join(name))?;
        }
        Ok(())
    }
}
