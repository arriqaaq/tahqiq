use generators::{MILLISECOND, Nanos, SECOND};
use random::Choices;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use target::{SpecError, TargetSpec};
use types::Validity;
use workloads::list_append;
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("config {path}: {msg}")]
pub struct ConfigError {
    pub path: String,
    pub msg: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Expect {
    Validity(Validity),
    Class(String),
    Classes(Vec<String>),
}
impl Expect {
    #[must_use]
    pub fn met(&self, validity: Validity, class: Option<&str>) -> bool {
        match self {
            Expect::Validity(v) => *v == validity,
            Expect::Class(c) => validity == Validity::Invalid && class == Some(c.as_str()),
            Expect::Classes(cs) => {
                validity == Validity::Invalid && class.is_some_and(|k| cs.iter().any(|c| c == k))
            }
        }
    }
}
impl std::fmt::Display for Expect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Expect::Validity(Validity::Valid) => f.write_str("valid"),
            Expect::Validity(Validity::Unknown) => f.write_str("unknown"),
            Expect::Validity(Validity::Invalid) => f.write_str("invalid"),
            Expect::Class(c) => write!(f, "invalid ({c})"),
            Expect::Classes(cs) => write!(f, "invalid ({})", cs.join(" or ")),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NodeCallConfig {
    pub min: Nanos,
    pub max: Nanos,
    pub kill: f64,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaintainConfig {
    pub schedule: NodeCallConfig,
    pub actions: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpgradeConfig {
    pub driver: PathBuf,
    pub chance: f64,
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct KillConfig {
    pub min: Nanos,
    pub max: Nanos,
    pub recovery: f64,
    pub after_ack: f64,
}
impl Default for KillConfig {
    fn default() -> KillConfig {
        KillConfig { min: MILLISECOND, max: 2 * SECOND, recovery: 0.3, after_ack: 0.02 }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DiskConfig {
    pub sector: u32,
    pub fs: types::FsProfile,
    pub threads: u32,
    pub latency: Option<(f64, Nanos)>,
    #[serde(default)]
    pub writeback: Writeback,
    #[serde(default)]
    pub capacity: Option<u64>,
}
impl Default for DiskConfig {
    fn default() -> DiskConfig {
        DiskConfig {
            sector: 512,
            fs: types::FsProfile::Ext4Ordered,
            threads: 4,
            latency: None,
            writeback: Writeback::Keep,
            capacity: None,
        }
    }
}
pub use disk::serve::Writeback;
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PowerConfig {
    pub chance: f64,
    #[serde(default)]
    pub fanout: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_drive: Option<Nanos>,
    #[serde(default)]
    pub shapes: disk::model::Shapes,
}
fn power_shapes(names: Option<&Vec<String>>) -> Result<disk::model::Shapes, String> {
    names.map_or(Ok(disk::model::Shapes::ALL), |n| {
        disk::model::Shapes::from_names(n).map_err(|e| format!("[faults.power] shapes: {e}"))
    })
}
pub const MAX_FANOUT: u32 = 64;
pub const RELEASE_NO_KILL_POINT: &str = "[faults.kill] at: release is no fault point (the disk \
     never asks its policy about the kernel's release, whose time is the kernel's): a kill \
     there could never fire; kill at the store's close, flush, instead";
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Schedule {
    pub workers: Option<u32>,
    pub incarnations: u32,
    pub drive: Nanos,
    pub drive_txns: Option<u64>,
    pub deadline: Nanos,
    pub max_events: u64,
    pub max_vacuous: u32,
    pub verify: bool,
    #[serde(default)]
    pub settle: bool,
}
impl Default for Schedule {
    fn default() -> Schedule {
        Schedule {
            workers: None,
            incarnations: 10,
            drive: 10 * SECOND,
            drive_txns: None,
            deadline: 10 * SECOND,
            max_events: 200_000,
            max_vacuous: 5,
            settle: false,
            verify: true,
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum WorkloadConfig {
    ListAppend(list_append::Config),
    Register(workloads::register::Config),
    Timestamps(workloads::register::Config),
    Ranges(workloads::ranges::Config),
    Bank(workloads::bank::Config),
    Internal(workloads::internal::Config),
    Model(workloads::model::Config),
    Probes(workloads::probes::Config),
    Acks(workloads::acks::Config),
}
impl WorkloadConfig {
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            WorkloadConfig::ListAppend(_) => "list-append",
            WorkloadConfig::Register(_) => "register",
            WorkloadConfig::Timestamps(_) => "timestamps",
            WorkloadConfig::Ranges(_) => "ranges",
            WorkloadConfig::Bank(_) => "bank",
            WorkloadConfig::Internal(_) => "internal",
            WorkloadConfig::Model(_) => "model",
            WorkloadConfig::Probes(_) => "probes",
            WorkloadConfig::Acks(_) => "acks",
        }
    }
    pub fn from_value(mut v: toml::Value) -> Result<WorkloadConfig, String> {
        let name = match v.as_table_mut().and_then(|t| t.remove("name")) {
            None => "list-append".to_string(),
            Some(toml::Value::String(n)) => n,
            Some(n) => return Err(format!("[workload] name {n}: a string")),
        };
        let bad = |e: toml::de::Error| format!("[workload]: {e}");
        match name.as_str() {
            "list-append" => {
                let c: list_append::Config = v.try_into().map_err(bad)?;
                c.resolve().map_err(|e| e.to_string())?;
                Ok(WorkloadConfig::ListAppend(c))
            }
            "register" => {
                let c: workloads::register::Config = v.try_into().map_err(bad)?;
                c.resolve().map_err(|e| e.to_string())?;
                Ok(WorkloadConfig::Register(c))
            }
            "timestamps" => {
                let c: workloads::register::Config = v.try_into().map_err(bad)?;
                c.resolve().map_err(|e| e.to_string())?;
                Ok(WorkloadConfig::Timestamps(c))
            }
            "ranges" => {
                let c: workloads::ranges::Config = v.try_into().map_err(bad)?;
                c.resolve().map_err(|e| e.to_string())?;
                Ok(WorkloadConfig::Ranges(c))
            }
            "bank" => {
                let c: workloads::bank::Config = v.try_into().map_err(bad)?;
                c.resolve().map_err(|e| e.to_string())?;
                Ok(WorkloadConfig::Bank(c))
            }
            "internal" => {
                let c: workloads::internal::Config = v.try_into().map_err(bad)?;
                c.resolve().map_err(|e| e.to_string())?;
                Ok(WorkloadConfig::Internal(c))
            }
            "model" => {
                let c: workloads::model::Config = v.try_into().map_err(bad)?;
                c.resolve().map_err(|e| e.to_string())?;
                Ok(WorkloadConfig::Model(c))
            }
            "probes" => {
                let c: workloads::probes::Config = v.try_into().map_err(bad)?;
                c.resolve().map_err(|e| e.to_string())?;
                Ok(WorkloadConfig::Probes(c))
            }
            "acks" => {
                let c: workloads::acks::Config = v.try_into().map_err(bad)?;
                c.resolve().map_err(|e| e.to_string())?;
                Ok(WorkloadConfig::Acks(c))
            }
            n => Err(format!(
                "[workload] name {n:?}: list-append, register, timestamps, ranges, bank, internal, \
                 model, probes or acks"
            )),
        }
    }
}
#[derive(Debug, Clone)]
pub struct RunConfig {
    pub path: PathBuf,
    pub doc: toml::Table,
    pub expect: Expect,
    pub spec: TargetSpec,
    pub workload: WorkloadConfig,
    pub buggify: BTreeMap<String, f64>,
    pub kill: Option<KillConfig>,
    pub power: Option<PowerConfig>,
    pub disk_kill: Option<faults::disk_kill::DiskKillConfig>,
    pub io_error: Option<faults::io_error::IoErrorConfig>,
    pub disk_full: Option<faults::disk_full::DiskFullConfig>,
    pub maintain: Option<MaintainConfig>,
    pub shutdown: Option<NodeCallConfig>,
    pub upgrade: Option<UpgradeConfig>,
    pub defer: u32,
    pub swarm: bool,
    pub rot: Option<RotSettings>,
    pub disk: Option<DiskConfig>,
    pub schedule: Schedule,
    pub ballast: Option<crate::ballast::BallastConfig>,
    pub cluster_faults: Option<ClusterFaults>,
    pub clock_preload: Option<PathBuf>,
    pub required: Vec<String>,
    pub guided: Option<crate::guide::Guided>,
    pub regenerate: Option<crate::runlevel::regen::Regenerate>,
    pub boundaries: bool,
}
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ClusterFaults {
    pub partition: Option<faults::schedule::PartitionPackage>,
    pub pause: Option<faults::schedule::PausePackage>,
    pub packet: Option<faults::schedule::PacketPackage>,
    pub kill: Option<faults::schedule::KillPackage>,
    pub membership: Option<faults::schedule::MembershipPackage>,
    pub power: Option<faults::schedule::PowerPackage>,
    pub clock: Option<faults::schedule::ClockPackage>,
    pub timing: faults::Timing,
    pub anchors: faults::anchor::Anchors,
    pub defer: u32,
    pub aim: Option<crate::aim::Aim>,
    pub rot: Option<ClusterRot>,
    pub fanout: u32,
    pub power_shapes: disk::model::Shapes,
}
#[derive(Debug, Clone, PartialEq)]
pub struct ClusterRot {
    pub settings: RotSettings,
    pub helical: bool,
    pub per_item: u32,
    pub nodes: Option<u32>,
    pub lag: bool,
}
const CLUSTER_PACKAGES: [&str; 8] =
    ["partition", "pause", "packet", "kill", "power", "clock", "rot", "membership"];
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawClusterFaults {
    #[serde(default)]
    packages: Vec<String>,
    partition: Option<RawPartition>,
    pause: Option<RawScopes>,
    packet: Option<RawScopes>,
    kill: Option<RawScopes>,
    power: Option<RawClusterPower>,
    membership: Option<RawScopes>,
    clock: Option<RawClock>,
    timing: Option<RawTiming>,
    anchors: Option<faults::anchor::Anchors>,
    rot: Option<toml::Value>,
    defer: Option<u32>,
    aim: Option<toml::Value>,
    #[serde(rename = "swarm")]
    _swarm: Option<bool>,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawAim {
    isolated: Option<String>,
    after: Option<String>,
    majority: Option<String>,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawPartition {
    menu: Option<Vec<RawShape>>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawShape {
    shape: faults::partition::Shape,
    weight: u32,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawScopes {
    scopes: Option<Vec<types::Scope>>,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawClusterPower {
    scopes: Option<Vec<types::Scope>>,
    fanout: Option<u32>,
    shapes: Option<Vec<String>>,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawClock {
    scopes: Option<Vec<types::Scope>>,
    offset: Option<[String; 2]>,
    rates: Option<Vec<f64>>,
    rate_chance: Option<f64>,
    decoy_rate: Option<f64>,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawTiming {
    gap: Option<[String; 2]>,
    hold: Option<[String; 2]>,
    again: Option<f64>,
    resync: Option<String>,
}
impl ClusterFaults {
    pub fn from_value(v: Option<&toml::Value>) -> Result<ClusterFaults, String> {
        let raw: RawClusterFaults = match v {
            None => RawClusterFaults::default(),
            Some(v) => v.clone().try_into().map_err(|e| format!("[faults]: {e}"))?,
        };
        if let Some(p) = raw.packages.iter().find(|p| !CLUSTER_PACKAGES.contains(&p.as_str())) {
            return Err(format!(
                "[faults] package {p:?} is not served for a cluster; only {CLUSTER_PACKAGES:?} are"
            ));
        }
        let on = |p: &str| raw.packages.iter().any(|x| x == p);
        let listed = |p: &str, there: bool| -> Result<(), String> {
            if there && !on(p) {
                return Err(format!("[faults.{p}] without {p} among [faults] packages"));
            }
            Ok(())
        };
        listed("partition", raw.partition.is_some())?;
        listed("pause", raw.pause.is_some())?;
        listed("packet", raw.packet.is_some())?;
        listed("kill", raw.kill.is_some())?;
        listed("power", raw.power.is_some())?;
        listed("membership", raw.membership.is_some())?;
        listed("clock", raw.clock.is_some())?;
        listed("rot", raw.rot.is_some())?;
        let scopes =
            |r: Option<&RawScopes>, def: &[types::Scope]| -> Result<Vec<types::Scope>, String> {
                let s = r.and_then(|r| r.scopes.clone()).unwrap_or_else(|| def.to_vec());
                if s.is_empty() {
                    return Err("[faults] scopes: at least one".into());
                }
                Ok(s)
            };
        use types::Scope::{Minority, One};
        let partition = on("partition")
            .then(|| -> Result<_, String> {
                let menu = match raw.partition.and_then(|p| p.menu) {
                    None => faults::partition::Menu::default(),
                    Some(m) if m.iter().all(|s| s.weight == 0) => {
                        return Err(
                            "[faults.partition] menu: some shape must weigh more than 0".into()
                        );
                    }
                    Some(m) => faults::partition::Menu(
                        m.into_iter().map(|s| (s.shape, s.weight)).collect(),
                    ),
                };
                Ok(faults::schedule::PartitionPackage { menu })
            })
            .transpose()?;
        let pause = on("pause")
            .then(|| {
                scopes(raw.pause.as_ref(), &[One, Minority])
                    .map(|scopes| faults::schedule::PausePackage { scopes })
            })
            .transpose()?;
        let packet = on("packet")
            .then(|| {
                scopes(raw.packet.as_ref(), &[One, Minority])
                    .map(|scopes| faults::schedule::PacketPackage { scopes })
            })
            .transpose()?;
        let kill = on("kill")
            .then(|| {
                scopes(raw.kill.as_ref(), &[One, Minority])
                    .map(|scopes| faults::schedule::KillPackage { scopes })
            })
            .transpose()?;
        let membership = on("membership")
            .then(|| {
                scopes(raw.membership.as_ref(), &[One])
                    .map(|scopes| faults::schedule::MembershipPackage { scopes })
            })
            .transpose()?;
        let power = on("power")
            .then(|| {
                let given = raw.power.as_ref().map(|p| RawScopes { scopes: p.scopes.clone() });
                scopes(given.as_ref(), &[One, Minority])
                    .map(|scopes| faults::schedule::PowerPackage { scopes })
            })
            .transpose()?;
        let clock = on("clock")
            .then(|| -> Result<_, String> {
                let def = faults::schedule::ClockPackage::default();
                let r = raw.clock.unwrap_or_default();
                let offset = match r.offset {
                    None => def.offset,
                    Some([a, b]) => [duration(&a)?, duration(&b)?],
                };
                if offset[0] > offset[1] || offset[0] == 0 {
                    return Err("[faults.clock] offset: need 0 < min <= max".into());
                }
                let rates = match r.rates {
                    None => def.rates,
                    Some(rs) => rs
                        .into_iter()
                        .map(|x| {
                            #[allow(clippy::float_cmp)]
                            if x > 0.0 && x <= 100.0 && x != 1.0 {
                                #[allow(clippy::cast_possible_truncation)]
                                Ok((x * 1e9).round() as i64)
                            } else {
                                Err(format!(
                                    "[faults.clock] rate {x}: a speed above 0, at most 100, not 1"
                                ))
                            }
                        })
                        .collect::<Result<_, _>>()?,
                };
                let rate_chance = r.rate_chance.unwrap_or(def.rate_chance);
                if !(0.0..=1.0).contains(&rate_chance) {
                    return Err(format!("[faults.clock] rate_chance {rate_chance}: a probability"));
                }
                let scopes = r.scopes.unwrap_or(def.scopes);
                #[allow(clippy::float_cmp, clippy::cast_possible_truncation)]
                let decoy_rate = match r.decoy_rate {
                    None => None,
                    Some(x) if x > 0.0 && x <= 100.0 && x != 1.0 => Some((x * 1e9).round() as i64),
                    Some(x) => {
                        return Err(format!(
                            "[faults.clock] decoy_rate {x}: a speed above 0, at most 100, not 1"
                        ));
                    }
                };
                Ok(faults::schedule::ClockPackage {
                    scopes,
                    offset,
                    rates,
                    rate_chance,
                    decoy_rate,
                })
            })
            .transpose()?;
        let d = faults::Timing::default();
        let t = raw.timing.unwrap_or_default();
        let pair =
            |p: Option<[String; 2]>, def: [u64; 2], what: &str| -> Result<[u64; 2], String> {
                let v = match p {
                    None => def,
                    Some([a, b]) => [duration(&a)?, duration(&b)?],
                };
                if v[0] > v[1] {
                    return Err(format!("[faults.timing] {what}: min above max"));
                }
                Ok(v)
            };
        let again = t.again.unwrap_or(d.again);
        if !(0.0..=1.0).contains(&again) {
            return Err(format!("[faults.timing] again {again}: a probability"));
        }
        let timing = faults::Timing {
            gap: pair(t.gap, d.gap, "gap")?,
            hold: pair(t.hold, d.hold, "hold")?,
            again,
            resync: t.resync.as_deref().map(duration).transpose()?.unwrap_or(d.resync),
        };
        let aims = on("partition") || on("pause");
        let aim = match raw.aim {
            Some(toml::Value::Boolean(false)) => None,
            Some(_) if !aims => {
                return Err(
                    "[faults.aim] aims at a cut's or a pause's side: it needs partition or \
                            pause among [faults] packages"
                        .into(),
                );
            }
            _ if !aims => None,
            None | Some(toml::Value::Boolean(true)) => Some(crate::aim::Aim::default()),
            Some(v) => {
                let r: RawAim = v.try_into().map_err(|e| format!("[faults.aim]: {e}"))?;
                let d = crate::aim::Aim::default();
                let get = |x: Option<String>, def: u64| -> Result<u64, String> {
                    x.as_deref().map(duration).transpose().map(|v| v.unwrap_or(def))
                };
                Some(crate::aim::Aim {
                    isolated: get(r.isolated, d.isolated)?,
                    after: get(r.after, d.after)?,
                    majority: get(r.majority, d.majority)?,
                })
            }
        };
        let anchors = raw.anchors.unwrap_or_default();
        for (what, p) in [
            ("role_change", anchors.role_change),
            ("join", anchors.join),
            ("ack", anchors.ack),
            ("new_leader", anchors.new_leader),
        ] {
            if !(0.0..=1.0).contains(&p) {
                return Err(format!("[faults.anchors] {what} {p}: a probability"));
            }
        }
        let fanout = raw.power.as_ref().and_then(|p| p.fanout).unwrap_or(0);
        if fanout > MAX_FANOUT {
            return Err(format!("[faults.power] fanout {fanout}: at most {MAX_FANOUT}"));
        }
        Ok(ClusterFaults {
            partition,
            pause,
            packet,
            kill,
            membership,
            power,
            clock,
            timing,
            anchors,
            defer: raw.defer.unwrap_or(3),
            aim,
            rot: None,
            fanout,
            power_shapes: power_shapes(raw.power.as_ref().and_then(|p| p.shapes.as_ref()))?,
        })
    }
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawFaults {
    #[serde(default)]
    packages: Vec<String>,
    kill: Option<RawKill>,
    power: Option<RawPower>,
    #[serde(rename = "io-error")]
    io_error: Option<RawIoError>,
    rot: Option<RawRot>,
    #[serde(rename = "disk-full")]
    disk_full: Option<RawDiskFull>,
    maintain: Option<RawNodeCall>,
    shutdown: Option<RawNodeCall>,
    upgrade: Option<RawUpgrade>,
    defer: Option<u32>,
    #[serde(rename = "swarm")]
    _swarm: Option<bool>,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawUpgrade {
    driver: Option<String>,
    chance: Option<f64>,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawNodeCall {
    min: Option<String>,
    max: Option<String>,
    kill: Option<f64>,
    actions: Option<Vec<String>>,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawDiskFull {
    chance: Option<f64>,
    hold: Option<[u64; 2]>,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawRot {
    kinds: Option<Vec<types::Rot>>,
    zones: Option<Vec<RawZone>>,
    budget: Option<u32>,
    max_zones: Option<u32>,
    down: Option<f64>,
    live: Option<f64>,
    read: Option<f64>,
    transient: Option<f64>,
    write: Option<f64>,
    refusals: Option<u32>,
    spread: Option<String>,
    per_item: Option<u32>,
    nodes: Option<u32>,
    lag: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawZone {
    class: Option<String>,
    range: Option<[u64; 2]>,
    tail: Option<u64>,
    chunk: Option<u64>,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawIoError {
    errno: Option<f64>,
    short_write: Option<f64>,
    writeback: Option<f64>,
    evict: Option<f64>,
    journal_failure: Option<f64>,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawPower {
    chance: Option<f64>,
    fanout: Option<u32>,
    child_drive: Option<String>,
    shapes: Option<Vec<String>>,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawDisk {
    sector: Option<u32>,
    fs: Option<types::FsProfile>,
    writeback: Option<Writeback>,
    threads: Option<u32>,
    latency: Option<RawLatency>,
    capacity: Option<String>,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawLatency {
    chance: f64,
    max: String,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawKill {
    min: Option<String>,
    max: Option<String>,
    recovery: Option<f64>,
    after_ack: Option<f64>,
    at: Option<Vec<types::FsOpKind>>,
    at_chance: Option<f64>,
    at_recovery: Option<f64>,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawSchedule {
    workers: Option<u32>,
    incarnations: Option<u32>,
    drive: Option<String>,
    drive_txns: Option<u64>,
    deadline: Option<String>,
    max_events: Option<u64>,
    max_vacuous: Option<u32>,
    verify: Option<bool>,
    settle: Option<bool>,
}
const SECTIONS: [&str; 10] = [
    "expect",
    "target",
    "workload",
    "faults",
    "schedule",
    "buggify",
    "disk",
    "ballast",
    "properties",
    "enumerate",
];
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnumerationControl {
    pub ops: u64,
    pub expect: Vec<String>,
}
impl EnumerationControl {
    pub fn of(doc: &toml::Table) -> Result<Option<EnumerationControl>, String> {
        let Some(v) = doc.get("enumerate") else { return Ok(None) };
        let c: EnumerationControl =
            v.clone().try_into().map_err(|e| format!("[enumerate]: {e}"))?;
        if c.ops == 0 || c.expect.is_empty() {
            return Err("[enumerate]: ops above 0 and at least one class expected".into());
        }
        Ok(Some(c))
    }
}
fn required_properties(v: Option<&toml::Value>) -> Result<Vec<String>, String> {
    let Some(v) = v else { return Ok(Vec::new()) };
    let t = v.as_table().ok_or("[properties]: a table")?;
    if let Some(k) = t.keys().find(|k| *k != "required") {
        return Err(format!("[properties]: {k:?} is not a setting; only `required` is"));
    }
    let Some(list) = t.get("required") else { return Ok(Vec::new()) };
    let list = list.as_array().ok_or("[properties] required: a list of messages")?;
    let mut out: Vec<String> = Vec::new();
    for m in list {
        let m = m.as_str().ok_or("[properties] required: each a message, as text")?;
        if m.trim().is_empty() {
            return Err("[properties] required: an empty message".into());
        }
        if out.iter().any(|x| x == m) {
            return Err(format!("[properties] required: {m:?} twice"));
        }
        out.push(m.to_string());
    }
    Ok(out)
}
const PACKAGES: [&str; 8] =
    ["kill", "power", "io-error", "rot", "disk-full", "maintain", "shutdown", "upgrade"];
fn node_call(
    name: &str,
    listed: bool,
    raw: Option<RawNodeCall>,
) -> Result<Option<(NodeCallConfig, Vec<String>)>, String> {
    if !listed {
        if raw.is_some() {
            return Err(format!("[faults.{name}] without {name} among [faults] packages"));
        }
        return Ok(None);
    }
    let raw = raw.unwrap_or_default();
    let min = raw.min.as_deref().map(duration).transpose()?.unwrap_or(100 * MILLISECOND).max(1);
    let max = raw.max.as_deref().map(duration).transpose()?.unwrap_or(2 * SECOND);
    if min > max {
        return Err(format!("[faults.{name}] min is above max"));
    }
    let kill = probability(&format!("[faults.{name}] kill"), raw.kill.unwrap_or(0.3))?;
    Ok(Some((NodeCallConfig { min, max, kill }, raw.actions.unwrap_or_default())))
}
#[derive(Debug, Clone, PartialEq)]
pub struct RotSettings {
    pub package: faults::rot::RotConfig,
    pub refusals: u32,
}
impl RotSettings {
    #[must_use]
    pub fn defaults(sector: u32) -> RotSettings {
        RotSettings {
            package: faults::rot::RotConfig {
                kinds: types::Rot::ALL.to_vec(),
                zones: vec![faults::rot::Zone::everywhere(u64::from(sector))],
                budget: 4,
                max_zones: None,
                down: 0.5,
                live: 0.0,
                read: 0.0,
                transient: 0.0,
                write: 0.0,
                sector,
            },
            refusals: 4,
        }
    }
}
fn cluster_rot(mut raw: RawRot, sector: u32) -> Result<ClusterRot, String> {
    let helical = match raw.spread.take().as_deref() {
        None | Some("helical") => true,
        Some("any") => false,
        Some(s) => return Err(format!("[faults.rot] spread {s:?}: helical or any")),
    };
    let per_item = raw.per_item.take().unwrap_or(1);
    if per_item == 0 {
        return Err("[faults.rot] per_item: at least 1".into());
    }
    let nodes = raw.nodes.take();
    if nodes == Some(0) {
        return Err("[faults.rot] nodes: at least 1".into());
    }
    let lag = raw.lag.take().unwrap_or(false);
    if raw.live.is_some_and(|l| l > 0.0)
        || raw.read.is_some_and(|r| r > 0.0)
        || raw.write.is_some_and(|w| w > 0.0)
    {
        return Err(
            "[faults.rot] a cluster's damage is done between incarnations only (`down`)".into()
        );
    }
    Ok(ClusterRot { settings: rot_settings(raw, sector)?, helical, per_item, nodes, lag })
}
fn bytes(s: &str) -> Result<u64, String> {
    let s = s.trim();
    let (n, unit) = match s.find(|c: char| !c.is_ascii_digit()) {
        Some(i) => s.split_at(i),
        None => (s, ""),
    };
    let n: u64 = n.parse().map_err(|_| format!("[disk] capacity {s:?}: a size, as \"2GiB\""))?;
    let k = match unit.trim() {
        "" | "B" => 1,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        u => {
            return Err(format!("[disk] capacity {s:?}: unit {u:?} is not B, KiB, MiB or GiB"));
        }
    };
    n.checked_mul(k).ok_or_else(|| format!("[disk] capacity {s:?}: too large"))
}
fn probability(what: &str, p: f64) -> Result<f64, String> {
    if (0.0..=1.0).contains(&p) { Ok(p) } else { Err(format!("{what} {p} is not a probability")) }
}
fn rot_settings(raw: RawRot, sector: u32) -> Result<RotSettings, String> {
    let def = RotSettings::defaults(sector);
    let kinds = raw.kinds.unwrap_or(def.package.kinds);
    if kinds.is_empty() {
        return Err("[faults.rot] kinds: at least one".into());
    }
    let zones = match raw.zones {
        None => def.package.zones,
        Some(zs) => zs
            .into_iter()
            .map(|z| {
                let chunk = z.chunk.unwrap_or(u64::from(sector));
                if chunk == 0 {
                    return Err("[faults.rot] zones: a chunk of at least 1 byte".to_string());
                }
                let extent = match (z.range, z.tail) {
                    (Some(_), Some(_)) => {
                        return Err("[faults.rot] zones: a range or a tail, not both".to_string());
                    }
                    (Some([lo, hi]), None) if lo >= hi => {
                        return Err(format!("[faults.rot] zones: range [{lo}, {hi}] is empty"));
                    }
                    (Some([lo, hi]), None) => faults::rot::Extent::Range(lo, hi),
                    (None, Some(0)) => {
                        return Err("[faults.rot] zones: a tail of at least 1 byte".into());
                    }
                    (None, Some(n)) => faults::rot::Extent::Tail(n),
                    (None, None) => faults::rot::Extent::Whole,
                };
                Ok(faults::rot::Zone { class: z.class, extent, chunk })
            })
            .collect::<Result<Vec<_>, String>>()?,
    };
    if zones.is_empty() {
        return Err("[faults.rot] zones: at least one".into());
    }
    if raw.max_zones == Some(0) {
        return Err("[faults.rot] max_zones: at least 1".into());
    }
    let refusals = raw.refusals.unwrap_or(def.refusals);
    if refusals == 0 {
        return Err("[faults.rot] refusals: at least 1".into());
    }
    Ok(RotSettings {
        package: faults::rot::RotConfig {
            kinds,
            zones,
            budget: raw.budget.unwrap_or(def.package.budget),
            max_zones: raw.max_zones,
            down: probability("[faults.rot] down", raw.down.unwrap_or(def.package.down))?,
            live: probability("[faults.rot] live", raw.live.unwrap_or(def.package.live))?,
            read: probability("[faults.rot] read", raw.read.unwrap_or(def.package.read))?,
            transient: probability(
                "[faults.rot] transient",
                raw.transient.unwrap_or(def.package.transient),
            )?,
            write: probability("[faults.rot] write", raw.write.unwrap_or(0.0))?,
            sector,
        },
        refusals,
    })
}
impl RotSettings {
    #[must_use]
    pub fn to_table(&self) -> toml::Table {
        let p = &self.package;
        let mut t = toml::Table::new();
        let kinds = toml::Value::try_from(&p.kinds).expect("kinds");
        t.insert("kinds".into(), kinds);
        let zones: Vec<toml::Value> = p
            .zones
            .iter()
            .map(|z| {
                let mut zt = toml::Table::new();
                if let Some(c) = &z.class {
                    zt.insert("class".into(), c.clone().into());
                }
                let int = |v: u64| toml::Value::Integer(i64::try_from(v).unwrap_or(i64::MAX));
                match z.extent {
                    faults::rot::Extent::Whole => {}
                    faults::rot::Extent::Range(lo, hi) => {
                        zt.insert("range".into(), toml::Value::Array(vec![int(lo), int(hi)]));
                    }
                    faults::rot::Extent::Tail(n) => {
                        zt.insert("tail".into(), int(n));
                    }
                }
                zt.insert("chunk".into(), int(z.chunk));
                toml::Value::Table(zt)
            })
            .collect();
        t.insert("zones".into(), toml::Value::Array(zones));
        t.insert("budget".into(), i64::from(p.budget).into());
        if let Some(m) = p.max_zones {
            t.insert("max_zones".into(), i64::from(m).into());
        }
        for (k, v) in [
            ("down", p.down),
            ("live", p.live),
            ("read", p.read),
            ("transient", p.transient),
            ("write", p.write),
        ] {
            t.insert(k.into(), v.into());
        }
        t.insert("refusals".into(), i64::from(self.refusals).into());
        t
    }
}
impl RunConfig {
    pub fn load(path: &Path) -> Result<RunConfig, ConfigError> {
        let err = |msg: String| ConfigError { path: path.display().to_string(), msg };
        let text = std::fs::read_to_string(path).map_err(|e| err(e.to_string()))?;
        let abs = std::fs::canonicalize(path).map_err(|e| err(e.to_string()))?;
        let doc: toml::Table = toml::from_str(&text).map_err(|e| err(e.to_string()))?;
        RunConfig::from_doc(&abs, doc).map_err(err)
    }
    pub fn from_doc(path: &Path, mut doc: toml::Table) -> Result<RunConfig, String> {
        if let Some(k) = doc.keys().find(|k| !SECTIONS.contains(&k.as_str())) {
            return Err(format!("unknown section or key {k:?}"));
        }
        EnumerationControl::of(&doc)?;
        let expect = match doc.get("expect") {
            None => Expect::Validity(Validity::Valid),
            Some(v) => parse_expect(v)?,
        };
        let base = path.parent().unwrap_or(Path::new("."));
        let driver = doc
            .get("target")
            .and_then(|t| t.get("client"))
            .and_then(|c| c.get("driver"))
            .and_then(toml::Value::as_str)
            .ok_or("[target.client] driver is missing")?;
        let driver = resolve_driver(base, driver);
        if let Some(c) = doc
            .get_mut("target")
            .and_then(|t| t.get_mut("client"))
            .and_then(toml::Value::as_table_mut)
        {
            c.insert("driver".into(), toml::Value::String(driver.display().to_string()));
        }
        if let Some(u) = doc
            .get_mut("faults")
            .and_then(|f| f.get_mut("upgrade"))
            .and_then(toml::Value::as_table_mut)
            && let Some(d) = u.get("driver").and_then(toml::Value::as_str).map(str::to_owned)
        {
            let d = resolve_driver(base, &d);
            u.insert("driver".into(), toml::Value::String(d.display().to_string()));
        }
        if let Some(c) =
            doc.get_mut("target").and_then(|t| t.get_mut("server")).and_then(|s| s.as_table_mut())
            && let Some(cmd) = c.get("command").and_then(toml::Value::as_str).map(str::to_owned)
        {
            c.insert(
                "command".into(),
                toml::Value::String(resolve_driver(base, &cmd).display().to_string()),
            );
        }
        let target = doc.get("target").cloned().ok_or("no [target]")?;
        let spec = TargetSpec::from_value(target).map_err(|e: SpecError| e.to_string())?;
        let workload =
            doc.get("workload").cloned().unwrap_or(toml::Value::Table(toml::Table::new()));
        let workload = WorkloadConfig::from_value(workload)?;
        let buggify: BTreeMap<String, f64> = match doc.get("buggify") {
            None => BTreeMap::new(),
            Some(b) => b.clone().try_into().map_err(|e| format!("[buggify]: {e}"))?,
        };
        let cluster = spec.cluster.is_some();
        let mut cluster_faults =
            if cluster { Some(ClusterFaults::from_value(doc.get("faults"))?) } else { None };
        let swarm = doc
            .get("faults")
            .and_then(|f| f.get("swarm"))
            .map(|v| v.as_bool().ok_or("[faults] swarm: true or false"))
            .transpose()?
            .unwrap_or(false);
        if swarm && expect != Expect::Validity(Validity::Valid) {
            return Err(format!(
                "[faults] swarm on a control (expect = {expect}): a control runs with the faults \
                 that reach its defect, never a swarm draw that may leave them out"
            ));
        }
        let required = required_properties(doc.get("properties"))?;
        let faults: RawFaults = match doc.get("faults") {
            None => RawFaults::default(),
            Some(_) if cluster => RawFaults::default(),
            Some(f) => f.clone().try_into().map_err(|e| format!("[faults]: {e}"))?,
        };
        if let Some(cf) = &mut cluster_faults
            && doc
                .get("faults")
                .and_then(|f| f.get("packages"))
                .and_then(|p| p.as_array())
                .is_some_and(|p| p.iter().any(|x| x.as_str() == Some("rot")))
        {
            let sector = doc
                .get("disk")
                .ok_or("the rot package needs a [disk]: damage is done on each node's")?
                .get("sector")
                .and_then(toml::Value::as_integer)
                .map_or(Ok(DiskConfig::default().sector), u32::try_from)
                .map_err(|e| format!("[disk] sector: {e}"))?;
            let raw: RawRot = match doc.get("faults").and_then(|f| f.get("rot")) {
                None => RawRot::default(),
                Some(r) => r.clone().try_into().map_err(|e| format!("[faults.rot]: {e}"))?,
            };
            cf.rot = Some(cluster_rot(raw, sector)?);
        }
        if cluster_faults.as_ref().is_some_and(|f| f.power.is_some()) && doc.get("disk").is_none() {
            return Err("the power package needs a [disk]: each node's crash is planned by its \
                        disk's model"
                .into());
        }
        if let Some(f) = cluster_faults.as_ref().filter(|f| f.fanout > 0) {
            if swarm {
                return Err("[faults.power] fanout with [faults] swarm: a swarm may draw the \
                            power package off, and the fan-out with it"
                    .into());
            }
            if f.rot.is_some() {
                return Err("[faults.power] fanout with the rot package: a child's image may \
                            drop damage its prefix holds active"
                    .into());
            }
            if f.membership.is_some() {
                return Err("[faults.power] fanout with the membership package: a child \
                            relaunches the spec's nodes, not the members a change made"
                    .into());
            }
        }
        if let Some(p) = faults.packages.iter().find(|p| !PACKAGES.contains(&p.as_str())) {
            return Err(format!("[faults] package {p:?} is not served yet; only {PACKAGES:?} are"));
        }
        let disk = match doc.get("disk") {
            None => None,
            Some(d) => {
                let raw: RawDisk = d.clone().try_into().map_err(|e| format!("[disk]: {e}"))?;
                let def = DiskConfig::default();
                let sector = raw.sector.unwrap_or(def.sector);
                if !sector.is_power_of_two() || sector > 4096 {
                    return Err(format!("[disk] sector {sector}: a power of two, at most 4096"));
                }
                let latency = match raw.latency {
                    None => None,
                    Some(l) if (0.0..=1.0).contains(&l.chance) => {
                        Some((l.chance, duration(&l.max)?))
                    }
                    Some(l) => {
                        return Err(format!(
                            "[disk.latency] chance {} is not a probability",
                            l.chance
                        ));
                    }
                };
                let threads = raw.threads.unwrap_or(def.threads);
                if threads == 0 {
                    return Err("[disk] threads: at least 1".into());
                }
                let capacity = raw.capacity.as_deref().map(bytes).transpose()?;
                Some(DiskConfig {
                    sector,
                    fs: raw.fs.unwrap_or(def.fs).usable()?,
                    threads,
                    latency,
                    writeback: raw.writeback.unwrap_or_default(),
                    capacity,
                })
            }
        };
        let power = if faults.packages.iter().any(|p| p == "power") {
            let raw_power = faults.power.unwrap_or_default();
            let chance = raw_power.chance.unwrap_or(0.3);
            if !(0.0..=1.0).contains(&chance) {
                return Err(format!("[faults.power] chance {chance} is not a probability"));
            }
            let Some(d) = disk else {
                return Err("the power package needs a [disk]".into());
            };
            if d.fs == types::FsProfile::Strict {
                return Err("[disk] fs \"strict\" is never drawn by power losses".into());
            }
            if !faults.packages.iter().any(|p| p == "kill") {
                return Err("the power package follows kills: it needs the kill package".into());
            }
            let fanout = raw_power.fanout.unwrap_or(0);
            if fanout > MAX_FANOUT {
                return Err(format!("[faults.power] fanout {fanout}: at most {MAX_FANOUT}"));
            }
            if fanout > 0 && faults.packages.iter().any(|p| p == "rot") {
                return Err("[faults.power] fanout with the rot package: a child's image may \
                            drop damage its prefix holds active"
                    .into());
            }
            if fanout > 0 && swarm {
                return Err("[faults.power] fanout with [faults] swarm: a swarm may draw the \
                            power package off, and the fan-out with it"
                    .into());
            }
            let child_drive = raw_power.child_drive.as_deref().map(duration).transpose()?;
            if child_drive.is_some() && fanout == 0 {
                return Err("[faults.power] child_drive without fanout: only a fan-out's \
                            children drive after their recovery"
                    .into());
            }
            if child_drive == Some(0) {
                return Err("[faults.power] child_drive 0: leave it out for children that only \
                            recover"
                    .into());
            }
            let shapes = power_shapes(raw_power.shapes.as_ref())?;
            Some(PowerConfig { chance, fanout, child_drive, shapes })
        } else {
            if faults.power.is_some() {
                return Err("[faults.power] without power among [faults] packages".into());
            }
            None
        };
        let mut disk_kill = None;
        let kill = if faults.packages.iter().any(|p| p == "kill") {
            let raw = faults.kill.unwrap_or_default();
            if let Some(at) = raw.at.clone().filter(|a| !a.is_empty()) {
                if disk.is_none() {
                    return Err("[faults.kill] at: kills at disk operations need a [disk]".into());
                }
                if at.contains(&types::FsOpKind::Release) {
                    return Err(RELEASE_NO_KILL_POINT.into());
                }
                let chance = probability("[faults.kill] at_chance", raw.at_chance.unwrap_or(0.01))?;
                let recovery =
                    probability("[faults.kill] at_recovery", raw.at_recovery.unwrap_or(chance))?;
                disk_kill = Some(faults::disk_kill::DiskKillConfig {
                    at: at.into_iter().collect(),
                    chance,
                    recovery,
                });
            }
            let d = KillConfig::default();
            let k = KillConfig {
                min: raw.min.as_deref().map(duration).transpose()?.unwrap_or(d.min).max(1),
                max: raw.max.as_deref().map(duration).transpose()?.unwrap_or(d.max),
                recovery: raw.recovery.unwrap_or(d.recovery),
                after_ack: raw.after_ack.unwrap_or(d.after_ack),
            };
            if k.min > k.max {
                return Err("[faults.kill] min is above max".into());
            }
            Some(k)
        } else {
            None
        };
        let io_error = if faults.packages.iter().any(|p| p == "io-error") {
            if disk.is_none() {
                return Err("the io-error package needs a [disk]".into());
            }
            let raw = faults.io_error.unwrap_or_default();
            let d = faults::io_error::IoErrorConfig::default();
            let p = |what: &str, v: Option<f64>, def: f64| {
                probability(&format!("[faults.io-error] {what}"), v.unwrap_or(def))
            };
            Some(faults::io_error::IoErrorConfig {
                errno: p("errno", raw.errno, d.errno)?,
                short_write: p("short_write", raw.short_write, d.short_write)?,
                writeback: p("writeback", raw.writeback, d.writeback)?,
                evict: p("evict", raw.evict, d.evict)?,
                journal_failure: p("journal_failure", raw.journal_failure, d.journal_failure)?,
            })
        } else {
            if faults.io_error.is_some() {
                return Err("[faults.io-error] without io-error among [faults] packages".into());
            }
            None
        };
        let disk_full = if faults.packages.iter().any(|p| p == "disk-full") {
            if disk.is_none() {
                return Err("the disk-full package needs a [disk]".into());
            }
            let raw = faults.disk_full.unwrap_or_default();
            let d = faults::disk_full::DiskFullConfig::default();
            let hold = raw.hold.unwrap_or(d.hold);
            if hold[0] > hold[1] {
                return Err(format!("[faults.disk-full] hold {hold:?}: min above max"));
            }
            let chance = probability("[faults.disk-full] chance", raw.chance.unwrap_or(d.chance))?;
            Some(faults::disk_full::DiskFullConfig { chance, hold })
        } else {
            if faults.disk_full.is_some() {
                return Err("[faults.disk-full] without disk-full among [faults] packages".into());
            }
            None
        };
        let listed = |name: &str| faults.packages.iter().any(|p| p == name);
        let maintain = node_call("maintain", listed("maintain"), faults.maintain)?
            .map(|(schedule, actions)| MaintainConfig { schedule, actions });
        let shutdown = match node_call("shutdown", listed("shutdown"), faults.shutdown)? {
            Some((_, actions)) if !actions.is_empty() => {
                return Err("[faults.shutdown] actions: only maintain takes actions".into());
            }
            s => s.map(|(schedule, _)| schedule),
        };
        let upgrade = match (listed("upgrade"), faults.upgrade) {
            (true, raw) => {
                let raw = raw.unwrap_or_default();
                let driver = raw.driver.ok_or("[faults.upgrade] driver is missing")?;
                let chance = probability("[faults.upgrade] chance", raw.chance.unwrap_or(0.5))?;
                Some(UpgradeConfig { driver: PathBuf::from(driver), chance })
            }
            (false, Some(_)) => {
                return Err("[faults.upgrade] without upgrade among [faults] packages".into());
            }
            (false, None) => None,
        };
        let rot = if faults.packages.iter().any(|p| p == "rot") {
            let Some(d) = disk else {
                return Err("the rot package needs a [disk]".into());
            };
            let raw = faults.rot.unwrap_or_default();
            if raw.spread.is_some()
                || raw.per_item.is_some()
                || raw.nodes.is_some()
                || raw.lag.is_some()
            {
                return Err("[faults.rot] spread, per_item, nodes and lag are a cluster's".into());
            }
            Some(rot_settings(raw, d.sector)?)
        } else {
            if faults.rot.is_some() {
                return Err("[faults.rot] without rot among [faults] packages".into());
            }
            None
        };
        let raw: RawSchedule = match doc.get("schedule") {
            None => RawSchedule::default(),
            Some(s) => s.clone().try_into().map_err(|e| format!("[schedule]: {e}"))?,
        };
        let d = Schedule::default();
        let schedule = Schedule {
            workers: raw.workers,
            incarnations: raw.incarnations.unwrap_or(d.incarnations).max(1),
            drive: raw.drive.as_deref().map(duration).transpose()?.unwrap_or(d.drive),
            drive_txns: raw.drive_txns,
            deadline: raw.deadline.as_deref().map(duration).transpose()?.unwrap_or(d.deadline),
            max_events: raw.max_events.unwrap_or(d.max_events),
            max_vacuous: raw.max_vacuous.unwrap_or(d.max_vacuous).max(1),
            verify: raw.verify.unwrap_or(d.verify),
            settle: raw.settle.unwrap_or(d.settle),
        };
        let sessions = spec.client.sessions_per_driver;
        if schedule.workers.is_some_and(|w| w == 0 || w > sessions) {
            return Err(format!("[schedule] workers: between 1 and the {sessions} sessions"));
        }
        let ballast =
            doc.get("ballast").map(crate::ballast::BallastConfig::from_value).transpose()?;
        if let Some(b) = &ballast {
            if cluster && b.workers >= sessions {
                return Err(format!(
                    "[ballast] workers {}: a cluster's ballast takes the last driver's sessions, \
                     which must keep one of its {sessions} for a client worker",
                    b.workers
                ));
            }
            let clients =
                if cluster { sessions - b.workers } else { schedule.workers.unwrap_or(sessions) };
            if clients + b.workers > sessions {
                return Err(format!(
                    "[ballast] workers {}: with {clients} client workers more than the {sessions} \
                     sessions per driver; lower [schedule] workers or raise sessions_per_driver",
                    b.workers
                ));
            }
        }
        Ok(RunConfig {
            path: path.to_path_buf(),
            doc,
            expect,
            spec,
            workload,
            buggify,
            kill,
            power,
            disk_kill,
            io_error,
            disk_full,
            maintain,
            shutdown,
            upgrade,
            defer: faults.defer.unwrap_or(3),
            swarm,
            rot,
            disk,
            schedule,
            ballast,
            cluster_faults,
            clock_preload: None,
            required,
            boundaries: false,
            guided: None,
            regenerate: None,
        })
    }
    #[must_use]
    pub fn workers(&self) -> u32 {
        self.schedule.workers.unwrap_or(self.spec.client.sessions_per_driver)
    }
    pub fn draw_engine(&self, rng: &mut Choices) -> Result<(wire::Value, toml::Table), String> {
        let mut drawn = toml::Table::new();
        let value = self
            .spec
            .engine
            .draw(|name, range| {
                let v = draw_range(range, rng)
                    .map_err(|why| SpecError::Invalid { field: format!("engine.{name}"), why })?;
                drawn.insert(name.to_string(), v.clone());
                Ok(v)
            })
            .map_err(|e| e.to_string())?;
        for (name, option) in &self.spec.engine.options {
            if let target::EngineOption::Value(v) = option {
                drawn.insert(name.clone(), v.clone());
            }
        }
        Ok((value, drawn))
    }
}
fn draw_range(range: &toml::Table, rng: &mut Choices) -> Result<toml::Value, String> {
    if let Some(pick) = range.get("pick") {
        let items = pick.as_array().filter(|a| !a.is_empty()).ok_or("pick: a non-empty array")?;
        return Ok(rng.pick(items).clone());
    }
    let r = range.get("range").and_then(toml::Value::as_array).ok_or("range: [lo, hi]")?;
    let bound =
        |i: usize| r.get(i).and_then(toml::Value::as_integer).and_then(|v| u64::try_from(v).ok());
    let (Some(lo), Some(hi)) = (bound(0), bound(1)) else {
        return Err("range: two non-negative integers".into());
    };
    if lo > hi {
        return Err("range: lo above hi".into());
    }
    let v = match range.get("favour").and_then(toml::Value::as_str) {
        Some("edges") => rng.favouring_edges(lo, hi, &[], 0.5),
        None => rng.range(lo, hi),
        Some(f) => return Err(format!("favour {f:?}: only \"edges\"")),
    };
    Ok(toml::Value::Integer(i64::try_from(v).map_err(|e| e.to_string())?))
}
fn parse_expect(v: &toml::Value) -> Result<Expect, String> {
    match v {
        toml::Value::String(s) => match s.as_str() {
            "valid" => Ok(Expect::Validity(Validity::Valid)),
            "invalid" => Ok(Expect::Validity(Validity::Invalid)),
            "unknown" => Ok(Expect::Validity(Validity::Unknown)),
            other => Err(format!(
                "expect = {other:?}: valid, invalid, unknown, {{ class }} or {{ class = [...] }}"
            )),
        },
        toml::Value::Table(t) if t.len() == 1 => match t.get("class") {
            Some(toml::Value::String(c)) => Ok(Expect::Class(c.clone())),
            Some(toml::Value::Array(a)) => {
                let cs: Vec<String> =
                    a.iter().filter_map(|c| c.as_str().map(str::to_string)).collect();
                let distinct: std::collections::BTreeSet<&String> = cs.iter().collect();
                if cs.len() < 2 || cs.len() != a.len() || distinct.len() != cs.len() {
                    return Err("expect: `class` lists two or more distinct classes".into());
                }
                Ok(Expect::Classes(cs))
            }
            _ => Err("expect: `class` is a class or a list of classes".into()),
        },
        toml::Value::Table(_) => Err("expect: a table names only `class`".into()),
        _ => Err("expect: a string, { class = \"…\" } or { class = [\"…\", …] }".into()),
    }
}
fn duration(text: &str) -> Result<Nanos, String> {
    let d = target::parse_duration(text)?;
    u64::try_from(d.as_nanos()).map_err(|e| e.to_string())
}
fn resolve_driver(base: &Path, driver: &str) -> PathBuf {
    let p = Path::new(driver);
    if p.components().count() == 1 && !p.is_absolute() {
        let mut dirs = Vec::new();
        if let Some(d) = std::env::var_os("TAHQIQ_DRIVER_DIR") {
            dirs.push(PathBuf::from(d));
        }
        if let Some(d) =
            std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf))
        {
            dirs.push(d.clone());
            if let Some(up) = d.parent() {
                dirs.push(up.to_path_buf());
            }
        }
        for d in dirs {
            let c = d.join(p);
            if c.is_file() {
                return c;
            }
        }
    }
    let joined = base.join(p);
    std::fs::canonicalize(&joined).unwrap_or(joined)
}
