use crate::keys::prefix_end;
use crate::workload::ConfigError;
use serde::{Deserialize, Serialize};
use types::Model;
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub ack_now: Option<f64>,
    pub ack_later: Option<f64>,
    pub ack_never: Option<f64>,
    pub reader_writes: Option<f64>,
    pub reader_two_step: Option<f64>,
    pub patience_ms: Option<u64>,
    pub page: Option<u32>,
    pub mode: Option<String>,
    pub clients: Option<u32>,
    pub check_models: Vec<Model>,
    pub prefix: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub ack_now: f64,
    pub ack_later: f64,
    pub ack_never: f64,
    pub reader_writes: f64,
    pub reader_two_step: f64,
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
            ack_now: 1.0,
            ack_later: 2.0,
            ack_never: 1.0,
            reader_writes: 0.5,
            reader_two_step: 0.25,
            patience_ms: 100,
            page: 64,
            mode: None,
            clients: None,
            check_models: Vec::new(),
            prefix: "ak/".into(),
        }
    }
}
impl Config {
    pub fn resolve(&self) -> Result<Settings, ConfigError> {
        let d = Settings::default();
        let c = self.clone();
        let s = Settings {
            ack_now: c.ack_now.unwrap_or(d.ack_now),
            ack_later: c.ack_later.unwrap_or(d.ack_later),
            ack_never: c.ack_never.unwrap_or(d.ack_never),
            reader_writes: c.reader_writes.unwrap_or(d.reader_writes),
            reader_two_step: c.reader_two_step.unwrap_or(d.reader_two_step),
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
        let w = [self.ack_now, self.ack_later, self.ack_never];
        if w.iter().any(|x| !(x.is_finite() && *x >= 0.0)) || w.iter().all(|x| *x == 0.0) {
            return bad(format!("ack weights {w:?}: finite, none negative, one above 0"));
        }
        for (name, p) in
            [("reader_writes", self.reader_writes), ("reader_two_step", self.reader_two_step)]
        {
            if !(0.0..=1.0).contains(&p) {
                return bad(format!("{name} {p}: a chance in [0, 1]"));
            }
        }
        if self.patience_ms == 0 || self.page == 0 {
            return bad(format!(
                "patience_ms {} and page {}: each at least 1",
                self.patience_ms, self.page
            ));
        }
        if self.clients.is_some_and(|c| c < 2) {
            return bad(format!("clients {:?}: a pair needs 2", self.clients));
        }
        if prefix_end(self.prefix.as_bytes()).is_none() {
            return bad(format!("prefix {:?}: must be non-empty and not all 0xff", self.prefix));
        }
        Ok(())
    }
}
