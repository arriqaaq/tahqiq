use std::path::PathBuf;
use std::process::ExitCode;
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    run: PathBuf,
}
pub(crate) fn main(a: &Args) -> ExitCode {
    match run::handoff::write(&a.run) {
        Ok((dir, m)) => {
            println!(
                "{} faults, {} crash images, certificate from {} ({})",
                m.faults,
                m.images.len(),
                m.certificate,
                m.validation
            );
            println!("{}", dir.display());
            crate::exit::pass()
        }
        Err(e) => {
            eprintln!("tahqiq handoff: {e}");
            crate::exit::harness()
        }
    }
}
