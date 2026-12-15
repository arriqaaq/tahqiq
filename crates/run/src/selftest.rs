use check::graph::Budget;
use check::pipeline::{self, Checked, Config, Unusable};
use check::verdict::{Validation, Verdict};
use history::Entry;
use std::path::{Path, PathBuf};
use types::{Contract, FaultClass, Model, Scope, Survival, SurvivalClause, Validity};
pub trait Oracle {
    fn name(&self) -> String;
    fn run(&self) -> (usize, Vec<String>);
}
type Pipeline = fn(&[Entry], &Config<'_>) -> Result<Checked, Unusable>;
fn contract(level: Survival, refuse: bool) -> Contract {
    contract_for(FaultClass::Kill, level, refuse)
}
fn contract_for(fault: FaultClass, level: Survival, refuse: bool) -> Contract {
    Contract {
        survival: vec![SurvivalClause { fault, scope: Scope::One, level, may_refuse_open: refuse }],
        ..Contract::default()
    }
}
fn verdict(
    entries: &[Entry],
    model: Model,
    c: &Contract,
    run: Pipeline,
) -> Result<Verdict, String> {
    let cfg = Config { contract: c, model, embedded: true, budget: Budget::default() };
    let checked = run(entries, &cfg).map_err(|e| e.to_string())?;
    Ok(checked.verdict(
        |x| match validate::certificate(entries, x) {
            Ok(()) => Validation::Accepted,
            Err(r) => Validation::Rejected { reason: format!("{}: {}", r.rule, r.detail) },
        },
        |w| match validate::witness(entries, w, c) {
            Ok(()) => Validation::Accepted,
            Err(r) => Validation::Rejected { reason: format!("{}: {}", r.rule, r.detail) },
        },
    ))
}
fn first(v: &Verdict) -> String {
    v.findings
        .first()
        .map_or_else(|| "-".into(), |f| format!("{}: {}", f.fingerprint.class, f.detail))
}
#[derive(Debug, Clone)]
pub struct Simulated {
    pub lists: bool,
    pub seeds: u64,
}
impl Oracle for Simulated {
    fn name(&self) -> String {
        format!("sim, {}", if self.lists { "list-append" } else { "registers" })
    }
    fn run(&self) -> (usize, Vec<String>) {
        use sim::{CrashMode, Kind, Shape};
        let shape = if self.lists { Shape::ListAppend } else { Shape::Register };
        let run: Pipeline = if self.lists { pipeline::list_append } else { pipeline::register };
        let mut n = 0;
        let mut bad = Vec::new();
        for kind in Kind::ALL {
            for mode in [
                None,
                Some(CrashMode::LoseSuffix),
                Some(CrashMode::LoseMiddle),
                Some(CrashMode::Tear),
                Some(CrashMode::Resurrect),
            ] {
                for fault in [FaultClass::Kill, FaultClass::PowerLoss] {
                    for level in [Survival::Synced, Survival::Prefix] {
                        for seed in 0..self.seeds {
                            let mut cfg = sim::Config::new(kind, shape);
                            cfg.crashes = mode.into_iter().collect();
                            cfg.survival = level;
                            cfg.fault = fault;
                            let s = sim::generate(&cfg, seed);
                            n += 1;
                            let c = contract_for(fault, level, false);
                            match verdict(&s.entries, s.known.model, &c, run) {
                                Ok(v) if v.validity == s.known.validity => {}
                                Ok(v) => {
                                    bad.push(
                                        format!(
                                            "{} {kind:?} {mode:?} {fault:?} {level:?} seed {seed}: sim {:?}, check {:?} ({})",
                                            self.name(), s.known.validity, v.validity, first(& v)
                                        ),
                                    );
                                }
                                Err(e) => {
                                    bad.push(format!("{kind:?} {mode:?} seed {seed}: {e}"));
                                }
                            }
                        }
                    }
                }
            }
        }
        (n, bad)
    }
}
#[derive(Debug, Clone)]
pub struct BruteForce {
    pub histories: usize,
}
impl Oracle for BruteForce {
    fn name(&self) -> String {
        "brute force".into()
    }
    fn run(&self) -> (usize, Vec<String>) {
        use random::{Choices, Stream};
        let mut c = Choices::live(Stream::root(20261025).fork("selftest-brute"));
        let mut bad = Vec::new();
        let mut n = 0;
        for round in 0..self.histories {
            let lists = round % 2 == 0;
            let entries = sim::brute::history(&mut c, 2 + round % 3, lists);
            let run: Pipeline = if lists { pipeline::list_append } else { pipeline::register };
            for (model, want) in sim::brute::judge(&entries, lists) {
                n += 1;
                let v = match verdict(&entries, model, &contract(Survival::Synced, false), run) {
                    Ok(v) => v,
                    Err(e) => {
                        bad.push(format!("round {round}: {e}"));
                        continue;
                    }
                };
                let open = absences_open(&entries);
                let honest = v.validity == Validity::Unknown
                    && v.findings.iter().all(|f| match f.fingerprint.class.as_str() {
                        "undecided-order" | "no-dependencies" => true,
                        "witness-not-found" => open,
                        _ => false,
                    });
                let got = match (v.validity, v.fingerprint.as_ref().map(|f| f.class.as_str())) {
                    (Validity::Unknown, Some("no-dependencies")) => Validity::Valid,
                    (x, _) => x,
                };
                if got != want && !honest {
                    bad.push(format!(
                        "round {round} {model:?}: judge {want:?}, check {:?} ({})",
                        v.validity,
                        first(&v)
                    ));
                }
            }
        }
        (n, bad)
    }
}
fn absences_open(entries: &[Entry]) -> bool {
    use history::{Event, Mop, Outcome};
    let ops: Vec<(u64, &[Mop], Outcome)> = entries
        .iter()
        .filter_map(|e| match &e.event {
            Event::Complete { invoke, completion, observed } => {
                Some((*invoke, &observed.mops[..], completion.outcome))
            }
            _ => None,
        })
        .collect();
    ops.iter().any(|&(o, mops, outcome)| {
        outcome != Outcome::Fail
            && mops.iter().any(|m| match m {
                Mop::Read { key, version: None, .. } => ops.iter().any(|&(d, dm, out)| {
                    d != o
                        && out != Outcome::Fail
                        && dm.iter().any(|x| matches!(x, Mop::Delete { key : k } if k == key))
                }),
                _ => false,
            })
    })
}
#[derive(Debug, Clone)]
pub struct Corpus {
    pub dir: PathBuf,
}
impl Oracle for Corpus {
    fn name(&self) -> String {
        format!("corpus {}", self.dir.display())
    }
    fn run(&self) -> (usize, Vec<String>) {
        let mut bad = Vec::new();
        let mut n = 0;
        let expected = match std::fs::read_to_string(self.dir.join("expected.toml")) {
            Ok(t) => t,
            Err(e) => return (0, vec![format!("expected.toml: {e}")]),
        };
        let table: toml::Table = match expected.parse() {
            Ok(t) => t,
            Err(e) => return (0, vec![format!("expected.toml: {e}")]),
        };
        for (history, wants) in &table {
            let Some(wants) = wants.as_table() else { continue };
            let path = self.dir.join(format!("{history}.wh"));
            if !path.is_file() {
                bad.push(format!("{}: missing; a generated corpus", path.display()));
                continue;
            }
            let h = match history::file::read_path(&path) {
                Ok(h) => h,
                Err(e) => {
                    bad.push(format!("{}: {e}", path.display()));
                    continue;
                }
            };
            for (model_name, want) in wants {
                let Some(model) =
                    Model::ALL.iter().copied().find(|m| check::lattice::name(*m) == model_name)
                else {
                    continue;
                };
                let (validity, class) = match want {
                    toml::Value::String(s) => (s.clone(), None),
                    toml::Value::Table(t) => (
                        t.get("validity").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
                        t.get("class").and_then(|v| v.as_str()).map(str::to_string),
                    ),
                    _ => continue,
                };
                n += 1;
                match verdict(&h.entries, model, &Contract::default(), pipeline::list_append) {
                    Ok(v) => {
                        let got = format!("{:?}", v.validity).to_lowercase();
                        let got_class = v.fingerprint.as_ref().map(|f| f.class.clone());
                        if got != validity || (class.is_some() && got_class != class) {
                            bad.push(
                                format!(
                                    "{history} under {model_name}: expected {validity} {class:?}, got {got} {got_class:?}"
                                ),
                            );
                        }
                    }
                    Err(e) => bad.push(format!("{history}: {e}")),
                }
            }
        }
        (n, bad)
    }
}
#[derive(Debug, Clone)]
pub struct Chains {
    pub keys: usize,
}
impl Oracle for Chains {
    fn name(&self) -> String {
        "chained conditional writes".into()
    }
    fn run(&self) -> (usize, Vec<String>) {
        use check::linear::chain::{Decision, decide};
        use check::linear::model::{Register, RegisterOp, RegisterOut};
        use check::linear::search::{Op, Outcome, search};
        use random::{Choices, Stream};
        let mut c = Choices::live(Stream::root(20261027).fork("selftest-chains"));
        let (mut n, mut bad) = (0, Vec::new());
        for key in 0..self.keys {
            let len = c.range(1, 12);
            let mut ops: Vec<Op<RegisterOp, RegisterOut>> = Vec::new();
            let mut last: Option<u64> = None;
            for id in 1..=len {
                let call = c.range(0, 40);
                let ret = Some(call + c.range(1, 12));
                let stray = c.chance(0.1);
                let expected = if stray {
                    c.range(0, len).checked_sub(1).map(|v| (v + 1, 0))
                } else {
                    last.map(|l| (l, 0))
                };
                let cas = RegisterOp::Cas { expected, new: Some((id, 0)) };
                let (input, output, ret) = match c.weighted(&[6, 1, 1, 4]) {
                    0 => (cas, Some(RegisterOut::Cas(true)), ret),
                    1 => (cas, None, if c.chance(0.5) { None } else { ret }),
                    2 => (cas, Some(RegisterOut::Cas(false)), ret),
                    _ => {
                        let seen = if c.chance(0.7) {
                            last
                        } else {
                            c.range(0, len).checked_sub(1).map(|v| v + 1)
                        };
                        (RegisterOp::Read, Some(RegisterOut::Read(seen.map(|v| (v, 0)))), ret)
                    }
                };
                if matches!(input, RegisterOp::Cas { .. })
                    && output != Some(RegisterOut::Cas(false))
                {
                    last = Some(id);
                }
                ops.push(Op { id, call, ret, input, output, lazy: false });
            }
            let Some(d) = decide(&ops) else { continue };
            n += 1;
            let theirs = match search(&Register, &ops, 10_000_000) {
                Outcome::Linearizable(_) => true,
                Outcome::NotLinearizable { .. } => false,
                Outcome::Unknown { .. } => continue,
            };
            if matches!(d, Decision::Linearizable(_)) != theirs {
                bad.push(format!("key {key}: the chain says {d:?}, the search {theirs}: {ops:?}"));
            }
        }
        (n, bad)
    }
}
#[must_use]
pub fn oracles(testdata: &Path, scale: u64) -> Vec<Box<dyn Oracle>> {
    vec![
        Box::new(Simulated { lists: true, seeds: 2 * scale }),
        Box::new(Simulated { lists: false, seeds: 2 * scale }),
        Box::new(BruteForce { histories: usize::try_from(500 * scale).unwrap_or(usize::MAX) }),
        Box::new(Corpus { dir: testdata.join("elle") }),
        Box::new(Chains { keys: usize::try_from(5000 * scale).unwrap_or(usize::MAX) }),
    ]
}
