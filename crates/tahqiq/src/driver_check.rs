use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};
use target::driver_check::{CheckOptions, CheckTimeouts, check_driver, engine_from_toml};
use types::NodeId;
use wire::{Endpoint, Role, Value};
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    driver: PathBuf,
    #[arg(long, value_enum, default_value_t = RoleArg::Embedded)]
    role: RoleArg,
    #[arg(long, value_name = "TOML")]
    engine: Option<PathBuf>,
    #[arg(long = "endpoint", value_name = "NODE=ADDR", value_parser = endpoint)]
    endpoints: Vec<Endpoint>,
    #[arg(long)]
    seed: Option<u64>,
    #[arg(long, default_value = "30s", value_name = "DURATION", value_parser = duration)]
    call_timeout: std::time::Duration,
    #[arg(long, default_value = "30s", value_name = "DURATION", value_parser = duration)]
    ready_timeout: std::time::Duration,
    #[arg(long, value_name = "DIR")]
    dir: Option<PathBuf>,
}
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum RoleArg {
    Embedded,
    Client,
}
pub(crate) fn run(args: &Args) -> ExitCode {
    match check(args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("tahqiq driver-check: {e}");
            crate::exit::harness()
        }
    }
}
fn check(args: &Args) -> Result<ExitCode, String> {
    let engine = match &args.engine {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .map_err(|e| format!("--engine {}: {e}", path.display()))?;
            engine_from_toml(&text).map_err(|e| format!("--engine {}: {e}", path.display()))?
        }
        None => Value::Null,
    };
    let endpoints = args.endpoints.clone();
    let timeouts = CheckTimeouts {
        call: args.call_timeout,
        ready: args.ready_timeout,
        ..CheckTimeouts::default()
    };
    let (dir, temp) = match &args.dir {
        Some(d) => (d.clone(), None),
        None => {
            let t = tempfile::Builder::new()
                .prefix("tahqiq-driver-check-")
                .tempdir()
                .map_err(|e| format!("cannot make a temporary directory: {e}"))?;
            (t.path().to_path_buf(), Some(t))
        }
    };
    let opts = CheckOptions {
        driver: args.driver.clone(),
        role: match args.role {
            RoleArg::Embedded => Role::Embedded,
            RoleArg::Client => Role::Client,
        },
        engine,
        endpoints,
        work_dir: dir.clone(),
        seed: args.seed.unwrap_or_else(clock_seed),
        timeouts,
    };
    let report = check_driver(&opts).map_err(|e| e.to_string())?;
    println!("{report}");
    if report.passed() {
        return Ok(crate::exit::pass());
    }
    if let Some(t) = temp {
        let kept = t.keep();
        println!("the launches' stderr and data are kept in {}", kept.display());
    }
    Ok(crate::exit::failure())
}
fn endpoint(text: &str) -> Result<Endpoint, String> {
    let (node, addr) = text.split_once('=').ok_or_else(|| format!("{text:?}: not NODE=ADDR"))?;
    let node: u32 = node.parse().map_err(|_| format!("{text:?}: {node:?} is not a node"))?;
    Ok(Endpoint { node: NodeId(node), addr: addr.to_string() })
}
fn duration(text: &str) -> Result<std::time::Duration, String> {
    target::parse_duration(text).map_err(|e| e.to_string())
}
fn clock_seed() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos() % u128::from(u64::MAX)).unwrap_or(0))
}
