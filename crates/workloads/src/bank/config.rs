use crate::keys::prefix_end;
use crate::list_append::MAX_PAD;
use crate::workload::ConfigError;
use serde::{Deserialize, Serialize};
use types::Model;
pub const MAX_SUBS: u32 = 255;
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
    pub transfer: f64,
    pub withdraw: f64,
    pub snapshot: f64,
}
impl Default for Weights {
    fn default() -> Weights {
        Weights { transfer: 4.0, withdraw: 2.0, snapshot: 1.0 }
    }
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub profile: Profile,
    pub accounts: Option<u32>,
    pub pairs: Option<u32>,
    pub balance: Option<u32>,
    pub subs: Option<u32>,
    pub max_transfer: Option<u32>,
    pub weights: Option<Weights>,
    pub locked: Option<f64>,
    pub page: Option<u32>,
    pub pad_bytes: Option<[u32; 2]>,
    pub mode: Option<String>,
    pub clients: Option<u32>,
    pub check_models: Vec<Model>,
    pub prefix: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub accounts: u32,
    pub pairs: u32,
    pub balance: u32,
    pub subs: u32,
    pub max_transfer: u32,
    pub weights: Weights,
    pub locked: f64,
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
            accounts: 8,
            pairs: 0,
            balance: 100,
            subs: 2,
            max_transfer: 10,
            weights: Weights::default(),
            locked: 0.0,
            page: 8,
            pad_bytes: [0, 16],
            mode: None,
            clients: None,
            check_models: Vec::new(),
            prefix: "bk/".into(),
        };
        match self {
            Profile::Default => default,
            Profile::Tiny => {
                Settings { accounts: 4, clients: Some(3), pad_bytes: [0, 0], ..default }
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
        s.accounts = c.accounts.unwrap_or(s.accounts);
        s.pairs = c.pairs.unwrap_or(s.pairs);
        s.balance = c.balance.unwrap_or(s.balance);
        s.subs = c.subs.unwrap_or(s.subs);
        s.max_transfer = c.max_transfer.unwrap_or(s.max_transfer);
        s.weights = c.weights.unwrap_or(s.weights);
        if s.pairs == 0 && c.weights.is_none() {
            s.weights.withdraw = 0.0;
        }
        s.locked = c.locked.unwrap_or(s.locked);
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
        if self.accounts < 2 {
            return bad("accounts must be at least 2: a transfer needs two".into());
        }
        if self.balance == 0 || self.subs == 0 || self.subs > MAX_SUBS {
            return bad(format!(
                "balance {} and subs {}: need a balance and 1 <= subs <= {MAX_SUBS}",
                self.balance, self.subs
            ));
        }
        if self.max_transfer == 0 || self.page == 0 {
            return bad("max_transfer and page must be at least 1".into());
        }
        let w = [self.weights.transfer, self.weights.withdraw, self.weights.snapshot];
        if w.iter().any(|&x| !(x >= 0.0 && x.is_finite())) || w.iter().all(|&x| x == 0.0) {
            return bad(format!("weights {:?}: finite, none negative, some above 0", self.weights));
        }
        if self.pairs == 0 && self.weights.withdraw > 0.0 {
            return bad("a withdrawal weight needs pairs".into());
        }
        if !(0.0..=1.0).contains(&self.locked) {
            return bad(format!("locked {}: a share in [0, 1]", self.locked));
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
    #[must_use]
    pub fn all_accounts(&self) -> u64 {
        u64::from(self.accounts) + 2 * u64::from(self.pairs) + 1
    }
    #[must_use]
    pub fn vault(&self) -> u64 {
        self.all_accounts() - 1
    }
    #[must_use]
    pub fn pair_ids(&self) -> Vec<[u64; 2]> {
        let base = u64::from(self.accounts);
        (0..u64::from(self.pairs)).map(|p| [base + 2 * p, base + 2 * p + 1]).collect()
    }
}
