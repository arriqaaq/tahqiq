use std::path::PathBuf;
use std::process::ExitCode;
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    #[arg(default_value = "regressions")]
    dir: PathBuf,
    #[arg(long, value_name = "RUN", requires = "name")]
    save: Option<PathBuf>,
    #[arg(long, value_name = "NAME", requires = "save")]
    name: Option<String>,
    #[arg(long, requires = "save")]
    control: bool,
}
pub(crate) fn main(a: &Args) -> ExitCode {
    if let (Some(run), Some(name)) = (&a.save, &a.name) {
        let kind = if a.control { run::regress::Kind::Control } else { run::regress::Kind::Case };
        return match run::regress::save(run, &a.dir, name, kind) {
            Ok(at) => {
                println!("{}", at.display());
                crate::exit::pass()
            }
            Err(e) => {
                eprintln!("tahqiq regress: {e}");
                crate::exit::harness()
            }
        };
    }
    let results = match run::regress::run(&a.dir) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("tahqiq regress: {e}");
            return crate::exit::harness();
        }
    };
    for r in run::regress::ordered(&results) {
        let side = |s: &Option<run::regress::Side>| {
            s.as_ref().map_or_else(
                || "-".into(),
                |s| format!("{} of {} failed", s.evidence.failures, s.evidence.replays),
            )
        };
        println!(
            "{:?} {} ({:?}): fixed {}, buggified {}{}",
            r.outcome,
            r.case.name,
            r.case.kind,
            side(&r.fixed),
            side(&r.buggified),
            r.error
                .as_ref()
                .or_else(|| r.fixed.as_ref().and_then(|f| f.why.as_ref()))
                .map_or_else(String::new, |e| format!(": {e}"))
        );
    }
    println!("{} cases", results.len());
    if run::regress::found_failure(&results) {
        crate::exit::failure()
    } else if results.iter().any(|r| {
        matches!(
            r.outcome,
            run::regress::Outcome::HarnessError | run::regress::Outcome::NotCarriedOut
        )
    }) {
        crate::exit::harness()
    } else {
        crate::exit::pass()
    }
}
