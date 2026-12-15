use std::path::PathBuf;
use std::process::ExitCode;
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    run: PathBuf,
}
pub(crate) fn main(a: &Args) -> ExitCode {
    let written = if report::campaign::is_campaign(&a.run) {
        report::campaign::write(&a.run).map(|w| (w.html, w.json, w.bytes, w.problems))
    } else {
        report::write(&a.run).map(|w| (w.html, w.json, w.bytes, w.problems))
    };
    match written {
        Ok((html, json, bytes, problems)) => {
            for p in &problems {
                eprintln!("tahqiq report: not read: {p}");
            }
            println!("{} ({bytes} bytes)", html.display());
            println!("{}", json.display());
            if problems.is_empty() { crate::exit::pass() } else { crate::exit::harness() }
        }
        Err(e) => {
            eprintln!("tahqiq report: {e}");
            crate::exit::harness()
        }
    }
}
