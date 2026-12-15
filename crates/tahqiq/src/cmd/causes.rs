use run::causes::search::{End, Reading};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    run: PathBuf,
    #[arg(long)]
    keep_images: bool,
    #[arg(long, value_name = "N", default_value_t = run::causes::stats::WITHOUT)]
    replays: u32,
    #[arg(
        long,
        value_name = "N",
        default_value_t = run::causes::search::Options::default().dd_budget
    )]
    dd_budget: usize,
    #[arg(long, value_name = "SECONDS")]
    time_limit: Option<u64>,
}
pub(crate) fn main(a: &Args) -> ExitCode {
    if a.keep_images {
        run::prune::keep_images();
    }
    let opts = run::causes::Options {
        search: run::causes::search::Options {
            without: a.replays,
            dd_budget: a.dd_budget,
            ..run::causes::search::Options::default()
        },
        time_limit: a.time_limit.map(Duration::from_secs),
    };
    let done = match run::causes::run(&a.run, &opts) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("tahqiq causes: {e}");
            return crate::exit::harness();
        }
    };
    let r = &done.record;
    let name = |id: &usize| r.faults.get(*id).map_or_else(|| id.to_string(), |f| f.label.clone());
    if let Some(b) = &r.base {
        println!(
            "with every fault ({}): {} of {} replays failed",
            b.source, b.evidence.failures, b.evidence.replays
        );
    }
    if let Some(why) = &r.sizing.short {
        println!("no dependence can be shown: {why}");
    } else if r.sizing.replays > 0 {
        println!("each fault removed or moved: {} replays (sized to the base)", r.sizing.replays);
    }
    for (what, ids) in
        [("depends on", &r.depends), ("suppressed by", &r.suppresses), ("timed by", &r.timing)]
    {
        for id in ids {
            println!("{what} fault {id}: {}", name(id));
        }
    }
    match (&r.curve.reading, &r.curve.refused) {
        (Some(Reading::Rise { from, to }), _) => {
            println!("the curve rises between transactions {from} and {to}");
        }
        (Some(Reading::Flat), _) => {
            println!("the curve is flat: no cause located in time");
        }
        (None, Some(why)) => {
            println!("the curve: not measured: {why}");
        }
        (None, None) => {}
    }
    match (&r.dd.isolated, &r.dd.refused) {
        (Some(i), _) => {
            let d: Vec<String> = i.difference().iter().map(ToString::to_string).collect();
            println!(
                "dd: the difference {{{}}} ({} configurations tested{})",
                d.join(", "),
                i.tests.len(),
                i.stopped.as_ref().map_or_else(String::new, |w| format!(", stopped: {w}"))
            );
        }
        (None, Some(why)) => {
            println!("dd: not run: {why}");
        }
        (None, None) => {}
    }
    for p in &done.problems {
        eprintln!("tahqiq causes: {p}");
    }
    println!("{}", done.dir.display());
    match r.end {
        End::Done => crate::exit::pass(),
        End::Stopped => {
            println!("stopped before the search ended: {}", r.why.as_deref().unwrap_or("?"));
            crate::exit::stopped()
        }
        _ => {
            eprintln!("tahqiq causes: {}", r.why.as_deref().unwrap_or("ended by an error"));
            crate::exit::harness()
        }
    }
}
