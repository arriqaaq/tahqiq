mod server;
use self::server::ServerSlot;
pub use self::server::{Server, StopError};
use crate::lifecycle::{CallError, End, LaunchError};
use crate::membership::{Membership, MembershipError, serving};
use crate::node::LaunchPlan;
use crate::pool::ClientPool;
use crate::seat::{ClientSeat, Endpoints, Seat};
use crate::spec::{ClusterSpec, Ready, TargetSpec};
use crate::storage::Storage;
use net::Lab;
use proc::{Launcher, Namespace, NamespaceKind};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use types::{ClientId, Endpoint, Incarnation, NodeId};
use wire::{Answer, Control, ControlKind, Outcome};
pub const READY_POLL: Duration = Duration::from_millis(20);
const CONNECT_SLICE: Duration = Duration::from_millis(500);
pub const CONTROL_DEADLINE: Duration = Duration::from_secs(30);
pub type Storages =
    Box<dyn Fn(NodeId, Option<BorrowedFd<'_>>) -> io::Result<Arc<dyn Storage>> + Send + Sync>;
#[derive(Debug, thiserror::Error)]
pub enum ClusterError {
    #[error(transparent)]
    Lab(#[from] net::LabError),
    #[error("{who}: {error}")]
    Launch { who: Endpoint, error: LaunchError },
    #[error("node {node}'s storage: {error}")]
    Storage { node: NodeId, error: io::Error },
    #[error(transparent)]
    Membership(#[from] MembershipError),
    #[error(transparent)]
    Template(#[from] crate::template::TemplateError),
    #[error("{control} on {who}: {why}")]
    Control { who: Endpoint, control: &'static str, why: String },
    #[error("the client driver declares no {0}: the cluster cannot replace a node")]
    NoMembership(&'static str),
    #[error("node {node}: {why}")]
    Node { node: NodeId, why: String },
    #[error(transparent)]
    Stop(#[from] StopError),
    #[error("node {node}: {error}")]
    Signal { node: NodeId, error: proc::Error },
}
#[derive(Clone)]
pub struct Cluster {
    inner: Arc<Inner>,
}
struct Inner {
    spec: ClusterSpec,
    launcher: Launcher,
    pool: ClientPool,
    endpoints: Endpoints,
    members: Mutex<Membership>,
    servers: Mutex<BTreeMap<NodeId, Arc<tokio::sync::Mutex<ServerSlot>>>>,
    storages: Storages,
    dir: PathBuf,
    lab: Mutex<Lab>,
}
impl std::fmt::Debug for Cluster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cluster").field("nodes", &self.members()).finish_non_exhaustive()
    }
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
fn dup(fd: BorrowedFd<'_>, kind: NamespaceKind) -> io::Result<Namespace> {
    Ok(Namespace::from_fd(kind, fd.try_clone_to_owned()?))
}
fn namespaces(lab: &Lab, e: Endpoint) -> io::Result<Vec<Namespace>> {
    let mut ns = Vec::new();
    if let Some(u) = lab.user_ns() {
        ns.push(dup(u, NamespaceKind::User)?);
    }
    let net = lab.net_ns(e).ok_or_else(|| io::Error::other(format!("the lab has no {e}")))?;
    ns.push(dup(net, NamespaceKind::Net)?);
    Ok(ns)
}
impl Cluster {
    pub fn new(
        launcher: Launcher,
        target: &TargetSpec,
        plan: LaunchPlan,
        dir: &Path,
        storages: Storages,
    ) -> Result<Cluster, ClusterError> {
        let spec = target.cluster.clone().ok_or_else(|| ClusterError::Node {
            node: NodeId(0),
            why: "the target is not a cluster".into(),
        })?;
        let members = Membership::new(spec.nodes)?;
        let clients: Vec<ClientId> = (0..spec.nodes * spec.per_node).map(ClientId).collect();
        let mut ends: Vec<Endpoint> =
            members.members().keys().map(|&n| Endpoint::Node(n)).collect();
        ends.extend(clients.iter().map(|&c| Endpoint::Client(c)));
        let lab = Lab::create(&ends)?;
        let endpoints = Endpoints::new(members.endpoints(&spec.endpoint)?);
        let io = |node: NodeId| move |error: io::Error| ClusterError::Storage { node, error };
        let mut servers = BTreeMap::new();
        for &node in members.members().keys() {
            let storage = storages(node, lab.user_ns()).map_err(io(node))?;
            let ns = namespaces(&lab, Endpoint::Node(node)).map_err(io(node))?;
            let slot =
                ServerSlot::new(node, storage, dir.join("nodes").join(node.0.to_string()), ns);
            servers.insert(node, Arc::new(tokio::sync::Mutex::new(slot)));
        }
        let mut seats: Vec<Box<dyn Seat>> = Vec::new();
        for &c in &clients {
            let ns = namespaces(&lab, Endpoint::Client(c)).map_err(io(NodeId(0)))?;
            let seat = ClientSeat::new(
                c,
                endpoints.clone(),
                dir.join("clients").join(c.0.to_string()).join("incarnations"),
            )
            .entering(ns);
            seats.push(Box::new(seat));
        }
        let pool = ClientPool::with_seats(launcher.clone(), plan, seats);
        Ok(Cluster {
            inner: Arc::new(Inner {
                spec,
                launcher,
                pool,
                endpoints,
                members: Mutex::new(members),
                servers: Mutex::new(servers),
                storages,
                dir: dir.to_path_buf(),
                lab: Mutex::new(lab),
            }),
        })
    }
    #[must_use]
    pub fn pool(&self) -> &ClientPool {
        &self.inner.pool
    }
    pub fn lab(&self) -> MutexGuard<'_, Lab> {
        lock(&self.inner.lab)
    }
    #[must_use]
    pub fn members(&self) -> Vec<NodeId> {
        lock(&self.inner.members).members().keys().copied().collect()
    }
    #[must_use]
    pub fn clients(&self) -> Vec<ClientId> {
        self.inner
            .pool
            .seats()
            .into_iter()
            .filter_map(|e| match e {
                Endpoint::Client(c) => Some(c),
                Endpoint::Node(_) => None,
            })
            .collect()
    }
    #[must_use]
    pub fn spec(&self) -> &ClusterSpec {
        &self.inner.spec
    }
    fn slot(&self, node: NodeId) -> Result<Arc<tokio::sync::Mutex<ServerSlot>>, ClusterError> {
        lock(&self.inner.servers)
            .get(&node)
            .cloned()
            .ok_or_else(|| ClusterError::Node { node, why: "not in the cluster".into() })
    }
    pub async fn server(&self, node: NodeId) -> Option<Server> {
        let slot = self.slot(node).ok()?;
        let s = slot.lock().await;
        s.current.clone()
    }
    pub async fn set_env(
        &self,
        node: NodeId,
        env: Vec<(String, String)>,
    ) -> Result<(), ClusterError> {
        let slot = self.slot(node)?;
        slot.lock().await.env = env;
        Ok(())
    }
    pub async fn storage(&self, node: NodeId) -> Option<Arc<dyn Storage>> {
        let slot = self.slot(node).ok()?;
        let s = slot.lock().await;
        Some(Arc::clone(&s.storage))
    }
    pub async fn start(&self) -> Result<(), ClusterError> {
        self.start_with(true, None).await
    }
    pub async fn start_recovered(&self) -> Result<(), ClusterError> {
        self.start_with(false, None).await
    }
    pub async fn start_recovered_holding(&self, held: NodeId) -> Result<(), ClusterError> {
        self.slot(held)?;
        self.start_with(false, Some(held)).await
    }
    pub async fn continue_at(&self, node: NodeId, next: Incarnation) -> Result<(), ClusterError> {
        let slot = self.slot(node)?;
        slot.lock().await.continue_at(next);
        Ok(())
    }
    async fn start_with(&self, setup: bool, held: Option<NodeId>) -> Result<(), ClusterError> {
        let nodes = self.members();
        let mut started = Vec::new();
        for &node in nodes.iter().filter(|&&n| Some(n) != held) {
            started.push((node, self.spawn(node).await?));
        }
        let client_ready = matches!(self.inner.spec.server.ready, Ready::Client { .. });
        if client_ready {
            self.launch_clients().await?;
        }
        for (node, server) in started {
            match self.wait_ready(node, &server).await {
                Ok(()) => {}
                Err(LaunchError::Refused { declared: true, .. }) if !setup => {}
                Err(error) => {
                    return Err(ClusterError::Launch { who: node.into(), error });
                }
            }
        }
        if !client_ready {
            self.launch_clients().await?;
        }
        if setup && self.declares(ControlKind::Setup) {
            self.control(Control::Setup, "setup").await?;
        }
        Ok(())
    }
    async fn launch_clients(&self) -> Result<(), ClusterError> {
        for c in self.clients() {
            self.inner
                .pool
                .launch(c)
                .await
                .map_err(|error| ClusterError::Launch { who: c.into(), error })?;
        }
        Ok(())
    }
    fn declares(&self, kind: ControlKind) -> bool {
        self.clients()
            .into_iter()
            .find_map(|c| self.inner.pool.driver(c))
            .and_then(|d| d.hello())
            .is_some_and(|h| h.capabilities.serves_control(kind))
    }
    async fn control(&self, control: Control, name: &'static str) -> Result<(), ClusterError> {
        let mut tried: BTreeSet<ClientId> = BTreeSet::new();
        let mut attempts = 0;
        loop {
            let left: Vec<Endpoint> = self
                .clients()
                .into_iter()
                .filter(|c| !tried.contains(c))
                .map(Endpoint::Client)
                .collect();
            let among = if left.is_empty() {
                tried.clear();
                self.clients().into_iter().map(Endpoint::Client).collect()
            } else {
                left
            };
            let Some(Endpoint::Client(who)) =
                self.inner.pool.first_serving(&among, CONTROL_DEADLINE).await
            else {
                return Err(ClusterError::Control {
                    who: Endpoint::Client(ClientId(0)),
                    control: name,
                    why: "no client driver served".into(),
                });
            };
            attempts += 1;
            tried.insert(who);
            let r = self.inner.pool.control(who, control.clone(), CONTROL_DEADLINE).await;
            match r {
                Ok(Outcome::Ok { answer: Answer::Done }) => return Ok(()),
                Err(CallError::Died(_) | CallError::Deadline { .. })
                    if matches!(control, Control::Join { .. } | Control::Leave { .. })
                        && attempts < 2 * self.clients().len() => {}
                other => {
                    return Err(ClusterError::Control {
                        who: who.into(),
                        control: name,
                        why: format!("{other:?}"),
                    });
                }
            }
        }
    }
    pub async fn launch(&self, node: NodeId) -> Result<Server, ClusterError> {
        let server = self.spawn(node).await?;
        self.wait_ready(node, &server)
            .await
            .map_err(|error| ClusterError::Launch { who: node.into(), error })?;
        Ok(server)
    }
    async fn spawn(&self, node: NodeId) -> Result<Server, ClusterError> {
        let slot = self.slot(node)?;
        let mut s = slot.lock().await;
        let members = lock(&self.inner.members).members().clone();
        s.launch(
            &self.inner.launcher,
            self.inner.pool.plan(),
            &self.inner.spec.server,
            &members,
            &self.inner.spec.endpoint,
            &self.inner.pool.event_sender(),
        )
        .map_err(|error| ClusterError::Launch { who: node.into(), error })
    }
    async fn wait_ready(&self, node: NodeId, server: &Server) -> Result<(), LaunchError> {
        let timeout = self.inner.spec.server.ready.timeout();
        loop {
            if let Some(end) = server.ended() {
                return Err(LaunchError::from_end(end));
            }
            if self.is_ready(node).await {
                if server.ended().is_none() {
                    server.ready();
                    return Ok(());
                }
                continue;
            }
            if server.age() >= timeout {
                let end = server.hung().await.map_err(|e| LaunchError::Spawn(e.to_string()))?;
                return Err(LaunchError::from_end(end));
            }
            tokio::select! {
                _ = server.wait() => {} () = tokio::time::sleep(READY_POLL) => {}
            }
        }
    }
    async fn is_ready(&self, node: NodeId) -> bool {
        match self.inner.spec.server.ready {
            Ready::Port { port, .. } => {
                let Some(addr) = lock(&self.inner.members).address(node) else { return false };
                let Ok(socket) = self.lab().hub_socket(libc::SOCK_STREAM | libc::SOCK_NONBLOCK)
                else {
                    return false;
                };
                tokio::task::spawn_blocking(move || connects(&socket, addr, port))
                    .await
                    .unwrap_or(false)
            }
            Ready::Client { .. } => {
                for c in self.clients() {
                    if !self.inner.pool.driver(c).is_some_and(|d| d.is_serving()) {
                        continue;
                    }
                    if let Ok(Outcome::Ok { answer: Answer::Status { detail } }) =
                        self.inner.pool.control(c, Control::Status, CONTROL_DEADLINE).await
                    {
                        return serving(&detail).contains(&node);
                    }
                }
                false
            }
        }
    }
    pub async fn kill(&self, node: NodeId) -> Result<End, ClusterError> {
        let s = self
            .server(node)
            .await
            .ok_or_else(|| ClusterError::Node { node, why: "never launched".into() })?;
        Ok(s.kill(crate::lifecycle::KillReason::Requested).await?)
    }
    pub async fn stop(&self, node: NodeId, grace: Duration) -> Result<End, ClusterError> {
        let s = self
            .server(node)
            .await
            .ok_or_else(|| ClusterError::Node { node, why: "never launched".into() })?;
        Ok(s.stop(grace).await?)
    }
    pub async fn pause(&self, node: NodeId) -> Result<(), ClusterError> {
        let s = self
            .server(node)
            .await
            .ok_or_else(|| ClusterError::Node { node, why: "never launched".into() })?;
        s.pause().map_err(|error| ClusterError::Signal { node, error })
    }
    pub async fn resume(&self, node: NodeId) -> Result<(), ClusterError> {
        let s = self
            .server(node)
            .await
            .ok_or_else(|| ClusterError::Node { node, why: "never launched".into() })?;
        s.resume().map_err(|error| ClusterError::Signal { node, error })
    }
    pub async fn wipe(&self, node: NodeId) -> Result<(), ClusterError> {
        let slot = self.slot(node)?;
        let s = slot.lock().await;
        if s.current.as_ref().is_some_and(|c| c.ended().is_none()) {
            return Err(ClusterError::Node { node, why: "its server runs: stop it first".into() });
        }
        s.storage.wipe().map_err(|error| ClusterError::Storage { node, error })
    }
    pub async fn replace(&self, old: NodeId) -> Result<NodeId, ClusterError> {
        self.replace_after(old, None).await
    }
    pub async fn replace_after(
        &self,
        old: NodeId,
        ended: Option<types::Incarnation>,
    ) -> Result<NodeId, ClusterError> {
        for (kind, name) in [
            (ControlKind::Leave, "leave"),
            (ControlKind::Join, "join"),
            (ControlKind::Endpoints, "endpoints"),
        ] {
            if !self.declares(kind) {
                return Err(ClusterError::NoMembership(name));
            }
        }
        if let Some(s) = self.server(old).await
            && ended == Some(s.incarnation())
        {
            s.wait().await;
        }
        if self.server(old).await.is_some_and(|s| s.ended().is_none()) {
            return Err(ClusterError::Node {
                node: old,
                why: "its server runs: only a node down is replaced".into(),
            });
        }
        self.control(Control::Leave { node: old }, "leave").await?;
        lock(&self.inner.members).leave(old)?;
        lock(&self.inner.servers).remove(&old);
        self.lab().remove(Endpoint::Node(old))?;
        let new = lock(&self.inner.members).join()?;
        self.lab().add(Endpoint::Node(new))?;
        let io = |error: io::Error| ClusterError::Storage { node: new, error };
        let (storage, ns) = {
            let lab = self.lab();
            (
                (self.inner.storages)(new, lab.user_ns()).map_err(io)?,
                namespaces(&lab, Endpoint::Node(new)).map_err(io)?,
            )
        };
        let slot =
            ServerSlot::new(new, storage, self.inner.dir.join("nodes").join(new.0.to_string()), ns);
        lock(&self.inner.servers).insert(new, Arc::new(tokio::sync::Mutex::new(slot)));
        let endpoints = lock(&self.inner.members).endpoints(&self.inner.spec.endpoint)?;
        self.inner.endpoints.set(endpoints.clone());
        for c in self.clients() {
            if self.inner.pool.driver(c).is_some_and(|d| d.is_serving()) {
                match self
                    .inner
                    .pool
                    .control(
                        c,
                        Control::Endpoints { endpoints: endpoints.clone() },
                        CONTROL_DEADLINE,
                    )
                    .await
                {
                    Ok(Outcome::Ok { answer: Answer::Done }) => {}
                    other => {
                        return Err(ClusterError::Control {
                            who: c.into(),
                            control: "endpoints",
                            why: format!("{other:?}"),
                        });
                    }
                }
            }
        }
        self.launch(new).await?;
        self.control(Control::Join { node: new }, "join").await?;
        Ok(new)
    }
    pub async fn close(&self) -> Vec<(Endpoint, Result<Option<End>, String>)> {
        let mut out: Vec<(Endpoint, Result<Option<End>, String>)> = self
            .inner
            .pool
            .close()
            .await
            .into_iter()
            .map(|(who, r)| (who, r.map_err(|e| e.to_string())))
            .collect();
        for node in self.members() {
            let r = match self.server(node).await {
                Some(s) => s
                    .kill(crate::lifecycle::KillReason::Requested)
                    .await
                    .map(Some)
                    .map_err(|e| e.to_string()),
                None => Ok(None),
            };
            out.push((node.into(), r));
        }
        out
    }
}
fn connects(socket: &std::os::fd::OwnedFd, addr: Ipv4Addr, port: u16) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec};
    match rustix::net::connect(socket, &SocketAddrV4::new(addr, port)) {
        Ok(()) => return true,
        Err(rustix::io::Errno::INPROGRESS) => {}
        Err(_) => return false,
    }
    let Ok(t) = Timespec::try_from(CONNECT_SLICE) else { return false };
    let mut fds = [PollFd::from_borrowed_fd(socket.as_fd(), PollFlags::OUT)];
    let start = Instant::now();
    loop {
        match rustix::event::poll(&mut fds, Some(&t)) {
            Ok(0) => return false,
            Ok(_) => {
                return matches!(rustix::net::sockopt::socket_error(socket), Ok(Ok(())));
            }
            Err(rustix::io::Errno::INTR) if start.elapsed() < CONNECT_SLICE => {}
            Err(_) => return false,
        }
    }
}
