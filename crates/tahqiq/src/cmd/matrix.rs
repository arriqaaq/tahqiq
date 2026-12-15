use std::path::PathBuf;
use std::process::ExitCode;
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    #[arg(short = 'c', long = "config", value_name = "CONFIG")]
    config: Vec<PathBuf>,
    #[arg(long, default_value = "configs")]
    configs: PathBuf,
    #[arg(long, default_value_t = 5)]
    iterations: u64,
    #[arg(long, default_value_t = 2)]
    parallel: u32,
    #[arg(long, default_value = "1", value_parser = super::seed)]
    seed: u64,
    #[arg(long, default_value = "runs/matrix")]
    runs: PathBuf,
    #[arg(long, default_value = "controls.md")]
    out: PathBuf,
    #[arg(long)]
    only: Option<String>,
    #[arg(long, default_value_t = 0)]
    again: u64,
}
pub(crate) fn main(a: &Args) -> ExitCode {
    let fail = |e: &str| {
        eprintln!("tahqiq matrix: {e}");
        crate::exit::harness()
    };
    let seed = a.seed;
    let mut planted = match run::matrix::planted(&a.configs) {
        Ok(p) => p,
        Err(e) => return fail(&e),
    };
    if !a.config.is_empty() {
        let canon =
            |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let wanted: Vec<PathBuf> = a.config.iter().map(|c| canon(c)).collect();
        for (w, given) in wanted.iter().zip(&a.config) {
            if !planted.iter().any(|p| canon(&p.config) == *w) {
                return fail(&format!(
                    "{}: not a config under {} that plants a defect",
                    given.display(),
                    a.configs.display()
                ));
            }
        }
        planted.retain(|p| wanted.contains(&canon(&p.config)));
    }
    if let Some(only) = &a.only {
        planted.retain(|p| p.name.contains(only.as_str()));
    }
    let o = run::matrix::Options {
        iterations: a.iterations,
        parallel: a.parallel,
        seed,
        runs: a.runs.clone(),
        again: a.again,
    };
    let ran = run::matrix::run(&planted, &o, |r| {
        let met = if r.met() { "met" } else { "NOT MET" };
        eprintln!(
            "{}: {} of {} as expected ({met}) {:?}",
            r.planted.name, r.as_expected, r.runs, r.classes
        );
    });
    let (rows, declared) = match ran {
        Ok(x) => x,
        Err(e) => return fail(&e),
    };
    if let Err(e) = std::fs::write(&a.out, run::matrix::render(&rows, &declared, &o)) {
        return fail(&format!("{}: {e}", a.out.display()));
    }
    match run::matrix::gate(&rows, &declared) {
        run::matrix::Gate::Met => crate::exit::pass(),
        run::matrix::Gate::Failed => crate::exit::failure(),
        run::matrix::Gate::Harness(e) => {
            eprintln!("matrix: {e}");
            crate::exit::harness()
        }
    }
}
