use crate::template::{Template, TemplateError, Use};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use types::Contract;
pub const DEFAULT_READY_TIMEOUT: Duration = Duration::from_secs(30);
#[derive(Debug, Clone, PartialEq)]
pub struct TargetSpec {
    pub name: String,
    pub topology: Topology,
    pub client: ClientSpec,
    pub engine: Engine,
    pub contract: Option<Contract>,
    pub cluster: Option<ClusterSpec>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct ClusterSpec {
    pub nodes: u32,
    pub server: ServerSpec,
    pub per_node: u32,
    pub endpoint: Template,
    pub timing: Timing,
}
#[derive(Debug, Clone, PartialEq)]
pub struct ServerSpec {
    pub command: PathBuf,
    pub args: Vec<Template>,
    pub env: BTreeMap<String, Template>,
    pub ready: Ready,
    pub clock: ClockMode,
    pub refusals: BTreeMap<i32, String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ready {
    Port { port: u16, timeout: Duration },
    Client { timeout: Duration },
}
impl Ready {
    #[must_use]
    pub fn timeout(self) -> Duration {
        match self {
            Ready::Port { timeout, .. } | Ready::Client { timeout } => timeout,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClockMode {
    Preload,
    #[default]
    None,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Timing {
    pub heartbeat: Option<Duration>,
    pub election_timeout: Option<Duration>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Topology {
    Embedded,
    Cluster,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientSpec {
    pub driver: PathBuf,
    pub sessions_per_driver: u32,
    pub ready_timeout: Duration,
}
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Engine {
    pub options: BTreeMap<String, EngineOption>,
}
#[derive(Debug, Clone, PartialEq)]
pub enum EngineOption {
    Value(toml::Value),
    Range(toml::Table),
}
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SpecError {
    #[error("[target]: {0}")]
    Parse(String),
    #[error("the config has no [target] table")]
    Missing,
    #[error("[target] {field} is for cluster targets only")]
    ClusterOnly { field: &'static str },
    #[error("[target] {field}: {why}")]
    Invalid { field: String, why: String },
    #[error(
        "[target.engine] {option} is a range; draw it before the launch (or give a plain value)"
    )]
    Undrawn { option: String },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTarget {
    name: String,
    topology: Topology,
    nodes: Option<u32>,
    server: Option<toml::Value>,
    client: RawClient,
    #[serde(default)]
    engine: toml::Table,
    contract: Option<Contract>,
    timing: Option<RawTiming>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawClient {
    driver: PathBuf,
    per_node: Option<u32>,
    #[serde(default = "one")]
    sessions_per_driver: u32,
    ready_timeout: Option<String>,
    endpoint: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawServer {
    command: PathBuf,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    ready: RawReady,
    #[serde(default)]
    clock: ClockMode,
    #[serde(default)]
    refusals: BTreeMap<String, String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, tag = "via", rename_all = "kebab-case")]
enum RawReady {
    Port { port: u16, timeout: Option<String> },
    Client { timeout: Option<String> },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTiming {
    heartbeat: Option<String>,
    election_timeout: Option<String>,
}
pub const DEFAULT_SERVER_READY: Duration = Duration::from_secs(10);
fn template(field: &str, text: &str, usage: Use) -> Result<Template, SpecError> {
    Template::parse(text, usage).map_err(|TemplateError { template, why }| SpecError::Invalid {
        field: field.into(),
        why: format!("{template:?}: {why}"),
    })
}
fn duration(field: &str, text: Option<&String>) -> Result<Option<Duration>, SpecError> {
    text.map(|t| parse_duration(t).map_err(|why| SpecError::Invalid { field: field.into(), why }))
        .transpose()
}
fn cluster(raw: &RawTarget) -> Result<ClusterSpec, SpecError> {
    let invalid =
        |field: &str, why: &str| SpecError::Invalid { field: field.into(), why: why.into() };
    let nodes =
        raw.nodes.ok_or_else(|| invalid("nodes", "a cluster names how many nodes it has"))?;
    if nodes == 0 {
        return Err(invalid("nodes", "at least 1"));
    }
    let server: RawServer = raw
        .server
        .clone()
        .ok_or_else(|| invalid("server", "a cluster needs [target.server]"))?
        .try_into()
        .map_err(|e: toml::de::Error| SpecError::Parse(format!("server: {e}")))?;
    let server = &server;
    let per_node = raw.client.per_node.unwrap_or(1);
    if per_node == 0 {
        return Err(invalid("client.per_node", "at least 1"));
    }
    let endpoint = raw.client.endpoint.as_deref().ok_or_else(|| {
        invalid(
            "client.endpoint",
            "a cluster's clients need the endpoint of a node, such as \"{addr}:7000\"",
        )
    })?;
    let endpoint = template("client.endpoint", endpoint, Use::Endpoint)?;
    let args = server
        .args
        .iter()
        .enumerate()
        .map(|(i, a)| template(&format!("server.args[{i}]"), a, Use::Server))
        .collect::<Result<_, _>>()?;
    let env = server
        .env
        .iter()
        .map(|(k, v)| Ok((k.clone(), template(&format!("server.env.{k}"), v, Use::Server)?)))
        .collect::<Result<_, SpecError>>()?;
    let ready = match &server.ready {
        RawReady::Port { port, timeout } => {
            if *port == net::plan::PROBE_PORT || *port == 0 {
                return Err(invalid(
                    "server.ready.port",
                    "port 0 is no port, and port 9 is the lab's probe port",
                ));
            }
            Ready::Port {
                port: *port,
                timeout: duration("server.ready.timeout", timeout.as_ref())?
                    .unwrap_or(DEFAULT_SERVER_READY),
            }
        }
        RawReady::Client { timeout } => Ready::Client {
            timeout: duration("server.ready.timeout", timeout.as_ref())?
                .unwrap_or(DEFAULT_SERVER_READY),
        },
    };
    let timing = match &raw.timing {
        Some(t) => Timing {
            heartbeat: duration("timing.heartbeat", t.heartbeat.as_ref())?,
            election_timeout: duration("timing.election_timeout", t.election_timeout.as_ref())?,
        },
        None => Timing::default(),
    };
    if let Timing { heartbeat: Some(h), election_timeout: Some(e) } = timing
        && e < h
    {
        return Err(invalid("timing.election_timeout", "shorter than the heartbeat"));
    }
    if server.command.as_os_str().is_empty() {
        return Err(invalid("server.command", "empty"));
    }
    let mut refusals = BTreeMap::new();
    for (code, name) in &server.refusals {
        let c: i32 =
            code.parse().ok().filter(|c| (1..=255).contains(c)).ok_or_else(|| {
                invalid("server.refusals", "keys are exit statuses from 1 to 255")
            })?;
        if name.is_empty() {
            return Err(invalid("server.refusals", "a refusal needs its name"));
        }
        refusals.insert(c, name.clone());
    }
    Ok(ClusterSpec {
        nodes,
        server: ServerSpec {
            command: server.command.clone(),
            args,
            env,
            ready,
            clock: server.clock,
            refusals,
        },
        per_node,
        endpoint,
        timing,
    })
}
fn one() -> u32 {
    1
}
impl TargetSpec {
    pub fn from_config(text: &str) -> Result<TargetSpec, SpecError> {
        let doc: toml::Table = toml::from_str(text).map_err(|e| SpecError::Parse(e.to_string()))?;
        let target = doc.get("target").ok_or(SpecError::Missing)?;
        TargetSpec::from_value(target.clone())
    }
    pub fn from_value(value: toml::Value) -> Result<TargetSpec, SpecError> {
        let raw: RawTarget = value.try_into().map_err(|e| SpecError::Parse(e.to_string()))?;
        let cluster = match raw.topology {
            Topology::Cluster => Some(cluster(&raw)?),
            Topology::Embedded => {
                if raw.server.is_some() {
                    return Err(SpecError::ClusterOnly { field: "server" });
                }
                if raw.client.per_node.is_some() {
                    return Err(SpecError::ClusterOnly { field: "client.per_node" });
                }
                if raw.client.endpoint.is_some() {
                    return Err(SpecError::ClusterOnly { field: "client.endpoint" });
                }
                if raw.timing.is_some() {
                    return Err(SpecError::ClusterOnly { field: "timing" });
                }
                None
            }
        };
        if cluster.is_none() && raw.nodes.is_some_and(|n| n != 1) {
            return Err(SpecError::Invalid {
                field: "nodes".into(),
                why: "an embedded target has one node; a campaign runs many runs at once instead"
                    .into(),
            });
        }
        if raw.name.is_empty() {
            return Err(SpecError::Invalid { field: "name".into(), why: "empty".into() });
        }
        if raw.client.sessions_per_driver == 0 {
            return Err(SpecError::Invalid {
                field: "client.sessions_per_driver".into(),
                why: "at least 1".into(),
            });
        }
        let ready_timeout = match &raw.client.ready_timeout {
            Some(text) => parse_duration(text)
                .map_err(|why| SpecError::Invalid { field: "client.ready_timeout".into(), why })?,
            None => DEFAULT_READY_TIMEOUT,
        };
        let options = raw.engine.into_iter().map(|(k, v)| (k, EngineOption::classify(v))).collect();
        Ok(TargetSpec {
            name: raw.name,
            topology: raw.topology,
            client: ClientSpec {
                driver: raw.client.driver,
                sessions_per_driver: raw.client.sessions_per_driver,
                ready_timeout,
            },
            engine: Engine { options },
            contract: raw.contract,
            cluster,
        })
    }
    #[must_use]
    pub fn resolve_paths(mut self, base: &Path) -> TargetSpec {
        if self.client.driver.is_relative() {
            self.client.driver = base.join(&self.client.driver);
        }
        if let Some(c) = &mut self.cluster
            && c.server.command.is_relative()
        {
            c.server.command = base.join(&c.server.command);
        }
        self
    }
    #[must_use]
    pub fn nodes(&self) -> u32 {
        self.cluster.as_ref().map_or(1, |c| c.nodes)
    }
}
impl EngineOption {
    pub(crate) fn classify(v: toml::Value) -> EngineOption {
        match v {
            toml::Value::Table(t) if is_range(&t) => EngineOption::Range(t),
            v => EngineOption::Value(v),
        }
    }
}
fn is_range(t: &toml::Table) -> bool {
    (t.contains_key("pick") || t.contains_key("range"))
        && t.keys().all(|k| matches!(k.as_str(), "pick" | "range" | "favour"))
}
impl Engine {
    #[must_use]
    pub fn is_plain(&self) -> bool {
        self.options.values().all(|o| matches!(o, EngineOption::Value(_)))
    }
    pub fn ranges(&self) -> impl Iterator<Item = (&str, &toml::Table)> {
        self.options.iter().filter_map(|(k, o)| match o {
            EngineOption::Range(r) => Some((k.as_str(), r)),
            EngineOption::Value(_) => None,
        })
    }
    pub fn draw<F>(&self, mut draw: F) -> Result<wire::Value, SpecError>
    where
        F: FnMut(&str, &toml::Table) -> Result<toml::Value, SpecError>,
    {
        let mut entries = Vec::with_capacity(self.options.len());
        for (name, option) in &self.options {
            let value = match option {
                EngineOption::Value(v) => to_cbor(v),
                EngineOption::Range(r) => to_cbor(&draw(name, r)?),
            };
            entries.push((wire::Value::Text(name.clone()), value));
        }
        Ok(wire::Value::Map(entries))
    }
    pub fn plain(&self) -> Result<wire::Value, SpecError> {
        self.draw(|name, _| Err(SpecError::Undrawn { option: name.to_string() }))
    }
}
pub fn within_declared(engine: &wire::Value, declared: &wire::Value) -> Result<(), String> {
    use wire::Value as C;
    let entries = |v: &wire::Value| -> Vec<(String, wire::Value)> {
        match v {
            C::Map(m) => m
                .iter()
                .filter_map(|(k, v)| k.as_text().map(|k| (k.to_string(), v.clone())))
                .collect(),
            _ => Vec::new(),
        }
    };
    let declared: BTreeMap<String, wire::Value> = entries(declared).into_iter().collect();
    for (name, value) in entries(engine) {
        let Some(range) = declared.get(&name) else { continue };
        let spec: BTreeMap<String, wire::Value> = entries(range).into_iter().collect();
        let within = match (spec.get("pick"), spec.get("range")) {
            (Some(C::Array(pick)), _) => pick.contains(&value),
            (_, Some(C::Array(lohi))) => match (lohi.as_slice(), &value) {
                ([C::Integer(lo), C::Integer(hi)], C::Integer(v)) => {
                    (i128::from(*lo)..=i128::from(*hi)).contains(&i128::from(*v))
                }
                _ => false,
            },
            _ => true,
        };
        if !within {
            return Err(format!(
                "[target.engine] {name} = {value:?} is outside the range the driver declares: \
                 {range:?}"
            ));
        }
    }
    Ok(())
}
#[must_use]
pub fn to_cbor(v: &toml::Value) -> wire::Value {
    use wire::Value as C;
    match v {
        toml::Value::String(s) => C::Text(s.clone()),
        toml::Value::Integer(i) => C::Integer((*i).into()),
        toml::Value::Float(f) => C::Float(*f),
        toml::Value::Boolean(b) => C::Bool(*b),
        toml::Value::Datetime(d) => C::Text(d.to_string()),
        toml::Value::Array(a) => C::Array(a.iter().map(to_cbor).collect()),
        toml::Value::Table(t) => {
            C::Map(t.iter().map(|(k, v)| (C::Text(k.clone()), to_cbor(v))).collect())
        }
    }
}
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let t = text.trim();
    let split = t.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    let n: f64 = num.parse().map_err(|_| format!("{text:?} is not a duration such as \"10s\""))?;
    let scale = match unit.trim() {
        "ms" => 1e-3,
        "s" => 1.0,
        "m" | "min" => 60.0,
        "h" => 3600.0,
        "" => return Err(format!("{text:?} has no unit (ms, s, m, h)")),
        u => return Err(format!("{text:?}: unknown unit {u:?} (ms, s, m, h)")),
    };
    Duration::try_from_secs_f64(n * scale).map_err(|e| format!("{text:?}: {e}"))
}
