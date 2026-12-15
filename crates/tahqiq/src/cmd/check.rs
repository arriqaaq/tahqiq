use std::path::PathBuf;
use std::process::ExitCode;
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    #[arg(required = true, num_args = 1..)]
    runs: Vec<PathBuf>,
    #[arg(long)]
    events: bool,
    #[arg(long)]
    explain: bool,
    #[arg(long = "op", value_name = "INDEX")]
    ops: Vec<u64>,
    #[arg(long = "key", value_name = "KEY")]
    keys: Vec<String>,
    #[arg(long)]
    defects: bool,
    #[arg(long)]
    ballast: bool,
}
fn print_defects(dir: &std::path::Path) -> Result<(), String> {
    let manifest = run::Manifest::read(dir)?;
    let enabled: Vec<String> = manifest
        .config
        .get("buggify")
        .and_then(|b| b.as_table())
        .map(|t| t.keys().cloned().collect())
        .unwrap_or_default();
    let (fired, processes) = run::explain::defect_firings(dir)?;
    println!("planted defects, over {processes} driver processes:");
    for name in enabled.iter().filter(|n| !fired.contains_key(*n)) {
        println!("  {name}: enabled, never fired");
    }
    for (name, f) in &fired {
        println!("  {name}: fired {} times, in {} of the processes", f.total, f.processes);
    }
    if enabled.is_empty() && fired.is_empty() {
        println!("  (none enabled)");
    }
    Ok(())
}
fn print_keys(dir: &std::path::Path, keys: &[String]) -> Result<(), String> {
    use run::history::Event;
    let keys: Vec<run::history::Key> =
        keys.iter().map(|k| run::history::Key(k.as_bytes().to_vec())).collect();
    let entries = history_of(dir)?;
    let mut invoked = std::collections::BTreeMap::new();
    println!("operations touching {}:", keys.iter().map(key_text).collect::<Vec<_>>().join(", "));
    for e in &entries {
        let (invoke, outcome, mops) = match &e.event {
            Event::Invoke { .. } => {
                invoked.insert(e.index, ());
                continue;
            }
            Event::Complete { invoke, completion, observed } => {
                (*invoke, format!("{:?}", completion.outcome), &observed.mops)
            }
            Event::Late { invoke, observed, .. } => (*invoke, "late".into(), &observed.mops),
            Event::Abandon { invoke, recorded, .. } => (*invoke, "abandoned".into(), recorded),
            Event::Launch { .. }
            | Event::Ready { .. }
            | Event::Kill { .. }
            | Event::Exit { .. }
            | Event::Replace { .. } => {
                println!("  {:>6} {:?}", e.index, e.event);
                continue;
            }
            _ => continue,
        };
        if !mops.iter().any(|m| keys.iter().any(|k| run::explain::touches(m, k))) {
            continue;
        }
        let text: Vec<String> = mops.iter().map(mop_text).collect();
        println!("  {:>6} op {invoke} {outcome}: {}", e.index, text.join(" | "));
    }
    let manifest = run::Manifest::read(dir)?;
    let inputs = run::inputs(&manifest)?;
    let x = run::explain::explain(&entries, &inputs, &[], &keys)?;
    for k in &x.keys {
        println!("survival of {}:", key_text(&k.key));
        if k.recovered.is_empty() {
            println!("  no window's recovery read it alone");
        }
        for (w, reads) in &k.recovered {
            let seen: Vec<String> = reads
                .iter()
                .map(|(by, v)| {
                    let v = v.map_or_else(|| "absent".into(), |(w, s)| format!("{w}.{s}"));
                    format!("op {} saw {v}", by.0)
                })
                .collect();
            println!("  window {w}, recovered: {}", seen.join(", "));
        }
        let ds: Vec<String> = k.deleters.iter().map(|o| o.0.to_string()).collect();
        if !ds.is_empty() {
            println!("  may be deleted by operations {}", ds.join(", "));
        }
    }
    Ok(())
}
fn print_events(dir: &std::path::Path) {
    let Ok(h) = history_of(dir) else { return };
    for e in &h {
        if !matches!(e.event.kind().name(), "invoke" | "complete") {
            #[allow(clippy::cast_precision_loss)]
            let ms = e.time_ns as f64 / 1e6;
            println!("{:>8} {ms:>10.3} ms {:?}", e.index, e.event);
        }
    }
}
fn history_of(dir: &std::path::Path) -> Result<Vec<run::history::Entry>, String> {
    run::history::file::read_path(dir.join("history.wh"))
        .map(|h| h.entries)
        .map_err(|e| e.to_string())
}
fn key_text(k: &run::history::Key) -> String {
    String::from_utf8_lossy(&k.0).into_owned()
}
fn version_text(v: &run::history::VersionRef) -> String {
    format!("{}.{}", v.writer, v.seq)
}
fn mop_text(m: &run::history::Mop) -> String {
    use run::history::{KeyBound, Mop};
    let bound = |b: &KeyBound| match b {
        KeyBound::Included(k) | KeyBound::Excluded(k) => key_text(k),
        KeyBound::Unbounded => "…".into(),
    };
    match m {
        Mop::Read { key, version, elements } => {
            let v = version.as_ref().map_or_else(|| "absent".into(), version_text);
            let listed = if elements.is_empty() {
                String::new()
            } else {
                format!(" ({} listed)", elements.len())
            };
            format!("read {} {v}{listed}", key_text(key))
        }
        Mop::Write { key, version } => {
            format!(
                "write {} {}{}",
                key_text(key),
                version_text(version),
                version.prev.map_or_else(String::new, |(w, s)| format!(" over {w}.{s}"))
            )
        }
        Mop::Cas { key, expected, version, applied } => {
            format!(
                "cas {} expecting {} to {}{}",
                key_text(key),
                expected.as_ref().map_or_else(|| "absent".into(), version_text),
                version_text(version),
                if *applied { "" } else { " (not applied)" }
            )
        }
        Mop::Delete { key } => format!("delete {}", key_text(key)),
        Mop::DeleteRange { range } => {
            format!("delete-range [{}, {})", bound(&range.start), bound(&range.end))
        }
        Mop::Scan { range, limit, reverse, rows } => {
            format!(
                "scan [{}, {}){}{} -> [{}]",
                bound(&range.start),
                bound(&range.end),
                limit.map_or_else(String::new, |l| format!(" limit {l}")),
                if *reverse { " reverse" } else { "" },
                rows.iter()
                    .map(|(k, v)| format!("{}={}", key_text(k), version_text(v)))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        Mop::Count { range, count } => {
            format!("count [{}, {}) = {count}", bound(&range.start), bound(&range.end))
        }
        other => format!("{other:?}"),
    }
}
fn ops_text(ops: &[run::history::certificate::OpRef]) -> String {
    ops.iter().map(|o| o.0.to_string()).collect::<Vec<_>>().join(", ")
}
fn print_explanation(dir: &std::path::Path, a: &Args) -> Result<(), String> {
    let manifest = run::Manifest::read(dir)?;
    let entries = history_of(dir)?;
    let inputs = run::inputs(&manifest)?;
    let x = run::explain::explain(&entries, &inputs, &a.ops, &[])?;
    if a.explain {
        println!("witness attempts:");
        let mut quiet = 0;
        for v in &x.views {
            if v.attempts.len() == 1 && v.attempts[0].refused.is_none() {
                quiet += 1;
                continue;
            }
            println!("  era {}:", v.era);
            for (i, t) in v.attempts.iter().enumerate() {
                let without = if t.without.is_empty() {
                    String::new()
                } else {
                    format!(", without {}", ops_text(&t.without))
                };
                let what = match &t.refused {
                    None => "built".to_string(),
                    Some((why, names)) if names.is_empty() => format!("refused: {why}"),
                    Some((why, names)) => {
                        format!("refused: {why}; names {}", ops_text(names))
                    }
                };
                println!("    {}. {:?}{without}: {what}", i + 1, t.policy);
            }
        }
        if x.views.is_empty() {
            println!("  (the judge builds no era views)");
        } else if quiet > 0 {
            println!("  ({quiet} other views built theirs at the first attempt)");
        }
        match &x.replay {
            Some(r) => {
                println!("the witness before its schedule search: rejected, {r}");
            }
            None => {
                println!("the witness before its schedule search: replays, or none was built");
            }
        }
    }
    for s in &x.ops {
        let Some(outcome) = s.outcome else {
            println!("operation {}: none invoked there", s.op);
            continue;
        };
        let done =
            s.completed.map_or_else(|| "no completion".into(), |c| format!("completed at {c}"));
        println!("operation {} ({outcome:?}, {done}, era {}):", s.op, s.era);
        for m in &s.mops {
            println!("    {}", mop_text(m));
        }
        if let Some(v) = &s.value {
            println!("  value: {v}");
        }
        for (i, (open, fate)) in s.windows.iter().enumerate() {
            if *fate != run::explain::Fate::NotCrossed {
                println!("  window {i} (opened at {open}): {fate:?}");
            }
        }
        for (era, att) in &s.attest {
            println!("  present in era {era}'s view: {att:?}");
        }
    }
    Ok(())
}
fn ballast(runs: &[PathBuf]) -> ExitCode {
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut broken = 0usize;
    for dir in runs {
        let found = match run::explain::ballast_alone(dir) {
            Ok(f) => f,
            Err(e) => {
                println!("{}: cannot be checked: {e}", dir.display());
                broken += 1;
                continue;
            }
        };
        let mut by: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
        for f in &found {
            *by.entry(f.fingerprint.to_string()).or_default() += 1;
        }
        let text: Vec<String> = by.iter().map(|(c, n)| format!("{n} {c}")).collect();
        let first = found.first().map_or_else(|| "nothing".into(), |f| f.fingerprint.to_string());
        println!(
            "{}: ballast alone found {}",
            dir.display(),
            if text.is_empty() { "nothing".into() } else { text.join(", ") }
        );
        if runs.len() == 1 {
            for f in found.iter().take(10) {
                println!("  {} at entry {}: {}", f.fingerprint, f.at, f.detail);
            }
        }
        *counts.entry(first).or_default() += 1;
    }
    println!("{} runs, by ballast's first finding:", runs.len());
    for (c, n) in &counts {
        println!("  {n:>5} {c}");
    }
    if broken > 0 {
        println!("  {broken:>5} could not be checked");
        return crate::exit::harness();
    }
    crate::exit::pass()
}
pub(crate) fn main(a: &Args) -> ExitCode {
    let runs = run::campaign::runs_in(&a.runs);
    if a.ballast {
        return ballast(&runs);
    }
    let detail = a.events || a.explain || !a.ops.is_empty() || !a.keys.is_empty() || a.defects;
    if let [named] = a.runs.as_slice()
        && run::campaign::is_run(named)
    {
        let inside = &runs[1..];
        let own = one_run(named, a);
        if inside.is_empty() {
            return own;
        }
        println!("the runs kept inside it:");
        let theirs = summary(inside);
        return worst(own, theirs);
    }
    match runs.as_slice() {
        [one] => one_run(one, a),
        _ if detail => {
            eprintln!("tahqiq check: --events, --explain, --op, --key and --defects take one run");
            crate::exit::harness()
        }
        many => summary(many),
    }
}
fn worst(a: ExitCode, b: ExitCode) -> ExitCode {
    let rank = |c: &ExitCode| {
        if *c == crate::exit::failure() {
            2
        } else if *c == crate::exit::harness() {
            1
        } else {
            0
        }
    };
    if rank(&a) >= rank(&b) { a } else { b }
}
fn summary(runs: &[PathBuf]) -> ExitCode {
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let (mut differ, mut broken) = (0usize, 0usize);
    for dir in runs {
        let report = match run::check_dir(dir) {
            Ok((r, _)) => r,
            Err(e) => {
                println!("{}: cannot be checked: {e}", dir.display());
                broken += 1;
                continue;
            }
        };
        let fp = report.fingerprint.as_ref().map_or_else(String::new, |f| format!(" {f}"));
        let verdict = format!("{:?}{fp}", report.validity);
        let note = match run::RunResult::read(dir) {
            Ok(saved)
                if saved.validity == report.validity && saved.fingerprint == report.fingerprint =>
            {
                String::new()
            }
            Ok(saved) => {
                differ += 1;
                let fp = saved.fingerprint.map_or_else(String::new, |f| format!(" {f}"));
                format!(" (DIFFERS from the recorded {:?}{fp})", saved.validity)
            }
            Err(_) => " (no result.json)".into(),
        };
        println!("{}: {verdict}{note}", dir.display());
        *counts.entry(verdict).or_default() += 1;
    }
    println!("{} runs:", runs.len());
    for (verdict, n) in &counts {
        println!("  {n:>5} {verdict}");
    }
    if broken > 0 {
        println!("  {broken:>5} could not be checked");
    }
    if differ > 0 {
        println!("{differ} differ from their recorded verdicts");
    }
    if differ > 0 {
        crate::exit::failure()
    } else if broken > 0 {
        crate::exit::harness()
    } else {
        crate::exit::pass()
    }
}
fn one_run(dir: &std::path::Path, a: &Args) -> ExitCode {
    let (report, _) = match run::check_dir(dir) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("tahqiq check: {e}");
            return crate::exit::harness();
        }
    };
    if a.events {
        print_events(dir);
    }
    let fp = report.fingerprint.as_ref().map_or_else(String::new, |f| format!(" {f}"));
    println!("{}: {:?}{fp}", dir.display(), report.validity);
    for f in report.failures.iter().take(10) {
        println!("  {} at entry {}: {}", f.fingerprint, f.at, f.detail);
    }
    if (a.explain || !a.ops.is_empty())
        && let Err(e) = print_explanation(dir, a)
    {
        eprintln!("tahqiq check: {e}");
        return crate::exit::harness();
    }
    if !a.keys.is_empty()
        && let Err(e) = print_keys(dir, &a.keys)
    {
        eprintln!("tahqiq check: {e}");
        return crate::exit::harness();
    }
    if a.defects
        && let Err(e) = print_defects(dir)
    {
        eprintln!("tahqiq check: {e}");
        return crate::exit::harness();
    }
    match run::RunResult::read(dir) {
        Ok(saved)
            if saved.validity == report.validity && saved.fingerprint == report.fingerprint =>
        {
            println!("the same verdict as recorded");
            crate::exit::pass()
        }
        Ok(saved) => {
            let fp = saved.fingerprint.map_or_else(String::new, |f| format!(" {f}"));
            println!("DIFFERS from the recorded {:?}{fp}", saved.validity);
            crate::exit::failure()
        }
        Err(_) => {
            println!("(no result.json to compare with)");
            crate::exit::pass()
        }
    }
}
