use super::agent::Agent;
use super::socket::Rtnl;
use crate::expect::{CutRule, Decision, Queueing, Snapshot, State, Uplink};
use crate::netlink::rtnl::{
    self, DEVCONF_FORWARDING, FR_ACT_BLACKHOLE, FR_ACT_PROHIBIT, FR_ACT_TO_TBL, Link, PROTO_STATIC,
    Qdisc, Route, Rule, SCOPE_LINK, SCOPE_UNIVERSE, TABLE_MAIN, TC_H_ROOT,
};
use crate::plan::{self, ENDPOINT_LINK, GATEWAY, LAB, PROBE_PORT};
use crate::{Cut, Endpoint, Grudge, LabError, Netem};
use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::io::Errno;
use rustix::net::SocketFlags;
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::time::{Duration, Instant};
const CUT_PRIORITY: u32 = 100;
const UNASSIGNED: Ipv4Addr = Ipv4Addr::new(10, 79, 255, 254);
pub const EHOSTUNREACH: i32 = 113;
const PROBE_BACKLOG: i32 = 16;
#[derive(Debug)]
struct Member {
    ns: OwnedFd,
    rtnl: Rtnl,
    address: Ipv4Addr,
    hub_index: u32,
    link_index: u32,
    listener: OwnedFd,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    Connected,
    Failed(i32),
    Pending,
}
#[derive(Debug)]
pub struct Probing {
    from: Endpoint,
    to: Endpoint,
    socket: OwnedFd,
    failed: Option<i32>,
}
#[derive(Debug)]
pub struct Lab {
    members: BTreeMap<Endpoint, Member>,
    hub: Rtnl,
    hub_ns: OwnedFd,
    user: Option<OwnedFd>,
    state: State,
    broken: Option<String>,
    agent: Agent,
}
fn io(what: impl Into<String>) -> impl FnOnce(std::io::Error) -> LabError {
    let what = what.into();
    move |source| LabError::Io { what, source }
}
fn decode(what: &str) -> impl Fn(crate::netlink::Malformed) -> LabError + '_ {
    move |e| LabError::Decode { what: what.to_string(), why: e.to_string() }
}
fn only(mut replies: Vec<Vec<u8>>, what: &str) -> Result<Vec<u8>, LabError> {
    match replies.len() {
        1 => Ok(replies.remove(0)),
        n => Err(LabError::Decode { what: what.to_string(), why: format!("{n} answers, not one") }),
    }
}
fn rule_for(r: &CutRule) -> Result<Rule, LabError> {
    Ok(Rule {
        priority: CUT_PRIORITY,
        iif: Some(plan::hub_link(r.from)),
        dst: Some(plan::address(r.to)?),
        dst_len: 32,
        action: match r.cut {
            Cut::Blackhole => FR_ACT_BLACKHOLE,
            Cut::Prohibit => FR_ACT_PROHIBIT,
        },
        table: 0,
        protocol: PROTO_STATIC,
    })
}
fn cut_of(r: &Rule) -> Option<CutRule> {
    let cut = match r.action {
        FR_ACT_BLACKHOLE => Cut::Blackhole,
        FR_ACT_PROHIBIT => Cut::Prohibit,
        _ => return None,
    };
    if r.priority != CUT_PRIORITY || r.protocol != PROTO_STATIC || r.dst_len != 32 || r.table != 0 {
        return None;
    }
    let from = plan::hub_link_endpoint(r.iif.as_deref()?)?;
    let to = plan::endpoint(r.dst?)?;
    Some(CutRule { from, to, cut })
}
fn is_default(r: &Rule) -> bool {
    let plain = r.iif.is_none() && r.dst.is_none() && r.action == FR_ACT_TO_TBL;
    plain && matches!((r.priority, r.table), (0, 255) | (32766, 254) | (32767, 253))
}
impl Lab {
    pub fn create(endpoints: &[Endpoint]) -> Result<Lab, LabError> {
        let started = super::agent::Agent::start().map_err(|e| {
            if e.raw_os_error() == Some(libc::EPERM)
                || e.kind() == std::io::ErrorKind::PermissionDenied
            {
                LabError::Unsupported(format!("{e}; unprivileged user namespaces may be disabled"))
            } else {
                LabError::Io { what: "start the lab's agent".into(), source: e }
            }
        })?;
        let hub = started
            .agent
            .socket_in(started.hub.as_fd(), libc::AF_NETLINK, libc::SOCK_RAW, libc::NETLINK_ROUTE)
            .map_err(io("make the hub's netlink socket"))?;
        let mut lab = Lab {
            members: BTreeMap::new(),
            hub: Rtnl::new(hub, "the hub")?,
            hub_ns: started.hub,
            user: started.user,
            state: State::default(),
            broken: None,
            agent: started.agent,
        };
        let lo = lab.link(None, "lo")?;
        lab.hub.exec(rtnl::set_up(lo.index), "set the hub's loopback up")?;
        for &e in endpoints {
            lab.build(e)?;
        }
        lab.verify()?;
        Ok(lab)
    }
    fn usable(&self) -> Result<(), LabError> {
        match &self.broken {
            Some(why) => Err(LabError::Broken(why.clone())),
            None => Ok(()),
        }
    }
    fn change<T>(
        &mut self,
        f: impl FnOnce(&mut Lab) -> Result<T, LabError>,
    ) -> Result<T, LabError> {
        self.usable()?;
        let r = f(self);
        if let Err(e) = &r {
            self.broken = Some(e.to_string());
        }
        r
    }
    fn link(&mut self, at: Option<Endpoint>, name: &str) -> Result<Link, LabError> {
        let what = format!("find link {name}");
        let rtnl = match at {
            None => &mut self.hub,
            Some(e) => &mut self.members.get_mut(&e).ok_or(LabError::Unknown(e))?.rtnl,
        };
        let p = only(rtnl.exec(rtnl::get_link(name), &what)?, &what)?;
        Link::decode(&p).map_err(decode(&what))
    }
    fn build(&mut self, e: Endpoint) -> Result<(), LabError> {
        if self.members.contains_key(&e) {
            return Err(LabError::Exists(e));
        }
        let address = plan::address(e)?;
        let ns = self.agent.new_netns().map_err(io(format!("make the namespace of {e}")))?;
        let fd = self
            .agent
            .socket_in(ns.as_fd(), libc::AF_NETLINK, libc::SOCK_RAW, libc::NETLINK_ROUTE)
            .map_err(io(format!("make the netlink socket of {e}")))?;
        let mut rtnl = Rtnl::new(fd, e.to_string())?;
        let link = plan::hub_link(e);
        let ns_fd = u32::try_from(ns.as_raw_fd()).map_err(|_| LabError::Decode {
            what: format!("link {e}"),
            why: "a negative descriptor".into(),
        })?;
        self.hub.exec(
            rtnl::new_veth(&link, ENDPOINT_LINK, ns_fd),
            &format!("create the link of {e}"),
        )?;
        let hub_index = self.link(None, &link)?.index;
        let h = &mut self.hub;
        h.exec(rtnl::set_up(hub_index), &format!("set {link} up"))?;
        h.exec(
            rtnl::set_inet_conf(hub_index, &[(DEVCONF_FORWARDING, 1)]),
            &format!("let {link} forward"),
        )?;
        h.exec(rtnl::new_addr(hub_index, GATEWAY), &format!("give {link} the gateway"))?;
        h.exec(
            rtnl::new_route(address, 32, hub_index, None, SCOPE_LINK),
            &format!("route {address} to {link}"),
        )?;
        let find = |rtnl: &mut Rtnl, name: &str| -> Result<Link, LabError> {
            let what = format!("find link {name}");
            let p = only(rtnl.exec(rtnl::get_link(name), &what)?, &what)?;
            Link::decode(&p).map_err(decode(&what))
        };
        let lo = find(&mut rtnl, "lo")?.index;
        rtnl.exec(rtnl::set_up(lo), "set the loopback up")?;
        let link_index = find(&mut rtnl, ENDPOINT_LINK)?.index;
        rtnl.exec(rtnl::set_up(link_index), "set the link up")?;
        rtnl.exec(rtnl::new_addr(link_index, address), &format!("give the link {address}"))?;
        rtnl.exec(
            rtnl::new_route(GATEWAY, 32, link_index, None, SCOPE_LINK),
            "route the gateway to the link",
        )?;
        rtnl.exec(
            rtnl::new_route(LAB.0, LAB.1, link_index, Some(GATEWAY), SCOPE_UNIVERSE),
            "route the lab through the gateway",
        )?;
        let listener = self.listener(&ns, e)?;
        self.members.insert(e, Member { ns, rtnl, address, hub_index, link_index, listener });
        self.state.endpoints.insert(e);
        Ok(())
    }
    fn listener(&self, ns: &OwnedFd, e: Endpoint) -> Result<OwnedFd, LabError> {
        let what = format!("{e}: make the probe listener");
        let s = self
            .agent
            .socket_in(ns.as_fd(), libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_NONBLOCK, 0)
            .map_err(io(what.clone()))?;
        rustix::net::sockopt::set_socket_reuseaddr(&s, true)
            .map_err(|e| io(what.clone())(e.into()))?;
        rustix::net::bind(&s, &SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PROBE_PORT))
            .map_err(|e| io(what.clone())(e.into()))?;
        rustix::net::listen(&s, PROBE_BACKLOG).map_err(|e| io(what)(e.into()))?;
        Ok(s)
    }
    pub fn add(&mut self, e: Endpoint) -> Result<(), LabError> {
        if self.members.contains_key(&e) {
            return Err(LabError::Exists(e));
        }
        self.change(|lab| lab.build(e))?;
        self.verify()
    }
    pub fn remove(&mut self, e: Endpoint) -> Result<(), LabError> {
        self.usable()?;
        if !self.members.contains_key(&e) {
            return Err(LabError::Unknown(e));
        }
        if self.state.partition.as_ref().is_some_and(|(g, _)| g.endpoints().contains(&e)) {
            return Err(LabError::Busy(format!("{e} is in the partition in force")));
        }
        self.change(|lab| {
            let link = plan::hub_link(e);
            lab.hub.exec(rtnl::del_link(&link), &format!("delete {link}"))?;
            lab.members.remove(&e);
            lab.state.endpoints.remove(&e);
            lab.state.netem.remove(&e);
            Ok(())
        })?;
        self.verify()
    }
    pub fn endpoints(&self) -> impl Iterator<Item = Endpoint> + '_ {
        self.members.keys().copied()
    }
    #[must_use]
    pub fn address(&self, e: Endpoint) -> Option<Ipv4Addr> {
        self.members.get(&e).map(|m| m.address)
    }
    #[must_use]
    pub fn user_ns(&self) -> Option<BorrowedFd<'_>> {
        self.user.as_ref().map(AsFd::as_fd)
    }
    #[must_use]
    pub fn net_ns(&self, e: Endpoint) -> Option<BorrowedFd<'_>> {
        self.members.get(&e).map(|m| m.ns.as_fd())
    }
    #[must_use]
    pub fn partition_in_force(&self) -> Option<&(Grudge, Cut)> {
        self.state.partition.as_ref()
    }
    #[must_use]
    pub fn netem_in_force(&self) -> &BTreeMap<Endpoint, Netem> {
        &self.state.netem
    }
    pub fn partition(&mut self, grudge: &Grudge, cut: Cut) -> Result<(), LabError> {
        self.usable()?;
        if self.state.partition.is_some() {
            return Err(LabError::Busy("a partition is in force: heal it first".into()));
        }
        if grudge.is_empty() {
            return Err(LabError::Busy("the grudge cuts nothing".into()));
        }
        if let Some(e) = grudge.endpoints().into_iter().find(|e| !self.members.contains_key(e)) {
            return Err(LabError::Unknown(e));
        }
        self.change(|lab| {
            lab.state.partition = Some((grudge.clone(), cut));
            for r in lab.state.rules() {
                let rule = rule_for(&r)?;
                lab.hub.exec(rtnl::new_rule(&rule), &format!("cut {} from {}", r.to, r.from))?;
            }
            Ok(())
        })?;
        self.verify()
    }
    pub fn heal_partition(&mut self) -> Result<(), LabError> {
        self.usable()?;
        if self.state.partition.is_none() {
            return Ok(());
        }
        self.change(|lab| {
            let rules = lab.state.rules();
            lab.state.partition = None;
            for r in rules {
                let rule = rule_for(&r)?;
                lab.hub.exec(rtnl::del_rule(&rule), &format!("heal {} from {}", r.to, r.from))?;
            }
            Ok(())
        })?;
        self.verify()
    }
    pub fn set_netem(&mut self, e: Endpoint, spec: &Netem) -> Result<(), LabError> {
        self.usable()?;
        let options = spec.options()?;
        if !self.members.contains_key(&e) {
            return Err(LabError::Unknown(e));
        }
        self.change(|lab| {
            let m = lab.members.get_mut(&e).ok_or(LabError::Unknown(e))?;
            lab.state.netem.insert(e, spec.clone());
            m.rtnl.exec(rtnl::set_root_qdisc(m.link_index, "netem", &options), "set netem")?;
            Ok(())
        })?;
        self.verify()
    }
    pub fn clear_netem(&mut self, e: Endpoint) -> Result<(), LabError> {
        self.usable()?;
        if !self.members.contains_key(&e) {
            return Err(LabError::Unknown(e));
        }
        if !self.state.netem.contains_key(&e) {
            return Ok(());
        }
        self.change(|lab| {
            let m = lab.members.get_mut(&e).ok_or(LabError::Unknown(e))?;
            lab.state.netem.remove(&e);
            m.rtnl.exec(rtnl::del_root_qdisc(m.link_index), "remove netem")?;
            Ok(())
        })?;
        self.verify()
    }
    pub fn heal(&mut self) -> Result<(), LabError> {
        self.heal_partition()?;
        let with: Vec<Endpoint> = self.state.netem.keys().copied().collect();
        for e in with {
            self.clear_netem(e)?;
        }
        Ok(())
    }
    pub fn check_netem(&mut self) -> Result<(), LabError> {
        self.usable()?;
        let lo = self.link(None, "lo")?.index;
        let options = Netem::delay(Duration::from_millis(1), 0).options()?;
        let unsupported = |e: LabError| LabError::Unsupported(format!("packet faults: {e}"));
        self.hub
            .exec(rtnl::set_root_qdisc(lo, "netem", &options), "try netem on the hub's loopback")
            .map_err(unsupported)?;
        self.change(|lab| {
            lab.hub.exec(rtnl::del_root_qdisc(lo), "remove the trial netem").map(drop)
        })
    }
    #[must_use]
    pub fn state(&self) -> &State {
        &self.state
    }
    pub fn observe(&mut self) -> Result<Snapshot, LabError> {
        let mut s = Snapshot::default();
        let by_hub_index: BTreeMap<u32, Endpoint> =
            self.members.iter().map(|(&e, m)| (m.hub_index, e)).collect();
        let pairs: Vec<(Endpoint, Ipv4Addr, u32, Endpoint, Ipv4Addr)> = self
            .members
            .iter()
            .flat_map(|(&a, ma)| {
                self.members
                    .iter()
                    .filter(move |&(&b, _)| b != a)
                    .map(move |(&b, mb)| (a, ma.address, ma.hub_index, b, mb.address))
            })
            .collect();
        for (a, src, iif, b, dst) in pairs {
            let what = format!("ask the hub how {a} reaches {b}");
            let d = match self.hub.exec(rtnl::get_route(dst, Some((src, iif))), &what) {
                Ok(p) => {
                    let r = Route::decode(&only(p, &what)?).map_err(decode(&what))?;
                    match r.oif.and_then(|i| by_hub_index.get(&i)) {
                        Some(&e) => Decision::Forward(e),
                        None => Decision::Elsewhere(format!("{r:?}")),
                    }
                }
                Err(LabError::Netlink { errno, .. }) => Decision::from_errno(errno),
                Err(e) => return Err(e),
            };
            s.decisions.insert((a, b), d);
        }
        for (&e, m) in &mut self.members {
            let what = format!("ask {e} how it reaches the lab");
            let up = match m.rtnl.exec(rtnl::get_route(UNASSIGNED, None), &what) {
                Ok(p) => {
                    let r = Route::decode(&only(p, &what)?).map_err(decode(&what))?;
                    if r.oif == Some(m.link_index) && r.gateway == Some(GATEWAY) {
                        Uplink::Lab
                    } else {
                        Uplink::Other(format!("{r:?}"))
                    }
                }
                Err(LabError::Netlink { errno, message, .. }) => {
                    Uplink::Other(format!("errno {errno} {message:?}"))
                }
                Err(e) => return Err(e),
            };
            s.uplinks.insert(e, up);
        }
        let what = "dump the hub's rules";
        for p in self.hub.dump(&rtnl::dump_rules(), what)? {
            let r = Rule::decode(&p).map_err(decode(what))?;
            if let Some(c) = cut_of(&r) {
                s.rules.insert(c);
            } else if !is_default(&r) {
                s.stray_rules.push(format!("{r:?}"));
            }
        }
        let mut queueing = Vec::new();
        for (&e, m) in &mut self.members {
            queueing.push((e, root_queueing(&mut m.rtnl, m.link_index, &format!("{e}'s link"))?));
        }
        s.queueing.extend(queueing);
        let hub_links: Vec<(Endpoint, u32)> =
            self.members.iter().map(|(&e, m)| (e, m.hub_index)).collect();
        for (e, index) in hub_links {
            let q = root_queueing(&mut self.hub, index, &format!("the hub's end of {e}'s link"))?;
            s.hub_queueing.insert(e, q);
        }
        let what = "dump the hub's routes";
        for p in self.hub.dump(&rtnl::dump_routes(), what)? {
            let r = Route::decode(&p).map_err(decode(what))?;
            if r.table != TABLE_MAIN {
                continue;
            }
            let ours = r.dst_len == 32
                && r.gateway.is_none()
                && r.dst.and_then(plan::endpoint).is_some_and(|e| {
                    self.members.get(&e).is_some_and(|m| r.oif == Some(m.hub_index))
                });
            if !ours {
                s.stray_routes.push(format!("{r:?}"));
            }
        }
        Ok(s)
    }
    pub fn verify(&mut self) -> Result<(), LabError> {
        self.change(|lab| {
            let s = lab.observe()?;
            let m = lab.state.check(&s);
            if m.is_empty() { Ok(()) } else { Err(LabError::Mismatch(m)) }
        })
    }
    pub fn packet_drops(&mut self, e: Endpoint) -> Result<u32, LabError> {
        let m = self.members.get_mut(&e).ok_or(LabError::Unknown(e))?;
        let what = format!("{e}: read its queue's statistics");
        let root = roots(&mut m.rtnl, m.link_index, &what)?;
        root.and_then(|q| q.drops)
            .ok_or_else(|| LabError::Decode { what, why: "no queue statistics".into() })
    }
    pub fn socket(&self, e: Endpoint, ty: i32) -> Result<OwnedFd, LabError> {
        self.socket_in(e, libc::AF_INET, ty, 0)
    }
    pub fn socket_in(
        &self,
        e: Endpoint,
        domain: i32,
        ty: i32,
        protocol: i32,
    ) -> Result<OwnedFd, LabError> {
        let m = self.members.get(&e).ok_or(LabError::Unknown(e))?;
        self.agent
            .socket_in(m.ns.as_fd(), domain, ty, protocol)
            .map_err(io(format!("{e}: make a socket")))
    }
    pub fn start_probe(&self, from: Endpoint, to: Endpoint) -> Result<Probing, LabError> {
        self.usable()?;
        let dst = self.address(to).ok_or(LabError::Unknown(to))?;
        let socket = self.socket(from, libc::SOCK_STREAM | libc::SOCK_NONBLOCK)?;
        let failed = match rustix::net::connect(&socket, &SocketAddrV4::new(dst, PROBE_PORT)) {
            Ok(()) | Err(Errno::INPROGRESS) => None,
            Err(e) => Some(e.raw_os_error()),
        };
        Ok(Probing { from, to, socket, failed })
    }
    pub fn finish_probe(&self, p: Probing, deadline: Duration) -> Result<Probe, LabError> {
        let Probing { from, to, socket, failed } = p;
        if let Some(errno) = failed {
            return Ok(Probe::Failed(errno));
        }
        let until = Instant::now() + deadline;
        if !wait(socket.as_fd(), PollFlags::OUT, until).map_err(io("poll a probe"))? {
            return Ok(Probe::Pending);
        }
        if let Err(e) = rustix::net::sockopt::socket_error(&socket)
            .map_err(|e| io("read a probe's error")(e.into()))?
        {
            return Ok(Probe::Failed(e.raw_os_error()));
        }
        let local =
            rustix::net::getsockname(&socket).map_err(|e| io("a probe's address")(e.into()))?;
        let local = SocketAddrV4::try_from(local)
            .map_err(|e| io("a probe's address")(std::io::Error::other(e)))?;
        let m = self.members.get(&to).ok_or(LabError::Unknown(to))?;
        loop {
            match rustix::net::acceptfrom_with(&m.listener, SocketFlags::CLOEXEC) {
                Ok((conn, Some(peer))) => {
                    drop(conn);
                    if SocketAddrV4::try_from(peer).is_ok_and(|peer| peer == local) {
                        return Ok(Probe::Connected);
                    }
                }
                Ok((conn, None)) => drop(conn),
                Err(Errno::AGAIN) => {
                    if !wait(m.listener.as_fd(), PollFlags::IN, until)
                        .map_err(io("poll a probe listener"))?
                    {
                        return Err(LabError::Probe {
                            from,
                            to,
                            why: "connected, but the listener never accepted the connection".into(),
                        });
                    }
                }
                Err(Errno::INTR) => {}
                Err(e) => return Err(io("accept a probe")(e.into())),
            }
        }
    }
    pub fn probe(
        &self,
        from: Endpoint,
        to: Endpoint,
        deadline: Duration,
    ) -> Result<Probe, LabError> {
        let p = self.start_probe(from, to)?;
        self.finish_probe(p, deadline)
    }
    pub fn probe_all(&self, deadline: Duration) -> Result<(), LabError> {
        let ends: Vec<Endpoint> = self.members.keys().copied().collect();
        for &a in &ends {
            for &b in &ends {
                if a == b || self.state.netem.contains_key(&a) || self.state.netem.contains_key(&b)
                {
                    continue;
                }
                let expected = match self.state.decision(a, b) {
                    Decision::Forward(_) => Probe::Connected,
                    Decision::Cut(Cut::Prohibit) => Probe::Failed(EHOSTUNREACH),
                    _ => continue,
                };
                let got = self.probe(a, b, deadline)?;
                if got != expected {
                    return Err(LabError::Probe {
                        from: a,
                        to: b,
                        why: format!("expected {expected:?}, got {got:?}"),
                    });
                }
            }
        }
        Ok(())
    }
    pub fn probe_open(&self, deadline: Duration) -> Result<(), LabError> {
        let ends: Vec<Endpoint> = self.members.keys().copied().collect();
        for &a in &ends {
            for &b in &ends {
                if a == b || self.state.netem.contains_key(&a) || self.state.netem.contains_key(&b)
                {
                    continue;
                }
                if !matches!(self.state.decision(a, b), Decision::Forward(_)) {
                    continue;
                }
                let got = self.probe(a, b, deadline)?;
                if got != Probe::Connected {
                    return Err(LabError::Probe {
                        from: a,
                        to: b,
                        why: format!("expected Connected, got {got:?}"),
                    });
                }
            }
        }
        Ok(())
    }
    pub fn hub_socket(&self, ty: i32) -> Result<OwnedFd, LabError> {
        self.agent
            .socket_in(self.hub_ns.as_fd(), libc::AF_INET, ty, 0)
            .map_err(io("make a socket in the hub"))
    }
    #[must_use]
    pub fn agent_pid(&self) -> u32 {
        self.agent.pid()
    }
    #[must_use]
    pub fn hub_ns(&self) -> BorrowedFd<'_> {
        self.hub_ns.as_fd()
    }
}
fn wait(fd: BorrowedFd<'_>, flags: PollFlags, until: Instant) -> std::io::Result<bool> {
    loop {
        let left = until.saturating_duration_since(Instant::now());
        let t = Timespec::try_from(left).map_err(std::io::Error::other)?;
        let mut fds = [PollFd::from_borrowed_fd(fd, flags)];
        match rustix::event::poll(&mut fds, Some(&t)) {
            Ok(0) if left.is_zero() => return Ok(false),
            Ok(0) => {}
            Ok(_) => return Ok(true),
            Err(Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
    }
}
fn roots(rtnl: &mut Rtnl, index: u32, what: &str) -> Result<Option<Qdisc>, LabError> {
    let mut root = None;
    for p in rtnl.dump(&rtnl::dump_qdiscs(index), what)? {
        let q = Qdisc::decode(&p).map_err(decode(what))?;
        if q.index == index && q.parent == TC_H_ROOT {
            if root.is_some() {
                return Err(LabError::Decode {
                    what: what.to_string(),
                    why: "two root qdiscs".into(),
                });
            }
            root = Some(q);
        }
    }
    Ok(root)
}
fn root_queueing(rtnl: &mut Rtnl, index: u32, what: &str) -> Result<Queueing, LabError> {
    let what = format!("{what}: read its queueing");
    Ok(match roots(rtnl, index, &what)? {
        None => Queueing::Other("no root qdisc reported".into()),
        Some(q) if q.kind == "noqueue" => Queueing::Default,
        Some(q) if q.kind == "netem" => {
            Queueing::Netem(Netem::decode(&q.options).map_err(decode(&what))?)
        }
        Some(q) => Queueing::Other(q.kind),
    })
}
