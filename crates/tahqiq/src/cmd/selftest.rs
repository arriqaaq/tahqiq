use std::path::{Path, PathBuf};
use std::process::ExitCode;
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    #[arg(long)]
    testdata: Option<PathBuf>,
    #[arg(long, default_value_t = 1)]
    scale: u64,
}
pub(crate) fn main(a: &Args) -> ExitCode {
    let Some(testdata) = a
        .testdata
        .clone()
        .or_else(|| std::env::current_dir().ok().as_deref().and_then(find_testdata))
    else {
        eprintln!(
            "selftest: no testdata/elle/expected.toml here or above; run it inside the \
             repository or pass --testdata"
        );
        return crate::exit::harness();
    };
    let mut failed = false;
    for oracle in run::selftest::oracles(&testdata, a.scale.max(1)) {
        let (n, bad) = oracle.run();
        if bad.is_empty() {
            println!("ok    {}: {n} checks", oracle.name());
        } else {
            failed = true;
            println!("FAIL  {}: {} of {n} checks disagree", oracle.name(), bad.len());
            for b in bad.iter().take(20) {
                println!("      {b}");
            }
        }
    }
    if failed { crate::exit::failure() } else { crate::exit::pass() }
}
fn find_testdata(from: &Path) -> Option<PathBuf> {
    from.ancestors()
        .map(|d| d.join("testdata"))
        .find(|t| t.join("elle").join("expected.toml").is_file())
}
