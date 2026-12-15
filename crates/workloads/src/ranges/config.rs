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
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Weights {
    pub get: f64,
    pub put: f64,
    pub insert: f64,
    pub delete: f64,
    pub delete_range: f64,
    pub scan: f64,
    pub count: f64,
}
impl Default for Weights {
    fn default() -> Weights {
        Weights {
            get: 2.0,
            put: 2.0,
            insert: 2.0,
            delete: 1.0,
            delete_range: 0.5,
            scan: 2.0,
            count: 1.0,
        }
    }
}
impl Weights {
    #[must_use]
    pub fn all(&self) -> [f64; 7] {
        [self.get, self.put, self.insert, self.delete, self.delete_range, self.scan, self.count]
    }
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub profile: Profile,
    pub keys: Option<u32>,
    pub ops: Option<[u32; 2]>,
    pub weights: Option<Weights>,
    pub span: Option<u32>,
    pub limit: Option<f64>,
    pub reverse: Option<f64>,
    pub page: Option<u32>,
    pub pad_bytes: Option<[u32; 2]>,
    pub mode: Option<String>,
    pub clients: Option<u32>,
    pub check_models: Vec<Model>,
    pub prefix: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub keys: u32,
    pub ops: [u32; 2],
    pub weights: Weights,
    pub span: u32,
    pub limit: f64,
    pub reverse: f64,
    pub page: u32,
    pub pad_bytes: [u32; 2],
    pub mode: Option<String>,
    pub clients: Option<u32>,
    pub check_models: Vec<Model>,
    pub prefix: String,
}
impl Profile {
    #[must_use]
    pub fn settings(self) -> Settings {
        let default = Settings {
            keys: 12,
            ops: [1, 4],
            weights: Weights::default(),
            span: 6,
            limit: 0.3,
            reverse: 0.3,
            page: 3,
            pad_bytes: [0, 16],
            mode: None,
            clients: None,
            check_models: Vec::new(),
            prefix: "ra/".into(),
        };
        match self {
            Profile::Default => default,
            Profile::Tiny => Settings {
                keys: 4,
                ops: [2, 2],
                span: 3,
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
        s.ops = c.ops.unwrap_or(s.ops);
        s.weights = c.weights.unwrap_or(s.weights);
        s.span = c.span.unwrap_or(s.span);
        s.limit = c.limit.unwrap_or(s.limit);
        s.reverse = c.reverse.unwrap_or(s.reverse);
        s.page = c.page.unwrap_or(s.page);
        s.pad_bytes = c.pad_bytes.unwrap_or(s.pad_bytes);
        s.mode = c.mode.or(s.mode);
        s.clients = c.clients.or(s.clients);
        s.check_models = c.check_models;
        s.prefix = c.prefix.unwrap_or(s.prefix);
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
        let w = self.weights.all();
        if w.iter().any(|&x| !(x >= 0.0 && x.is_finite())) || w.iter().all(|&x| x == 0.0) {
            return bad(format!("weights {:?}: finite, none negative, some above 0", self.weights));
        }
        if self.span == 0 || self.page == 0 {
            return bad(format!("span {} and page {}: each at least 1", self.span, self.page));
        }
        for (name, p) in [("limit", self.limit), ("reverse", self.reverse)] {
            if !(0.0..=1.0).contains(&p) {
                return bad(format!("{name} {p}: a share in [0, 1]"));
            }
        }
        let [lo, hi] = self.pad_bytes;
        if lo > hi || hi > MAX_PAD {
            return bad(format!("pad_bytes {:?}: need min <= max <= {MAX_PAD}", self.pad_bytes));
        }
        if prefix_end(self.prefix.as_bytes()).is_none() {
            return bad(format!("prefix {:?}: must be non-empty and not all 0xff", self.prefix));
        }
        Ok(())
    }
}
