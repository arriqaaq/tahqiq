use crate::lifecycle::{End, Ending, Event, EventKind, KillReason, LaunchError, Stage};
use crate::spec::ServerSpec;
use crate::storage::Storage;
use crate::template::{Context, Template};
use proc::{Child, Exit, Killer, Launcher, Spec, Status};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use types::{Endpoint, Incarnation, NodeId};
#[derive(Debug)]
pub(crate) struct ServerSlot {
    pub(crate) node: NodeId,
    pub(crate) storage: Arc<dyn Storage>,
    dir: PathBuf,
    namespaces: Vec<proc::Namespace>,
    launches: u32,
    pub(crate) current: Option<Server>,
    pub(crate) env: Vec<(String, String)>,
}
#[derive(Debug, Clone)]
pub struct Server {
    sh: Arc<Shared>,
}
#[derive(Debug)]
struct Shared {
    node: NodeId,
    incarnation: Incarnation,
    pid: u32,
    child: Child,
    launched: Instant,
    kill_reason: Mutex<Option<KillReason>>,
    stopping: AtomicBool,
    ready: AtomicBool,
    refusals: BTreeMap<i32, String>,
    storage: Arc<dyn Storage>,
    events: mpsc::UnboundedSender<Event>,
    ended: watch::Sender<Option<End>>,
}
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum StopError {
    #[error("cannot signal node {node}: {why}")]
    Signal { node: NodeId, why: String },
    #[error("node {node}'s server (pid {pid}) not verified gone: {why}")]
    NotVerified { node: NodeId, pid: u32, why: String },
}
impl ServerSlot {
    pub(crate) fn new(
        node: NodeId,
        storage: Arc<dyn Storage>,
        dir: PathBuf,
        namespaces: Vec<proc::Namespace>,
    ) -> ServerSlot {
        ServerSlot { node, storage, dir, namespaces, launches: 0, current: None, env: Vec::new() }
    }
    pub(crate) fn continue_at(&mut self, next: Incarnation) {
        self.launches = next.0;
    }
    pub(crate) fn incarnation_dir(&self, incarnation: Incarnation) -> PathBuf {
        self.dir.join("incarnations").join(incarnation.0.to_string())
    }
    pub(crate) fn launch(
        &mut self,
        launcher: &Launcher,
        plan: &crate::node::LaunchPlan,
        spec: &ServerSpec,
        members: &BTreeMap<NodeId, std::net::Ipv4Addr>,
        endpoint: &Template,
        events: &mpsc::UnboundedSender<Event>,
    ) -> Result<Server, LaunchError> {
        let node = self.node;
        let spawn = |what: &str, e: &dyn std::fmt::Display| {
            LaunchError::Spawn(format!("node {node}: {what}: {e}"))
        };
        if let Some(s) = &self.current
            && s.ended().is_none()
        {
            return Err(LaunchError::Running { who: Endpoint::Node(node), pid: s.pid() });
        }
        self.storage.ended();
        let data = self.storage.data_dir().map_err(|e| spawn("data directory", &e))?;
        let incarnation = Incarnation(self.launches);
        let dir = self.incarnation_dir(incarnation);
        std::fs::create_dir_all(&dir).map_err(|e| spawn("incarnation directory", &e))?;
        self.storage.snapshot(&dir.join("image")).map_err(|e| spawn("image of the files", &e))?;
        let seed = plan.server_seed(node, incarnation);
        let ctx = Context {
            node,
            data: &data,
            members,
            endpoint,
            engine: &plan.engine,
            buggify: &plan.needs.buggify,
            seed,
        };
        let args = spec
            .args
            .iter()
            .map(|t| t.render(&ctx))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| spawn("arguments", &e))?;
        let mut proc_spec = Spec::new(format!("node-{node}"), &spec.command)
            .args(args)
            .no_pipes()
            .stderr(dir.join("log"));
        for (k, t) in &spec.env {
            proc_spec = proc_spec.env(k, t.render(&ctx).map_err(|e| spawn("environment", &e))?);
        }
        for (k, v) in &self.env {
            proc_spec = proc_spec.env(k, v);
        }
        proc_spec = proc_spec.env(assert::sink::ENV, dir.join(crate::node::PROPERTIES));
        for ns in &self.namespaces {
            proc_spec = proc_spec.enter(ns.clone());
        }
        let proc_spec = self.storage.prepare(proc_spec);
        self.storage.launching();
        let child = match launcher.launch(proc_spec) {
            Ok(c) => c,
            Err(e) => {
                self.storage.ended();
                return Err(spawn("launch", &e));
            }
        };
        self.storage.launched(child.kill_switch());
        self.launches += 1;
        let (ended, _) = watch::channel(None);
        let sh = Arc::new(Shared {
            node,
            incarnation,
            pid: child.pid(),
            child,
            launched: Instant::now(),
            kill_reason: Mutex::new(None),
            stopping: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            refusals: spec.refusals.clone(),
            storage: Arc::clone(&self.storage),
            events: events.clone(),
            ended,
        });
        sh.event(EventKind::Launched { pid: sh.pid });
        tokio::spawn(Arc::clone(&sh).watch());
        let server = Server { sh };
        self.current = Some(server.clone());
        Ok(server)
    }
}
impl Shared {
    fn event(&self, kind: EventKind) {
        let _ = self.events.send(Event {
            who: Endpoint::Node(self.node),
            incarnation: self.incarnation,
            kind,
        });
    }
    fn reason(&self) -> Option<KillReason> {
        *self.kill_reason.lock().unwrap_or_else(PoisonError::into_inner)
    }
    async fn watch(self: Arc<Shared>) {
        let exit = crate::exit::exit_of(&self.child).await;
        let sh = Arc::clone(&self);
        let verified = tokio::task::spawn_blocking(move || sh.child.kill())
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r.map(|_| ()).map_err(|e| e.to_string()));
        let ending = self.ending(&exit);
        self.storage.ended();
        let end = End { ending, exit, verified };
        self.event(EventKind::Ended(end.clone()));
        self.ended.send_replace(Some(end));
    }
    fn ending(&self, exit: &Exit) -> Ending {
        match exit.killed_by {
            Some(Killer::Disk) => Ending::Killed { by: Killer::Disk, reason: None },
            Some(Killer::Harness) => match self.reason() {
                Some(KillReason::Hung(stage)) => {
                    Ending::Hung { stage, waited: self.launched.elapsed() }
                }
                reason => Ending::Killed { by: Killer::Harness, reason },
            },
            None => {
                let asked = self.stopping.load(Ordering::SeqCst);
                if asked && matches!(exit.status, Status::Code(0) | Status::Signal(15)) {
                    return Ending::Shutdown;
                }
                if !self.ready.load(Ordering::SeqCst)
                    && let Status::Code(c) = exit.status
                    && let Some(name) = self.refusals.get(&c)
                {
                    return Ending::Refused {
                        name: name.clone(),
                        detail: format!("exit status {c} before it was ready"),
                        declared: true,
                    };
                }
                Ending::Crashed { after_restart: None }
            }
        }
    }
}
impl Server {
    #[must_use]
    pub fn node(&self) -> NodeId {
        self.sh.node
    }
    #[must_use]
    pub fn incarnation(&self) -> Incarnation {
        self.sh.incarnation
    }
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.sh.pid
    }
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.sh.ready.load(Ordering::SeqCst)
    }
    #[must_use]
    pub fn ended(&self) -> Option<End> {
        self.sh.ended.borrow().clone()
    }
    pub async fn wait(&self) -> End {
        let mut rx = self.sh.ended.subscribe();
        match rx.wait_for(Option::is_some).await {
            Ok(end) => end.clone().unwrap_or_else(|| unreachable!("waited for an end")),
            Err(_) => unreachable!("the end's sender outlives every handle"),
        }
    }
    pub(crate) fn ready(&self) {
        if !self.sh.ready.swap(true, Ordering::SeqCst) {
            self.sh.event(EventKind::Ready { after: self.sh.launched.elapsed() });
        }
    }
    pub(crate) fn age(&self) -> Duration {
        self.sh.launched.elapsed()
    }
    pub async fn kill(&self, reason: KillReason) -> Result<End, StopError> {
        if let Some(end) = self.ended() {
            return Ok(end);
        }
        self.sh.kill_reason.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert(reason);
        self.sh.storage.killing();
        let sh = Arc::clone(&self.sh);
        let sent = tokio::task::spawn_blocking(move || sh.child.kill().map(|_| ()))
            .await
            .map_err(|e| StopError::Signal { node: self.node(), why: e.to_string() })?;
        let end = self.wait().await;
        match (&end.verified, sent) {
            (Ok(()), Ok(())) => Ok(end),
            (Err(why), _) => {
                Err(StopError::NotVerified { node: self.node(), pid: self.pid(), why: why.clone() })
            }
            (_, Err(e)) => Err(StopError::NotVerified {
                node: self.node(),
                pid: self.pid(),
                why: e.to_string(),
            }),
        }
    }
    pub async fn stop(&self, grace: Duration) -> Result<End, StopError> {
        if let Some(end) = self.ended() {
            return Ok(end);
        }
        self.sh.stopping.store(true, Ordering::SeqCst);
        match self.sh.child.terminate() {
            Ok(()) | Err(proc::Error::Exited { .. }) => {}
            Err(e) => {
                return Err(StopError::Signal { node: self.node(), why: e.to_string() });
            }
        }
        match tokio::time::timeout(grace, self.wait()).await {
            Ok(end) => Ok(end),
            Err(_) => self.kill(KillReason::Lingered).await,
        }
    }
    pub fn pause(&self) -> Result<(), proc::Error> {
        self.sh.child.pause()
    }
    pub fn resume(&self) -> Result<(), proc::Error> {
        self.sh.child.resume()
    }
    #[must_use]
    pub fn kill_switch(&self) -> proc::KillSwitch {
        self.sh.child.kill_switch()
    }
    pub(crate) async fn hung(&self) -> Result<End, StopError> {
        self.kill(KillReason::Hung(Stage::Open)).await
    }
}
