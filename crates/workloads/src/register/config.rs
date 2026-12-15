use crate::keys::prefix_end;
use crate::list_append::MAX_PAD;
use crate::workload::ConfigError;
use serde::{Deserialize, Serialize};
use types::Model;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Profile {
    #[default]
    Default,
    Tiny,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Shape {
    Transactions,
    Autocommit,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub profile: Profile,
    pub shape: Option<Shape>,
    pub keys: Option<u32>,
    pub ops: Option<[u32; 2]>,
    pub writes: Option<f64>,
    pub cas: Option<f64>,
    pub deletes: Option<f64>,
    pub blind: Option<f64>,
    pub pad_bytes: Option<[u32; 2]>,
    pub mode: Option<String>,
    pub clients: Option<u32>,
    pub check_models: Vec<Model>,
    pub prefix: Option<String>,
    pub recovery_batch: Option<u32>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub shape: Option<Shape>,
    pub keys: u32,
    pub ops: [u32; 2],
    pub writes: f64,
    pub cas: f64,
    pub deletes: f64,
    pub blind: f64,
    pub pad_bytes: [u32; 2],
    pub mode: Option<String>,
    pub clients: Option<u32>,
    pub check_models: Vec<Model>,
    pub prefix: String,
    pub recovery_batch: u32,
}
impl Profile {
    #[must_use]
    pub fn settings(self) -> Settings {
        let default = Settings {
            shape: None,
            keys: 5,
            ops: [1, 3],
            writes: 0.5,
            cas: 0.5,
            deletes: 0.05,
            blind: 0.0,
            pad_bytes: [0, 32],
            mode: None,
            clients: None,
            check_models: Vec::new(),
            prefix: "rg/".into(),
            recovery_batch: 8,
        };
        match self {
            Profile::Default => default,
            Profile::Tiny => {
                Settings { keys: 3, ops: [2, 2], pad_bytes: [0, 0], clients: Some(3), ..default }
            }
        }
    }
}
impl Config {
    #[must_use]
    pub fn profile(profile: Profile) -> Config {
        Config { profile, ..Config::default() }
    }
    pub fn resolve(&self) -> Result<Settings, ConfigError> {
        let mut s = self.profile.settings();
        let c = self.clone();
        s.shape = c.shape.or(s.shape);
        s.keys = c.keys.unwrap_or(s.keys);
        s.ops = c.ops.unwrap_or(s.ops);
        s.writes = c.writes.unwrap_or(s.writes);
        s.cas = c.cas.unwrap_or(s.cas);
        s.deletes = c.deletes.unwrap_or(s.deletes);
        s.blind = c.blind.unwrap_or(s.blind);
        s.pad_bytes = c.pad_bytes.unwrap_or(s.pad_bytes);
        s.mode = c.mode.or(s.mode);
        s.clients = c.clients.or(s.clients);
        s.check_models = c.check_models;
        s.prefix = c.prefix.unwrap_or(s.prefix);
        s.recovery_batch = c.recovery_batch.unwrap_or(s.recovery_batch);
        s.check()?;
        Ok(s)
    }
}
impl Settings {
    fn check(&self) -> Result<(), ConfigError> {
        let bad = |m: String| Err(ConfigError(m));
        if self.keys == 0 {
            return bad("keys must be at least 1".into());
        }
        let [lo, hi] = self.ops;
        if lo == 0 || lo > hi {
            return bad(format!("ops {:?}: need 1 <= min <= max", self.ops));
        }
        let shares = [
            ("writes", self.writes),
            ("cas", self.cas),
            ("deletes", self.deletes),
            ("blind", self.blind),
        ];
        for (name, p) in shares {
            if !(0.0..=1.0).contains(&p) {
                return bad(format!("{name} {p}: a share in [0, 1]"));
            }
        }
        if self.deletes + self.blind > 1.0 {
            return bad(format!(
                "deletes {} and blind {}: shares of the writes, summing to at most 1",
                self.deletes, self.blind
            ));
        }
        let [lo, hi] = self.pad_bytes;
        if lo > hi || hi > MAX_PAD {
            return bad(format!("pad_bytes {:?}: need min <= max <= {MAX_PAD}", self.pad_bytes));
        }
        if prefix_end(self.prefix.as_bytes()).is_none() {
            return bad(format!("prefix {:?}: must be non-empty and not all 0xff", self.prefix));
        }
        if self.recovery_batch == 0 {
            return bad("recovery_batch must be at least 1".into());
        }
        Ok(())
    }
}
