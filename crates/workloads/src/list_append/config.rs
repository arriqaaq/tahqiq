use crate::keys::prefix_end;
use crate::workload::ConfigError;
use serde::{Deserialize, Serialize};
use types::Model;
pub const MAX_PAD: u32 = 1 << 24;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Profile {
    #[default]
    Default,
    Tiny,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum KeyDist {
    Uniform,
    Exponential { base: u32 },
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub profile: Profile,
    pub keys: Option<u32>,
    pub appends_per_key: Option<u32>,
    pub ops: Option<[u32; 2]>,
    pub writes: Option<f64>,
    pub key_dist: Option<KeyDist>,
    pub scans: Option<f64>,
    pub locked: Option<f64>,
    pub pad_bytes: Option<[u32; 2]>,
    pub mode: Option<String>,
    pub clients: Option<u32>,
    pub check_models: Vec<Model>,
    pub prefix: Option<String>,
    pub recovery_batch: Option<u32>,
    pub page: Option<u32>,
    pub delete_retired: Option<bool>,
    pub junk: Option<u32>,
    pub junk_share: Option<f64>,
}
pub const MAX_JUNK: u32 = 4096;
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub keys: u32,
    pub appends_per_key: u32,
    pub ops: [u32; 2],
    pub writes: f64,
    pub key_dist: KeyDist,
    pub scans: f64,
    pub locked: f64,
    pub pad_bytes: [u32; 2],
    pub mode: Option<String>,
    pub clients: Option<u32>,
    pub check_models: Vec<Model>,
    pub prefix: String,
    pub recovery_batch: u32,
    pub page: u32,
    #[serde(default)]
    pub delete_retired: bool,
    #[serde(default)]
    pub junk: u32,
    #[serde(default)]
    pub junk_share: f64,
}
impl Profile {
    #[must_use]
    pub fn settings(self) -> Settings {
        let default = Settings {
            keys: 10,
            appends_per_key: 64,
            ops: [1, 4],
            writes: 0.5,
            key_dist: KeyDist::Exponential { base: 2 },
            scans: 0.25,
            locked: 0.5,
            pad_bytes: [0, 64],
            mode: None,
            clients: None,
            check_models: Vec::new(),
            prefix: "la/".into(),
            recovery_batch: 8,
            page: 16,
            delete_retired: false,
            junk: 0,
            junk_share: 0.25,
        };
        match self {
            Profile::Default => default,
            Profile::Tiny => Settings {
                keys: 3,
                appends_per_key: 32,
                ops: [2, 2],
                writes: 0.5,
                key_dist: KeyDist::Uniform,
                pad_bytes: [0, 0],
                clients: Some(3),
                ..default
            },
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
        s.keys = c.keys.unwrap_or(s.keys);
        s.appends_per_key = c.appends_per_key.unwrap_or(s.appends_per_key);
        s.ops = c.ops.unwrap_or(s.ops);
        s.writes = c.writes.unwrap_or(s.writes);
        s.key_dist = c.key_dist.unwrap_or(s.key_dist);
        s.scans = c.scans.unwrap_or(s.scans);
        s.locked = c.locked.unwrap_or(s.locked);
        s.pad_bytes = c.pad_bytes.unwrap_or(s.pad_bytes);
        s.mode = c.mode.or(s.mode);
        s.clients = c.clients.or(s.clients);
        s.check_models = c.check_models;
        s.prefix = c.prefix.unwrap_or(s.prefix);
        s.recovery_batch = c.recovery_batch.unwrap_or(s.recovery_batch);
        s.page = c.page.unwrap_or(s.page);
        s.delete_retired = c.delete_retired.unwrap_or(s.delete_retired);
        s.junk = c.junk.unwrap_or(s.junk);
        s.junk_share = c.junk_share.unwrap_or(s.junk_share);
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
        if self.appends_per_key == 0 {
            return bad("appends_per_key must be at least 1".into());
        }
        let [lo, hi] = self.ops;
        if lo == 0 || lo > hi {
            return bad(format!("ops {:?}: need 1 <= min <= max", self.ops));
        }
        for (name, p) in [
            ("writes", self.writes),
            ("scans", self.scans),
            ("locked", self.locked),
            ("junk_share", self.junk_share),
        ] {
            if !(0.0..=1.0).contains(&p) {
                return bad(format!("{name} {p}: a share in [0, 1]"));
            }
        }
        if let KeyDist::Exponential { base } = self.key_dist
            && (base < 2 || self.weights().is_none())
        {
            return bad(format!(
                "key_dist base {base} with {} keys: need 2 <= base and base^keys < 2^63",
                self.keys
            ));
        }
        let [lo, hi] = self.pad_bytes;
        if lo > hi || hi > MAX_PAD {
            return bad(format!("pad_bytes {:?}: need min <= max <= {MAX_PAD}", self.pad_bytes));
        }
        if prefix_end(self.prefix.as_bytes()).is_none() {
            return bad(format!("prefix {:?}: must be non-empty and not all 0xff", self.prefix));
        }
        if self.recovery_batch == 0 || self.page == 0 {
            return bad("recovery_batch and page must be at least 1".into());
        }
        if self.junk > MAX_JUNK {
            return bad(format!("junk {}: at most {MAX_JUNK} per key", self.junk));
        }
        Ok(())
    }
    pub(crate) fn weights(&self) -> Option<Vec<u64>> {
        match self.key_dist {
            KeyDist::Uniform => Some(vec![1; self.keys as usize]),
            KeyDist::Exponential { base } => {
                let top = u64::from(base).checked_pow(self.keys - 1)?;
                if top >= 1 << 62 {
                    return None;
                }
                let mut w = Vec::with_capacity(self.keys as usize);
                let mut x = top;
                for _ in 0..self.keys {
                    w.push(x);
                    x /= u64::from(base);
                }
                Some(w)
            }
        }
    }
}
