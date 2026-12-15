use crate::model::{FsEvent, ORPHANS};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
#[derive(Debug)]
pub(crate) struct Feeder {
    root: PathBuf,
    next_saved: u64,
}
impl Feeder {
    pub(crate) fn new(root: impl Into<PathBuf>) -> Feeder {
        Feeder { root: root.into(), next_saved: 0 }
    }
    pub(crate) fn at(&self, path: &str) -> PathBuf {
        if path.is_empty() { self.root.clone() } else { self.root.join(path) }
    }
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }
    fn save(&mut self, path: &str) -> io::Result<String> {
        fs::create_dir_all(self.root.join(ORPHANS))?;
        loop {
            let name = self.next_saved.to_string();
            self.next_saved += 1;
            match fs::hard_link(self.at(path), self.root.join(ORPHANS).join(&name)) {
                Ok(()) => return Ok(name),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
    }
    pub(crate) fn create(&mut self, path: &str) -> io::Result<(File, FsEvent)> {
        let f = OpenOptions::new().read(true).write(true).create_new(true).open(self.at(path))?;
        Ok((f, FsEvent::Create { path: path.into() }))
    }
    pub(crate) fn mkdir(&mut self, path: &str) -> io::Result<FsEvent> {
        fs::create_dir(self.at(path))?;
        Ok(FsEvent::Mkdir { path: path.into() })
    }
    pub(crate) fn rmdir(&mut self, path: &str) -> io::Result<FsEvent> {
        fs::remove_dir(self.at(path))?;
        Ok(FsEvent::Rmdir { path: path.into() })
    }
    pub(crate) fn link(&mut self, from: &str, to: &str) -> io::Result<FsEvent> {
        fs::hard_link(self.at(from), self.at(to))?;
        Ok(FsEvent::Link { from: from.into(), to: to.into() })
    }
    pub(crate) fn unlink(&mut self, path: &str) -> io::Result<FsEvent> {
        if fs::symlink_metadata(self.at(path))?.is_dir() {
            return Err(io::Error::from_raw_os_error(21));
        }
        let saved = self.save(path)?;
        if let Err(e) = fs::remove_file(self.at(path)) {
            let _ = fs::remove_file(self.root.join(ORPHANS).join(&saved));
            return Err(e);
        }
        Ok(FsEvent::Unlink { path: path.into(), saved })
    }
    pub(crate) fn rename(&mut self, from: &str, to: &str) -> io::Result<FsEvent> {
        let src = fs::symlink_metadata(self.at(from))?;
        let saved = match fs::symlink_metadata(self.at(to)) {
            Ok(dst) if dst.is_file() && (dst.dev(), dst.ino()) != (src.dev(), src.ino()) => {
                if src.is_dir() {
                    return Err(io::Error::from_raw_os_error(20));
                }
                Some(self.save(to)?)
            }
            _ => None,
        };
        if let Err(e) = fs::rename(self.at(from), self.at(to)) {
            if let Some(s) = &saved {
                let _ = fs::remove_file(self.root.join(ORPHANS).join(s));
            }
            return Err(e);
        }
        Ok(FsEvent::Rename { from: from.into(), to: to.into(), saved })
    }
    pub(crate) fn write(
        &mut self,
        file: &File,
        path: &str,
        offset: u64,
        data: &[u8],
    ) -> io::Result<FsEvent> {
        let size = file.metadata()?.len();
        let n = (data.len() as u64).min(size.saturating_sub(offset));
        let mut old = vec![0; usize::try_from(n).map_err(io::Error::other)?];
        file.read_exact_at(&mut old, offset)?;
        file.write_all_at(data, offset)?;
        Ok(FsEvent::Write { path: path.into(), offset, data: data.to_vec(), old })
    }
    pub(crate) fn damage(&mut self, path: &str, offset: u64, after: &[u8]) -> io::Result<FsEvent> {
        let f = std::fs::OpenOptions::new().read(true).write(true).open(self.at(path))?;
        let mut before = vec![0; after.len()];
        f.read_exact_at(&mut before, offset)?;
        f.write_all_at(after, offset)?;
        Ok(FsEvent::Damage { path: path.into(), offset, before, after: after.to_vec() })
    }
    pub(crate) fn read(&self, path: &str, range: std::ops::Range<u64>) -> io::Result<Vec<u8>> {
        let f = std::fs::File::open(self.at(path))?;
        let mut buf = vec![0; usize::try_from(range.end - range.start).map_err(io::Error::other)?];
        f.read_exact_at(&mut buf, range.start)?;
        Ok(buf)
    }
    pub(crate) fn truncate(&mut self, file: &File, path: &str, size: u64) -> io::Result<FsEvent> {
        let before = file.metadata()?.len();
        let mut cut =
            vec![0; usize::try_from(before.saturating_sub(size)).map_err(io::Error::other)?];
        if !cut.is_empty() {
            file.read_exact_at(&mut cut, size)?;
        }
        file.set_len(size)?;
        Ok(FsEvent::Truncate { path: path.into(), size, cut })
    }
    pub(crate) fn release(&self, names: &[String]) -> io::Result<()> {
        for name in names {
            fs::remove_file(self.root.join(ORPHANS).join(name))?;
        }
        Ok(())
    }
}
