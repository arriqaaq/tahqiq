use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
pub const KEEP: &str = "TAHQIQ_KEEP_IMAGES";
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pruned {
    pub removed: Vec<String>,
    pub bytes: u64,
    pub why: String,
}
static KEEP_ALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn keep_images() {
    KEEP_ALL.store(true, std::sync::atomic::Ordering::Relaxed);
}
#[must_use]
pub fn keeping() -> bool {
    KEEP_ALL.load(std::sync::atomic::Ordering::Relaxed)
        || std::env::var_os(KEEP).is_some_and(|v| v != "0")
}
fn size(p: &Path) -> u64 {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => std::fs::read_dir(p)
            .map(|d| d.filter_map(Result::ok).map(|e| size(&e.path())).sum())
            .unwrap_or(0),
        Ok(m) => m.len(),
        Err(_) => 0,
    }
}
fn images(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let sorted = |p: &Path| -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(p)
            .map(|d| d.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_default();
        v.sort();
        v
    };
    for node in sorted(&dir.join("nodes")) {
        let backing = node.join("backing");
        if backing.exists() {
            out.push(backing);
        }
        for inc in sorted(&node.join("incarnations")) {
            let image = inc.join("image");
            if image.exists() {
                out.push(image);
            }
        }
    }
    out
}
pub fn under(root: &Path, why: &str) -> Result<(), String> {
    if keeping() || !root.is_dir() {
        return Ok(());
    }
    if root.join("manifest.toml").is_file() {
        return run(root, why);
    }
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(root)
        .map_err(|e| format!("{}: {e}", root.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    for d in dirs {
        under(&d, why)?;
    }
    Ok(())
}
pub fn run(dir: &Path, why: &str) -> Result<(), String> {
    if keeping() {
        return Ok(());
    }
    let found = images(dir);
    if found.is_empty() {
        return Ok(());
    }
    let mut m = crate::manifest::Manifest::read(dir)?;
    let mut pruned = m.pruned.take().unwrap_or_default();
    for p in &found {
        pruned.bytes += size(p);
        std::fs::remove_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
        let rel = p.strip_prefix(dir).unwrap_or(p).display().to_string();
        pruned.removed.push(rel);
    }
    pruned.why = why.to_string();
    m.pruned = Some(pruned);
    m.write(dir)
}
