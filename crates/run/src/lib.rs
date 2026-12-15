pub mod aim;
pub mod ballast;
pub mod campaign;
pub mod causes;
pub mod checker;
#[cfg(target_os = "linux")]
mod cluster;
pub mod cluster_composer;
#[cfg(target_os = "linux")]
mod cluster_damage;
pub mod composer;
pub mod config;
pub mod coverage;
pub mod cut;
pub mod enumerate;
pub mod explain;
pub mod export;
pub mod failure;
pub mod fanout;
pub mod gauntlet;
pub mod guide;
pub mod handoff;
pub mod inspect;
pub mod lifecycle;
pub mod manifest;
pub mod matrix;
mod power;
pub mod properties;
pub mod prune;
pub mod rate;
pub mod regress;
pub mod replay;
mod rot;
pub mod runlevel;
pub mod runner;
pub mod selftest;
pub mod session;
pub mod shrink;
pub mod swarm;
pub mod swarm_yield;
pub use campaign::{Campaign, CampaignReport, RunSummary, check_dir};
pub use checker::{Failure, Report};
pub use composer::{Composer, KillWhy, RunCall};
pub use config::{Expect, RunConfig};
pub use history;
pub use manifest::{Manifest, RunResult};
use std::path::Path;
pub fn inputs(manifest: &Manifest) -> Result<checker::Inputs, String> {
    let cfg = RunConfig::from_doc(Path::new(&manifest.config_path), manifest.config.clone())?;
    let caps = wire::Capabilities {
        modes: [manifest.mode.clone()].into_iter().collect(),
        ..wire::Capabilities::default()
    };
    fn of<W: workloads::Workload>(
        c: W::Config,
        caps: &wire::Capabilities,
    ) -> Result<(std::sync::Arc<dyn lifecycle::Intents>, workloads::Analysis), String> {
        let w = W::new(c, caps).map_err(|e| e.to_string())?;
        let analysis = w.analysis();
        Ok((std::sync::Arc::new(lifecycle::IntentsOf(w)), analysis))
    }
    let (intents, rebuilt) = match &cfg.workload {
        config::WorkloadConfig::ListAppend(c) => of::<workloads::ListAppend>(c.clone(), &caps)?,
        config::WorkloadConfig::Register(c) => {
            of::<workloads::register::Register>(c.clone(), &caps)?
        }
        config::WorkloadConfig::Timestamps(c) => of::<workloads::Timestamps>(c.clone(), &caps)?,
        config::WorkloadConfig::Ranges(c) => of::<workloads::Ranges>(c.clone(), &caps)?,
        config::WorkloadConfig::Bank(c) => of::<workloads::Bank>(c.clone(), &caps)?,
        config::WorkloadConfig::Internal(c) => of::<workloads::Internal>(c.clone(), &caps)?,
        config::WorkloadConfig::Model(c) => of::<workloads::ModelWorkload>(c.clone(), &caps)?,
        config::WorkloadConfig::Probes(c) => of::<workloads::Probes>(c.clone(), &caps)?,
        config::WorkloadConfig::Acks(c) => of::<workloads::Acks>(c.clone(), &caps)?,
    };
    let analysis = manifest.analysis.clone().unwrap_or(rebuilt);
    let contract = manifest.contract.clone().unwrap_or_default();
    Ok(checker::Inputs {
        model: checker::model(&contract, &manifest.mode),
        embedded: cfg.spec.topology == target::Topology::Embedded,
        analysis,
        lifecycle: lifecycle::Inputs {
            intents,
            contract,
            max_vacuous: cfg.schedule.max_vacuous,
            child_after: manifest.parent.as_ref().map(|p| p.crash),
        },
    })
}
