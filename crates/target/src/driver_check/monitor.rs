use super::hello;
use super::report::{Direction, Frame, Violation};
use std::collections::{BTreeMap, BTreeSet};
use types::SessionId;
use wire::{
    Answer, Bytes, CURRENT, Certainty, Control, Down, Hello, Init, Op, OpKind, Outcome, Refusal,
    Retries, Row, Up, names,
};
const TEXT_MAX: usize = 600;
pub(crate) const RULES: [&str; 23] = [
    "stdout-frames-only",
    "frame-size",
    "version",
    "hello-first",
    "hello-buggify-known",
    "open-answer",
    "note-after-hello",
    "reply-once",
    "reply-shape",
    "end",
    "not-supported",
    "autocommit",
    "conditional-definite",
    "certainty",
    "declared-refusals",
    "retries",
    "next-after-key",
    "next",
    "page-snapshot",
    "no-reply-after-abandon",
    "abandon-drops-transaction",
    "abandon-fresh",
    "nothing-after-restart",
];
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Received {
    Hello(Box<Hello>),
    Ready,
    Refused { name: String },
    Failed { msg: String },
    Reply { id: u64, outcome: Outcome },
    Late,
    Restart { reason: String },
    Note,
    Ignored,
    Fatal,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Over {
    Failed,
    Refused,
    Restart,
    Shutdown,
    Killed,
    Broken,
}
impl Over {
    fn after(self) -> &'static str {
        match self {
            Over::Failed => "after failed",
            Over::Refused => "after refused",
            Over::Restart => "after restart",
            Over::Shutdown => "after the reply to shutdown",
            Over::Killed => "after the kill",
            Over::Broken => "after a violation",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Init,
    Greeted,
    Opening,
    Serving,
    Over(Over),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Txn {
    #[default]
    Out,
    In,
    Unknown,
}
impl Txn {
    fn known(self) -> Option<bool> {
        match self {
            Txn::Out => Some(false),
            Txn::In => Some(true),
            Txn::Unknown => None,
        }
    }
}
#[derive(Debug, Clone, Copy, Default)]
struct Sess {
    txn: Txn,
    fresh: bool,
}
#[derive(Debug, Clone)]
enum Sent {
    Call { session: SessionId, op: Op, txn: Txn },
    Control(Control),
}
#[derive(Debug, Clone)]
struct Pending {
    frame: usize,
    what: Sent,
}
#[derive(Debug, Clone, Copy)]
struct Gone {
    call: usize,
    abandon: usize,
}
#[derive(Debug)]
struct Conv {
    launch: usize,
    pid: u32,
    init: Option<Init>,
    phase: Phase,
    hello: Option<Hello>,
    hello_frame: Option<usize>,
    ended_by: Option<usize>,
    pending: BTreeMap<u64, Pending>,
    answered: BTreeMap<u64, usize>,
    abandoned: BTreeMap<u64, Gone>,
    sessions: BTreeMap<SessionId, Sess>,
    latest_answered: Option<(usize, usize)>,
    restart_due: Option<usize>,
    late_allowed: usize,
}
impl Conv {
    fn new(launch: usize, pid: u32) -> Conv {
        Conv {
            launch,
            pid,
            init: None,
            phase: Phase::Init,
            hello: None,
            hello_frame: None,
            ended_by: None,
            pending: BTreeMap::new(),
            answered: BTreeMap::new(),
            abandoned: BTreeMap::new(),
            sessions: BTreeMap::new(),
            latest_answered: None,
            restart_due: None,
            late_allowed: 0,
        }
    }
}
#[derive(Debug)]
pub(crate) struct Monitor {
    frames: Vec<Frame>,
    violations: Vec<Violation>,
    seen: BTreeSet<(&'static str, String)>,
    warnings: Vec<String>,
    conv: Conv,
}
impl Monitor {
    pub(crate) fn new() -> Monitor {
        Monitor {
            frames: Vec::new(),
            violations: Vec::new(),
            seen: BTreeSet::new(),
            warnings: Vec::new(),
            conv: Conv::new(0, 0),
        }
    }
    pub(crate) fn begin_launch(&mut self, launch: usize, pid: u32) {
        self.conv = Conv::new(launch, pid);
    }
    pub(crate) fn violations(&self) -> &[Violation] {
        &self.violations
    }
    pub(crate) fn into_parts(self) -> (Vec<Frame>, Vec<Violation>, Vec<String>) {
        (self.frames, self.violations, self.warnings)
    }
    pub(crate) fn next_frame(&self) -> usize {
        self.frames.len()
    }
    pub(crate) fn late_allowed(&self) -> usize {
        self.conv.late_allowed
    }
    pub(crate) fn txn(&self, session: u32) -> Txn {
        self.conv.sessions.get(&SessionId(session)).map(|s| s.txn).unwrap_or_default()
    }
    pub(crate) fn violation(&mut self, rule: &'static str, detail: String, mut frames: Vec<usize>) {
        debug_assert!(RULES.contains(&rule), "{rule} is not a rule the checker reports");
        if !self.seen.insert((rule, detail.clone())) {
            return;
        }
        frames.sort_unstable();
        frames.dedup();
        self.violations.push(Violation { rule, detail, frames });
    }
    pub(crate) fn warn(&mut self, text: String) {
        if !self.warnings.contains(&text) {
            self.warnings.push(text);
        }
    }
    fn record(&mut self, direction: Direction, payload: &[u8]) -> usize {
        let text = match wire::diag::payload_diagnostic(payload) {
            Some(t) => cut(t),
            None => format!("<{} bytes that are not one CBOR item>", payload.len()),
        };
        self.note_frame(direction, text)
    }
    pub(crate) fn note_frame(&mut self, direction: Direction, text: String) -> usize {
        let index = self.frames.len();
        self.frames.push(Frame { index, launch: self.conv.launch, direction, text });
        index
    }
    pub(crate) fn sent(&mut self, msg: &Down, payload: &[u8]) -> usize {
        let index = self.record(Direction::Down, payload);
        let c = &mut self.conv;
        match msg {
            Down::Init(init) => c.init = Some(init.clone()),
            Down::Control { action: Control::Open, .. } => c.phase = Phase::Opening,
            Down::Control { id, action } => {
                c.pending
                    .insert(*id, Pending { frame: index, what: Sent::Control(action.clone()) });
            }
            Down::Call { id, session, op } => {
                let txn = c.sessions.get(session).map(|s| s.txn).unwrap_or_default();
                let what = Sent::Call { session: *session, op: op.clone(), txn };
                c.pending.insert(*id, Pending { frame: index, what });
            }
            Down::Abandon { session } => {
                let ids: Vec<u64> = c
                    .pending
                    .iter()
                    .filter(|(_, p)| {
                        matches!(
                            & p.what, Sent::Call { session : s, .. } if s == session
                        )
                    })
                    .map(|(id, _)| *id)
                    .collect();
                for id in ids {
                    if let Some(p) = c.pending.remove(&id) {
                        c.abandoned.insert(id, Gone { call: p.frame, abandon: index });
                    }
                }
                c.sessions.insert(*session, Sess { txn: Txn::Out, fresh: true });
            }
        }
        index
    }
    pub(crate) fn killed(&mut self) {
        if !matches!(self.conv.phase, Phase::Over(Over::Broken)) {
            self.conv.phase = Phase::Over(Over::Killed);
        }
    }
    pub(crate) fn is_over(&self) -> bool {
        matches!(self.conv.phase, Phase::Over(_))
    }
    pub(crate) fn ended_with(&self) -> Option<&'static str> {
        match self.conv.phase {
            Phase::Over(Over::Restart) => Some("restart"),
            Phase::Over(Over::Failed) => Some("failed"),
            Phase::Over(Over::Refused) => Some("refused"),
            Phase::Over(Over::Shutdown) => Some("the reply to shutdown"),
            _ => None,
        }
    }
    pub(crate) fn restart_due(&self) -> Option<usize> {
        self.conv.restart_due
    }
    pub(crate) fn no_restart(&mut self) {
        if let Some(reply) = self.conv.restart_due.take() {
            let mut frames = vec![reply];
            frames.extend(self.conv.hello_frame);
            self.violation(
                "declared-refusals",
                "a refusal declared with restart: true, or not declared at all, was not \
                 followed by restart"
                    .into(),
                frames,
            );
        }
    }
    pub(crate) fn broken(&mut self, e: &wire::FrameError) {
        if matches!(self.conv.phase, Phase::Over(Over::Killed | Over::Broken)) {
            return;
        }
        let index = self.note_frame(Direction::Up, format!("<{e}>"));
        let rule = if e.name() == "oversized" { "frame-size" } else { "stdout-frames-only" };
        self.violation(rule, format!("the driver's stdout broke: {e}"), vec![index]);
        self.conv.phase = Phase::Over(Over::Broken);
    }
    pub(crate) fn received(&mut self, payload: &[u8]) -> Received {
        let index = self.record(Direction::Up, payload);
        if matches!(self.conv.phase, Phase::Over(Over::Killed | Over::Broken)) {
            return Received::Ignored;
        }
        let msg = match wire::decode::<Up>(payload) {
            Ok(m) => m,
            Err(e) => return self.undecodable(index, payload, &e),
        };
        if let Phase::Over(over) = self.conv.phase {
            let rule = if over == Over::Restart { "nothing-after-restart" } else { "end" };
            let mut frames = vec![index];
            frames.extend(self.conv.ended_by);
            self.violation(rule, format!("{} {}", kind(&msg), over.after()), frames);
            return self.fatal();
        }
        match (self.conv.phase, msg) {
            (Phase::Init, Up::Hello(h)) => self.greeted(index, payload, h),
            (
                Phase::Init | Phase::Greeted | Phase::Opening | Phase::Serving,
                Up::Failed { msg },
            ) => {
                self.end(index, Over::Failed);
                Received::Failed { msg }
            }
            (Phase::Init, Up::Note { .. }) => {
                self.violation("note-after-hello", "a note before hello".into(), vec![index]);
                Received::Note
            }
            (Phase::Init, m) => {
                self.violation("hello-first", format!("{} before hello", kind(&m)), vec![index]);
                self.fatal()
            }
            (_, Up::Note { .. }) => Received::Note,
            (_, Up::Hello(_)) => {
                let mut frames = vec![index];
                frames.extend(self.conv.hello_frame);
                self.violation("hello-first", "a second hello".into(), frames);
                self.fatal()
            }
            (Phase::Opening, Up::Ready) => {
                self.conv.phase = Phase::Serving;
                Received::Ready
            }
            (Phase::Opening, Up::Refused { name, .. }) => {
                let declared = self.conv.hello.as_ref().is_some_and(|h| h.refusal(&name).is_some());
                if !declared && !names::is_reserved(&name) {
                    let mut frames = vec![index];
                    frames.extend(self.conv.hello_frame);
                    self.violation(
                        "declared-refusals",
                        format!("open was refused {name:?}, which hello.refusals does not declare"),
                        frames,
                    );
                }
                self.end(index, Over::Refused);
                Received::Refused { name }
            }
            (Phase::Serving, Up::Reply { id, outcome }) => self.reply(index, id, outcome),
            (Phase::Serving, Up::Restart { reason }) => {
                self.conv.pending.clear();
                self.conv.restart_due = None;
                self.end(index, Over::Restart);
                Received::Restart { reason }
            }
            (Phase::Greeted | Phase::Opening, Up::Reply { id, .. }) => {
                self.violation(
                    "reply-once",
                    format!("a reply to id {id} before the store was open"),
                    vec![index],
                );
                self.fatal()
            }
            (phase, m) => {
                let when = match phase {
                    Phase::Greeted => "before open was sent",
                    Phase::Opening => "in answer to open",
                    _ => "while serving",
                };
                self.violation("open-answer", format!("{} {when}", kind(&m)), vec![index]);
                self.fatal()
            }
        }
    }
    fn end(&mut self, index: usize, over: Over) {
        self.conv.phase = Phase::Over(over);
        self.conv.ended_by = Some(index);
    }
    fn fatal(&mut self) -> Received {
        self.conv.phase = Phase::Over(Over::Broken);
        Received::Fatal
    }
    fn undecodable(&mut self, index: usize, payload: &[u8], e: &wire::FrameError) -> Received {
        if matches!(self.conv.phase, Phase::Over(_)) {
            let mut frames = vec![index];
            frames.extend(self.conv.ended_by);
            self.violation("end", format!("an undecodable frame after the end: {e}"), frames);
            return self.fatal();
        }
        let ty = wire::peek_type(payload);
        if self.conv.phase == Phase::Init && ty.as_deref() == Some("hello") {
            let harness = self.conv.init.as_ref().map_or(CURRENT, |i| i.wire);
            if let Some(v) = wire::peek_version(payload)
                && v.major != harness.major
            {
                let m = wire::VersionMismatch { harness, driver: v };
                self.violation("version", format!("{m}: the majors must match"), vec![index]);
                return self.fatal();
            }
            let missing = hello::missing_fields(payload);
            let detail = if missing.is_empty() {
                format!("the hello does not decode: {e}")
            } else {
                let list: Vec<String> = missing.iter().map(|f| format!("`{f}`")).collect();
                format!("the hello lacks the required field {}", list.join(", "))
            };
            self.violation("hello-first", detail, vec![index]);
            return self.fatal();
        }
        let what = ty.map_or_else(|| "a frame".to_string(), |t| format!("a {t:?} frame"));
        self.violation(
            "stdout-frames-only",
            format!("{what} that does not decode: {e}"),
            vec![index],
        );
        self.fatal()
    }
    fn greeted(&mut self, index: usize, payload: &[u8], h: Box<Hello>) -> Received {
        if let Some(init) = self.conv.init.clone() {
            for f in hello::check(&h, payload, &init, self.conv.pid) {
                match f.rule {
                    Some(rule) => self.violation(rule, f.detail, vec![index]),
                    None => self.warn(f.detail),
                }
            }
        }
        self.conv.hello = Some((*h).clone());
        self.conv.hello_frame = Some(index);
        self.conv.phase = Phase::Greeted;
        Received::Hello(h)
    }
    fn reply(&mut self, index: usize, id: u64, outcome: Outcome) -> Received {
        if let Some(p) = self.conv.pending.remove(&id) {
            self.conv.answered.insert(id, index);
            if self.conv.latest_answered.is_none_or(|(sent, _)| p.frame > sent) {
                self.conv.latest_answered = Some((p.frame, index));
            }
            if matches!(p.what, Sent::Control(Control::Shutdown))
                && matches!(outcome, Outcome::Ok { .. })
            {
                self.end(index, Over::Shutdown);
            }
            self.judge(&p, &outcome, index);
            return Received::Reply { id, outcome };
        }
        if let Some(g) = self.conv.abandoned.remove(&id) {
            self.conv.answered.insert(id, index);
            match self.conv.latest_answered {
                Some((sent, reply)) if sent > g.abandon => {
                    self.violation(
                        "no-reply-after-abandon",
                        format!(
                            "a reply to the abandoned call {id} came after the reply to a call sent \
                         after the abandon, so the driver wrote it after it read the abandon"
                        ),
                        vec![g.call, g.abandon, sent, reply, index],
                    );
                }
                _ => self.conv.late_allowed += 1,
            }
            return Received::Late;
        }
        let detail = match self.conv.answered.get(&id) {
            Some(&first) => {
                let detail = format!("a second reply to id {id}");
                self.violation("reply-once", detail, vec![first, index]);
                return self.fatal();
            }
            None => format!("a reply to id {id}, which the harness never sent"),
        };
        self.violation("reply-once", detail, vec![index]);
        self.fatal()
    }
    fn judge(&mut self, p: &Pending, outcome: &Outcome, reply: usize) {
        let Some(hello) = self.conv.hello.clone() else { return };
        let frames = vec![p.frame, reply];
        match &p.what {
            Sent::Call { session, op, txn } => {
                let flagged = self.admits(&hello, *session, op, *txn, outcome, &frames);
                if !flagged {
                    match outcome {
                        Outcome::Ok { answer } => self.shape(op, *txn, answer, &frames),
                        Outcome::Err(r) => {
                            self.refusal(&hello, r, Some(op.kind()), &frames);
                        }
                    }
                }
                let s = self.conv.sessions.entry(*session).or_default();
                s.txn = next_txn(*txn, op.kind(), outcome);
                s.fresh = false;
            }
            Sent::Control(action) => {
                let kind = action.kind();
                let undeclared = !hello.capabilities.serves_control(kind)
                    || matches!(
                        action, Control::Maintain { name } if ! hello.maintenance
                        .contains(name)
                    );
                if undeclared {
                    if !is_refusal(outcome, names::NOT_SUPPORTED, true) {
                        self.violation(
                            "not-supported",
                            format!(
                                "the undeclared control {} must be refused NotSupported, \
                                 definite; it was answered {}",
                                describe_control(action),
                                describe(outcome)
                            ),
                            frames,
                        );
                    }
                    return;
                }
                match outcome {
                    Outcome::Ok { answer } if !answer.fits_control(kind) => {
                        self.violation(
                            "reply-shape",
                            format!(
                                "{} was answered {}",
                                describe_control(action),
                                answer_name(answer)
                            ),
                            frames,
                        );
                    }
                    Outcome::Ok { answer: Answer::Page { rows, next } } => {
                        if let Control::Verify { page, after } = action {
                            let scan = PageCall {
                                range: None,
                                reverse: false,
                                after: after.as_ref(),
                                page: *page,
                                limit: None,
                            };
                            self.page(&scan, rows, next.as_ref(), &frames);
                        }
                    }
                    Outcome::Ok { .. } => {}
                    Outcome::Err(r) => self.refusal(&hello, r, None, &frames),
                }
            }
        }
    }
    fn admits(
        &mut self,
        hello: &Hello,
        session: SessionId,
        op: &Op,
        txn: Txn,
        outcome: &Outcome,
        frames: &[usize],
    ) -> bool {
        let Some(in_txn) = txn.known() else { return false };
        let caps = &hello.capabilities;
        let Err(expected) = caps.admits(op, in_txn) else { return false };
        let kind = op.kind();
        let place = if in_txn { "inside a transaction" } else { "outside a transaction" };
        if expected.name == names::NOT_SUPPORTED {
            if is_refusal(outcome, names::NOT_SUPPORTED, true) {
                return false;
            }
            let rule = if kind.is_data() && !in_txn && caps.ops.contains(&kind) {
                "autocommit"
            } else {
                "not-supported"
            };
            let what = if let Op::Begin { mode, .. } = op {
                format!("begin in the undeclared mode {mode:?}")
            } else {
                format!("{kind} {place}, which hello does not declare,")
            };
            self.violation(
                rule,
                format!(
                    "{what} must be refused NotSupported, definite; it was answered {}",
                    describe(outcome)
                ),
                frames.to_vec(),
            );
            return true;
        }
        let fresh = self.conv.sessions.get(&session).is_some_and(|s| s.fresh);
        if fresh && !is_refusal(outcome, names::BAD_CALL, false) {
            self.violation(
                "abandon-fresh",
                format!(
                    "the first call on session {session} after its abandon, {kind}, found a \
                     transaction open: it must be refused BadCall ({}) with none open, and was \
                     answered {}",
                    expected.detail,
                    describe(outcome)
                ),
                frames.to_vec(),
            );
            return true;
        }
        false
    }
    fn shape(&mut self, op: &Op, txn: Txn, answer: &Answer, frames: &[usize]) {
        let kind = op.kind();
        let fits = match txn {
            Txn::Out => answer.fits_op(kind, true),
            Txn::In => answer.fits_op(kind, false),
            Txn::Unknown => answer.fits_op(kind, true) || answer.fits_op(kind, false),
        };
        if !fits {
            let place = match txn {
                Txn::Out => " outside a transaction",
                Txn::In => " inside a transaction",
                Txn::Unknown => "",
            };
            self.violation(
                "reply-shape",
                format!("{kind}{place} was answered {}", answer_name(answer)),
                frames.to_vec(),
            );
            return;
        }
        match (op, answer) {
            (Op::GetMany { keys }, Answer::Values { values }) if keys.len() != values.len() => {
                self.violation(
                    "reply-shape",
                    format!("get-many of {} keys was answered {} values", keys.len(), values.len()),
                    frames.to_vec(),
                );
            }
            (Op::Scan { lo, hi, limit, reverse, page, after }, Answer::Page { rows, next }) => {
                let scan = PageCall {
                    range: Some((lo, hi)),
                    reverse: *reverse,
                    after: after.as_ref(),
                    page: *page,
                    limit: *limit,
                };
                self.page(&scan, rows, next.as_ref(), frames);
            }
            _ => {}
        }
    }
    fn page(&mut self, call: &PageCall<'_>, rows: &[Row], next: Option<&Bytes>, frames: &[usize]) {
        let most = call.page.max(1) as usize;
        if rows.len() > most {
            self.violation(
                "reply-shape",
                format!("a page of {} rows, more than the page size {most}", rows.len()),
                frames.to_vec(),
            );
        }
        if let Some(limit) = call.limit
            && rows.len() > limit as usize
        {
            self.violation(
                "reply-shape",
                format!(
                    "a page of {} rows, more than the {limit} the scan still wants",
                    rows.len()
                ),
                frames.to_vec(),
            );
        }
        let order = |a: &Bytes, b: &Bytes| if call.reverse { a > b } else { a < b };
        let direction = if call.reverse { "descending" } else { "ascending" };
        for (i, (k, _)) in rows.iter().enumerate() {
            let problem = if call.range.is_some_and(|(lo, hi)| k < lo || k >= hi) {
                Some(format!("row {i} has the key {k:?}, outside the range [lo, hi)"))
            } else if call.after.is_some_and(|a| !order(a, k)) {
                Some(format!("row {i} has the key {k:?}, not strictly after `after`"))
            } else if i > 0 && !order(&rows[i - 1].0, k) {
                Some(format!("row {i} has the key {k:?}, out of {direction} scan order"))
            } else {
                None
            };
            if let Some(p) = problem {
                self.violation("next-after-key", p, frames.to_vec());
                break;
            }
        }
        if let Some(n) = next {
            let problem = match rows.last() {
                None => Some("a page with next set holds no row".to_string()),
                Some((last, _)) if last != n => {
                    Some(format!("next is {n:?}, not the last row's key {last:?}"))
                }
                _ if call.limit.is_some_and(|l| rows.len() >= l as usize) => Some(format!(
                    "the page reaches the scan's limit ({:?} rows) yet sets next",
                    call.limit
                )),
                _ => None,
            };
            if let Some(p) = problem {
                self.violation("next", p, frames.to_vec());
            }
        }
    }
    fn refusal(&mut self, hello: &Hello, r: &Refusal, op: Option<OpKind>, frames: &[usize]) {
        let mut evidence = frames.to_vec();
        evidence.extend(self.conv.hello_frame);
        let reply = frames.last().copied();
        if names::is_reserved(&r.name) {
            if r.name == names::OVERSIZED && r.certainty == Certainty::Definite {
                self.violation(
                    "declared-refusals",
                    "Oversized is reserved indefinite; it was answered definite, stronger".into(),
                    evidence.clone(),
                );
            }
            if r.name == names::MISMATCH
                && r.certainty == Certainty::Indefinite
                && hello.retries != Retries::Writes
            {
                self.violation(
                    "conditional-definite",
                    "a Mismatch answered indefinite, by a driver whose library retries no writes"
                        .into(),
                    frames.to_vec(),
                );
            }
        } else if let Some(spec) = hello.refusal(&r.name) {
            if r.certainty == Certainty::Definite && spec.certainty == Certainty::Indefinite {
                self.violation(
                    "declared-refusals",
                    format!(
                        "{:?} is declared indefinite and was answered definite, stronger than \
                         its declaration",
                        r.name
                    ),
                    evidence.clone(),
                );
            }
            if spec.restart {
                self.conv.restart_due = reply;
            }
        } else if r.certainty == Certainty::Definite {
            self.violation(
                "declared-refusals",
                format!("{:?} is neither declared nor reserved, and was answered definite", r.name),
                evidence.clone(),
            );
        } else {
            self.warn(format!(
                "the driver answered the undeclared refusal {:?}: the store is not what it should \
                 be, and restart must follow",
                r.name
            ));
            self.conv.restart_due = reply;
        }
        if hello.retries == Retries::Writes
            && op.is_some_and(OpKind::writes)
            && r.certainty == Certainty::Definite
        {
            self.violation(
                "retries",
                format!(
                    "a failed {} answered {:?} definite, by a driver declaring retries: writes",
                    op.map_or("write", OpKind::name),
                    r.name
                ),
                evidence,
            );
        }
    }
}
struct PageCall<'a> {
    range: Option<(&'a Bytes, &'a Bytes)>,
    reverse: bool,
    after: Option<&'a Bytes>,
    page: u32,
    limit: Option<u32>,
}
fn next_txn(before: Txn, kind: OpKind, outcome: &Outcome) -> Txn {
    let ok = matches!(outcome, Outcome::Ok { .. });
    match (before, kind) {
        (_, OpKind::Commit) => Txn::Out,
        (_, OpKind::Abort | OpKind::Publish) if ok => Txn::Out,
        (Txn::Out, OpKind::Begin) if ok => Txn::In,
        (Txn::Unknown, OpKind::Begin) if ok => Txn::In,
        (Txn::Out, _) => Txn::Out,
        (Txn::In, _) if ok => Txn::In,
        _ => Txn::Unknown,
    }
}
fn is_refusal(outcome: &Outcome, name: &str, definite: bool) -> bool {
    matches!(
        outcome, Outcome::Err(r) if r.name == name && (! definite || r.certainty ==
        Certainty::Definite)
    )
}
fn kind(m: &Up) -> &'static str {
    match m {
        Up::Hello(_) => "hello",
        Up::Ready => "ready",
        Up::Refused { .. } => "refused",
        Up::Failed { .. } => "failed",
        Up::Reply { .. } => "a reply",
        Up::Restart { .. } => "restart",
        Up::Note { .. } => "a note",
    }
}
fn answer_name(a: &Answer) -> &'static str {
    match a {
        Answer::Done => "done",
        Answer::Committed { .. } => "committed",
        Answer::Ticket { .. } => "ticket",
        Answer::Value { .. } => "value",
        Answer::Values { .. } => "values",
        Answer::Page { .. } => "page",
        Answer::Count { .. } => "count",
        Answer::Timestamp { .. } => "timestamp",
        Answer::Status { .. } => "status",
    }
}
pub(crate) fn describe(o: &Outcome) -> String {
    match o {
        Outcome::Ok { answer } => answer_name(answer).to_string(),
        Outcome::Err(r) => {
            let c = match r.certainty {
                Certainty::Definite => "definite",
                Certainty::Indefinite => "indefinite",
            };
            format!("{} {c}", r.name)
        }
    }
}
fn describe_control(c: &Control) -> String {
    match c {
        Control::Maintain { name } => format!("maintain {name:?}"),
        other => format!("{:?}", other.kind()).to_lowercase(),
    }
}
fn cut(mut s: String) -> String {
    if s.len() > TEXT_MAX {
        let total = s.len();
        let mut end = TEXT_MAX;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push_str(&format!("… ({total} characters)"));
    }
    s
}
