use run::{Campaign, RunSummary};
use std::path::PathBuf;
use std::process::ExitCode;
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    #[arg(short, long)]
    config: PathBuf,
    #[arg(long, default_value = "runs")]
    runs: PathBuf,
    #[arg(long, conflicts_with = "duration")]
    iterations: Option<u64>,
    #[arg(long, value_parser = super::duration)]
    duration: Option<std::time::Duration>,
    #[arg(long, value_parser = super::seed)]
    seed: Option<u64>,
    #[arg(long, default_value_t = 1)]
    parallel: u32,
    #[arg(long)]
    keep_going: bool,
    #[arg(long)]
    keep_passing: bool,
    #[arg(long)]
    failed_dir: Option<PathBuf>,
    #[arg(long)]
    guide: bool,
}
pub(crate) fn main(a: &Args) -> ExitCode {
    let (seed, duration) = (a.seed, a.duration);
    let c = Campaign {
        config: a.config.clone(),
        runs: a.runs.clone(),
        iterations: a.iterations,
        duration,
        seed,
        parallel: a.parallel,
        keep_going: a.keep_going,
        keep_passing: a.keep_passing,
        failed_dir: a.failed_dir.clone(),
        guide: a.guide,
    };
    match c.run(|s| {
        print(s);
        report_of(s);
    }) {
        Ok(report) => {
            let met = report.runs.iter().filter(|r| r.as_expected()).count();
            println!("{met} of {} runs as expected", report.runs.len());
            properties(&report.properties);
            coverage(&report.coverage);
            buckets(&report.buckets);
            if report.found_failure() {
                return crate::exit::failure();
            }
            if let Some(e) = report.harness_error() {
                eprintln!("run: {e}");
                return crate::exit::harness();
            }
            crate::exit::pass()
        }
        Err(e) => fail(&e),
    }
}
fn properties(p: &run::properties::Report) {
    use run::properties::State;
    let count = |s: State| p.properties.values().filter(|o| o.state == s).count();
    println!(
        "properties: {} met, {} unmet, {} unreached, {} failed, {} unjudged; {} gaps, {} sometimes \
         never true",
        count(State::Met),
        count(State::Unmet),
        count(State::Unreached),
        count(State::Failed),
        count(State::Unjudged),
        p.gaps.len(),
        p.never_true.len(),
    );
    for m in &p.gaps {
        let state = p.properties.get(m).map_or("?", |o| match o.state {
            State::Unreached => "unreached",
            State::Unmet => "never true",
            State::Failed => "failed",
            State::Met => "met",
            State::Unjudged => "unjudged: a catalog error",
        });
        println!("  gap ({state}): {m}");
    }
    for m in &p.missing_catalogs {
        println!("  no whole catalog: {m}");
    }
    for r in &p.errored {
        println!("  properties missing: run {r} never ran");
    }
    for e in &p.catalog_errors {
        println!("  catalog error: {e}");
    }
    for m in &p.required_unmet {
        println!("  REQUIRED, NOT MET: {m}");
    }
    for e in &p.config_errors {
        println!("  CONFIG ERROR: {e}");
    }
}
fn coverage(g: &run::coverage::Growth) {
    let last = |l: Option<u64>| l.map_or_else(|| "never".to_string(), |i| format!("run {i}"));
    println!("coverage over {} runs (last growth {} runs ago):", g.runs, g.since_growth());
    for (name, s) in &g.signals {
        println!("  {name}: {} cells, last grew at {}", s.total, last(s.last_grew));
    }
    println!(
        "  behaviour: {} distinct, last new at {}",
        g.behaviours.total,
        last(g.behaviours.last_grew)
    );
    for (name, m) in &g.watermarks {
        println!("  watermark {name}: {} (set at {})", m.value, last(m.at));
    }
    for p in &g.capped {
        println!("  log templates capped: {p}");
    }
}
fn buckets(b: &run::fanout::Buckets) {
    if b.buckets.is_empty() {
        return;
    }
    let children: u64 = b.buckets.values().map(|c| c.children).sum();
    println!("fan-out: {children} children in {} buckets", b.buckets.len());
    for c in b.buckets.values() {
        let Some(k) = &c.key else { continue };
        let losses: Vec<&str> = k.losses.iter().map(String::as_str).collect();
        println!(
            "  {} {} [{}] pages {} after {}: {} children, {} images, {} invalid; {}",
            k.config,
            k.shape,
            losses.join(" "),
            k.pages,
            k.cause,
            c.children,
            c.images.len(),
            c.invalid,
            c.exemplars.join(" ")
        );
    }
}
fn print(s: &RunSummary) {
    let dir = s.dir.as_ref().map_or_else(|| "(removed)".into(), |d| d.display().to_string());
    match (&s.result, &s.error) {
        (Some(r), _) => {
            let fp = r.fingerprint.as_ref().map_or_else(String::new, |f| format!(" {f}"));
            let met = if r.as_expected { "as expected" } else { "NOT AS EXPECTED" };
            let stopped =
                r.stopped.as_ref().map_or_else(String::new, |w| format!(" (stopped: {w})"));
            let power = if r.stats.power_losses == 0 {
                String::new()
            } else {
                let shapes: Vec<String> =
                    r.stats.shapes.iter().map(|(k, n)| format!("{k} {n}")).collect();
                format!(", {} power losses ({})", r.stats.power_losses, shapes.join(", "))
            };
            println!(
                "run {:016x}: {:?}{fp}, expected {}: {met}{stopped}; {} ops, {} incarnations, {} kills{power}, {} ms; {dir}",
                s.seed,
                r.validity,
                r.expect,
                r.stats.invoked,
                r.stats.incarnations,
                r.stats.kills,
                r.millis
            );
            if !r.children.is_empty() {
                let count = |v: Option<types::Validity>| {
                    r.children.iter().filter(|c| c.validity == v).count()
                };
                println!(
                    "  {} children: {} valid, {} unknown, {} invalid, {} not run; overall {:?}",
                    r.children.len(),
                    count(Some(types::Validity::Valid)),
                    count(Some(types::Validity::Unknown)),
                    count(Some(types::Validity::Invalid)),
                    count(None),
                    r.overall().0
                );
                for c in &r.children {
                    if let Some(e) = &c.error {
                        println!("  child {}: harness error: {e}", c.child);
                    } else if c.validity != Some(types::Validity::Valid) {
                        let fp =
                            c.fingerprint.as_ref().map_or_else(String::new, |f| format!(" {f}"));
                        println!("  child {} ({}): {:?}{fp}", c.child, c.bucket.shape, c.validity);
                    }
                }
            }
            if let Some(e) = &s.error {
                println!("run {:016x}: harness error: {e}; {dir}", s.seed);
            }
        }
        (None, Some(e)) => {
            println!("run {:016x}: harness error: {e}; {dir}", s.seed);
        }
        (None, None) => {
            println!("run {:016x}: no result; {dir}", s.seed);
        }
    }
}
fn wants_report(s: &RunSummary) -> bool {
    let passed = s.error.is_none()
        && s.result
            .as_ref()
            .is_some_and(|r| r.as_expected && r.overall().0 == types::Validity::Valid);
    s.dir.is_some() && !passed
}
fn report_of(s: &RunSummary) {
    let Some(dir) = s.dir.as_ref().filter(|_| wants_report(s)) else { return };
    match report::write(dir) {
        Ok(w) => {
            println!("  report: {}", w.html.display());
            for p in &w.problems {
                println!("  report: not read: {p}");
            }
        }
        Err(e) => {
            eprintln!("tahqiq run: no report for {}: {e}", dir.display());
        }
    }
}
fn fail(e: &str) -> ExitCode {
    eprintln!("tahqiq run: {e}");
    crate::exit::harness()
}
