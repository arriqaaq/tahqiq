use std::path::PathBuf;
use std::process::ExitCode;
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    run: PathBuf,
    #[arg(long, required = true)]
    jsonl: bool,
}
pub(crate) fn main(a: &Args) -> ExitCode {
    debug_assert!(a.jsonl);
    let stdout = std::io::stdout();
    match run::export::jsonl(&a.run, std::io::BufWriter::new(stdout.lock())) {
        Ok(x) if x.tail == run::export::Tail::Clean => crate::exit::pass(),
        Ok(x) => {
            eprintln!("tahqiq export: {} entries; the history ends torn: {:?}", x.entries, x.tail);
            crate::exit::harness()
        }
        Err(e) => {
            eprintln!("tahqiq export: {e}");
            crate::exit::harness()
        }
    }
}
