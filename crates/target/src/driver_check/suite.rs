use super::link::{Incoming, Link};
use super::monitor::{Monitor, Received, Txn, describe};
use super::report::{Launch, Report, Step, StepOutcome};
use super::{CheckError, CheckOptions};
use proc::{Exit, Launcher};
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use types::{FaultClass, NodeId, Scope, SessionId, Survival};
use wire::{
    Answer, Bytes, CURRENT, Certainty, Control, ControlKind, Down, Hello, Init, Op, OpKind,
    Outcome, Refusal, Role, Row, Version, names,
};
const SESSIONS: u32 = 3;
const OPEN_ID: u64 = 0;
const UNKNOWN_DEFECT: &str = "tahqiq-check-unknown-defect";
const UNDECLARED_MODE: &str = "tahqiq-check-undeclared-mode";
const UNDECLARED_ACTION: &str = "tahqiq-check-undeclared-action";
const PAGE: u32 = 5;
const ROWS: usize = 24;
const LIMIT: u32 = 11;
const MAX_PAGES: usize = 10_000;
#[derive(Debug)]
enum Stop {
    Violation,
    Restart(String),
    Failed(String),
    Refused(String),
    Ended,
    Timeout(String),
    Io(String),
}
impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Stop::Violation => f.write_str("a violation ended the conversation"),
            Stop::Restart(r) => write!(f, "the driver sent restart ({r:?})"),
            Stop::Failed(m) => write!(f, "the driver sent failed ({m:?})"),
            Stop::Refused(n) => write!(f, "the store refused to open ({n})"),
            Stop::Ended => f.write_str("the driver's stdout ended"),
            Stop::Timeout(t) | Stop::Io(t) => f.write_str(t),
        }
    }
}
enum Done {
    Ran(String),
    Skipped(String),
}
#[derive(Debug, Clone)]
struct Exchange {
    outcome: Outcome,
    call: usize,
    reply: usize,
}
impl Exchange {
    fn ok(&self) -> Option<&Answer> {
        match &self.outcome {
            Outcome::Ok { answer } => Some(answer),
            Outcome::Err(_) => None,
        }
    }
}
enum Next {
    Got(Received),
    Timeout,
    Eof,
}
enum First {
    Hello(Box<Hello>),
    Failed(String),
}
struct Conn {
    link: Link,
    launch: usize,
    next_id: u64,
    stash: BTreeMap<u64, Exchange>,
    sent: BTreeMap<u64, usize>,
}
impl Conn {
    fn id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }
}
struct Scan {
    lo: Bytes,
    hi: Bytes,
    reverse: bool,
    limit: Option<u32>,
    after: Option<Bytes>,
    rows: Vec<Row>,
    pages: usize,
    complete: bool,
    done: bool,
    refused: Option<Refusal>,
    frames: Vec<usize>,
}
impl Scan {
    fn new(lo: &Bytes, hi: &Bytes, reverse: bool, limit: Option<u32>) -> Scan {
        Scan {
            lo: lo.clone(),
            hi: hi.clone(),
            reverse,
            limit,
            after: None,
            rows: Vec::new(),
            pages: 0,
            complete: false,
            done: false,
            refused: None,
            frames: Vec::new(),
        }
    }
    fn op(&self) -> Op {
        let got = u32::try_from(self.rows.len()).unwrap_or(u32::MAX);
        Op::Scan {
            lo: self.lo.clone(),
            hi: self.hi.clone(),
            limit: self.limit.map(|l| l.saturating_sub(got)),
            reverse: self.reverse,
            page: PAGE,
            after: self.after.clone(),
        }
    }
}
struct Checker<'a> {
    opts: &'a CheckOptions,
    work: PathBuf,
    launcher: Launcher,
    mon: Monitor,
    launches: Vec<Launch>,
    steps: Vec<Step>,
    prefix: String,
    data_dir: Option<PathBuf>,
    hello: Hello,
    launch_error: Option<String>,
    acked: bool,
}
pub(super) fn run(opts: &CheckOptions) -> Result<Report, CheckError> {
    let dir = |e: std::io::Error| CheckError::Dir(format!("{}: {e}", opts.work_dir.display()));
    std::fs::create_dir_all(&opts.work_dir).map_err(dir)?;
    let work = std::fs::canonicalize(&opts.work_dir).map_err(dir)?;
    if !opts.driver.is_file() {
        return Err(CheckError::Launch(format!("{}: no such file", opts.driver.display())));
    }
    let data_dir = match opts.role {
        Role::Embedded => {
            let d = work.join("data");
            std::fs::create_dir_all(&d).map_err(dir)?;
            Some(d)
        }
        Role::Client => None,
    };
    let mut c = Checker {
        opts,
        work,
        launcher: Launcher::new(),
        mon: Monitor::new(),
        launches: Vec::new(),
        steps: Vec::new(),
        prefix: format!("tahqiq-check/{:016x}/", opts.seed),
        data_dir,
        hello: Hello::default(),
        launch_error: None,
        acked: false,
    };
    c.step("version", Checker::versions);
    if c.launches.is_empty()
        && let Some(e) = c.launch_error.take()
    {
        return Err(CheckError::Launch(e));
    }
    c.step("buggify", Checker::unknown_defect);
    c.main();
    c.step("kill", Checker::kill);
    c.step("relaunch", Checker::relaunch);
    c.launcher.shutdown();
    Ok(c.report())
}
type ConnStep<C> = fn(&mut C, &mut Conn) -> Result<Done, Stop>;
impl Checker<'_> {
    fn report(self) -> Report {
        let engine = wire::diag::diagnostic(&self.opts.engine);
        let (frames, violations, warnings) = self.mon.into_parts();
        Report {
            driver: self.opts.driver.clone(),
            engine,
            seed: self.opts.seed,
            launches: self.launches,
            steps: self.steps,
            violations,
            warnings,
            frames,
        }
    }
    fn step(
        &mut self,
        name: &'static str,
        f: impl FnOnce(&mut Self) -> Result<Done, Stop>,
    ) -> bool {
        let before = self.mon.violations().len();
        let r = f(self);
        let violations = (before..self.mon.violations().len()).collect();
        let outcome = match r {
            Ok(Done::Ran(t)) => StepOutcome::Ran(t),
            Ok(Done::Skipped(t)) => StepOutcome::Skipped(t),
            Err(s) => StepOutcome::Cut(s.to_string()),
        };
        let ran = !matches!(outcome, StepOutcome::Cut(_));
        self.steps.push(Step { name, outcome, violations });
        ran
    }
    fn skip(&mut self, name: &'static str, why: String) {
        self.steps.push(Step { name, outcome: StepOutcome::Skipped(why), violations: Vec::new() });
    }
    fn main(&mut self) {
        let steps: [(&'static str, ConnStep<Self>); 8] = [
            ("handshake", Checker::handshake),
            ("open", Checker::open),
            ("operations", Checker::operations),
            ("undeclared", Checker::undeclared),
            ("controls", Checker::controls),
            ("paging", Checker::paging),
            ("abandon", Checker::abandon),
            ("shutdown", Checker::shutdown),
        ];
        let init = self.init(CURRENT, BTreeMap::new(), self.data_dir.clone());
        let mut conn = match self.launch("main", init) {
            Ok(c) => c,
            Err(e) => {
                for (name, _) in steps {
                    self.skip(name, format!("not run: {e}"));
                }
                return;
            }
        };
        let mut stopped = None;
        for (name, f) in steps {
            if let Some(why) = &stopped {
                self.skip(name, format!("not run: {why}"));
            } else if !self.step(name, |c| f(c, &mut conn)) {
                stopped = Some(format!("the {name} step was cut short"));
            }
        }
        self.finish(conn);
    }
    fn init(
        &self,
        wire: Version,
        buggify: BTreeMap<String, f64>,
        data_dir: Option<PathBuf>,
    ) -> Init {
        let embedded = self.opts.role == Role::Embedded;
        Init {
            wire,
            role: self.opts.role,
            node: embedded.then_some(NodeId(0)),
            data_dir: if embedded { data_dir } else { None },
            endpoints: if embedded { Vec::new() } else { self.opts.endpoints.clone() },
            sessions: SESSIONS,
            engine: self.opts.engine.clone(),
            buggify,
            seed: self.opts.seed,
        }
    }
    fn side_dir(&self, name: &str) -> Result<Option<PathBuf>, Stop> {
        if self.opts.role != Role::Embedded {
            return Ok(None);
        }
        let d = self.work.join("side").join(name);
        std::fs::create_dir_all(&d).map_err(|e| Stop::Io(format!("{}: {e}", d.display())))?;
        Ok(Some(d))
    }
    fn launch(&mut self, name: &'static str, init: Init) -> Result<Conn, Stop> {
        let n = self.launches.len();
        let dir = self.work.join("launches").join(format!("{n}-{name}"));
        std::fs::create_dir_all(&dir).map_err(|e| Stop::Io(format!("{}: {e}", dir.display())))?;
        let stderr = dir.join("stderr");
        let program = &self.opts.driver;
        let link = match Link::launch(&self.launcher, format!("driver-check-{n}"), program, &stderr)
        {
            Ok(l) => l,
            Err(e) => {
                if self.launches.is_empty() {
                    self.launch_error = Some(format!("{}: {e}", program.display()));
                }
                return Err(Stop::Io(format!("cannot launch the driver: {e}")));
            }
        };
        self.launches.push(Launch { name, pid: link.pid(), stderr, exit: None });
        self.mon.begin_launch(n, link.pid());
        let mut conn = Conn {
            link,
            launch: n,
            next_id: OPEN_ID + 1,
            stash: BTreeMap::new(),
            sent: BTreeMap::new(),
        };
        self.send(&mut conn, &Down::Init(init))?;
        Ok(conn)
    }
    fn finish(&mut self, mut conn: Conn) {
        if let Some(what) = self.mon.ended_with()
            && conn.link.wait_exit(Duration::ZERO).is_none()
        {
            conn.link.close_stdin();
            let after = format!("{what} and the end of its stdin");
            self.expect_exit(&mut conn, &after, None, false, Vec::new());
        }
        self.mon.killed();
        let exit = conn.link.kill().ok();
        if let Some(l) = self.launches.get_mut(conn.launch) {
            l.exit = exit;
        }
    }
    fn send(&mut self, conn: &mut Conn, msg: &Down) -> Result<usize, Stop> {
        let frame = wire::encode(msg).map_err(|e| Stop::Io(format!("cannot encode: {e}")))?;
        let index = self.mon.sent(msg, &frame[wire::HEADER..]);
        match msg {
            Down::Call { id, .. } | Down::Control { id, .. } => {
                conn.sent.insert(*id, index);
            }
            Down::Init(_) | Down::Abandon { .. } => {}
        }
        conn.link
            .write(&frame)
            .map_err(|e| Stop::Io(format!("cannot write to the driver's stdin: {e}")))?;
        Ok(index)
    }
    fn next(&mut self, conn: &mut Conn, deadline: Instant) -> Next {
        match conn.link.recv(deadline) {
            None => Next::Timeout,
            Some(Incoming::Payload(p)) => {
                let r = self.mon.received(&p);
                if let Received::Reply { id, outcome } = &r
                    && let Some(call) = conn.sent.remove(id)
                {
                    let reply = self.mon.next_frame() - 1;
                    conn.stash.insert(*id, Exchange { outcome: outcome.clone(), call, reply });
                }
                Next::Got(r)
            }
            Some(Incoming::Broken(e)) => {
                self.mon.broken(&e);
                Next::Got(Received::Fatal)
            }
            Some(Incoming::Eof(e)) => {
                if let Some(e) = e {
                    self.mon.broken(&e);
                }
                Next::Eof
            }
        }
    }
    fn await_reply(
        &mut self,
        conn: &mut Conn,
        id: u64,
        timeout: Duration,
    ) -> Result<Exchange, Stop> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(ex) = conn.stash.remove(&id) {
                self.restart_check(conn)?;
                return Ok(ex);
            }
            match self.next(conn, deadline) {
                Next::Got(r) => stop_on(r)?,
                Next::Timeout => {
                    return Err(Stop::Timeout(format!(
                        "no reply to id {id} within {}",
                        secs(timeout)
                    )));
                }
                Next::Eof => return Err(Stop::Ended),
            }
        }
    }
    fn restart_check(&mut self, conn: &mut Conn) -> Result<(), Stop> {
        if self.mon.restart_due().is_none() {
            return Ok(());
        }
        let deadline = Instant::now() + self.opts.timeouts.exit;
        loop {
            match self.next(conn, deadline) {
                Next::Got(r) => stop_on(r)?,
                Next::Timeout => {
                    self.mon.no_restart();
                    return Ok(());
                }
                Next::Eof => {
                    self.mon.no_restart();
                    return Err(Stop::Ended);
                }
            }
        }
    }
    fn send_call(&mut self, conn: &mut Conn, session: u32, op: Op) -> Result<u64, Stop> {
        let id = conn.id();
        self.send(conn, &Down::Call { id, session: SessionId(session), op })?;
        Ok(id)
    }
    fn call(&mut self, conn: &mut Conn, session: u32, op: Op) -> Result<Exchange, Stop> {
        let id = self.send_call(conn, session, op)?;
        self.await_reply(conn, id, self.opts.timeouts.call)
    }
    fn control(&mut self, conn: &mut Conn, action: Control) -> Result<Exchange, Stop> {
        let id = conn.id();
        self.send(conn, &Down::Control { id, action })?;
        self.await_reply(conn, id, self.opts.timeouts.call)
    }
    fn first_message(&mut self, conn: &mut Conn) -> Result<First, Stop> {
        let deadline = Instant::now() + self.opts.timeouts.hello;
        loop {
            match self.next(conn, deadline) {
                Next::Got(Received::Hello(h)) => return Ok(First::Hello(h)),
                Next::Got(Received::Failed { msg }) => return Ok(First::Failed(msg)),
                Next::Got(Received::Note) => {}
                Next::Got(_) => return Err(Stop::Violation),
                Next::Timeout => {
                    let t = secs(self.opts.timeouts.hello);
                    return Err(Stop::Timeout(format!("no hello within {t}")));
                }
                Next::Eof => return Err(Stop::Ended),
            }
        }
    }
    fn greet(&mut self, conn: &mut Conn) -> Result<Hello, Stop> {
        match self.first_message(conn)? {
            First::Hello(h) => Ok(*h),
            First::Failed(msg) => Err(Stop::Failed(msg)),
        }
    }
    fn open_store(&mut self, conn: &mut Conn) -> Result<Duration, Stop> {
        let start = Instant::now();
        self.send(conn, &Down::Control { id: OPEN_ID, action: Control::Open })?;
        let deadline = start + self.opts.timeouts.ready;
        loop {
            match self.next(conn, deadline) {
                Next::Got(Received::Ready) => return Ok(start.elapsed()),
                Next::Got(Received::Refused { name }) => return Err(Stop::Refused(name)),
                Next::Got(r) => stop_on(r)?,
                Next::Timeout => {
                    let t = secs(self.opts.timeouts.ready);
                    return Err(Stop::Timeout(format!("no answer to open within {t}")));
                }
                Next::Eof => return Err(Stop::Ended),
            }
        }
    }
    fn expect_exit(
        &mut self,
        conn: &mut Conn,
        after: &str,
        rule: Option<&'static str>,
        zero: bool,
        evidence: Vec<usize>,
    ) -> Option<Exit> {
        let deadline = Instant::now() + self.opts.timeouts.exit;
        while let Next::Got(_) = self.next(conn, deadline) {}
        let exit = conn.link.wait_exit(deadline.saturating_duration_since(Instant::now()));
        let problem = match exit {
            None => Some(format!(
                "the driver did not exit within {} after {after}",
                secs(self.opts.timeouts.exit)
            )),
            Some(e) if zero && !e.success() => {
                Some(format!("the driver exited with {e} after {after}, not with status 0"))
            }
            Some(_) => None,
        };
        match (problem, rule) {
            (Some(p), Some(rule)) => self.mon.violation(rule, p, evidence),
            (Some(p), None) => self.mon.warn(p),
            (None, _) => {}
        }
        exit
    }
    fn key(&self, name: &str) -> Bytes {
        Bytes(format!("{}{name}", self.prefix).into_bytes())
    }
    fn range(&self, name: &str) -> (Bytes, Bytes) {
        (self.key(&format!("{name}/")), self.key(&format!("{name}0")))
    }
    fn caps(&self) -> wire::Capabilities {
        self.hello.capabilities.clone()
    }
    fn mode(&self) -> Option<String> {
        self.hello.capabilities.modes.iter().next().cloned()
    }
    fn txn_ok(&self) -> bool {
        self.hello.capabilities.ops.contains(&OpKind::Begin) && self.mode().is_some()
    }
    fn begin(&mut self, conn: &mut Conn, session: u32, write: bool) -> Result<bool, Stop> {
        let Some(mode) = self.mode() else { return Ok(false) };
        let ex = self.call(conn, session, Op::Begin { write, mode })?;
        Ok(ex.ok().is_some())
    }
    fn abort(&mut self, conn: &mut Conn, session: u32) -> Result<(), Stop> {
        let caps = self.caps();
        if caps.ops.contains(&OpKind::Abort) {
            self.call(conn, session, Op::Abort)?;
        } else if caps.ops.contains(&OpKind::Commit) {
            self.call(conn, session, Op::Commit)?;
        }
        Ok(())
    }
    fn read(
        &mut self,
        conn: &mut Conn,
        session: u32,
        key: &Bytes,
    ) -> Result<Option<(Option<Bytes>, usize)>, Stop> {
        let caps = self.caps();
        let get = Op::Get { key: key.clone() };
        let value = |ex: &Exchange| match ex.ok() {
            Some(Answer::Value { value }) => Some((value.clone(), ex.reply)),
            _ => None,
        };
        if caps.autocommit.contains(&OpKind::Get) {
            let ex = self.call(conn, session, get)?;
            return Ok(value(&ex));
        }
        if self.txn_ok() && caps.ops.contains(&OpKind::Get) {
            if !self.begin(conn, session, false)? {
                return Ok(None);
            }
            let ex = self.call(conn, session, get)?;
            self.abort(conn, session)?;
            return Ok(value(&ex));
        }
        Ok(None)
    }
    fn write(
        &mut self,
        conn: &mut Conn,
        session: u32,
        rows: &[(Bytes, Bytes)],
    ) -> Result<bool, Stop> {
        let caps = self.caps();
        let put = |(k, v): &(Bytes, Bytes)| Op::Put { key: k.clone(), value: v.clone() };
        if caps.autocommit.contains(&OpKind::Put) {
            for row in rows {
                if self.call(conn, session, put(row))?.ok().is_none() {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        if self.txn_ok() && caps.ops.contains(&OpKind::Put) && caps.ops.contains(&OpKind::Commit) {
            if !self.begin(conn, session, true)? {
                return Ok(false);
            }
            for row in rows {
                if self.call(conn, session, put(row))?.ok().is_none() {
                    self.abort(conn, session)?;
                    return Ok(false);
                }
            }
            return Ok(self.call(conn, session, Op::Commit)?.ok().is_some());
        }
        Ok(false)
    }
    fn sample(
        &self,
        kind: OpKind,
        known: &BTreeMap<Bytes, Option<Bytes>>,
        version: Option<u64>,
        in_txn: bool,
    ) -> Op {
        let a = self.key("op/a");
        let b = self.key("op/b");
        let v = |s: &str| Bytes::from(s);
        let (lo, hi) = self.range("op");
        match kind {
            OpKind::Begin => Op::Begin { write: true, mode: self.mode().unwrap_or_default() },
            OpKind::Commit => Op::Commit,
            OpKind::Abort => Op::Abort,
            OpKind::Publish => Op::Publish,
            OpKind::AwaitAck => Op::AwaitAck { ticket: 1 },
            OpKind::Get => Op::Get { key: a },
            OpKind::GetMany => Op::GetMany { keys: vec![a, b] },
            OpKind::GetLocked => Op::GetLocked { key: a },
            OpKind::GetAt => Op::GetAt { key: a, at: version.unwrap_or(1) },
            OpKind::Put => Op::Put { key: a, value: v(if in_txn { "1" } else { "3" }) },
            OpKind::Insert => Op::Insert {
                key: self.key(if in_txn { "op/ins-txn" } else { "op/ins" }),
                value: v("1"),
            },
            OpKind::Cas => Op::Cas {
                expected: known.get(&a).cloned().flatten(),
                key: a,
                value: Some(v(if in_txn { "2" } else { "4" })),
            },
            OpKind::Delete => Op::Delete { key: b },
            OpKind::DeleteRange => Op::DeleteRange { lo: self.key("op/r0"), hi: self.key("op/r9") },
            OpKind::Scan => Op::Scan { lo, hi, limit: None, reverse: false, page: 16, after: None },
            OpKind::Count => Op::Count { lo, hi },
            OpKind::Timestamp => Op::Timestamp,
            OpKind::Savepoint => Op::Savepoint,
            OpKind::RollbackTo => Op::RollbackTo,
            OpKind::Release => Op::Release,
        }
    }
    fn versions(&mut self) -> Result<Done, Stop> {
        let mut said = Vec::new();
        let newer = Version { major: CURRENT.major, minor: CURRENT.minor + 1 };
        let init = self.init(newer, BTreeMap::new(), self.side_dir("newer-minor")?);
        let mut conn = self.launch("newer-minor", init)?;
        let r = self.newer_minor(&mut conn, newer, &mut said);
        self.finish(conn);
        r?;
        let other = Version { major: CURRENT.major + 1, minor: 0 };
        let init = self.init(other, BTreeMap::new(), self.side_dir("other-major")?);
        let mut conn = self.launch("other-major", init)?;
        let r = self.other_major(&mut conn, other, &mut said);
        self.finish(conn);
        r?;
        Ok(Done::Ran(said.join("; ")))
    }
    fn newer_minor(
        &mut self,
        conn: &mut Conn,
        newer: Version,
        said: &mut Vec<String>,
    ) -> Result<(), Stop> {
        match self.first_message(conn)? {
            First::Hello(h) => {
                said.push(format!("an init of {newer} is answered hello {}", h.wire));
            }
            First::Failed(msg) => {
                let frame = self.mon.next_frame() - 1;
                self.mon.violation(
                    "version",
                    format!(
                        "an init of version {newer} was answered failed ({msg:?}): minor \
                         versions only add, so the driver answers hello and the lower minor is \
                         used"
                    ),
                    vec![frame],
                );
                said.push(format!("an init of {newer} is answered failed"));
                return Ok(());
            }
        }
        if !self.mon.is_over() {
            conn.link.close_stdin();
            if let Some(e) =
                self.expect_exit(conn, "its stdin ended", Some("end"), false, Vec::new())
            {
                said.push(format!("it exits when its stdin ends ({e})"));
            }
        }
        Ok(())
    }
    fn other_major(
        &mut self,
        conn: &mut Conn,
        other: Version,
        said: &mut Vec<String>,
    ) -> Result<(), Stop> {
        match self.first_message(conn)? {
            First::Failed(msg) => {
                let frame = self.mon.next_frame() - 1;
                if !msg.contains(&other.to_string()) {
                    self.mon.warn(format!(
                        "the failed answer to an init of version {other} does not name it: {msg:?}"
                    ));
                }
                let after = format!("failing an init of version {other}");
                self.expect_exit(conn, &after, Some("version"), false, vec![frame]);
                said.push(format!("an init of {other} is answered failed"));
            }
            First::Hello(h) => {
                said.push(format!("an init of {other} is answered hello {}", h.wire));
            }
        }
        Ok(())
    }
    fn unknown_defect(&mut self) -> Result<Done, Stop> {
        let buggify = [(UNKNOWN_DEFECT.to_string(), 0.0)].into_iter().collect();
        let init = self.init(CURRENT, buggify, self.side_dir("unknown-defect")?);
        let mut conn = self.launch("unknown-defect", init)?;
        let r = match self.first_message(&mut conn) {
            Ok(First::Failed(msg)) => {
                self.expect_exit(&mut conn, "failed", None, false, Vec::new());
                Ok(Done::Ran(format!(
                    "an init enabling the unknown planted defect {UNKNOWN_DEFECT:?} is answered \
                     failed ({:?})",
                    short(&msg)
                )))
            }
            Ok(First::Hello(_)) => Ok(Done::Ran(format!(
                "an init enabling the unknown planted defect {UNKNOWN_DEFECT:?} is answered hello"
            ))),
            Err(e) => Err(e),
        };
        self.finish(conn);
        r
    }
    fn handshake(&mut self, conn: &mut Conn) -> Result<Done, Stop> {
        let h = self.greet(conn)?;
        let caps = &h.capabilities;
        let modes: Vec<&str> = caps.modes.iter().map(String::as_str).collect();
        let controls: Vec<String> =
            caps.controls.iter().map(|c| format!("{c:?}").to_lowercase()).collect();
        let text = format!(
            "{} {}, wire {}: {} operations in a transaction, {} autocommit, modes [{}], controls \
             [{}], {} refusals, {} planted defects, can_abandon {}",
            h.product,
            h.version,
            h.wire,
            caps.ops.len(),
            caps.autocommit.len(),
            modes.join(", "),
            controls.join(", "),
            h.refusals.len(),
            h.buggify.len(),
            h.can_abandon
        );
        self.hello = h;
        Ok(Done::Ran(text))
    }
    fn open(&mut self, conn: &mut Conn) -> Result<Done, Stop> {
        let after = self.open_store(conn)?;
        Ok(Done::Ran(format!("ready after {} ms", after.as_millis())))
    }
    fn operations(&mut self, conn: &mut Conn) -> Result<Done, Stop> {
        let caps = self.caps();
        let s = 0;
        let mut said = Vec::new();
        let mut known: BTreeMap<Bytes, Option<Bytes>> = BTreeMap::new();
        let mut version = None;
        if self.txn_ok() {
            let (mut served, mut refused) = (0, 0);
            let mut view = known.clone();
            let mut open = false;
            let data = OpKind::ALL.into_iter().filter(|k| k.is_data() && caps.ops.contains(k));
            for kind in data {
                if !open {
                    if !self.begin(conn, s, true)? {
                        break;
                    }
                    open = true;
                    view = known.clone();
                }
                let op = self.sample(kind, &view, version, true);
                let ex = self.call(conn, s, op.clone())?;
                match ex.ok() {
                    Some(answer) => {
                        served += 1;
                        learn(&mut view, &op, answer, &mut version);
                    }
                    None => {
                        refused += 1;
                        self.abort(conn, s)?;
                        open = false;
                    }
                }
            }
            if open && caps.ops.contains(&OpKind::Savepoint) {
                let mut ok = self.call(conn, s, Op::Savepoint)?.ok().is_some();
                if ok && caps.ops.contains(&OpKind::Put) {
                    let put = Op::Put { key: self.key("op/c"), value: Bytes::from("sp") };
                    ok = self.call(conn, s, put)?.ok().is_some();
                }
                for k in [OpKind::RollbackTo, OpKind::Release] {
                    if ok && caps.ops.contains(&k) {
                        ok = self
                            .call(conn, s, self.sample(k, &view, version, true))?
                            .ok()
                            .is_some();
                    }
                }
                if !ok {
                    self.abort(conn, s)?;
                    open = false;
                }
            }
            if open {
                if caps.ops.contains(&OpKind::Publish) {
                    let ex = self.call(conn, s, Op::Publish)?;
                    if let Some(Answer::Ticket { ticket }) = ex.ok() {
                        known.clone_from(&view);
                        if caps.ops.contains(&OpKind::AwaitAck) {
                            self.call(conn, s, Op::AwaitAck { ticket: *ticket })?;
                        }
                    } else {
                        self.abort(conn, s)?;
                    }
                } else if caps.ops.contains(&OpKind::Commit) {
                    let ex = self.call(conn, s, Op::Commit)?;
                    if let Some(Answer::Committed { commit_version }) = ex.ok() {
                        known.clone_from(&view);
                        version = commit_version.or(version);
                    }
                } else {
                    self.abort(conn, s)?;
                }
            }
            if self.begin(conn, s, false)? {
                if caps.ops.contains(&OpKind::Get) {
                    self.call(conn, s, Op::Get { key: self.key("op/a") })?;
                }
                self.abort(conn, s)?;
            }
            if caps.ops.contains(&OpKind::Abort) {
                if self.begin(conn, s, true)? {
                    self.call(conn, s, Op::Abort)?;
                }
                self.call(conn, s, Op::Abort)?;
            }
            said.push(format!("{served} served and {refused} refused in a transaction"));
        }
        let auto: Vec<OpKind> = OpKind::ALL
            .into_iter()
            .filter(|k| k.is_data() && caps.autocommit.contains(k))
            .collect();
        let readable = caps.autocommit.contains(&OpKind::Get);
        for &kind in &auto {
            let op = self.sample(kind, &known, version, false);
            let key = single_key(&op);
            let before = match (&key, kind.writes() && readable) {
                (Some(k), true) => self.read(conn, s, k)?,
                _ => None,
            };
            let ex = self.call(conn, s, op.clone())?;
            match &ex.outcome {
                Outcome::Ok { answer } => learn(&mut known, &op, answer, &mut version),
                Outcome::Err(r) => {
                    if let (Some(k), Some(b)) = (&key, before) {
                        self.unchanged(conn, s, k, b.0.as_ref(), r, &ex)?;
                    }
                }
            }
        }
        if !auto.is_empty() {
            said.push(format!("{} autocommit", auto.len()));
        }
        let mut mismatches = 0;
        if caps.autocommit.contains(&OpKind::Insert) {
            let key = self.key("op/ins");
            let insert = Op::Insert { key: key.clone(), value: Bytes::from("again") };
            mismatches += usize::from(self.mismatch(conn, s, &key, insert)?);
        }
        if caps.autocommit.contains(&OpKind::Cas) {
            let key = self.key("op/a");
            let cas = Op::Cas {
                key: key.clone(),
                expected: Some(Bytes::from("tahqiq-check-not-the-value")),
                value: Some(Bytes::from("x")),
            };
            mismatches += usize::from(self.mismatch(conn, s, &key, cas)?);
        }
        if mismatches > 0 {
            said.push(format!("{mismatches} conditional writes refused Mismatch"));
        }
        if said.is_empty() {
            return Ok(Done::Skipped("the driver declares no data operation".into()));
        }
        Ok(Done::Ran(said.join(", ")))
    }
    fn mismatch(&mut self, conn: &mut Conn, s: u32, key: &Bytes, op: Op) -> Result<bool, Stop> {
        let before = self.read(conn, s, key)?;
        let kind = op.kind();
        let ex = self.call(conn, s, op)?;
        match &ex.outcome {
            Outcome::Ok { .. } => {
                self.mon.warn(format!(
                    "a {kind} whose condition does not hold (the key holds {:?}) was served",
                    before.map(|b| b.0)
                ));
                Ok(false)
            }
            Outcome::Err(r) => {
                if let Some(b) = before {
                    self.unchanged(conn, s, key, b.0.as_ref(), r, &ex)?;
                }
                Ok(r.name == names::MISMATCH)
            }
        }
    }
    fn unchanged(
        &mut self,
        conn: &mut Conn,
        s: u32,
        key: &Bytes,
        before: Option<&Bytes>,
        r: &Refusal,
        ex: &Exchange,
    ) -> Result<(), Stop> {
        if r.certainty != Certainty::Definite {
            return Ok(());
        }
        if let Some((after, frame)) = self.read(conn, s, key)?
            && after.as_ref() != before
        {
            self.mon.violation(
                "certainty",
                format!(
                    "a write of {key:?} was refused {} definite, yet the key went from {before:?} \
                     to {after:?}",
                    r.name
                ),
                vec![ex.call, ex.reply, frame],
            );
        }
        Ok(())
    }
    fn undeclared(&mut self, conn: &mut Conn) -> Result<Done, Stop> {
        let caps = self.caps();
        let none = BTreeMap::new();
        let mut sent = Vec::new();
        let all = OpKind::ALL;
        if let Some(kind) = all
            .into_iter()
            .find(|k| k.is_data() && !caps.ops.contains(k) && !caps.autocommit.contains(k))
        {
            let op = self.sample(kind, &none, Some(1), false);
            self.call(conn, 0, op.clone())?;
            sent.push(format!("{kind} outside a transaction"));
            if self.txn_ok() && self.begin(conn, 0, true)? {
                self.call(conn, 0, op)?;
                self.abort(conn, 0)?;
                sent.push(format!("{kind} inside one"));
            }
        }
        if let Some(kind) = all.into_iter().find(|k| !k.is_data() && !caps.ops.contains(k)) {
            self.call(conn, 0, self.sample(kind, &none, Some(1), false))?;
            sent.push(kind.to_string());
        }
        if let Some(kind) = all
            .into_iter()
            .find(|k| k.is_data() && caps.ops.contains(k) && !caps.autocommit.contains(k))
        {
            self.call(conn, 0, self.sample(kind, &none, Some(1), false))?;
            sent.push(format!("{kind} outside a transaction (declared inside only)"));
        }
        if self.txn_ok()
            && let Some(kind) = all
                .into_iter()
                .find(|k| k.is_data() && caps.autocommit.contains(k) && !caps.ops.contains(k))
            && self.begin(conn, 0, true)?
        {
            self.call(conn, 0, self.sample(kind, &none, Some(1), true))?;
            self.abort(conn, 0)?;
            sent.push(format!("{kind} inside a transaction (declared outside only)"));
        }
        if caps.ops.contains(&OpKind::Begin) {
            let begin = Op::Begin { write: true, mode: UNDECLARED_MODE.into() };
            self.call(conn, 0, begin)?;
            sent.push("begin in an undeclared mode".into());
        }
        if self.mon.txn(0) != Txn::Out {
            self.abort(conn, 0)?;
        }
        if sent.is_empty() {
            return Ok(Done::Skipped("the driver declares every operation".into()));
        }
        Ok(Done::Ran(format!("sent {}", sent.join(", "))))
    }
    fn controls(&mut self, conn: &mut Conn) -> Result<Done, Stop> {
        let caps = self.caps();
        let mut sent = Vec::new();
        if caps.serves_control(ControlKind::Status) {
            self.control(conn, Control::Status)?;
            sent.push("status".to_string());
        }
        if caps.serves_control(ControlKind::Maintain) {
            for name in self.hello.maintenance.clone() {
                sent.push(format!("maintain {name:?}"));
                self.control(conn, Control::Maintain { name })?;
            }
        }
        self.control(conn, Control::Maintain { name: UNDECLARED_ACTION.into() })?;
        sent.push("an undeclared maintenance action".into());
        let undeclared = [
            ControlKind::Verify,
            ControlKind::Status,
            ControlKind::Maintain,
            ControlKind::Setup,
            ControlKind::Join,
            ControlKind::Leave,
            ControlKind::Endpoints,
        ]
        .into_iter()
        .find(|k| !caps.serves_control(*k));
        if let Some(kind) = undeclared {
            let action = match kind {
                ControlKind::Verify => Control::Verify { page: PAGE, after: None },
                ControlKind::Status => Control::Status,
                ControlKind::Maintain => Control::Maintain { name: UNDECLARED_ACTION.into() },
                ControlKind::Setup | ControlKind::Open | ControlKind::Shutdown => Control::Setup,
                ControlKind::Join => Control::Join { node: NodeId(0) },
                ControlKind::Leave => Control::Leave { node: NodeId(0) },
                ControlKind::Endpoints => Control::Endpoints { endpoints: Vec::new() },
            };
            self.control(conn, action)?;
            sent.push(format!("the undeclared control {}", format!("{kind:?}").to_lowercase()));
        }
        Ok(Done::Ran(format!("sent {}", sent.join(", "))))
    }
    fn paging(&mut self, conn: &mut Conn) -> Result<Done, Stop> {
        let caps = self.caps();
        let scan_txn = self.txn_ok() && caps.ops.contains(&OpKind::Scan);
        let scan_auto = caps.autocommit.contains(&OpKind::Scan);
        let verify = caps.serves_control(ControlKind::Verify);
        if !(scan_txn || scan_auto || verify) {
            return Ok(Done::Skipped("the driver serves neither scan nor verify".into()));
        }
        let (lo, hi) = self.range("page");
        let mut state: BTreeMap<Bytes, Bytes> = (0..ROWS)
            .map(|i| (self.key(&format!("page/{i:02}")), Bytes::from(format!("v{i:02}").as_str())))
            .collect();
        let rows: Vec<Row> = state.clone().into_iter().collect();
        if !self.write(conn, 0, &rows)? {
            return Ok(Done::Skipped("the rows to page through could not be written".into()));
        }
        let mut said = Vec::new();
        if scan_txn {
            said.push(self.snapshot_scan(conn, &lo, &hi, &mut state)?);
        } else if scan_auto {
            let s = self.scan_all(conn, 0, Scan::new(&lo, &hi, false, None))?;
            let expected: Vec<Row> = state.clone().into_iter().collect();
            self.compare("an autocommit scan", &s, &expected);
            said.push(format!("{} rows in {} pages outside a transaction", s.rows.len(), s.pages));
        }
        if scan_txn || scan_auto {
            let in_txn = !scan_auto;
            if !in_txn || self.begin(conn, 1, false)? {
                let s = self.scan_all(conn, 1, Scan::new(&lo, &hi, true, Some(LIMIT)))?;
                if in_txn {
                    self.abort(conn, 1)?;
                }
                let expected: Vec<Row> = state
                    .iter()
                    .rev()
                    .take(LIMIT as usize)
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                self.compare("a reverse scan with a limit", &s, &expected);
                said.push(format!("a reverse scan limited to {LIMIT} rows in {} pages", s.pages));
            }
        }
        if verify {
            said.push(self.verify_all(conn, &lo, &hi, &state)?);
        }
        Ok(Done::Ran(said.join("; ")))
    }
    fn snapshot_scan(
        &mut self,
        conn: &mut Conn,
        lo: &Bytes,
        hi: &Bytes,
        state: &mut BTreeMap<Bytes, Bytes>,
    ) -> Result<String, Stop> {
        let snapshot: Vec<Row> = state.clone().into_iter().collect();
        let first = self.mon.next_frame();
        if !self.begin(conn, 1, false)? && !self.begin(conn, 1, true)? {
            return Ok("no transaction could begin for a paged scan".into());
        }
        let mut scan = Scan::new(lo, hi, false, None);
        self.scan_page(conn, 1, &mut scan)?;
        let writes: Vec<Row> =
            [("page/02", "changed"), ("page/17", "changed"), ("page/115", "new")]
                .into_iter()
                .map(|(k, v)| (self.key(k), Bytes::from(v)))
                .collect();
        let wrote = !scan.done && self.write_between(conn, 2, &writes)?;
        if wrote {
            state.extend(writes);
        }
        let first_page = scan.rows.len();
        while !scan.done {
            self.scan_page(conn, 1, &mut scan)?;
        }
        self.abort(conn, 1)?;
        if scan.refused.is_some() || !wrote {
            self.compare("a scan inside a transaction", &scan, &snapshot);
            return Ok(format!(
                "{} rows in {} pages inside a transaction",
                scan.rows.len(),
                scan.pages
            ));
        }
        if scan.rows == snapshot {
            return Ok(format!(
                "{} rows in {} pages inside a transaction, another session writing between \
                 them, read one snapshot",
                scan.rows.len(),
                scan.pages
            ));
        }
        if scan.rows.get(..first_page) != snapshot.get(..first_page)
            || (scan.complete && snapshot.starts_with(&scan.rows))
        {
            self.compare("a scan inside a transaction", &scan, &snapshot);
        } else {
            let frames = (first..self.mon.next_frame()).collect();
            self.mon.violation(
                "page-snapshot",
                format!(
                    "the pages of one scan inside a transaction read {}, while the snapshot its \
                     first page read holds {}: the later pages saw another session's writes",
                    first_difference(&scan.rows, &snapshot).0,
                    first_difference(&scan.rows, &snapshot).1
                ),
                frames,
            );
        }
        Ok(format!("{} rows in {} pages inside a transaction", scan.rows.len(), scan.pages))
    }
    fn write_between(&mut self, conn: &mut Conn, session: u32, rows: &[Row]) -> Result<bool, Stop> {
        let caps = self.caps();
        if !caps.autocommit.contains(&OpKind::Put) {
            return self.write(conn, session, rows);
        }
        for (k, v) in rows {
            let id = self.send_call(conn, session, Op::Put { key: k.clone(), value: v.clone() })?;
            match self.await_reply(conn, id, self.opts.timeouts.call) {
                Ok(ex) if ex.ok().is_some() => {}
                Ok(_) => return Ok(false),
                Err(Stop::Timeout(_)) if self.hello.can_abandon => {
                    self.send(conn, &Down::Abandon { session: SessionId(session) })?;
                    self.mon.warn(
                        "a write from another session waited behind a scanning transaction, \
                         so the scan's snapshot was not exercised"
                            .into(),
                    );
                    return Ok(false);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }
    fn scan_page(&mut self, conn: &mut Conn, session: u32, scan: &mut Scan) -> Result<(), Stop> {
        let ex = self.call(conn, session, scan.op())?;
        scan.pages += 1;
        scan.frames.extend([ex.call, ex.reply]);
        match ex.outcome {
            Outcome::Ok { answer: Answer::Page { rows, next } } => {
                let progress = !rows.is_empty();
                scan.rows.extend(rows);
                let reached = scan.limit.is_some_and(|l| scan.rows.len() >= l as usize);
                match next {
                    None => {
                        scan.complete = true;
                        scan.done = true;
                    }
                    Some(_) if !progress || reached => scan.done = true,
                    Some(n) => scan.after = Some(n),
                }
                if scan.pages >= MAX_PAGES {
                    self.mon.warn(format!("a scan was given up after {MAX_PAGES} pages"));
                    scan.done = true;
                }
            }
            Outcome::Ok { .. } => scan.done = true,
            Outcome::Err(r) => {
                scan.refused = Some(r);
                scan.done = true;
            }
        }
        Ok(())
    }
    fn scan_all(&mut self, conn: &mut Conn, session: u32, mut scan: Scan) -> Result<Scan, Stop> {
        while !scan.done {
            self.scan_page(conn, session, &mut scan)?;
        }
        Ok(scan)
    }
    fn compare(&mut self, what: &str, scan: &Scan, expected: &[Row]) {
        if let Some(r) = &scan.refused {
            self.mon.warn(format!("{what} was refused {} ({})", r.name, r.detail));
            return;
        }
        if scan.rows == expected {
            return;
        }
        if scan.complete && scan.rows.len() < expected.len() && expected.starts_with(&scan.rows) {
            let tail = scan.frames.len().saturating_sub(2);
            self.mon.violation(
                "next",
                format!(
                    "{what} ended (next: null) after {} of the {} rows in its range",
                    scan.rows.len(),
                    expected.len()
                ),
                scan.frames[tail..].to_vec(),
            );
            return;
        }
        let (got, want) = first_difference(&scan.rows, expected);
        self.mon.warn(format!("{what} read {got} where the checker wrote {want}"));
    }
    fn verify_all(
        &mut self,
        conn: &mut Conn,
        lo: &Bytes,
        hi: &Bytes,
        state: &BTreeMap<Bytes, Bytes>,
    ) -> Result<String, Stop> {
        let mut after: Option<Bytes> = None;
        let mut total = 0;
        let mut pages = 0;
        let mut mine = Scan::new(lo, hi, false, None);
        loop {
            let ex = self.control(conn, Control::Verify { page: PAGE, after: after.clone() })?;
            pages += 1;
            mine.frames.extend([ex.call, ex.reply]);
            match ex.outcome {
                Outcome::Ok { answer: Answer::Page { rows, next } } => {
                    total += rows.len();
                    let progress = !rows.is_empty();
                    mine.rows.extend(rows.into_iter().filter(|(k, _)| k >= lo && k < hi));
                    match next {
                        None => {
                            mine.complete = true;
                            break;
                        }
                        Some(_) if !progress || pages >= MAX_PAGES => break,
                        Some(n) => after = Some(n),
                    }
                }
                Outcome::Ok { .. } => break,
                Outcome::Err(r) => {
                    mine.refused = Some(r);
                    break;
                }
            }
        }
        let expected: Vec<Row> = state.clone().into_iter().collect();
        self.compare("verify", &mine, &expected);
        Ok(format!("verify read {total} rows in {pages} pages"))
    }
    fn abandon(&mut self, conn: &mut Conn) -> Result<Done, Stop> {
        if !self.hello.can_abandon {
            return Ok(Done::Skipped(
                "can_abandon is false: the harness kills and relaunches such a driver instead"
                    .into(),
            ));
        }
        let caps = self.caps();
        let (a, b, probe) = (1, 2, 0);
        let kx = self.key("abandon/x");
        let put = |v: &str| Op::Put { key: kx.clone(), value: Bytes::from(v) };
        let txn = self.txn_ok();
        let writes = txn && caps.ops.contains(&OpKind::Put);
        let window = self.opts.timeouts.blocked;
        let mut a_open = false;
        let how;
        let target;
        if txn {
            a_open = self.begin(conn, a, true)?;
            if a_open && writes {
                self.call(conn, a, put("a"))?;
            }
            let mode = self.mode().unwrap_or_default();
            let id = self.send_call(conn, b, Op::Begin { write: true, mode })?;
            match self.await_reply(conn, id, window) {
                Err(Stop::Timeout(_)) => {
                    target = id;
                    how = "a begin blocked behind another session's writing transaction";
                }
                Err(e) => return Err(e),
                Ok(ex) => {
                    let b_open = ex.ok().is_some();
                    let mut blocked = None;
                    if b_open && writes {
                        let id = self.send_call(conn, b, put("b"))?;
                        match self.await_reply(conn, id, window) {
                            Err(Stop::Timeout(_)) => blocked = Some(id),
                            Err(e) => return Err(e),
                            Ok(_) => {}
                        }
                    }
                    if let Some(id) = blocked {
                        target = id;
                        how = "a put blocked behind another session's write of the same key";
                    } else {
                        let op = if b_open && caps.ops.contains(&OpKind::Get) {
                            Op::Get { key: kx.clone() }
                        } else {
                            self.probe_op(&kx)
                        };
                        target = self.send_call(conn, b, op)?;
                        how = "a call abandoned as soon as it was sent, its transaction holding a write";
                    }
                }
            }
        } else {
            target = self.send_call(conn, b, self.probe_op(&kx))?;
            how = "an autocommit call abandoned as soon as it was sent";
        }
        self.send(conn, &Down::Abandon { session: SessionId(b) })?;
        let abandon_frame = self.mon.next_frame() - 1;
        self.call(conn, probe, self.probe_op(&kx))?;
        if a_open {
            self.abort(conn, a)?;
        }
        if txn && caps.ops.contains(&OpKind::Commit) {
            self.call(conn, b, Op::Commit)?;
        } else {
            self.call(conn, b, self.probe_op(&kx))?;
        }
        if writes {
            if let Some((Some(v), frame)) = self.read(conn, probe, &kx)? {
                self.mon.violation(
                    "abandon-drops-transaction",
                    format!(
                        "after the abandon, and the other writer's abort, {kx:?} reads {v:?}: a \
                         write of the abandoned session's transaction was committed"
                    ),
                    vec![abandon_frame, frame],
                );
            }
            let mode = self.mode().unwrap_or_default();
            let id = self.send_call(conn, probe, Op::Begin { write: true, mode })?;
            let begin_frame = self.mon.next_frame() - 1;
            match self.await_reply(conn, id, self.opts.timeouts.call) {
                Ok(ex) => {
                    if ex.ok().is_some() {
                        self.abort(conn, probe)?;
                    }
                }
                Err(Stop::Timeout(t)) => {
                    self.mon.violation(
                        "abandon-drops-transaction",
                        format!(
                            "a writing transaction on another session waited {} after the \
                             abandon and the release of the call it blocked on: the abandoned \
                             session's transaction still holds its locks",
                            secs(self.opts.timeouts.call)
                        ),
                        vec![abandon_frame, begin_frame],
                    );
                    return Err(Stop::Timeout(t));
                }
                Err(e) => return Err(e),
            }
        }
        let late = if self.mon.late_allowed() > 0 {
            "; its reply had been written before the abandon was read"
        } else {
            ""
        };
        Ok(Done::Ran(format!("{how} (id {target}); the session then served afresh{late}")))
    }
    fn probe_op(&self, key: &Bytes) -> Op {
        let caps = &self.hello.capabilities;
        if !caps.autocommit.contains(&OpKind::Get) && caps.ops.contains(&OpKind::Abort) {
            Op::Abort
        } else {
            Op::Get { key: key.clone() }
        }
    }
    fn shutdown(&mut self, conn: &mut Conn) -> Result<Done, Stop> {
        let ex = self.control(conn, Control::Shutdown)?;
        if let Outcome::Err(r) = &ex.outcome {
            return Ok(Done::Ran(format!("shutdown was refused {} ({})", r.name, r.detail)));
        }
        let exit = self.expect_exit(conn, "answering shutdown", Some("end"), true, vec![ex.reply]);
        Ok(Done::Ran(match exit {
            Some(e) => format!("answered {}, then {e}", describe(&ex.outcome)),
            None => {
                format!("answered {}, and did not exit", describe(&ex.outcome))
            }
        }))
    }
    fn kill(&mut self) -> Result<Done, Stop> {
        let init = self.init(CURRENT, BTreeMap::new(), self.data_dir.clone());
        let mut conn = self.launch("after-shutdown", init)?;
        let r = self.kill_inner(&mut conn);
        self.finish(conn);
        r
    }
    fn kill_inner(&mut self, conn: &mut Conn) -> Result<Done, Stop> {
        self.hello = self.greet(conn)?;
        let ready = self.open_store(conn)?;
        let caps = self.caps();
        let auto = caps.autocommit.contains(&OpKind::Put);
        let txn =
            self.txn_ok() && caps.ops.contains(&OpKind::Put) && caps.ops.contains(&OpKind::Commit);
        let acked = (self.key("kill/acked"), Bytes::from("1"));
        self.acked = (auto || txn) && self.write(conn, 0, &[acked])?;
        let mid = Op::Put { key: self.key("kill/mid"), value: Bytes::from("1") };
        let what = if auto {
            self.send_call(conn, 0, mid)?;
            "a put"
        } else if txn && self.begin(conn, 0, true)? {
            self.call(conn, 0, mid)?;
            self.send_call(conn, 0, Op::Commit)?;
            "a commit"
        } else {
            self.send_call(conn, 0, self.probe_op(&self.key("kill/mid")))?;
            "a call"
        };
        self.mon.killed();
        let exit = conn.link.kill().map_err(|e| Stop::Io(format!("the kill failed: {e}")))?;
        Ok(Done::Ran(format!(
            "reopened after the shutdown (ready after {} ms), then killed with {what} \
             outstanding: {exit}",
            ready.as_millis()
        )))
    }
    fn relaunch(&mut self) -> Result<Done, Stop> {
        let init = self.init(CURRENT, BTreeMap::new(), self.data_dir.clone());
        let mut conn = self.launch("after-kill", init)?;
        let r = self.relaunch_inner(&mut conn);
        self.finish(conn);
        r
    }
    fn relaunch_inner(&mut self, conn: &mut Conn) -> Result<Done, Stop> {
        self.hello = self.greet(conn)?;
        let kill = self.hello.contract.survival(FaultClass::Kill, Scope::One);
        let ready = match self.open_store(conn) {
            Ok(r) => r,
            Err(Stop::Refused(name)) => {
                if !kill.is_some_and(|k| k.may_refuse_open) {
                    self.mon.warn(format!(
                        "the store refused to open after a kill ({name}), which its contract \
                         does not allow"
                    ));
                }
                return Ok(Done::Ran(format!("refused to open after the kill: {name}")));
            }
            Err(e) => return Err(e),
        };
        let mut said = vec![format!("ready after {} ms", ready.as_millis())];
        if self.acked
            && let Some((v, _)) = self.read(conn, 0, &self.key("kill/acked"))?
        {
            if v.as_deref() == Some(b"1".as_slice()) {
                said.push("the write acknowledged before the kill reads back".into());
            } else if kill.is_some_and(|k| k.level == Survival::Synced) {
                self.mon.warn(format!(
                    "the write acknowledged before the kill reads back {v:?}, though the \
                     contract says every acknowledged write survives a kill"
                ));
            }
        }
        conn.link.close_stdin();
        if let Some(e) = self.expect_exit(conn, "its stdin ended", Some("end"), false, Vec::new()) {
            said.push(format!("exits when its stdin ends ({e})"));
        }
        Ok(Done::Ran(said.join("; ")))
    }
}
fn stop_on(r: Received) -> Result<(), Stop> {
    match r {
        Received::Restart { reason } => Err(Stop::Restart(reason)),
        Received::Failed { msg } => Err(Stop::Failed(msg)),
        Received::Refused { name } => Err(Stop::Refused(name)),
        Received::Fatal => Err(Stop::Violation),
        _ => Ok(()),
    }
}
fn learn(
    view: &mut BTreeMap<Bytes, Option<Bytes>>,
    op: &Op,
    answer: &Answer,
    version: &mut Option<u64>,
) {
    match (op, answer) {
        (Op::Get { key }, Answer::Value { value }) => {
            view.insert(key.clone(), value.clone());
        }
        (Op::Put { key, value } | Op::Insert { key, value }, _) => {
            view.insert(key.clone(), Some(value.clone()));
        }
        (Op::Cas { key, value, .. }, _) => {
            view.insert(key.clone(), value.clone());
        }
        (Op::Delete { key }, _) => {
            view.insert(key.clone(), None);
        }
        (Op::Timestamp, Answer::Timestamp { value }) => *version = Some(*value),
        _ => {}
    }
    if let Answer::Committed { commit_version: Some(v) } = answer {
        *version = Some(*v);
    }
}
fn single_key(op: &Op) -> Option<Bytes> {
    match op {
        Op::Put { key, .. } | Op::Insert { key, .. } | Op::Cas { key, .. } | Op::Delete { key } => {
            Some(key.clone())
        }
        _ => None,
    }
}
fn first_difference(got: &[Row], want: &[Row]) -> (String, String) {
    let row = |r: Option<&Row>| {
        r.map_or_else(|| "nothing".to_string(), |(k, v)| format!("{k:?} = {v:?}"))
    };
    let i = got.iter().zip(want).position(|(g, w)| g != w).unwrap_or(got.len().min(want.len()));
    (
        format!("{} rows, row {i} being {}", got.len(), row(got.get(i))),
        format!("{} rows, row {i} being {}", want.len(), row(want.get(i))),
    )
}
fn short(msg: &str) -> String {
    const MAX: usize = 80;
    match msg.char_indices().nth(MAX) {
        Some((i, _)) => format!("{}…", &msg[..i]),
        None => msg.to_string(),
    }
}
fn secs(d: Duration) -> String {
    format!("{:.1}s", d.as_secs_f64())
}
