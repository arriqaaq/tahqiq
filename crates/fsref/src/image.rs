use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt;
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Image {
    pub dirs: BTreeSet<String>,
    pub files: BTreeMap<BTreeSet<String>, Vec<u8>>,
}
impl Image {
    #[must_use]
    pub fn new() -> Image {
        Image::default()
    }
    #[must_use]
    pub fn dir(mut self, path: &str) -> Image {
        self.dirs.insert(path.to_string());
        self
    }
    #[must_use]
    pub fn file(self, path: &str, contents: &[u8]) -> Image {
        self.linked(&[path], contents)
    }
    #[must_use]
    pub fn linked(mut self, paths: &[&str], contents: &[u8]) -> Image {
        let names = paths.iter().map(|p| (*p).to_string()).collect();
        self.files.insert(names, contents.to_vec());
        self
    }
    #[must_use]
    pub fn contents(&self, path: &str) -> Option<&[u8]> {
        self.files.iter().find(|(names, _)| names.contains(path)).map(|(_, c)| c.as_slice())
    }
    #[must_use]
    pub fn paths(&self) -> BTreeMap<String, bool> {
        let mut all: BTreeMap<String, bool> = self.dirs.iter().map(|d| (d.clone(), true)).collect();
        for names in self.files.keys() {
            for n in names {
                all.insert(n.clone(), false);
            }
        }
        all
    }
}
impl fmt::Display for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.dirs.is_empty() && self.files.is_empty() {
            return write!(f, "(empty)");
        }
        let mut first = true;
        let mut line = |f: &mut fmt::Formatter<'_>, s: String| {
            let sep = if first { "" } else { "; " };
            first = false;
            write!(f, "{sep}{s}")
        };
        for d in &self.dirs {
            line(f, format!("{d}/"))?;
        }
        for (names, contents) in &self.files {
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            line(f, format!("{} = \"{}\"", names.join(" = "), contents.escape_ascii()))?;
        }
        Ok(())
    }
}
