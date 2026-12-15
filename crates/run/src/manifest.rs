use crate::checker::Failure;
use crate::config::Expect;
use crate::lifecycle::Stats;
use serde::{Deserialize, Serialize};
use std::path::Path;
use types::{Contract, Fingerprint, Validity};
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub tahqiq: String,
    pub seed: String,
    pub config_path: String,
    pub config: toml::Table,
    pub options: toml::Table,
    pub workers: u32,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub analysis: Option<workloads::Analysis>,
    pub contract: Option<Contract>,
    #[serde(default)]
    pub hello: Vec<toml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm: Option<crate::swarm::Draw>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guided: Option<crate::guide::Guided>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<Parent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut: Option<crate::cut::Record>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regenerated: Option<crate::runlevel::regen::Note>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pruned: Option<crate::prune::Pruned>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Parent {
    pub dir: String,
    pub seed: String,
    pub crash: u64,
    pub child: u64,
    pub how: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
}
impl Manifest {
    pub fn hello(&self) -> Result<Option<wire::Hello>, String> {
        let Some(h) = self.hello.first() else { return Ok(None) };
        let mut json = serde_json::to_value(h).map_err(|e| format!("the manifest's hello: {e}"))?;
        let shape = serde_json::to_value(wire::Hello::default())
            .map_err(|e| format!("the manifest's hello: {e}"))?;
        if let (Some(o), Some(shape)) = (json.as_object_mut(), shape.as_object()) {
            for (k, v) in shape {
                if v.is_null() {
                    o.entry(k.clone()).or_insert(serde_json::Value::Null);
                }
            }
        }
        serde_json::from_value(json).map(Some).map_err(|e| format!("the manifest's hello: {e}"))
    }
    pub fn replay_config(&self) -> Result<crate::config::RunConfig, String> {
        let mut cfg =
            crate::config::RunConfig::from_doc(Path::new(&self.config_path), self.config.clone())?;
        self.apply_options(&mut cfg);
        Ok(cfg)
    }
    pub fn apply_options(&self, cfg: &mut crate::config::RunConfig) {
        for (k, v) in &self.options {
            cfg.spec.engine.options.insert(k.clone(), target::EngineOption::Value(v.clone()));
        }
    }
    pub fn seed(&self) -> Result<u64, String> {
        parse_seed(&self.seed)
    }
    pub fn write(&self, dir: &Path) -> Result<(), String> {
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::replay::write_atomic(&dir.join("manifest.toml"), text.as_bytes())
    }
    pub fn read(dir: &Path) -> Result<Manifest, String> {
        let text = std::fs::read_to_string(dir.join("manifest.toml"))
            .map_err(|e| format!("{}: {e}", dir.join("manifest.toml").display()))?;
        toml::from_str(&text).map_err(|e| e.to_string())
    }
}
pub fn parse_seed(text: &str) -> Result<u64, String> {
    let t = text.trim();
    let r = match t.strip_prefix("0x") {
        Some(h) => u64::from_str_radix(h, 16),
        None => t.parse(),
    };
    r.map_err(|e| format!("seed {text:?}: {e}"))
}
#[must_use]
pub fn seed_name(seed: u64) -> String {
    format!("{seed:016x}")
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunResult {
    pub seed: String,
    pub validity: Validity,
    pub fingerprint: Option<Fingerprint>,
    pub expect: Expect,
    pub as_expected: bool,
    pub failures: Vec<Failure>,
    pub stats: Stats,
    pub stopped: Option<String>,
    pub millis: u64,
    #[serde(default)]
    pub properties: crate::properties::Ledger,
    #[serde(default)]
    pub coverage: crate::coverage::Coverage,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<crate::fanout::ChildResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm: Option<crate::swarm::Draw>,
}
impl RunResult {
    #[must_use]
    pub fn overall(&self) -> (Validity, Option<&Fingerprint>) {
        let child = |c: &crate::fanout::ChildResult| {
            if c.error.is_some() {
                Validity::Unknown
            } else {
                c.validity.unwrap_or(Validity::Unknown)
            }
        };
        let v = Validity::merge_all(
            std::iter::once(self.validity).chain(self.children.iter().map(child)),
        );
        if v == Validity::Valid || self.validity == v {
            return (v, self.fingerprint.as_ref());
        }
        let fp = self.children.iter().find(|c| child(c) == v).and_then(|c| c.fingerprint.as_ref());
        (v, fp)
    }
    pub fn write(&self, dir: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::replay::write_atomic(&dir.join("result.json"), (text + "\n").as_bytes())
    }
    pub fn read(dir: &Path) -> Result<RunResult, String> {
        let text = std::fs::read_to_string(dir.join("result.json")).map_err(|e| e.to_string())?;
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }
}
#[must_use]
pub fn json_to_toml(v: &serde_json::Value) -> Option<toml::Value> {
    use serde_json::Value as J;
    Some(match v {
        J::Null => return None,
        J::Bool(b) => toml::Value::Boolean(*b),
        J::Number(n) => match n.as_i64() {
            Some(i) => toml::Value::Integer(i),
            None => {
                n.as_f64().map_or_else(|| toml::Value::String(n.to_string()), toml::Value::Float)
            }
        },
        J::String(s) => toml::Value::String(s.clone()),
        J::Array(a) => toml::Value::Array(a.iter().filter_map(json_to_toml).collect()),
        J::Object(o) => toml::Value::Table(
            o.iter().filter_map(|(k, v)| json_to_toml(v).map(|v| (k.clone(), v))).collect(),
        ),
    })
}
