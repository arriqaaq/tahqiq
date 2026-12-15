use history::{Entry, Event, FaultStep, Outcome, Payload};
use serde::Serialize;
use std::collections::BTreeMap;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum End {
    Ok,
    Fail,
    Info,
    Open,
}
impl End {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            End::Ok => "ok",
            End::Fail => "fail",
            End::Info => "info",
            End::Open => "open",
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    pub invoke: u64,
    pub worker: u32,
    pub start: u64,
    pub end: Option<u64>,
    pub how: End,
    pub error: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Life {
    pub node: u32,
    pub incarnation: u32,
    pub binary: String,
    pub start: u64,
    pub ready: Option<u64>,
    pub end: Option<u64>,
    pub ended: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Band {
    pub kind: String,
    pub node: Option<u32>,
    pub start: u64,
    pub from: u64,
    pub end: Option<u64>,
    pub label: Text,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pairs: Vec<(String, String)>,
    pub ended_by: Option<&'static str>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Mark {
    pub kind: String,
    pub node: Option<u32>,
    pub at: u64,
    pub index: u64,
    pub label: Text,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    pub span: Option<(u64, u64)>,
    pub ops: Vec<Op>,
    pub workers: Vec<u32>,
    pub nodes: Vec<u32>,
    pub lives: Vec<Life>,
    pub bands: Vec<Band>,
    pub phases: Vec<Band>,
    pub marks: Vec<Mark>,
    pub times: Vec<u64>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Text(pub Vec<u8>);
impl Text {
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
    pub fn push_str(&mut self, s: &str) {
        self.0.extend_from_slice(s.as_bytes());
    }
    pub fn push(&mut self, t: &Text) {
        self.0.extend_from_slice(&t.0);
    }
    #[must_use]
    pub fn cat(parts: &[&[u8]]) -> Text {
        Text(parts.concat())
    }
}
impl From<String> for Text {
    fn from(s: String) -> Text {
        Text(s.into_bytes())
    }
}
impl From<&str> for Text {
    fn from(s: &str) -> Text {
        Text(s.as_bytes().to_vec())
    }
}
impl Serialize for Text {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&crate::escape::clean_bytes(&self.0))
    }
}
fn quoted(out: &mut Vec<u8>, b: &[u8]) {
    out.push(b'"');
    for &c in b {
        if c == b'"' || c == b'\\' {
            out.push(b'\\');
        }
        out.push(c);
    }
    out.push(b'"');
}
fn push_cbor(out: &mut Vec<u8>, v: &ciborium::Value) {
    use ciborium::Value as C;
    match v {
        C::Integer(i) => out.extend(i128::from(*i).to_string().into_bytes()),
        C::Bytes(b) => {
            out.push(b'b');
            quoted(out, b);
        }
        C::Text(t) => quoted(out, t.as_bytes()),
        C::Float(f) => out.extend(format!("{f}").into_bytes()),
        C::Bool(b) => out.extend(b.to_string().into_bytes()),
        C::Null => out.extend(b"null"),
        C::Tag(_, v) => push_cbor(out, v),
        C::Array(a) => {
            out.push(b'[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.extend(b", ");
                }
                push_cbor(out, x);
            }
            out.push(b']');
        }
        C::Map(m) => {
            out.push(b'{');
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.extend(b", ");
                }
                push_cbor(out, k);
                out.extend(b": ");
                push_cbor(out, x);
            }
            out.push(b'}');
        }
        _ => out.push(b'?'),
    }
}
#[must_use]
pub fn cbor_text(v: &ciborium::Value) -> Text {
    let mut out = Vec::new();
    push_cbor(&mut out, v);
    Text(out)
}
#[must_use]
pub fn payload_text(p: &Payload) -> Text {
    cbor_text(&p.0)
}
#[must_use]
pub fn variant(v: &impl Serialize) -> String {
    match serde_json::to_value(v) {
        Ok(serde_json::Value::String(s)) => s,
        Ok(serde_json::Value::Object(o)) if o.len() == 1 => {
            o.keys().next().cloned().unwrap_or_default()
        }
        Ok(other) => other.to_string(),
        Err(e) => format!("({e})"),
    }
}
#[must_use]
pub fn grudge_text(p: &Payload) -> (Vec<(String, String)>, Text) {
    match p.decode::<(net::Grudge, net::Cut)>() {
        Ok((g, cut)) => {
            (g.pairs().map(|(a, b)| (a.to_string(), b.to_string())).collect(), variant(&cut).into())
        }
        Err(_) => (Vec::new(), payload_text(p)),
    }
}
impl Facts {
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn of(history: &[Entry]) -> Facts {
        let mut f = Facts {
            span: history.first().zip(history.last()).map(|(a, b)| (a.time_ns, b.time_ns)),
            times: history.iter().map(|e| e.time_ns).collect(),
            ..Facts::default()
        };
        let mut ops: BTreeMap<u64, Op> = BTreeMap::new();
        let mut workers = std::collections::BTreeSet::new();
        let mut nodes = std::collections::BTreeSet::new();
        let mut lives: BTreeMap<(u32, u32), usize> = BTreeMap::new();
        let mut open: BTreeMap<(String, Option<u32>, u64), Band> = BTreeMap::new();
        let mut phase: Option<Band> = None;
        let end_life = |f: &mut Facts,
                        lives: &BTreeMap<(u32, u32), usize>,
                        n: u32,
                        i: u32,
                        t: u64,
                        how: String| {
            if let Some(&k) = lives.get(&(n, i))
                && f.lives[k].end.is_none()
            {
                f.lives[k].end = Some(t);
                f.lives[k].ended = Some(how);
            }
        };
        for e in history {
            let t = e.time_ns;
            let mut mark = |kind: &str, node: Option<u32>, label: Text| {
                f.marks.push(Mark { kind: kind.into(), node, at: t, index: e.index, label });
            };
            match &e.event {
                Event::Invoke { worker, .. } => {
                    workers.insert(worker.0);
                    ops.insert(
                        e.index,
                        Op {
                            invoke: e.index,
                            worker: worker.0,
                            start: t,
                            end: None,
                            how: End::Open,
                            error: None,
                        },
                    );
                }
                Event::Complete { invoke, completion, .. } => {
                    if let Some(o) = ops.get_mut(invoke)
                        && o.how == End::Open
                    {
                        o.end = Some(t);
                        o.how = match completion.outcome {
                            Outcome::Ok => End::Ok,
                            Outcome::Fail => End::Fail,
                            Outcome::Info => End::Info,
                        };
                        o.error.clone_from(&completion.error);
                    }
                }
                Event::Abandon { invoke, .. } => {
                    if let Some(o) = ops.get_mut(invoke)
                        && o.how == End::Open
                    {
                        o.end = Some(t);
                        o.how = End::Info;
                        o.error = Some("abandoned".into());
                    }
                }
                Event::Late { invoke, .. } => {
                    mark("late", None, format!("a late reply to operation {invoke}").into());
                }
                Event::Launch { node, incarnation, binary } => {
                    nodes.insert(node.0);
                    lives.insert((node.0, incarnation.0), f.lives.len());
                    f.lives.push(Life {
                        node: node.0,
                        incarnation: incarnation.0,
                        binary: binary.0.clone(),
                        start: t,
                        ready: None,
                        end: None,
                        ended: None,
                    });
                }
                Event::Ready { node, incarnation } => {
                    if let Some(&k) = lives.get(&(node.0, incarnation.0)) {
                        f.lives[k].ready.get_or_insert(t);
                    }
                }
                Event::Refused { node, incarnation, refusal } => {
                    mark(
                        "refused",
                        Some(node.0),
                        format!("incarnation {incarnation} refused: {refusal}").into(),
                    );
                }
                Event::Kill { node, incarnation, cause, anchor } => {
                    let at =
                        anchor.as_ref().map(|k| format!(" at {:?} {} #{}", k.op, k.path, k.nth));
                    mark(
                        "kill",
                        Some(node.0),
                        format!(
                            "killed incarnation {incarnation} ({}){}",
                            variant(cause),
                            at.unwrap_or_default()
                        )
                        .into(),
                    );
                    end_life(
                        &mut f,
                        &lives,
                        node.0,
                        incarnation.0,
                        t,
                        format!("killed ({})", variant(cause)),
                    );
                }
                Event::PowerLoss { node, incarnation, fs, sector, .. } => {
                    mark(
                        "power-loss",
                        Some(node.0),
                        format!(
                            "power lost under incarnation {incarnation} ({}, {sector}-byte sectors)",
                            variant(fs)
                        )
                            .into(),
                    );
                    end_life(&mut f, &lives, node.0, incarnation.0, t, "power lost".into());
                }
                Event::Exit { node, incarnation, by_disk, code, signal } => {
                    let how = match (code, signal) {
                        (Some(c), _) => format!("exited {c}"),
                        (None, Some(s)) => format!("signal {s}"),
                        (None, None) => "exited".into(),
                    };
                    let how = if *by_disk { format!("{how}, by the disk") } else { how };
                    end_life(&mut f, &lives, node.0, incarnation.0, t, how);
                }
                Event::Restart { node, incarnation, reason } => {
                    mark(
                        "restart",
                        Some(node.0),
                        format!("incarnation {incarnation} asked to restart: {reason}").into(),
                    );
                }
                Event::Fault { node, incarnation, key, action, failed, .. } => {
                    mark(
                        "disk-fault",
                        Some(node.0),
                        Text::cat(&[
                            format!("incarnation {incarnation}: ").as_bytes(),
                            payload_text(action).as_bytes(),
                            format!(
                                " on {:?} {} #{}{}",
                                key.op,
                                key.path,
                                key.nth,
                                if *failed { " (fails)" } else { "" }
                            )
                            .as_bytes(),
                        ]),
                    );
                }
                Event::Pause { node, resumed } => {
                    let k = ("pause".to_string(), Some(node.0), 0);
                    if *resumed {
                        if let Some(mut b) = open.remove(&k) {
                            b.end = Some(t);
                            b.ended_by = Some("healed");
                            f.bands.push(b);
                        }
                    } else {
                        open.entry(k).or_insert(Band {
                            kind: "pause".into(),
                            node: Some(node.0),
                            start: t,
                            from: e.index,
                            end: None,
                            label: format!("node {node} paused").into(),
                            pairs: Vec::new(),
                            ended_by: None,
                        });
                    }
                }
                Event::Partition { grudge, healed } => {
                    let k = ("partition".to_string(), None, 0);
                    if let Some(mut b) = open.remove(&k) {
                        b.end = Some(t);
                        b.ended_by = Some(if *healed { "healed" } else { "replaced" });
                        f.bands.push(b);
                    }
                    if !*healed {
                        let (pairs, cut) = grudge_text(grudge);
                        let shown: Vec<String> =
                            pairs.iter().map(|(a, b)| format!("{a} / {b}")).collect();
                        open.insert(
                            k,
                            Band {
                                kind: "partition".into(),
                                node: None,
                                start: t,
                                from: e.index,
                                end: None,
                                label: Text::cat(&[
                                    b"partition (",
                                    cut.as_bytes(),
                                    b"): ",
                                    shown.join(", ").as_bytes(),
                                ]),
                                pairs,
                                ended_by: None,
                            },
                        );
                    }
                }
                Event::Netem { node, spec } => {
                    let k = ("packet".to_string(), Some(node.0), 0);
                    if let Some(mut b) = open.remove(&k) {
                        b.end = Some(t);
                        b.ended_by = Some(if spec.is_none() { "cleared" } else { "replaced" });
                        f.bands.push(b);
                    }
                    if let Some(s) = spec {
                        open.insert(
                            k,
                            Band {
                                kind: "packet".into(),
                                node: Some(node.0),
                                start: t,
                                from: e.index,
                                end: None,
                                label: Text::cat(&[
                                    format!("node {node} packets: ").as_bytes(),
                                    payload_text(s).as_bytes(),
                                ]),
                                pairs: Vec::new(),
                                ended_by: None,
                            },
                        );
                    }
                }
                Event::Clock { node, offset_ns, rate_ppb, drifted } => {
                    let k = ("clock".to_string(), Some(node.0), 0);
                    let off =
                        *offset_ns != 0 || rate_ppb.is_some_and(|r| r != 1_000_000_000) || *drifted;
                    if let Some(mut b) = open.remove(&k) {
                        b.end = Some(t);
                        b.ended_by = Some(if off { "replaced" } else { "healed" });
                        f.bands.push(b);
                    }
                    if off {
                        open.insert(
                            k,
                            Band {
                                kind: "clock".into(),
                                node: Some(node.0),
                                start: t,
                                from: e.index,
                                end: None,
                                label: format!(
                                    "node {node} clock {offset_ns} ns off{}{}",
                                    rate_ppb.map(|r| format!(", rate {r} ppb")).unwrap_or_default(),
                                    if *drifted { ", drifted" } else { "" }
                                )
                                .into(),
                                pairs: Vec::new(),
                                ended_by: None,
                            },
                        );
                    }
                }
                Event::Damage { node, id, how, path, offset, len, .. } => {
                    open.insert(
                        ("damage".to_string(), Some(node.0), *id),
                        Band {
                            kind: "damage".into(),
                            node: Some(node.0),
                            start: t,
                            from: e.index,
                            end: None,
                            label: format!(
                                "damage {id}: {} of {path} at {offset}+{len}",
                                how.name()
                            )
                            .into(),
                            pairs: Vec::new(),
                            ended_by: None,
                        },
                    );
                }
                Event::DamageCleared { node, id, .. } => {
                    if let Some(mut b) = open.remove(&("damage".to_string(), Some(node.0), *id)) {
                        b.end = Some(t);
                        b.ended_by = Some("healed");
                        f.bands.push(b);
                    }
                }
                Event::Wipe { node, incarnation } => {
                    mark(
                        "wipe",
                        Some(node.0),
                        format!("wiped after incarnation {incarnation} refused").into(),
                    );
                }
                Event::Replace { old, new } => {
                    mark("replace", Some(new.0), format!("node {new} replaced node {old}").into());
                }
                Event::Verify { node, incarnation, outcome } => {
                    mark(
                        "verify",
                        Some(node.0),
                        Text::cat(&[
                            format!("incarnation {incarnation} verify: ").as_bytes(),
                            payload_text(outcome).as_bytes(),
                        ]),
                    );
                }
                Event::Note { node, kind, detail } => {
                    mark(
                        "note",
                        node.map(|n| n.0),
                        Text::cat(&[
                            format!("{kind}: ").as_bytes(),
                            payload_text(detail).as_bytes(),
                        ]),
                    );
                }
                Event::FaultOp { op, .. } => {
                    if op.step == FaultStep::Invoke {
                        let on: Vec<String> = op.nodes.iter().map(ToString::to_string).collect();
                        let on = if on.is_empty() {
                            String::new()
                        } else {
                            format!(" on node {}", on.join(", "))
                        };
                        mark(
                            "fault-op",
                            None,
                            Text::cat(&[
                                format!("{}{on}: ", op.kind.0).as_bytes(),
                                payload_text(&op.detail).as_bytes(),
                            ]),
                        );
                    }
                }
                Event::Phase { phase: p } => {
                    if let Some(mut b) = phase.take() {
                        b.end = Some(t);
                        b.ended_by = Some("replaced");
                        f.phases.push(b);
                    }
                    let name = variant(p);
                    phase = Some(Band {
                        kind: name.clone(),
                        node: None,
                        start: t,
                        from: e.index,
                        end: None,
                        label: name.as_str().into(),
                        pairs: Vec::new(),
                        ended_by: None,
                    });
                }
                Event::Decision { .. } => {}
            }
        }
        f.phases.extend(phase);
        f.bands.extend(open.into_values());
        f.bands.sort_by(|a, b| (a.start, a.from, &a.kind).cmp(&(b.start, b.from, &b.kind)));
        f.ops = ops.into_values().collect();
        f.workers = workers.into_iter().collect();
        nodes.extend(f.marks.iter().filter_map(|m| m.node));
        f.nodes = nodes.into_iter().collect();
        f
    }
    #[must_use]
    pub fn time(&self, index: u64) -> Option<u64> {
        usize::try_from(index).ok().and_then(|i| self.times.get(i).copied())
    }
}
