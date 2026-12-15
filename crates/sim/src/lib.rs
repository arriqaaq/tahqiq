pub mod brute;
mod config;
mod engine;
pub mod fixed;
mod known;
mod oracle;
mod run;
pub use config::{Config, CrashMode, Kind, Shape};
pub use known::{
    Anomaly, Element, Fate, Intent, Known, MODELS, ReadList, Reads, Sim, Step, SurvivalClass,
    Window,
};
pub use oracle::{Analysis, analyze};
use random::{Choices, Stream};
#[must_use]
pub fn generate(config: &Config, seed: u64) -> Sim {
    let mut choices = Choices::live(Stream::root(seed).fork("sim"));
    generate_with(config, &mut choices)
}
#[must_use]
pub fn generate_with(config: &Config, choices: &mut Choices) -> Sim {
    run::generate(config, choices)
}
#[must_use]
pub fn key_name(id: u32) -> history::Key {
    run::key_of(id)
}
