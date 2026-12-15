use random::{Decision, Regeneration};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
pub const GENERATOR: &str = "generator";
pub const FILE: &str = "choices.json";
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Regenerate {
    pub logs: BTreeMap<String, Vec<Decision>>,
}
impl Regenerate {
    #[must_use]
    pub fn regeneration(&self) -> Arc<Regeneration> {
        Regeneration::new(self.logs.clone())
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Note {
    pub given: Vec<String>,
    pub file: String,
    pub conflicted: Vec<String>,
}
pub fn write(dir: &Path, logs: &BTreeMap<String, Vec<Decision>>) -> Result<(), String> {
    let text = serde_json::to_string(logs).map_err(|e| e.to_string())?;
    crate::replay::write_atomic(&dir.join(FILE), text.as_bytes())
}
pub fn read(dir: &Path) -> Result<BTreeMap<String, Vec<Decision>>, String> {
    let at = dir.join(FILE);
    let text = std::fs::read_to_string(&at).map_err(|e| format!("{}: {e}", at.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", at.display()))
}
