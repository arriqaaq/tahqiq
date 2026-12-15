use super::{
    Builder, Malformed, NLM_F_ACK, NLM_F_CREATE, NLM_F_DUMP, NLM_F_EXCL, NLM_F_REPLACE,
    NLM_F_REQUEST, as_str, as_u32, attrs, find,
};
use std::net::Ipv4Addr;
pub(crate) const RTM_NEWLINK: u16 = 16;
pub(crate) const RTM_DELLINK: u16 = 17;
pub(crate) const RTM_GETLINK: u16 = 18;
pub(crate) const RTM_NEWADDR: u16 = 20;
pub(crate) const RTM_NEWROUTE: u16 = 24;
pub(crate) const RTM_GETROUTE: u16 = 26;
pub(crate) const RTM_NEWRULE: u16 = 32;
pub(crate) const RTM_DELRULE: u16 = 33;
pub(crate) const RTM_GETRULE: u16 = 34;
pub(crate) const RTM_NEWQDISC: u16 = 36;
pub(crate) const RTM_DELQDISC: u16 = 37;
pub(crate) const RTM_GETQDISC: u16 = 38;
const AF_UNSPEC: u8 = 0;
const AF_INET: u8 = 2;
const IFF_UP: u32 = 1;
const IFLA_IFNAME: u16 = 3;
const IFLA_LINKINFO: u16 = 18;
const IFLA_AF_SPEC: u16 = 26;
const IFLA_NET_NS_FD: u16 = 28;
const IFLA_INFO_KIND: u16 = 1;
const IFLA_INFO_DATA: u16 = 2;
const VETH_INFO_PEER: u16 = 1;
const IFLA_INET_CONF: u16 = 1;
pub(crate) const DEVCONF_FORWARDING: u16 = 1;
const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const RTA_DST: u16 = 1;
const RTA_SRC: u16 = 2;
const RTA_IIF: u16 = 3;
const RTA_OIF: u16 = 4;
const RTA_GATEWAY: u16 = 5;
const RTA_TABLE: u16 = 15;
pub(crate) const TABLE_MAIN: u32 = 254;
pub(crate) const PROTO_STATIC: u8 = 4;
pub(crate) const SCOPE_UNIVERSE: u8 = 0;
pub(crate) const SCOPE_LINK: u8 = 253;
const RTN_UNICAST: u8 = 1;
const FRA_DST: u16 = 1;
const FRA_IIFNAME: u16 = 3;
const FRA_PRIORITY: u16 = 6;
const FRA_TABLE: u16 = 15;
const FRA_PROTOCOL: u16 = 21;
pub(crate) const FR_ACT_TO_TBL: u8 = 1;
pub(crate) const FR_ACT_BLACKHOLE: u8 = 6;
pub(crate) const FR_ACT_PROHIBIT: u8 = 8;
const TCA_KIND: u16 = 1;
const TCA_OPTIONS: u16 = 2;
const TCA_STATS2: u16 = 7;
const TCA_STATS_QUEUE: u16 = 3;
pub(crate) const TC_H_ROOT: u32 = 0xffff_ffff;
fn ifinfomsg(index: u32, flags: u32, change: u32) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[0] = AF_UNSPEC;
    b[4..8].copy_from_slice(&index.to_ne_bytes());
    b[8..12].copy_from_slice(&flags.to_ne_bytes());
    b[12..16].copy_from_slice(&change.to_ne_bytes());
    b
}
fn rtmsg(dst_len: u8, src_len: u8, table: u8, protocol: u8, scope: u8, kind: u8) -> [u8; 12] {
    [AF_INET, dst_len, src_len, 0, table, protocol, scope, kind, 0, 0, 0, 0]
}
fn fib_rule_hdr(dst_len: u8, action: u8) -> [u8; 12] {
    [AF_INET, dst_len, 0, 0, 0, 0, 0, action, 0, 0, 0, 0]
}
fn tcmsg(index: u32, handle: u32, parent: u32) -> [u8; 20] {
    let mut b = [0u8; 20];
    b[4..8].copy_from_slice(&index.to_ne_bytes());
    b[8..12].copy_from_slice(&handle.to_ne_bytes());
    b[12..16].copy_from_slice(&parent.to_ne_bytes());
    b
}
const DO: u16 = NLM_F_REQUEST | NLM_F_ACK;
const ADD: u16 = DO | NLM_F_CREATE | NLM_F_EXCL;
pub(crate) fn new_veth(name: &str, peer: &str, peer_ns: u32) -> Builder {
    let mut b = Builder::new(RTM_NEWLINK, ADD);
    b.fixed(&ifinfomsg(0, 0, 0)).str(IFLA_IFNAME, name);
    let info = b.begin(IFLA_LINKINFO, true);
    b.str(IFLA_INFO_KIND, "veth");
    let data = b.begin(IFLA_INFO_DATA, true);
    let p = b.begin(VETH_INFO_PEER, false);
    b.fixed(&ifinfomsg(0, 0, 0)).str(IFLA_IFNAME, peer).u32(IFLA_NET_NS_FD, peer_ns);
    b.end(p);
    b.end(data);
    b.end(info);
    b
}
pub(crate) fn set_up(index: u32) -> Builder {
    let mut b = Builder::new(RTM_NEWLINK, DO);
    b.fixed(&ifinfomsg(index, IFF_UP, IFF_UP));
    b
}
pub(crate) fn set_inet_conf(index: u32, conf: &[(u16, u32)]) -> Builder {
    let mut b = Builder::new(RTM_NEWLINK, DO);
    b.fixed(&ifinfomsg(index, 0, 0));
    let spec = b.begin(IFLA_AF_SPEC, true);
    let inet = b.begin(u16::from(AF_INET), true);
    let c = b.begin(IFLA_INET_CONF, true);
    for &(id, v) in conf {
        b.u32(id, v);
    }
    b.end(c);
    b.end(inet);
    b.end(spec);
    b
}
pub(crate) fn get_link(name: &str) -> Builder {
    let mut b = Builder::new(RTM_GETLINK, DO);
    b.fixed(&ifinfomsg(0, 0, 0)).str(IFLA_IFNAME, name);
    b
}
pub(crate) fn del_link(name: &str) -> Builder {
    let mut b = Builder::new(RTM_DELLINK, DO);
    b.fixed(&ifinfomsg(0, 0, 0)).str(IFLA_IFNAME, name);
    b
}
pub(crate) fn new_addr(index: u32, addr: Ipv4Addr) -> Builder {
    let mut b = Builder::new(RTM_NEWADDR, ADD);
    let mut h = [AF_INET, 32, 0, SCOPE_UNIVERSE, 0, 0, 0, 0];
    h[4..8].copy_from_slice(&index.to_ne_bytes());
    b.fixed(&h).attr(IFA_LOCAL, &addr.octets()).attr(IFA_ADDRESS, &addr.octets());
    b
}
pub(crate) fn new_route(
    dst: Ipv4Addr,
    len: u8,
    oif: u32,
    gateway: Option<Ipv4Addr>,
    scope: u8,
) -> Builder {
    let mut b = Builder::new(RTM_NEWROUTE, ADD);
    b.fixed(&rtmsg(len, 0, 254, PROTO_STATIC, scope, RTN_UNICAST))
        .attr(RTA_DST, &dst.octets())
        .u32(RTA_OIF, oif);
    if let Some(g) = gateway {
        b.attr(RTA_GATEWAY, &g.octets());
    }
    b
}
pub(crate) fn get_route(dst: Ipv4Addr, from: Option<(Ipv4Addr, u32)>) -> Builder {
    let mut b = Builder::new(RTM_GETROUTE, DO);
    let src_len = if from.is_some() { 32 } else { 0 };
    b.fixed(&rtmsg(32, src_len, 0, 0, 0, 0)).attr(RTA_DST, &dst.octets());
    if let Some((src, iif)) = from {
        b.attr(RTA_SRC, &src.octets()).u32(RTA_IIF, iif);
    }
    b
}
pub(crate) fn dump_routes() -> Builder {
    let mut b = Builder::new(RTM_GETROUTE, NLM_F_REQUEST | NLM_F_DUMP);
    b.fixed(&rtmsg(0, 0, 0, 0, 0, 0));
    b
}
fn rule(ty: u16, flags: u16, r: &Rule) -> Builder {
    let mut b = Builder::new(ty, flags);
    b.fixed(&fib_rule_hdr(r.dst_len, r.action)).u32(FRA_PRIORITY, r.priority);
    if let Some(iif) = &r.iif {
        b.str(FRA_IIFNAME, iif);
    }
    if let Some(dst) = r.dst {
        b.attr(FRA_DST, &dst.octets());
    }
    if r.table != 0 {
        b.u32(FRA_TABLE, r.table);
    }
    b.u8(FRA_PROTOCOL, r.protocol);
    b
}
pub(crate) fn new_rule(r: &Rule) -> Builder {
    rule(RTM_NEWRULE, ADD, r)
}
pub(crate) fn del_rule(r: &Rule) -> Builder {
    rule(RTM_DELRULE, DO, r)
}
pub(crate) fn dump_rules() -> Builder {
    let mut b = Builder::new(RTM_GETRULE, NLM_F_REQUEST | NLM_F_DUMP);
    b.fixed(&fib_rule_hdr(0, 0));
    b
}
pub(crate) fn set_root_qdisc(index: u32, kind: &str, options: &[u8]) -> Builder {
    let mut b = Builder::new(RTM_NEWQDISC, DO | NLM_F_CREATE | NLM_F_REPLACE);
    b.fixed(&tcmsg(index, 0x0001_0000, TC_H_ROOT)).str(TCA_KIND, kind);
    b.attr(TCA_OPTIONS, options);
    b
}
pub(crate) fn del_root_qdisc(index: u32) -> Builder {
    let mut b = Builder::new(RTM_DELQDISC, DO);
    b.fixed(&tcmsg(index, 0, TC_H_ROOT));
    b
}
pub(crate) fn dump_qdiscs(index: u32) -> Builder {
    let mut b = Builder::new(RTM_GETQDISC, NLM_F_REQUEST | NLM_F_DUMP);
    b.fixed(&tcmsg(index, 0, 0));
    b
}
fn ipv4(p: &[u8]) -> Result<Ipv4Addr, Malformed> {
    let b: [u8; 4] = p.try_into().map_err(|_| Malformed("IPv4 address"))?;
    Ok(Ipv4Addr::from(b))
}
fn u32_at(p: &[u8], at: usize) -> Result<u32, Malformed> {
    let b = p.get(at..at + 4).ok_or(Malformed("structure"))?;
    Ok(u32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Link {
    pub(crate) index: u32,
    pub(crate) name: String,
    pub(crate) up: bool,
    pub(crate) forwarding: Option<u32>,
}
impl Link {
    pub(crate) fn decode(p: &[u8]) -> Result<Link, Malformed> {
        let index = u32_at(p, 4)?;
        let flags = u32_at(p, 8)?;
        let attrs = p.get(16..).ok_or(Malformed("ifinfomsg"))?;
        let name = as_str(find(attrs, IFLA_IFNAME)?.ok_or(Malformed("link without a name"))?)?;
        let mut forwarding = None;
        if let Some(spec) = find(attrs, IFLA_AF_SPEC)?
            && let Some(inet) = find(spec, u16::from(AF_INET))?
            && let Some(conf) = find(inet, IFLA_INET_CONF)?
        {
            let at = (usize::from(DEVCONF_FORWARDING) - 1) * 4;
            forwarding = Some(u32_at(conf, at)?);
        }
        Ok(Link { index, name: name.to_string(), up: flags & IFF_UP != 0, forwarding })
    }
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Route {
    pub(crate) table: u32,
    pub(crate) dst: Option<Ipv4Addr>,
    pub(crate) dst_len: u8,
    pub(crate) kind: u8,
    pub(crate) scope: u8,
    pub(crate) protocol: u8,
    pub(crate) oif: Option<u32>,
    pub(crate) gateway: Option<Ipv4Addr>,
}
impl Route {
    pub(crate) fn decode(p: &[u8]) -> Result<Route, Malformed> {
        let h = p.get(..12).ok_or(Malformed("rtmsg"))?;
        let mut r = Route {
            table: u32::from(h[4]),
            dst: None,
            dst_len: h[1],
            kind: h[7],
            scope: h[6],
            protocol: h[5],
            oif: None,
            gateway: None,
        };
        for a in attrs(&p[12..]) {
            let (ty, v) = a?;
            match ty {
                RTA_DST => r.dst = Some(ipv4(v)?),
                RTA_OIF => r.oif = Some(as_u32(v)?),
                RTA_GATEWAY => r.gateway = Some(ipv4(v)?),
                RTA_TABLE => r.table = as_u32(v)?,
                _ => {}
            }
        }
        Ok(r)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Rule {
    pub(crate) priority: u32,
    pub(crate) iif: Option<String>,
    pub(crate) dst: Option<Ipv4Addr>,
    pub(crate) dst_len: u8,
    pub(crate) action: u8,
    pub(crate) table: u32,
    pub(crate) protocol: u8,
}
impl Rule {
    pub(crate) fn decode(p: &[u8]) -> Result<Rule, Malformed> {
        let h = p.get(..12).ok_or(Malformed("fib_rule_hdr"))?;
        let mut r = Rule {
            priority: 0,
            iif: None,
            dst: None,
            dst_len: h[1],
            action: h[7],
            table: u32::from(h[4]),
            protocol: 0,
        };
        for a in attrs(&p[12..]) {
            let (ty, v) = a?;
            match ty {
                FRA_PRIORITY => r.priority = as_u32(v)?,
                FRA_IIFNAME => r.iif = Some(as_str(v)?.to_string()),
                FRA_DST => r.dst = Some(ipv4(v)?),
                FRA_TABLE => r.table = as_u32(v)?,
                FRA_PROTOCOL => {
                    r.protocol = *v.first().ok_or(Malformed("rule protocol"))?;
                }
                _ => {}
            }
        }
        Ok(r)
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Qdisc {
    pub(crate) index: u32,
    pub(crate) handle: u32,
    pub(crate) parent: u32,
    pub(crate) kind: String,
    pub(crate) options: Vec<u8>,
    pub(crate) drops: Option<u32>,
}
impl Qdisc {
    pub(crate) fn decode(p: &[u8]) -> Result<Qdisc, Malformed> {
        let mut q = Qdisc {
            index: u32_at(p, 4)?,
            handle: u32_at(p, 8)?,
            parent: u32_at(p, 12)?,
            kind: String::new(),
            options: Vec::new(),
            drops: None,
        };
        for a in attrs(p.get(20..).ok_or(Malformed("tcmsg"))?) {
            let (ty, v) = a?;
            match ty {
                TCA_KIND => q.kind = as_str(v)?.to_string(),
                TCA_OPTIONS => q.options = v.to_vec(),
                TCA_STATS2 => {
                    if let Some(queue) = find(v, TCA_STATS_QUEUE)? {
                        q.drops = Some(u32_at(queue, 8)?);
                    }
                }
                _ => {}
            }
        }
        Ok(q)
    }
}
