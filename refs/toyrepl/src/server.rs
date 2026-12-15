use crate::core::{Action, Defects, Id, Msg, Node, ReqId, Request, Response, Timing};
use crate::storage::{Files, Recovery};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
const TICK: Duration = Duration::from_millis(5);
#[derive(Debug, Clone)]
pub struct Args {
    pub id: Id,
    pub listen: String,
    pub data: PathBuf,
    pub peers: BTreeMap<Id, String>,
    pub sync: bool,
    pub timing: Timing,
    pub buggify: BTreeMap<String, f64>,
    pub seed: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientLine {
    pub req: u64,
    pub op: Request,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplyLine {
    pub req: u64,
    pub response: Response,
    pub term: u64,
    pub primary: Option<Id>,
}
enum Input {
    Peer(Id, Msg),
    Client { conn: u64, req: u64, op: Request },
    ClientGone(u64),
    NewClient(u64, TcpStream),
}
fn parse_peers(s: &str) -> Result<BTreeMap<Id, String>, String> {
    let mut out = BTreeMap::new();
    for item in s.split(',').filter(|i| !i.is_empty()) {
        let (id, addr) =
            item.split_once('=').ok_or_else(|| format!("peer {item:?}: not id=addr"))?;
        out.insert(id.parse().map_err(|_| format!("peer id {id:?}"))?, addr.to_string());
    }
    Ok(out)
}
fn parse_buggify(s: &str) -> Result<BTreeMap<String, f64>, String> {
    let mut out = BTreeMap::new();
    for item in s.split(',').filter(|i| !i.is_empty()) {
        let (name, rate) =
            item.split_once('=').ok_or_else(|| format!("buggify {item:?}: not name=rate"))?;
        out.insert(name.to_string(), rate.parse().map_err(|_| format!("buggify rate {rate:?}"))?);
    }
    Ok(out)
}
impl Args {
    pub fn parse(args: &[String]) -> Result<Args, String> {
        let get =
            |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
        let need = |name: &str| get(name).ok_or_else(|| format!("{name} is required"));
        let ms = |name: &str, default: u64| -> Result<u64, String> {
            get(name).map_or(Ok(default), |v| v.parse().map_err(|_| format!("{name} {v:?}")))
        };
        let heartbeat = ms("--heartbeat-ms", 50)?;
        let election = ms("--election-ms", 500)?;
        if election < 2 * heartbeat {
            return Err("the election timeout must be at least two heartbeats".into());
        }
        Ok(Args {
            id: need("--id")?.parse().map_err(|_| "--id")?,
            listen: need("--listen")?,
            data: PathBuf::from(need("--data")?),
            peers: parse_peers(&get("--peers").unwrap_or_default())?,
            sync: match get("--sync").as_deref() {
                None | Some("always") => true,
                Some("never") => false,
                Some(v) => return Err(format!("--sync {v:?}: always or never")),
            },
            timing: Timing {
                heartbeat: heartbeat * 1_000_000,
                election: election * 1_000_000,
                stagger: heartbeat * 1_000_000,
            },
            buggify: parse_buggify(&get("--buggify").unwrap_or_default())?,
            seed: get("--seed")
                .map_or(Ok(0), |v| v.parse().map_err(|_| format!("--seed {v:?}")))?,
        })
    }
    fn defect(&self, name: &str) -> bool {
        self.buggify.get(name).is_some_and(|&r| r > 0.0)
    }
}
fn wall_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}
fn reader(stream: TcpStream, tx: &Sender<Input>, conn: u64) {
    let Ok(read) = stream.try_clone() else { return };
    let mut lines = BufReader::new(read).lines();
    let Some(Ok(first)) = lines.next() else { return };
    if let Some(id) = first.strip_prefix("peer ") {
        let Ok(from) = id.trim().parse::<Id>() else { return };
        for line in lines {
            let Ok(line) = line else { return };
            if let Ok(msg) = serde_json::from_str::<Msg>(&line)
                && tx.send(Input::Peer(from, msg)).is_err()
            {
                return;
            }
        }
    } else if first == "client" {
        if tx.send(Input::NewClient(conn, stream)).is_err() {
            return;
        }
        for line in lines {
            let Ok(line) = line else { break };
            match serde_json::from_str::<ClientLine>(&line) {
                Ok(c) => {
                    if tx.send(Input::Client { conn, req: c.req, op: c.op }).is_err() {
                        return;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = tx.send(Input::ClientGone(conn));
    }
}
fn peer_link(me: Id, addr: &str, rx: Receiver<Msg>) {
    let mut conn: Option<TcpStream> = None;
    for msg in rx {
        if conn.is_none()
            && let Ok(addr) = addr.parse()
            && let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(200))
            && writeln!(s, "peer {me}").is_ok()
        {
            let _ = s.set_nodelay(true);
            conn = Some(s);
        }
        let Some(s) = &mut conn else { continue };
        let Ok(line) = serde_json::to_string(&msg) else { continue };
        if writeln!(s, "{line}").is_err() {
            conn = None;
        }
    }
}
pub fn run(args: &Args) -> ! {
    let forget = args.defect("forget-on-rejoin");
    if forget && args.data.exists() {
        let _ = std::fs::remove_dir_all(&args.data);
    }
    if args.defect("refuse-on-relaunch") && args.data.join("log").exists() {
        eprintln!("refusing to open: refuse-on-relaunch planted");
        std::process::exit(3);
    }
    let defects = Arc::new(driver::buggify::Buggify::new(args.seed, &args.buggify));
    let (mut files, hard) = match Files::open(&args.data, args.sync, Some(defects)) {
        Ok(f) => f,
        Err(Recovery::Corrupt(why)) => {
            eprintln!("refusing to open: {why}");
            std::process::exit(3);
        }
        Err(Recovery::Io(e)) => {
            eprintln!("cannot open the data: {e}");
            std::process::exit(1);
        }
    };
    let defects = Defects {
        ack_before_replicate: args.defect("ack-before-replicate"),
        read_from_follower: args.defect("read-from-follower"),
        lease_ignores_clock: args.defect("lease-ignores-clock"),
        accept_gap: args.defect("accept-gap"),
    };
    let lease_bug = defects.lease_ignores_clock;
    let mut members = args.peers.clone();
    members.insert(args.id, args.listen.clone());
    let start = Instant::now();
    let now = || u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let mut node = Node::new(args.id, &members, hard, args.timing, now(), defects);
    eprintln!("node {} up, term {}, {} entries", args.id, node.term(), node.hard().log.len());
    let (tx, rx) = mpsc::channel();
    let listener = TcpListener::bind(&args.listen).unwrap_or_else(|e| {
        eprintln!("cannot listen on {}: {e}", args.listen);
        std::process::exit(1);
    });
    {
        let tx = tx.clone();
        thread::spawn(move || {
            for (conn, stream) in (1u64..).zip(listener.incoming()) {
                let Ok(stream) = stream else { continue };
                let _ = stream.set_nodelay(true);
                let tx = tx.clone();
                thread::spawn(move || reader(stream, &tx, conn));
            }
        });
    }
    let mut links: BTreeMap<Id, (String, Sender<Msg>)> = BTreeMap::new();
    let relink = |links: &mut BTreeMap<Id, (String, Sender<Msg>)>,
                  members: &BTreeMap<Id, String>| {
        links.retain(|p, (addr, _)| members.get(p) == Some(addr));
        for (&p, addr) in members {
            if p == args.id || links.contains_key(&p) {
                continue;
            }
            let (ptx, prx) = mpsc::channel();
            let (me, a) = (args.id, addr.clone());
            thread::spawn(move || peer_link(me, &a, prx));
            links.insert(p, (addr.clone(), ptx));
        }
    };
    relink(&mut links, node.members());
    let mut clients: BTreeMap<u64, TcpStream> = BTreeMap::new();
    let mut origin: BTreeMap<ReqId, (u64, u64)> = BTreeMap::new();
    let mut next_req: ReqId = 1;
    loop {
        let stale_wall = wall_nanos();
        let input = rx.recv_timeout(TICK);
        let wall = if lease_bug { stale_wall } else { wall_nanos() };
        node.set_wall(wall);
        let mut out = Vec::new();
        match input {
            Ok(Input::Peer(from, msg)) => node.receive(now(), from, msg, &mut out),
            Ok(Input::Client { conn, req, op }) => {
                let id = next_req;
                next_req += 1;
                origin.insert(id, (conn, req));
                node.request(now(), id, op, &mut out);
            }
            Ok(Input::NewClient(conn, stream)) => {
                clients.insert(conn, stream);
            }
            Ok(Input::ClientGone(conn)) => {
                clients.remove(&conn);
            }
            Err(_) => {}
        }
        node.tick(now(), &mut out);
        for a in out {
            match a {
                Action::PersistHard { term, voted_for } => {
                    if let Err(e) = files.hard(term, voted_for) {
                        eprintln!("cannot persist the hard state: {e}");
                        std::process::exit(1);
                    }
                }
                Action::PersistLog { after, entries } => {
                    if let Err(e) = files.log(after, &entries, &node.hard().log) {
                        eprintln!("cannot persist the log: {e}");
                        std::process::exit(1);
                    }
                }
                Action::Send { to, msg } => {
                    if let Some((_, l)) = links.get(&to) {
                        let _ = l.send(msg);
                    }
                }
                Action::Members { members } => {
                    driver::assert::reachable!("toyrepl: a server's membership changed");
                    eprintln!("members {:?}", members.keys().collect::<Vec<_>>());
                    relink(&mut links, &members);
                }
                Action::Reply { req, response } => {
                    let Some((conn, creq)) = origin.remove(&req) else { continue };
                    let Some(s) = clients.get_mut(&conn) else { continue };
                    let line = ReplyLine {
                        req: creq,
                        response,
                        term: node.term(),
                        primary: node.primary(),
                    };
                    if let Ok(text) = serde_json::to_string(&line)
                        && writeln!(s, "{text}").is_err()
                    {
                        clients.remove(&conn);
                    }
                }
                Action::Primary { term, primary } => {
                    driver::assert::sometimes!(
                        primary.is_some(),
                        "toyrepl: a server learned of a primary"
                    );
                    eprintln!("term {term}: primary {primary:?}");
                }
            }
        }
    }
}
