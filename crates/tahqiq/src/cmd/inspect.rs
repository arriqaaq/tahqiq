use run::inspect::Inspection;
use std::path::PathBuf;
use std::process::ExitCode;
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    image: PathBuf,
    #[arg(long)]
    target: PathBuf,
    #[arg(long)]
    engine: Option<PathBuf>,
}
pub(crate) fn main(a: &Args) -> ExitCode {
    let fail = |e: &str| {
        eprintln!("tahqiq inspect: {e}");
        crate::exit::harness()
    };
    let cfg = match run::RunConfig::load(&a.target) {
        Ok(c) => c,
        Err(e) => return fail(&e.to_string()),
    };
    let engine = match &a.engine {
        None => None,
        Some(p) => {
            match std::fs::read_to_string(p)
                .map_err(|e| e.to_string())
                .and_then(|t| toml::from_str::<toml::Table>(&t).map_err(|e| e.to_string()))
            {
                Ok(t) => Some(t),
                Err(e) => return fail(&format!("{}: {e}", p.display())),
            }
        }
    };
    match run::inspect::inspect(&a.image, &cfg, engine.as_ref()) {
        Ok(Inspection::Opened(v)) => {
            println!("{}: opened; verify {} ({} rows)", a.image.display(), v.outcome, v.rows);
            if v.outcome == "ok" { crate::exit::pass() } else { crate::exit::failure() }
        }
        Ok(Inspection::NotOpened(why)) => {
            println!("{}: not opened: {why}", a.image.display());
            crate::exit::failure()
        }
        Ok(Inspection::NotLaunched(why)) => fail(&format!("could not launch the driver: {why}")),
        Err(e) => fail(&e),
    }
}
