mod hello;
mod link;
mod monitor;
mod report;
mod suite;
pub use report::{Direction, Frame, Launch, Report, Step, StepOutcome, Violation};
use std::path::PathBuf;
use std::time::Duration;
use wire::{Endpoint, Role, Value};
#[derive(Debug, Clone, PartialEq)]
pub struct CheckOptions {
    pub driver: PathBuf,
    pub role: Role,
    pub engine: Value,
    pub endpoints: Vec<Endpoint>,
    pub work_dir: PathBuf,
    pub seed: u64,
    pub timeouts: CheckTimeouts,
}
impl CheckOptions {
    #[must_use]
    pub fn new(driver: impl Into<PathBuf>, work_dir: impl Into<PathBuf>) -> CheckOptions {
        CheckOptions {
            driver: driver.into(),
            role: Role::Embedded,
            engine: Value::Null,
            endpoints: Vec::new(),
            work_dir: work_dir.into(),
            seed: 0,
            timeouts: CheckTimeouts::default(),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckTimeouts {
    pub hello: Duration,
    pub ready: Duration,
    pub call: Duration,
    pub exit: Duration,
    pub blocked: Duration,
}
impl Default for CheckTimeouts {
    fn default() -> CheckTimeouts {
        CheckTimeouts {
            hello: Duration::from_secs(30),
            ready: crate::spec::DEFAULT_READY_TIMEOUT,
            call: Duration::from_secs(30),
            exit: Duration::from_secs(10),
            blocked: Duration::from_millis(500),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CheckError {
    #[error("cannot launch the driver: {0}")]
    Launch(String),
    #[error("cannot make the work directory: {0}")]
    Dir(String),
}
pub fn check_driver(opts: &CheckOptions) -> Result<Report, CheckError> {
    suite::run(opts)
}
pub fn engine_from_toml(text: &str) -> Result<Value, String> {
    let doc: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    let table = match doc.get("target").and_then(|t| t.get("engine")) {
        Some(toml::Value::Table(t)) => t.clone(),
        Some(_) => return Err("[target.engine] is not a table".into()),
        None => doc,
    };
    let spec = crate::Engine {
        options: table
            .into_iter()
            .map(|(k, v)| (k, crate::spec::EngineOption::classify(v)))
            .collect(),
    };
    spec.plain().map_err(|e| e.to_string())
}
