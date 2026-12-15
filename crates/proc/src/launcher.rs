use crate::child::{Child, Shared};
use crate::error::Error;
use crate::exit::{Exit, Killer};
use crate::spec::Spec;
use crate::sys;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::process::CommandExt;
use std::panic::AssertUnwindSafe;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
type Job = Box<dyn FnOnce() + Send>;
type Hook = Box<dyn FnOnce() -> io::Result<()> + Send>;
fn spawner() -> Option<&'static mpsc::Sender<Job>> {
    static SPAWNER: OnceLock<Option<mpsc::Sender<Job>>> = OnceLock::new();
    SPAWNER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Job>();
            std::thread::Builder::new()
                .name("tahqiq-spawner".into())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        let _ = std::panic::catch_unwind(AssertUnwindSafe(job));
                    }
                    loop {
                        std::thread::park();
                    }
                })
                .ok()
                .map(|_| tx)
        })
        .as_ref()
}
#[derive(Debug, Clone, Default)]
pub struct Launcher {
    registry: Arc<Registry>,
}
#[derive(Default)]
pub(crate) struct Registry {
    state: Mutex<RegistryState>,
}
impl core::fmt::Debug for Registry {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let s = self.lock();
        f.debug_struct("Registry")
            .field("closed", &s.closed)
            .field("live", &s.live.len())
            .field("hooks", &s.hooks.len())
            .finish()
    }
}
#[derive(Default)]
struct RegistryState {
    closed: bool,
    next_id: u64,
    live: BTreeMap<u64, Weak<Shared>>,
    last_pid: BTreeMap<String, u32>,
    hooks: Vec<(String, Hook)>,
}
impl Registry {
    fn lock(&self) -> MutexGuard<'_, RegistryState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub(crate) fn reaped(&self, id: u64, name: &str, pid: u32) {
        let mut s = self.lock();
        s.live.remove(&id);
        s.last_pid.insert(name.to_string(), pid);
    }
}
impl Launcher {
    #[must_use]
    pub fn new() -> Launcher {
        Launcher::default()
    }
    pub fn launch(&self, spec: Spec) -> Result<Child, Error> {
        let tx = spawner().ok_or(Error::SpawnerGone)?;
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let registry = Arc::clone(&self.registry);
        let job: Job = Box::new(move || {
            let _ = reply_tx.send(spawn(&registry, &spec));
        });
        tx.send(job).map_err(|_| Error::SpawnerGone)?;
        let child = reply_rx.recv().map_err(|_| Error::SpawnerGone)??;
        Ok(child)
    }
    #[allow(clippy::needless_pass_by_value)]
    pub fn launch_from_current_thread(&self, spec: Spec) -> Result<Child, Error> {
        spawn(&self.registry, &spec)
    }
    #[must_use]
    pub fn live(&self) -> Vec<(String, u32)> {
        let live: Vec<Arc<Shared>> =
            self.registry.lock().live.values().filter_map(Weak::upgrade).collect();
        live.iter().map(|s| (s.name.clone(), s.pid)).collect()
    }
    pub fn on_shutdown(
        &self,
        name: impl Into<String>,
        hook: impl FnOnce() -> io::Result<()> + Send + 'static,
    ) {
        self.registry.lock().hooks.push((name.into(), Box::new(hook)));
    }
    #[must_use]
    pub fn is_shut_down(&self) -> bool {
        self.registry.lock().closed
    }
    pub fn shutdown(&self) -> ShutdownReport {
        let (live, hooks) = {
            let mut s = self.registry.lock();
            s.closed = true;
            let live: Vec<Arc<Shared>> = s.live.values().filter_map(Weak::upgrade).collect();
            (live, std::mem::take(&mut s.hooks))
        };
        let sent: Vec<Result<Option<Exit>, Error>> =
            live.iter().map(|c| c.send_kill(Killer::Harness)).collect();
        let killed = live
            .iter()
            .zip(sent)
            .map(|(c, sent)| Killed {
                name: c.name.clone(),
                pid: c.pid,
                result: match sent {
                    Ok(_) => c.finish_kill(),
                    Err(e) => Err(e),
                },
            })
            .collect();
        let hooks = hooks
            .into_iter()
            .rev()
            .map(|(name, hook)| HookOutcome { name, result: hook() })
            .collect();
        ShutdownReport { killed, hooks }
    }
    pub fn shutdown_on_signals(&self) -> Result<(), Error> {
        use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
        let mut signals = signal_hook::iterator::Signals::new([SIGINT, SIGTERM, SIGHUP])
            .map_err(Error::Signals)?;
        let launcher = self.clone();
        std::thread::Builder::new()
            .name("tahqiq-signals".into())
            .spawn(move || {
                if let Some(signal) = signals.forever().next() {
                    let report = launcher.shutdown();
                    report.complain(&format!("shutdown on signal {signal}"));
                    let _ = signal_hook::low_level::emulate_default_handler(signal);
                    std::process::exit(128 + signal);
                }
            })
            .map_err(Error::Signals)?;
        Ok(())
    }
    #[must_use]
    pub fn guard(&self) -> ShutdownGuard {
        ShutdownGuard { launcher: self.clone() }
    }
}
#[derive(Debug)]
pub struct ShutdownGuard {
    launcher: Launcher,
}
impl Drop for ShutdownGuard {
    fn drop(&mut self) {
        self.launcher.shutdown().complain("shutdown");
    }
}
#[derive(Debug)]
pub struct ShutdownReport {
    pub killed: Vec<Killed>,
    pub hooks: Vec<HookOutcome>,
}
#[derive(Debug)]
pub struct Killed {
    pub name: String,
    pub pid: u32,
    pub result: Result<Exit, Error>,
}
#[derive(Debug)]
pub struct HookOutcome {
    pub name: String,
    pub result: io::Result<()>,
}
impl ShutdownReport {
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.killed.iter().all(|k| k.result.is_ok()) && self.hooks.iter().all(|h| h.result.is_ok())
    }
    fn complain(&self, during: &str) {
        for k in &self.killed {
            if let Err(e) = &k.result {
                eprintln!("tahqiq-proc: {during}: {e}");
            }
        }
        for h in &self.hooks {
            if let Err(e) = &h.result {
                eprintln!("tahqiq-proc: {during}: hook {}: {e}", h.name);
            }
        }
    }
}
fn spawn(registry: &Arc<Registry>, spec: &Spec) -> Result<Child, Error> {
    let name = spec.name.clone();
    let stderr = match &spec.stderr {
        Some(path) => {
            Some(OpenOptions::new().create(true).append(true).open(path).map_err(|source| {
                Error::Stderr { name: name.clone(), path: path.clone(), source }
            })?)
        }
        None => None,
    };
    let mut cmd =
        command(spec, stderr).map_err(|source| Error::Spawn { name: name.clone(), source })?;
    let (child, previous) = {
        let mut s = registry.lock();
        if s.closed {
            return Err(Error::ShutDown { name });
        }
        let mut std_child =
            cmd.spawn().map_err(|source| Error::Spawn { name: name.clone(), source })?;
        let pid = std_child.id();
        let handle = match sys::track(pid) {
            Ok(h) => h,
            Err(source) => {
                let _ = std_child.kill();
                let _ = std_child.wait();
                return Err(Error::Os { op: "pidfd_open", name, pid, source });
            }
        };
        let id = s.next_id;
        s.next_id += 1;
        let shared = Arc::new(Shared::new(id, name.clone(), pid, handle, Arc::clone(registry)));
        s.live.insert(id, Arc::downgrade(&shared));
        let previous = s.last_pid.get(&name).copied();
        let child = Child::new(shared, std_child.stdin.take(), std_child.stdout.take());
        (child, previous)
    };
    if previous == Some(child.pid()) {
        let pid = child.pid();
        drop(child);
        return Err(Error::PidReused { name, pid });
    }
    Ok(child)
}
fn command(spec: &Spec, stderr: Option<File>) -> io::Result<Command> {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args);
    if spec.env_clear {
        cmd.env_clear();
    }
    for (k, v) in &spec.env {
        match v {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
    if let Some(dir) = &spec.cwd
        && sys::std_sets_cwd(spec)
    {
        cmd.current_dir(dir);
    }
    cmd.process_group(0);
    if spec.pipes {
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
        match &stderr {
            Some(f) => cmd.stdout(f.try_clone()?),
            None => cmd.stdout(Stdio::null()),
        };
    }
    match stderr {
        Some(f) => cmd.stderr(f),
        None => cmd.stderr(Stdio::null()),
    };
    sys::configure(&mut cmd, spec)?;
    Ok(cmd)
}
