use faults::phase::{Change, Observed, Phases};
use history::{Entry, Event, FaultStep, KillCause, Outcome};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use types::NodeId;
#[derive(Debug, Clone, Copy)]
pub struct Records<'a> {
    pub entries: &'a [Entry],
    pub journals: &'a [(String, Vec<disk::journal::Record>)],
    pub logs: &'a [(String, String)],
    pub ledger: &'a crate::properties::Ledger,
    pub classes: Option<&'a disk::classes::FileClasses>,
}
impl Records<'_> {
    fn class_of(&self, recorded: Option<&types::FileClass>, path: &str) -> String {
        recorded
            .cloned()
            .or_else(|| self.classes.and_then(|c| c.class_of(path)))
            .map_or_else(|| "-".to_string(), |c| c.0)
    }
}
pub type Cell = Vec<String>;
pub trait Signal {
    fn name(&self) -> &'static str;
    fn cells(&self, r: &Records<'_>) -> BTreeSet<Cell>;
}
fn cell<const N: usize>(parts: [&str; N]) -> Cell {
    parts.iter().map(|s| (*s).to_string()).collect()
}
fn action_name(a: disk::policy::Action) -> &'static str {
    use disk::policy::Action;
    match a {
        Action::Pass => "pass",
        Action::Errno(_) => "errno",
        Action::WritebackError(_) => "writeback-error",
        Action::Delay(_) => "delay",
        Action::KillBefore => "kill-before",
        Action::KillAfter => "kill-after",
        Action::ShortWrite(_) => "short-write",
        Action::TornWrite(_) => "torn-write",
        Action::JournalFailure(_) => "journal-failure",
        Action::Evict => "evict",
        Action::DamageAfter => "damage-after",
        Action::Corrupt(_) => "corrupt",
        Action::Misdirect => "misdirect",
        Action::Lose => "lose",
    }
}
#[derive(Debug, Clone, Copy)]
pub struct DiskCells;
impl Signal for DiskCells {
    fn name(&self) -> &'static str {
        "disk"
    }
    fn cells(&self, r: &Records<'_>) -> BTreeSet<Cell> {
        let mut out = BTreeSet::new();
        for (_, j) in r.journals {
            for rec in j {
                if let disk::journal::Record::Op(e) = rec {
                    let class = r.class_of(e.key.class.as_ref(), &e.key.path);
                    let op = format!("{:?}", e.key.op).to_lowercase();
                    let phase = format!("{:?}", e.phase).to_lowercase();
                    out.insert(cell([&class, &op, action_name(e.action), &phase]));
                }
            }
        }
        out
    }
}
#[derive(Debug, Clone, Copy)]
pub struct CrashCells;
impl Signal for CrashCells {
    fn name(&self) -> &'static str {
        "crash"
    }
    fn cells(&self, r: &Records<'_>) -> BTreeSet<Cell> {
        let mut out = BTreeSet::new();
        for (_, j) in r.journals {
            for rec in j {
                if let disk::journal::Record::Crash { report, .. } = rec {
                    out.insert(cell(["shape", report.shape.name()]));
                    for f in &report.files {
                        let class = f
                            .before
                            .iter()
                            .chain(&f.after)
                            .map(|n| r.class_of(None, n))
                            .find(|c| c != "-")
                            .unwrap_or_else(|| "-".to_string());
                        for (what, pages) in
                            [("lost", &f.lost), ("torn", &f.torn), ("failed", &f.failed)]
                        {
                            if !pages.is_empty() {
                                out.insert(cell([&class, what]));
                            }
                        }
                    }
                    if !report.undone.is_empty() {
                        out.insert(cell(["-", "namespace-undone"]));
                    }
                }
            }
        }
        out
    }
}
fn fault_kind(e: &Event) -> Option<String> {
    Some(match e {
        Event::Kill { cause, .. } => match cause {
            KillCause::Timer => "kill".into(),
            KillCause::DiskOp => "kill-at-disk-operation".into(),
            KillCause::Maintain => "kill-in-maintain".into(),
            KillCause::Shutdown => "kill-in-shutdown".into(),
            KillCause::Other(c) if c.starts_with("anchored") => "kill-anchored".into(),
            _ => return None,
        },
        Event::PowerLoss { .. } => "power".into(),
        Event::Pause { resumed: false, .. } => "pause".into(),
        Event::Partition { healed: false, .. } => "partition".into(),
        Event::Netem { spec: Some(_), .. } => "packet".into(),
        Event::Clock { offset_ns, rate_ppb, drifted, .. }
            if *offset_ns != 0 || rate_ppb.is_some_and(|r| r != 1_000_000_000) || *drifted =>
        {
            "clock".into()
        }
        Event::Damage { how, .. } => format!("rot-{}", how.name()),
        Event::Fault { .. } => {
            let classes = e.fault_classes();
            return classes.first().map(|c| c.name().to_string());
        }
        _ => return None,
    })
}
fn phase_name(p: &Observed) -> String {
    match p {
        Observed::Serving => "serving".into(),
        Observed::Recovering => "recovering".into(),
        Observed::Joining => "joining".into(),
        Observed::Leaderless => "leaderless".into(),
        Observed::Maintaining => "maintaining".into(),
        Observed::ShuttingDown => "shutting-down".into(),
        Observed::Noted(n) => format!("noted:{n}"),
    }
}
fn phases_at(entries: &[Entry], mut at: impl FnMut(&Entry, &BTreeSet<Observed>)) {
    let mut p = Phases::default();
    let mut inside: BTreeMap<u64, (&'static str, Vec<NodeId>)> = BTreeMap::new();
    let mut members: BTreeSet<NodeId> = BTreeSet::new();
    let mut cut: BTreeSet<NodeId> = BTreeSet::new();
    for e in entries {
        let mut now = p.current();
        for (what, _) in inside.values() {
            now.remove(&Observed::Serving);
            now.insert(if *what == faults::act::MAINTAIN {
                Observed::Maintaining
            } else {
                Observed::ShuttingDown
            });
        }
        at(e, &now);
        match &e.event {
            Event::Launch { node, .. } => {
                members.insert(*node);
                p.on(&Change::Launched(*node));
            }
            Event::Replace { old, new } => {
                members.remove(old);
                members.insert(*new);
            }
            Event::Partition { healed: false, grudge } => {
                if let Ok((g, _)) = grudge.decode::<(net::Grudge, net::Cut)>() {
                    cut = faults::phase::cut_off_by(&g, &members);
                    for n in &cut {
                        p.on(&Change::Lost(*n));
                    }
                }
            }
            Event::Partition { healed: true, .. } => {
                for n in std::mem::take(&mut cut) {
                    p.on(&Change::Back(n));
                }
            }
            Event::Ready { node, .. } => p.on(&Change::Ready(*node)),
            Event::Kill { node, .. } | Event::PowerLoss { node, .. } | Event::Exit { node, .. } => {
                p.on(&Change::Lost(*node));
            }
            Event::Pause { node, resumed: false } => p.on(&Change::Lost(*node)),
            Event::Pause { node, resumed: true } => p.on(&Change::Back(*node)),
            Event::Note { node, kind, detail } => {
                if kind == "leader" {
                    if let Some(n) = faults::anchor::leader_of(detail) {
                        p.on(&Change::Leader(n));
                    }
                } else if kind == "phase"
                    && let Some(n) = node
                {
                    let name = detail.decode::<Option<String>>().ok().flatten();
                    p.on(&Change::Noted(*n, name));
                }
            }
            Event::FaultOp { op, .. } => match op.step {
                FaultStep::Invoke
                    if op.kind.0 == faults::act::MAINTAIN || op.kind.0 == faults::act::SHUTDOWN =>
                {
                    let what = if op.kind.0 == faults::act::MAINTAIN {
                        faults::act::MAINTAIN
                    } else {
                        faults::act::SHUTDOWN
                    };
                    inside.insert(e.index, (what, op.nodes.clone()));
                }
                FaultStep::Complete { invoke } => {
                    inside.remove(&invoke);
                }
                FaultStep::Invoke => {}
            },
            _ => {}
        }
    }
}
#[derive(Debug, Clone, Copy)]
pub struct FaultPhaseCells;
impl Signal for FaultPhaseCells {
    fn name(&self) -> &'static str {
        "fault-phase"
    }
    fn cells(&self, r: &Records<'_>) -> BTreeSet<Cell> {
        let mut out = BTreeSet::new();
        phases_at(r.entries, |e, now| {
            if let Some(k) = fault_kind(&e.event) {
                for p in now {
                    out.insert(vec![k.clone(), phase_name(p)]);
                }
            }
        });
        out
    }
}
#[derive(Debug, Clone, Copy)]
pub struct KillScoreCells;
impl Signal for KillScoreCells {
    fn name(&self) -> &'static str {
        "kill-score"
    }
    fn cells(&self, r: &Records<'_>) -> BTreeSet<Cell> {
        r.entries
            .iter()
            .filter_map(|e| match &e.event {
                Event::Fault { action, .. } => action.decode::<disk::policy::FaultRecord>().ok(),
                _ => None,
            })
            .filter(|f| f.action.kills())
            .filter_map(|f| f.score)
            .map(|s| vec!["score".into(), s.to_string()])
            .collect()
    }
}
fn mop_kinds(o: &history::Observed) -> String {
    let kinds: BTreeSet<&'static str> = o
        .mops
        .iter()
        .map(|m| match m {
            history::Mop::Read { .. } => "read",
            history::Mop::Write { .. } => "write",
            history::Mop::Delete { .. } => "delete",
            history::Mop::Scan { .. } => "scan",
            history::Mop::DeleteRange { .. } => "delete-range",
            history::Mop::Cas { .. } => "cas",
            history::Mop::Stamp { .. } => "stamp",
            history::Mop::Count { .. } => "count",
        })
        .collect();
    if kinds.is_empty() { "-".into() } else { kinds.into_iter().collect::<Vec<_>>().join("+") }
}
#[derive(Debug, Clone, Copy)]
pub struct NetworkCells;
impl Signal for NetworkCells {
    fn name(&self) -> &'static str {
        "network"
    }
    fn cells(&self, r: &Records<'_>) -> BTreeSet<Cell> {
        let mut out = BTreeSet::new();
        let mut in_flight: BTreeSet<u64> = BTreeSet::new();
        let mut acts: BTreeMap<u64, faults::Act> = BTreeMap::new();
        let mut leader: Option<NodeId> = None;
        let mut members: BTreeSet<NodeId> = BTreeSet::new();
        let mut partitions: Vec<(Vec<String>, BTreeSet<u64>)> = Vec::new();
        let mut kinds: BTreeMap<u64, String> = BTreeMap::new();
        for e in r.entries {
            match &e.event {
                Event::Invoke { .. } => {
                    in_flight.insert(e.index);
                }
                Event::Complete { invoke, observed, .. } => {
                    in_flight.remove(invoke);
                    kinds.insert(*invoke, mop_kinds(observed));
                }
                Event::Abandon { invoke, .. } => {
                    in_flight.remove(invoke);
                }
                Event::Note { kind, detail, .. } if kind == "leader" => {
                    leader = faults::anchor::leader_of(detail).or(leader);
                }
                Event::Launch { node, .. } => {
                    members.insert(*node);
                }
                Event::Replace { old, new } => {
                    members.remove(old);
                    members.insert(*new);
                }
                Event::FaultOp { op, .. } => match op.step {
                    FaultStep::Invoke => {
                        if let Ok(a) = op.detail.decode::<faults::Act>() {
                            acts.insert(e.index, a);
                        }
                    }
                    FaultStep::Complete { invoke } => {
                        let Some(act) = acts.remove(&invoke) else { continue };
                        match act {
                            faults::Act::Partition(p) => {
                                let led = leader.is_some_and(|l| {
                                    faults::properties::cut_off(&p.grudge, &members, l)
                                });
                                let head = vec![
                                    "partition".into(),
                                    format!("{:?}", p.shape).to_lowercase(),
                                    format!("{:?}", p.scope).to_lowercase(),
                                    format!("{:?}", p.cut).to_lowercase(),
                                    if led { "leader-cut" } else { "leader-not-cut" }.into(),
                                ];
                                partitions.push((head, in_flight.clone()));
                            }
                            faults::Act::Packet { nodes, profile, .. } => {
                                let profile = format!("{profile:?}").to_lowercase();
                                let led = leader.is_some_and(|l| nodes.contains(&l));
                                out.insert(vec![
                                    "packet".into(),
                                    profile,
                                    format!("{} nodes", nodes.len()),
                                    if led { "leader" } else { "no-leader" }.into(),
                                ]);
                            }
                            _ => {}
                        }
                    }
                },
                _ => {}
            }
        }
        for (head, flying) in partitions {
            let named: BTreeSet<&str> =
                flying.iter().map(|i| kinds.get(i).map_or("unknown", String::as_str)).collect();
            let mut c = head;
            c.push(if named.is_empty() {
                "nothing-in-flight".into()
            } else {
                named.into_iter().collect::<Vec<_>>().join(",")
            });
            out.insert(c);
        }
        out
    }
}
#[derive(Debug, Clone, Copy)]
pub struct OutcomeCells;
impl Signal for OutcomeCells {
    fn name(&self) -> &'static str {
        "outcome"
    }
    fn cells(&self, r: &Records<'_>) -> BTreeSet<Cell> {
        let mut out = BTreeSet::new();
        for e in r.entries {
            match &e.event {
                Event::Complete { completion, observed, .. } => {
                    let outcome = match completion.outcome {
                        Outcome::Ok => "ok",
                        Outcome::Fail => "fail",
                        Outcome::Info => "info",
                    };
                    let err = completion.error.as_deref().unwrap_or("-");
                    out.insert(cell(["completion", &mop_kinds(observed), outcome, err]));
                }
                Event::Abandon { .. } => {
                    out.insert(cell(["completion", "-", "abandoned", "-"]));
                }
                Event::Refused { refusal, .. } => {
                    out.insert(cell(["refused", refusal]));
                }
                _ => {}
            }
        }
        out
    }
}
#[derive(Debug, Clone, Copy)]
pub struct PropertyCells;
impl Signal for PropertyCells {
    fn name(&self) -> &'static str {
        "property"
    }
    fn cells(&self, r: &Records<'_>) -> BTreeSet<Cell> {
        let unjudgeable = r.ledger.unjudgeable();
        r.ledger
            .properties
            .iter()
            .filter(|(m, e)| e.outcomes.passed && !unjudgeable.contains(m.as_str()))
            .map(|(m, _)| vec![m.clone()])
            .collect()
    }
}
#[must_use]
pub fn signals() -> Vec<Box<dyn Signal>> {
    vec![
        Box::new(DiskCells),
        Box::new(CrashCells),
        Box::new(FaultPhaseCells),
        Box::new(KillScoreCells),
        Box::new(NetworkCells),
        Box::new(OutcomeCells),
        Box::new(PropertyCells),
    ]
}
#[must_use]
pub fn watermarks(r: &Records<'_>) -> BTreeMap<String, u64> {
    let mut w: BTreeMap<String, u64> = BTreeMap::new();
    let mut raise = |k: &str, v: u64| {
        let e = w.entry(k.to_string()).or_insert(0);
        *e = (*e).max(v);
    };
    let mut cuts: BTreeSet<u64> = BTreeSet::new();
    let mut down: BTreeMap<NodeId, u64> = BTreeMap::new();
    let takes_down =
        ["kill", faults::act::POWER_LOSS, faults::act::MAINTAIN, faults::act::SHUTDOWN];
    let mut calls: BTreeMap<u64, (bool, Vec<NodeId>)> = BTreeMap::new();
    for e in r.entries {
        match &e.event {
            Event::FaultOp { op, .. } if takes_down.contains(&op.kind.0.as_str()) => {
                match op.step {
                    FaultStep::Invoke => {
                        for n in &op.nodes {
                            down.insert(*n, e.index);
                        }
                        let lifecycle = op.kind.0 == faults::act::MAINTAIN
                            || op.kind.0 == faults::act::SHUTDOWN;
                        calls.insert(e.index, (lifecycle, op.nodes.clone()));
                    }
                    FaultStep::Complete { invoke } => {
                        let killed = matches!(
                            & op.detail.0, ciborium::Value::Map(m) if m.iter().any(| (k,
                            v) | { matches!(k, ciborium::Value::Text(t) if t == "killed")
                            && matches!(v, ciborium::Value::Bool(true)) })
                        );
                        if let (Some((true, nodes)), false) = (calls.remove(&invoke), killed) {
                            for n in nodes {
                                if down.get(&n) == Some(&invoke) {
                                    down.remove(&n);
                                }
                            }
                        }
                    }
                }
            }
            Event::Fault { node, action, .. } => {
                let kills =
                    action.decode::<disk::policy::FaultRecord>().is_ok_and(|f| f.action.kills());
                if kills {
                    down.insert(*node, e.index);
                }
            }
            Event::Kill { node, .. } => {
                let placed = down.remove(node);
                if fault_kind(&e.event).is_some() {
                    cuts.insert(placed.unwrap_or(e.index));
                }
            }
            _ => {}
        }
    }
    let definite: BTreeSet<u64> = r
        .entries
        .iter()
        .filter_map(|e| match &e.event {
            Event::Complete { invoke, completion, .. }
                if completion.outcome != history::Outcome::Info =>
            {
                Some(*invoke)
            }
            _ => None,
        })
        .collect();
    let mut live: BTreeSet<NodeId> = BTreeSet::new();
    let mut open: BTreeSet<u64> = BTreeSet::new();
    for e in r.entries {
        if cuts.contains(&e.index) {
            raise("operations in flight at a kill", open.len() as u64);
            open.clear();
        }
        match &e.event {
            Event::Ready { node, .. } => {
                live.insert(*node);
            }
            Event::Kill { node, .. } | Event::Exit { node, .. } | Event::PowerLoss { node, .. } => {
                live.remove(node);
            }
            Event::Invoke { node, .. } if !definite.contains(&e.index) => {
                let sent = match node {
                    Some(n) => live.contains(n),
                    None => !live.is_empty(),
                };
                if sent {
                    open.insert(e.index);
                }
            }
            Event::Complete { invoke, .. } | Event::Abandon { invoke, .. } => {
                open.remove(invoke);
            }
            _ => {}
        }
    }
    for (_, j) in r.journals {
        for rec in j {
            if let disk::journal::Record::Crash { report, .. } = rec {
                let changed: usize = report
                    .files
                    .iter()
                    .map(|f| f.kept.len() + f.lost.len() + f.torn.len() + f.failed.len())
                    .sum();
                raise("unsynced pages at a crash", changed as u64);
                let largest = report.files.iter().map(|f| f.size).max().unwrap_or(0);
                raise("largest unsynced file at a crash, bytes", largest);
            }
        }
    }
    w
}
pub const TEMPLATE_CAP: usize = 256;
#[must_use]
pub fn template(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() && out.chars().count() < 120 {
        let c = chars[i];
        if c == '"' {
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                i += 1;
            }
            i += 1;
            out.push_str("<s>");
        } else if let Some(n) = uuid_at(&chars[i..]) {
            out.push_str("<u>");
            i += n;
        } else if c.is_ascii_alphanumeric() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let token: String = chars[start..i].iter().collect();
            if token.len() >= 8 && token.chars().all(|d| d.is_ascii_hexdigit()) {
                out.push_str("<h>");
            } else if token.chars().any(|d| d.is_ascii_digit()) {
                out.push_str("<n>");
            } else {
                out.push_str(&token);
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    out.chars().take(120).collect()
}
fn uuid_at(s: &[char]) -> Option<usize> {
    let mut i = 0;
    for (k, len) in [8, 4, 4, 4, 12].into_iter().enumerate() {
        if k > 0 {
            if s.get(i) != Some(&'-') {
                return None;
            }
            i += 1;
        }
        for _ in 0..len {
            if !s.get(i).is_some_and(char::is_ascii_hexdigit) {
                return None;
            }
            i += 1;
        }
    }
    (!s.get(i).is_some_and(char::is_ascii_alphanumeric)).then_some(i)
}
pub fn whole_lines(text: &str) -> impl Iterator<Item = &str> {
    let whole = match text.rfind('\n') {
        Some(at) => &text[..=at],
        None => "",
    };
    whole.lines()
}
pub const MINHASH: usize = 64;
fn minhash_key(i: usize) -> [u8; 32] {
    *blake3::hash(format!("tahqiq/coverage/minhash/{i}").as_bytes()).as_bytes()
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Behaviour {
    pub signature: Vec<u64>,
    pub pairs: u64,
}
impl Behaviour {
    #[must_use]
    pub fn of(pairs: &BTreeSet<(String, String)>) -> Behaviour {
        let keys: Vec<[u8; 32]> = (0..MINHASH).map(minhash_key).collect();
        let signature = keys
            .iter()
            .map(|k| {
                pairs
                    .iter()
                    .map(|(a, b)| {
                        let mut h = blake3::Hasher::new_keyed(k);
                        h.update(a.as_bytes());
                        h.update(&[0]);
                        h.update(b.as_bytes());
                        let d = h.finalize();
                        u64::from_le_bytes(d.as_bytes()[..8].try_into().unwrap_or([0; 8]))
                    })
                    .min()
                    .unwrap_or(u64::MAX)
            })
            .collect();
        Behaviour { signature, pairs: pairs.len() as u64 }
    }
    #[must_use]
    pub fn similarity(&self, other: &Behaviour) -> f64 {
        let n = self.signature.len().min(other.signature.len());
        if n == 0 {
            return if self.pairs == other.pairs { 1.0 } else { 0.0 };
        }
        let same = self.signature.iter().zip(&other.signature).filter(|(a, b)| a == b).count();
        #[allow(clippy::cast_precision_loss)]
        let s = same as f64 / n as f64;
        s
    }
}
fn steps_of(entries: &[Entry], node: NodeId, templates: &[String]) -> Vec<String> {
    let mut marks: Vec<String> = Vec::new();
    let mut groups: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
    let mut invoked: BTreeMap<u64, (Option<NodeId>, usize)> = BTreeMap::new();
    let mut add =
        |invoked: &BTreeMap<u64, (Option<NodeId>, usize)>, at: usize, invoke: u64, what: String| {
            let (n, step) = invoked.get(&invoke).copied().unwrap_or((None, at));
            if n.is_none_or(|n| n == node) {
                groups.entry(step).or_default().insert(what);
            }
        };
    for e in entries {
        let on_node = e.event.node().is_none_or(|n| n == node);
        match &e.event {
            Event::Invoke { node: n, .. } => {
                invoked.insert(e.index, (*n, marks.len()));
            }
            Event::Complete { invoke, completion, observed } => {
                let o = match completion.outcome {
                    Outcome::Ok => "ok",
                    Outcome::Fail => "fail",
                    Outcome::Info => "info",
                };
                let err = completion.error.as_deref().unwrap_or("");
                add(&invoked, marks.len(), *invoke, format!("{}:{o}{err}", mop_kinds(observed)));
            }
            Event::Abandon { invoke, .. } => {
                add(&invoked, marks.len(), *invoke, "abandoned".into());
            }
            Event::Launch { .. }
            | Event::Ready { .. }
            | Event::Exit { .. }
            | Event::Restart { .. }
                if on_node =>
            {
                marks.push(e.event.kind().name().to_string());
            }
            Event::Refused { refusal, .. } if on_node => {
                marks.push(format!("refused:{refusal}"));
            }
            Event::Note { kind, .. } if on_node => marks.push(format!("note:{kind}")),
            _ if on_node && fault_kind(&e.event).is_some() => {
                marks.push(format!("fault:{}", fault_kind(&e.event).unwrap_or_default()));
            }
            _ => {}
        }
    }
    groups.entry(marks.len()).or_default().extend(templates.iter().map(|t| format!("log:{t}")));
    let mut steps = Vec::new();
    for i in 0..=marks.len() {
        if let Some(g) = groups.get(&i).filter(|g| !g.is_empty()) {
            steps.push(format!("[{}]", g.iter().cloned().collect::<Vec<_>>().join(" ")));
        }
        if let Some(m) = marks.get(i) {
            steps.push(m.clone());
        }
    }
    steps
}
#[must_use]
pub fn behaviour(r: &Records<'_>) -> (BTreeMap<String, Behaviour>, Vec<String>) {
    let mut nodes: BTreeSet<NodeId> = BTreeSet::new();
    for e in r.entries {
        if let Event::Launch { node, .. } = e.event {
            nodes.insert(node);
        }
    }
    let mut capped = Vec::new();
    let mut out = BTreeMap::new();
    for n in nodes {
        let prefix = format!("node {} ", n.0);
        let mut templates: BTreeSet<String> = BTreeSet::new();
        for (name, text) in r.logs.iter().filter(|(name, _)| name.starts_with(&prefix)) {
            let mine: BTreeSet<String> = whole_lines(text).map(template).collect();
            if mine.len() > TEMPLATE_CAP {
                capped.push(name.clone());
            }
            templates.extend(mine.into_iter().take(TEMPLATE_CAP));
        }
        let templates: Vec<String> = templates.into_iter().collect();
        let steps = steps_of(r.entries, n, &templates);
        let pairs: BTreeSet<(String, String)> =
            steps.windows(2).map(|w| (w[0].clone(), w[1].clone())).collect();
        out.insert(format!("node {}", n.0), Behaviour::of(&pairs));
    }
    (out, capped)
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Coverage {
    pub cells: BTreeMap<String, BTreeSet<Cell>>,
    pub watermarks: BTreeMap<String, u64>,
    pub behaviour: BTreeMap<String, Behaviour>,
    pub capped: Vec<String>,
}
impl Coverage {
    pub fn absorb(&mut self, name: &str, other: &Coverage) {
        for (k, cells) in &other.cells {
            self.cells.entry(k.clone()).or_default().extend(cells.iter().cloned());
        }
        for (k, v) in &other.watermarks {
            let w = self.watermarks.entry(k.clone()).or_default();
            *w = (*w).max(*v);
        }
        for (k, b) in &other.behaviour {
            self.behaviour.insert(format!("{name}/{k}"), b.clone());
        }
        self.capped.extend(other.capped.iter().map(|p| format!("{name}/{p}")));
    }
}
#[must_use]
pub fn of(r: &Records<'_>) -> Coverage {
    let cells = signals().iter().map(|s| (s.name().to_string(), s.cells(r))).collect();
    let (behaviour, capped) = behaviour(r);
    Coverage { cells, watermarks: watermarks(r), behaviour, capped }
}
#[must_use]
pub fn logs(dir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (group, what) in [("nodes", "node"), ("clients", "client")] {
        let mut seats: Vec<_> = std::fs::read_dir(dir.join(group))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        seats.sort();
        for seat in seats {
            let id = seat.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let mut incs: Vec<(u64, std::path::PathBuf)> =
                std::fs::read_dir(seat.join("incarnations"))
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter_map(|e| {
                        Some((e.file_name().to_string_lossy().parse::<u64>().ok()?, e.path()))
                    })
                    .collect();
            incs.sort();
            for (n, path) in incs {
                for f in ["stderr", "log"] {
                    if let Ok(bytes) = std::fs::read(path.join(f)) {
                        let text = String::from_utf8_lossy(&bytes).into_owned();
                        out.push((format!("{what} {id} incarnation {n}"), text));
                    }
                }
            }
        }
    }
    out
}
pub const SIMILAR: f64 = 0.9;
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grown {
    pub total: u64,
    pub added: Vec<u64>,
    pub last_grew: Option<u64>,
}
impl Grown {
    fn step(&mut self, index: u64, added: u64) {
        self.total += added;
        self.added.push(added);
        if added > 0 {
            self.last_grew = Some(index);
        }
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    pub value: u64,
    pub at: Option<u64>,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Growth {
    pub runs: u64,
    pub signals: BTreeMap<String, Grown>,
    pub watermarks: BTreeMap<String, Mark>,
    pub behaviours: Grown,
    pub capped: BTreeSet<String>,
}
impl Growth {
    #[must_use]
    pub fn since_growth(&self) -> u64 {
        let last = self
            .signals
            .values()
            .chain(std::iter::once(&self.behaviours))
            .filter_map(|g| g.last_grew)
            .chain(self.watermarks.values().filter_map(|m| m.at))
            .max();
        last.map_or(self.runs, |l| self.runs.saturating_sub(l + 1))
    }
}
#[must_use]
pub fn growth(runs: &[(u64, Coverage)]) -> Growth {
    let mut sorted: Vec<&(u64, Coverage)> = runs.iter().collect();
    sorted.sort_by_key(|(i, _)| *i);
    let mut g = Growth { runs: sorted.len() as u64, ..Growth::default() };
    let mut seen: BTreeMap<String, BTreeSet<Cell>> = BTreeMap::new();
    let mut summaries: Vec<Behaviour> = Vec::new();
    for (index, c) in sorted {
        for s in signals() {
            let cells = c.cells.get(s.name()).cloned().unwrap_or_default();
            let mine = seen.entry(s.name().to_string()).or_default();
            let before = mine.len();
            mine.extend(cells);
            let added = (mine.len() - before) as u64;
            g.signals.entry(s.name().to_string()).or_default().step(*index, added);
        }
        for (k, v) in &c.watermarks {
            let m = g.watermarks.entry(k.clone()).or_default();
            if *v > m.value {
                *m = Mark { value: *v, at: Some(*index) };
            }
        }
        let mut new = 0;
        for b in c.behaviour.values() {
            if summaries.iter().all(|s| s.similarity(b) < SIMILAR) {
                summaries.push(b.clone());
                new += 1;
            }
        }
        g.behaviours.step(*index, new);
        g.capped.extend(c.capped.iter().map(|p| format!("{index}/{p}")));
    }
    g
}
