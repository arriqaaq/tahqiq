use super::plan::{CrashPlan, CrashReport, ImageEntry};
use super::state::{Inode, Kind, StableModel};
use super::{ORPHANS, PAGE, STAGING};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;
impl StableModel {
    pub fn apply(&self, plan: &CrashPlan, backing: &Path) -> io::Result<CrashReport> {
        if !self.fits(plan) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, self.misfit(plan)));
        }
        let image = self.image(plan);
        let staging = backing.join(STAGING);
        if staging.exists() {
            fs::remove_dir_all(&staging)?;
        }
        fs::create_dir(&staging)?;
        let current = self.current.paths();
        let mut source: BTreeMap<Inode, String> = BTreeMap::new();
        for (path, node) in &current {
            source.entry(*node).or_insert_with(|| path.clone());
        }
        for (name, saved) in self.saved.iter().filter(|(_, s)| !s.released) {
            source.entry(saved.node).or_insert_with(|| format!("{ORPHANS}/{name}"));
        }
        let staged = |f: Inode| staging.join(f.0.to_string());
        for entry in image.entries.values() {
            if let ImageEntry::File { file, .. } = entry
                && !staged(*file).exists()
            {
                let from = source.get(file).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, format!("no copy of file {}", file.0))
                })?;
                fs::hard_link(backing.join(from), staged(*file))?;
            }
        }
        for (path, node) in current.iter().rev() {
            match self.kinds[node] {
                Kind::File => fs::remove_file(backing.join(path))?,
                Kind::Dir => fs::remove_dir(backing.join(path))?,
            }
        }
        let orphans = backing.join(ORPHANS);
        if orphans.exists() {
            fs::remove_dir_all(&orphans)?;
        }
        for fp in &plan.files {
            let path = staged(fp.file);
            if !path.exists() {
                continue;
            }
            let st = &self.files[&fp.file];
            let mut f = OpenOptions::new().write(true).open(&path)?;
            let sector = plan.sector as usize;
            for pp in &fp.pages {
                let Some(page) = st.pages.get(&pp.page) else { continue };
                for s in 0..(PAGE as usize / sector) {
                    if pp.fate.keeps_sector(s) {
                        continue;
                    }
                    let c = pp.older_of(s) as usize;
                    if c >= page.older() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("page {} has no older version {c}", pp.page),
                        ));
                    }
                    for (start, bytes) in page.older_runs(c, s * sector, (s + 1) * sector) {
                        f.seek(SeekFrom::Start(pp.page * PAGE + start as u64))?;
                        f.write_all(&bytes)?;
                    }
                }
            }
            f.set_len(fp.size)?;
        }
        let sizes: BTreeMap<Inode, u64> = image
            .entries
            .values()
            .filter_map(|e| match e {
                ImageEntry::File { file, size } => Some((*file, *size)),
                ImageEntry::Dir { .. } => None,
            })
            .collect();
        for (file, runs) in self.put_back(plan, &sizes) {
            let path = staged(file);
            if !path.exists() {
                continue;
            }
            let mut f = OpenOptions::new().write(true).open(&path)?;
            for (at, bytes) in runs {
                f.seek(SeekFrom::Start(at))?;
                f.write_all(&bytes)?;
            }
        }
        for (path, entry) in &image.entries {
            match entry {
                ImageEntry::Dir { .. } => fs::create_dir(backing.join(path))?,
                ImageEntry::File { file, .. } => {
                    fs::hard_link(staged(*file), backing.join(path))?;
                }
            }
        }
        fs::remove_dir_all(&staging)?;
        Ok(self.report(plan))
    }
}
