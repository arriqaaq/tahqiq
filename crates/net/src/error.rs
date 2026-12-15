use crate::expect::Mismatch;
use crate::{Endpoint, NetemError, PlanError};
#[derive(Debug, thiserror::Error)]
pub enum LabError {
    #[error("the lab cannot run here: {0}")]
    Unsupported(String),
    #[error("{what}: {source}")]
    Io { what: String, source: std::io::Error },
    #[error(
        "{what}: the kernel answered errno {errno}{}",
        .message.as_deref().map(|m|format!(" ({m})")).unwrap_or_default()
    )]
    Netlink { what: String, errno: i32, message: Option<String> },
    #[error("{what}: {why}")]
    Decode { what: String, why: String },
    #[error(
        "the lab is not as intended: {}",
        .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
    )]
    Mismatch(Vec<Mismatch>),
    #[error("probe from {from} to {to}: {why}")]
    Probe { from: Endpoint, to: Endpoint, why: String },
    #[error("the lab has no {0}")]
    Unknown(Endpoint),
    #[error("the lab already has {0}")]
    Exists(Endpoint),
    #[error("{0}")]
    Busy(String),
    #[error("the lab is broken by an earlier failure: {0}")]
    Broken(String),
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error(transparent)]
    Netem(#[from] NetemError),
}
