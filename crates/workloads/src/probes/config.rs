use super::catalogue::Kind;
use crate::keys::prefix_end;
use crate::workload::ConfigError;
use serde::{Deserialize, Serialize};
use types::Model;
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub kinds: Option<Vec<Kind>>,
    pub patience_ms: Option<u64>,
    pub page: Option<u32>,
    pub mode: Option<String>,
    pub clients: Option<u32>,
    pub check_models: Vec<Model>,
    pub prefix: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub kinds: Option<Vec<Kind>>,
    pub patience_ms: u64,
    pub page: u32,
    pub mode: Option<String>,
    pub clients: Option<u32>,
    pub check_models: Vec<Model>,
    pub prefix: String,
}
impl Default for Settings {
    fn default() -> Settings {
        Settings {
            kinds: None,
            patience_ms: 100,
            page: 8,
            mode: None,
            clients: None,
            check_models: Vec::new(),
            prefix: "pr/".into(),
        }
    }
}
impl Config {
    pub fn resolve(&self) -> Result<Settings, ConfigError> {
        let d = Settings::default();
        let c = self.clone();
        let s = Settings {
            kinds: c.kinds,
            patience_ms: c.patience_ms.unwrap_or(d.patience_ms),
            page: c.page.unwrap_or(d.page),
            mode: c.mode,
            clients: c.clients,
            check_models: c.check_models,
            prefix: c.prefix.unwrap_or(d.prefix),
        };
        s.check()?;
        Ok(s)
    }
}
impl Settings {
    fn check(&self) -> Result<(), ConfigError> {
        let bad = |m: String| Err(ConfigError(m));
        if self.kinds.as_ref().is_some_and(Vec::is_empty) {
            return bad("kinds: name at least one probe".into());
        }
        if self.patience_ms == 0 || self.page == 0 {
            return bad(format!(
                "patience_ms {} and page {}: each at least 1",
                self.patience_ms, self.page
            ));
        }
        let most = Kind::ALL.iter().map(|k| u32::from(k.roles())).max().unwrap_or(0);
        if self.clients.is_some_and(|c| c < most) {
            return bad(format!("clients {:?}: a probe needs {most}", self.clients));
        }
        if prefix_end(self.prefix.as_bytes()).is_none() {
            return bad(format!("prefix {:?}: must be non-empty and not all 0xff", self.prefix));
        }
        Ok(())
    }
}
