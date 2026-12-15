use std::path::PathBuf;
use std::process::ExitCode;
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    run: PathBuf,
    #[arg(long)]
    keep_images: bool,
    #[arg(
        long,
        conflicts_with = "until_rate",
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    attempts: Option<u32>,
    #[arg(long)]
    until_rate: bool,
    #[arg(long, value_name = "SECONDS", conflicts_with = "attempts")]
    time_limit: Option<u64>,
    #[arg(long, requires = "attempts", conflicts_with = "until_rate")]
    without_damage: bool,
    #[arg(long)]
    across_builds: bool,
}
fn attempt_line(n: u32, at: &run::replay::Attempt, without_damage: bool) -> String {
    let Some(d) = &at.divergence else {
        return format!(
            "attempt {n}: harness error: {}: counted neither way; no divergence (no history)",
            at.harness_error.as_deref().unwrap_or("none")
        );
    };
    let verdict = match (&at.harness_error, &at.run.result) {
        (Some(e), _) => format!("harness error: {e}"),
        (None, Some(r)) => {
            let fp = r.fingerprint.as_ref().map_or_else(String::new, |f| format!(" {f}"));
            format!("{:?}{fp}", r.validity)
        }
        (None, None) => "harness error".to_string(),
    };
    let faults = match d.matches {
        Some(m) => {
            format!(
                "{} disk faults ({} anchored kills): {} matched exactly, {} by class, {} unmatched",
                d.faults, d.anchored_kills, m.exact, m.by_class, m.unmatched
            )
        }
        None => format!("{} disk faults, none replayed (no disk)", d.faults),
    };
    let damage = match d.damage_matches {
        Some(m) => {
            format!(
                "{} damages at rest: {} done to their file, {} to a file of their class, {} not done",
                d.damage, m.exact, m.by_class, m.unmatched
            )
        }
        None if without_damage => "replayed without its damage at rest".to_string(),
        None => format!("{} damages at rest", d.damage),
    };
    let counted = if at.harness_error.is_some() {
        "counted neither way"
    } else if at.reproduced {
        "reproduced"
    } else {
        "NOT reproduced"
    };
    format!(
        "attempt {n}: {verdict}: {counted}; divergence: {} of {} transactions replayed, {} with \
         another outcome, {} of {} kills fired, {} of {} fault acts done, {faults}, {} power \
         losses: {} exact, {} planned again, {damage}, incarnations {} recorded and {} replayed",
        d.replayed,
        d.transactions,
        d.outcomes_differ,
        d.kills_fired,
        d.kills,
        d.acts_done,
        d.acts,
        d.power_losses,
        d.power_exact,
        d.power_replanned,
        d.incarnations.0,
        d.incarnations.1,
    )
}
fn attribution_line(a: Option<&run::replay::Attribution>) -> Option<String> {
    Some(match a? {
        run::replay::Attribution::Confirmed { replays } => {
            format!("served-corrupt confirmed: {replays} replays without the damage passed")
        }
        run::replay::Attribution::Persists { replays, fingerprint } => {
            format!(
                "served-corrupt not the damage's: replayed without it, the failure persists as \
             {fingerprint} (replay {replays})"
            )
        }
        run::replay::Attribution::Undecided { replays } => {
            format!(
                "served-corrupt undecided: none of {replays} replays without the damage gave a wrong \
             answer, but not every one passed"
            )
        }
        run::replay::Attribution::Stopped { replays, why } => {
            format!(
                "served-corrupt undecided: the replays without the damage stopped at {replays} \
             ({why}), counted neither way"
            )
        }
    })
}
fn count_exit(r: &run::replay::Reproduction) -> u8 {
    if r.stopped.is_some() || !r.problems.is_empty() {
        crate::exit::HARNESS
    } else if r.attempts.iter().any(|a| a.reproduced) {
        crate::exit::PASS
    } else {
        crate::exit::FAILURE
    }
}
fn rate_exit(outcome: &run::rate::Outcome, problems: bool) -> u8 {
    use crate::exit::{FAILURE, HARNESS, PASS, STOPPED};
    use run::rate::{Outcome, Stop};
    match outcome {
        _ if problems => HARNESS,
        Outcome::Reproduced(_) => PASS,
        Outcome::Rejected { .. } => FAILURE,
        Outcome::Stopped { why: Stop::HarnessError { .. }, .. } => HARNESS,
        Outcome::Stopped { why: Stop::WallClock { .. }, .. } => STOPPED,
    }
}
pub(crate) fn main(a: &Args) -> ExitCode {
    if a.keep_images {
        run::prune::keep_images();
    }
    let options =
        run::replay::Options { damage: !a.without_damage, across_builds: a.across_builds };
    let each = |n: u32, at: &run::replay::Attempt| {
        println!("{}", attempt_line(n, at, a.without_damage));
    };
    if let Some(attempts) = a.attempts {
        return match run::replay::reproduce(&a.run, attempts, options, each) {
            Ok(r) => {
                let counted = r.failure.counted.unwrap_or_default();
                println!(
                    "reproduced {} of {} judged (counts only: a rate is --until-rate's)",
                    counted.failures, counted.replays
                );
                if let Some(line) = attribution_line(r.attribution.as_ref()) {
                    println!("{line}");
                }
                println!("recorded in {}", r.dir.join(run::failure::FILE).display());
                if let Some(why) = &r.stopped {
                    eprintln!("tahqiq reproduce: stopped by {}", run::failure::stop(why));
                }
                for p in &r.problems {
                    eprintln!("tahqiq reproduce: not recorded: {p}");
                }
                ExitCode::from(count_exit(&r))
            }
            Err(e) => {
                eprintln!("tahqiq reproduce: {e}");
                crate::exit::harness()
            }
        };
    }
    let limit = a.time_limit.map(std::time::Duration::from_secs);
    match run::replay::reproduce_until_rate(&a.run, options, limit, each) {
        Ok(r) => {
            println!("{}", r.failure.summary);
            if let Some(note) = &r.failure.range {
                println!("note: {note}");
            }
            if let (Some(batch), Some(budget)) = (r.failure.batch, r.failure.budget) {
                println!("discovery batch {batch} of {budget} on this build");
            }
            if let Some(line) = attribution_line(r.attribution.as_ref()) {
                println!("{line}");
            }
            println!("recorded in {}", r.dir.join(run::failure::FILE).display());
            if r.established {
                println!("written to {}", a.run.join(run::failure::FILE).display());
            } else {
                println!(
                    "{} keeps the outcome established before (this one decided nothing)",
                    a.run.join(run::failure::FILE).display()
                );
            }
            for p in &r.problems {
                eprintln!("tahqiq reproduce: not recorded: {p}");
            }
            ExitCode::from(rate_exit(&r.outcome, !r.problems.is_empty()))
        }
        Err(e) => {
            eprintln!("tahqiq reproduce: {e}");
            crate::exit::harness()
        }
    }
}
