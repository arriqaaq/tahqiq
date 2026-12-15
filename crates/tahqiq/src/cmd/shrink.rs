use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    run: PathBuf,
    #[arg(long)]
    keep_images: bool,
    #[arg(long)]
    history_only: bool,
    #[arg(
        long,
        value_name = "N",
        default_value_t = run::shrink::Options::default().budget.candidates
    )]
    budget: u64,
    #[arg(long, value_name = "N", default_value_t = run::shrink::IMAGES)]
    images: u32,
    #[arg(long, value_name = "N", default_value_t = run::runlevel::search::REPLAYS)]
    replays: u64,
    #[arg(long)]
    no_regenerate: bool,
    #[arg(long, value_name = "SECONDS")]
    time_limit: Option<u64>,
}
pub(crate) fn main(a: &Args) -> ExitCode {
    if a.keep_images {
        run::prune::keep_images();
    }
    let opts = run::shrink::Options {
        budget: run::shrink::Budget { candidates: a.budget },
        images: a.images,
        time_limit: a.time_limit.map(Duration::from_secs),
        history_only: a.history_only,
        run_level: Some(run::runlevel::search::Options {
            replays: a.replays,
            regenerate: !a.no_regenerate,
        }),
    };
    let done = match run::shrink::shrink(&a.run, &opts) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("tahqiq shrink: {e}");
            return crate::exit::harness();
        }
    };
    let s = &done.summary;
    match &s.image {
        run::shrink::ImageStep::NotTried { why } => {
            println!("crash image: not tried: {why}");
        }
        run::shrink::ImageStep::Reproduced { incarnation, dir, tried } => {
            println!(
                "crash image: the failure reproduced from incarnation {incarnation}'s image ({} tried): {dir}",
                tried.len()
            );
        }
        run::shrink::ImageStep::NotReproduced { tried, stopped } => {
            println!(
                "crash image: no image's recovery failed as the run did ({} tried{})",
                tried.len(),
                stopped.as_ref().map_or_else(String::new, |w| format!(", stopped: {w}"))
            );
        }
    }
    let fp = s.fingerprint.as_ref().map_or_else(|| "(none)".into(), ToString::to_string);
    println!(
        "history: {} operations, {} micro-operations -> {} operations, {} micro-operations: {fp}, \
         certificate {}",
        s.before.operations, s.before.mops, s.after.operations, s.after.mops, s.certificate
    );
    for k in &s.kinds {
        println!("  {}: {} candidates, {} accepted", k.kind, k.judged, k.accepted);
    }
    let kept: Vec<String> = s.invocations.iter().map(ToString::to_string).collect();
    println!("  operations kept, by invocation: {}", kept.join(" "));
    for n in &s.new_failures {
        let f = n.fingerprint.as_ref().map_or_else(|| "(none)".into(), ToString::to_string);
        println!("  new failure {f} ({} candidates), never accepted: {}", n.candidates, n.dir);
    }
    let mut stopped = false;
    match &s.run_level {
        None => {}
        Some(r) if !r.ran => match r.refused {
            Some(run::runlevel::shell::Refusal::Child) => {
                println!("run level: not applicable: {}", r.why.as_deref().unwrap_or("?"));
            }
            Some(run::runlevel::shell::Refusal::Rate) => {
                println!("run level: not run: {}", r.why.as_deref().unwrap_or("?"));
            }
            Some(run::runlevel::shell::Refusal::Harness) | None => {
                println!("run level: not run: {}", r.why.as_deref().unwrap_or("?"));
                eprintln!("tahqiq shrink: run level: {}", r.why.as_deref().unwrap_or("?"));
                println!("{}", done.dir.display());
                return crate::exit::harness();
            }
        },
        Some(r) => {
            let (b, f) = (r.before, r.after);
            println!(
                "run level: {} incarnation-ending faults, {} faults, {} intents on {} workers, {}                  values, {} ballast -> {}, {}, {} on {}, {}, {}; {} replays, anchor {:.3} -> {:.3}: {:?}",
                b.incarnations,
                b.faults,
                b.txns,
                b.workers,
                b.values,
                b.ballast,
                f.incarnations,
                f.faults,
                f.txns,
                f.workers,
                f.values,
                f.ballast,
                r.replays,
                r.anchor.0,
                r.anchor.1,
                r.end
            );
            if let Some(w) = &r.witness {
                println!("  the shrunk run: {w}");
            }
            if let Some(w) = &r.regenerated {
                println!("  the regenerated run: {w}");
            }
            match r.end {
                run::runlevel::search::End::Done => {}
                run::runlevel::search::End::Error | run::runlevel::search::End::Running => {
                    eprintln!("tahqiq shrink: run level: {}", r.why.as_deref().unwrap_or("?"));
                    println!("{}", done.dir.display());
                    return crate::exit::harness();
                }
                _ => {
                    println!("  run level stopped: {}", r.why.as_deref().unwrap_or("?"));
                    stopped = true;
                }
            }
        }
    }
    println!("{}", done.dir.display());
    match s.end {
        run::shrink::End::Shrunk if stopped => crate::exit::stopped(),
        run::shrink::End::Shrunk => crate::exit::pass(),
        run::shrink::End::Stopped => {
            println!("stopped before the search ended: {}", s.stopped.as_deref().unwrap_or("?"));
            crate::exit::stopped()
        }
        _ => {
            eprintln!("tahqiq shrink: {}", s.why.as_deref().unwrap_or("ended by an error"));
            crate::exit::harness()
        }
    }
}
