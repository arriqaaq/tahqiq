use std::path::PathBuf;
use std::process::ExitCode;
use types::Validity;
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    run: PathBuf,
    #[arg(long, default_value_t = 40)]
    ops: u64,
    #[arg(long, default_value_t = 2)]
    cap: usize,
    #[arg(long, default_value_t = 4)]
    parallel: usize,
    #[arg(long)]
    keep_passing: bool,
    #[arg(long)]
    damage: bool,
}
pub(crate) fn main(a: &Args) -> ExitCode {
    if a.damage {
        return sweep(a);
    }
    let options = run::enumerate::Options {
        ops: a.ops,
        cap: a.cap,
        parallel: a.parallel,
        keep_passing: a.keep_passing,
    };
    match run::enumerate::enumerate(&a.run, options) {
        Ok(r) => {
            println!(
                "segment {:?}: {} sync boundaries, {} states listed, {} distinct images opened",
                r.segment,
                r.boundaries,
                r.listed,
                r.states.len()
            );
            for (role, node) in &r.roles {
                println!("  {} enumerated on node {}", role.name(), node.0);
            }
            for k in &r.skipped {
                println!(
                    "  skipped: {} node {} boundary {}: {}",
                    k.role.name(),
                    k.node.0,
                    k.boundary,
                    k.why
                );
            }
            for s in &r.states {
                if s.validity == Some(Validity::Valid) {
                    continue;
                }
                let fp = s.fingerprint.as_ref().map_or_else(String::new, |f| format!(" {f}"));
                let what = match (&s.error, s.validity) {
                    (Some(e), _) => format!("harness error: {e}"),
                    (None, v) => format!("{v:?}{fp}"),
                };
                let strict = if s.strict_only { " [strict only]" } else { "" };
                let whose = match (s.role, s.node) {
                    (Some(r), Some(n)) => format!("{} node {}, ", r.name(), n.0),
                    _ => String::new(),
                };
                println!(
                    "  {whose}boundary {} ({}), {}{strict}: {what}; {}",
                    s.boundary, s.sync, s.label, s.dir
                );
            }
            match r.first_failure() {
                Some(s) => {
                    println!(
                        "first failure: boundary {} ({}), {} ({})",
                        s.boundary,
                        s.sync,
                        s.label,
                        if s.targeted { "a targeted state" } else { "a subset" }
                    );
                }
                None => {
                    println!("no failure under the run's profile");
                }
            }
            let unjudged = r.unjudged().len();
            if r.first_failure().is_some() {
                crate::exit::failure()
            } else if unjudged > 0 {
                eprintln!(
                    "tahqiq enumerate: {unjudged} children judged nothing (not run, or `Unknown` \
                     with something owed): no failure found is not a pass"
                );
                crate::exit::harness()
            } else {
                crate::exit::pass()
            }
        }
        Err(e) => {
            eprintln!("tahqiq enumerate: {e}");
            crate::exit::harness()
        }
    }
}
fn sweep(a: &Args) -> ExitCode {
    let options = run::enumerate::Options {
        ops: a.ops,
        cap: a.cap,
        parallel: a.parallel,
        keep_passing: a.keep_passing,
    };
    match run::enumerate::sweep(&a.run, options) {
        Ok(r) => {
            let ran: Vec<&run::enumerate::Swept> =
                r.faults.iter().filter(|f| f.skipped.is_none()).collect();
            let delivered = ran.iter().filter(|f| f.delivered).count();
            println!(
                "segment {:?}: {} faults listed, {} skipped for lack of a contract entry, {} run, {} delivered",
                r.segment,
                r.faults.len(),
                r.skipped(),
                ran.len(),
                delivered
            );
            for (role, node) in &r.roles {
                println!("  {} swept on node {}", role.name(), node.0);
            }
            let whose = |f: &run::enumerate::Swept| match (f.role, f.node) {
                (Some(r), Some(n)) => format!("{} node {}, ", r.name(), n.0),
                _ => String::new(),
            };
            for f in &ran {
                if f.validity == Some(Validity::Valid) {
                    continue;
                }
                let fp = f.fingerprint.as_ref().map_or_else(String::new, |x| format!(" {x}"));
                let what = match (&f.error, f.validity) {
                    (Some(e), _) => format!("harness error: {e}"),
                    (None, v) => format!("{v:?}{fp}"),
                };
                println!("  {}{} at {} ({}): {what}; {}", whose(f), f.fault, f.at, f.class, f.dir);
            }
            for f in ran.iter().filter(|f| !f.delivered && f.error.is_none()) {
                println!(
                    "  {}{} at {} ({}): never delivered, judged nothing; {}",
                    whose(f),
                    f.fault,
                    f.at,
                    f.class,
                    f.dir
                );
            }
            match (r.first_failure(), r.validity()) {
                (Some(f), _) => {
                    println!("first failure: {}{} at {}", whose(f), f.fault, f.at);
                    crate::exit::failure()
                }
                (None, Validity::Valid) => {
                    println!("no failure");
                    crate::exit::pass()
                }
                (None, v) => {
                    println!(
                        "{v:?}: {} of {} faults run were delivered and judged; no failure found is not a pass",
                        ran.iter().filter(|f| f.delivered && f.error.is_none()).count(),
                        ran.len()
                    );
                    crate::exit::harness()
                }
            }
        }
        Err(e) => {
            eprintln!("tahqiq enumerate --damage: {e}");
            crate::exit::harness()
        }
    }
}
