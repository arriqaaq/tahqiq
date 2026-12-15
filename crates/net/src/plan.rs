use crate::Endpoint;
use std::net::Ipv4Addr;
use types::{ClientId, NodeId};
pub const GATEWAY: Ipv4Addr = Ipv4Addr::new(169, 254, 0, 1);
pub const LAB: (Ipv4Addr, u8) = (Ipv4Addr::new(10, 76, 0, 0), 14);
pub const ENDPOINT_LINK: &str = "eth0";
pub const MAX_ID: u32 = 65_533;
pub const PROBE_PORT: u16 = 9;
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    #[error("{0} is beyond the address plan (ids 0 to {MAX_ID})")]
    TooLarge(Endpoint),
}
pub fn address(e: Endpoint) -> Result<Ipv4Addr, PlanError> {
    if e.id() > MAX_ID {
        return Err(PlanError::TooLarge(e));
    }
    let host = e.id() + 1;
    let net = if e.is_node() { 77 } else { 78 };
    let [_, _, hi, lo] = host.to_be_bytes();
    Ok(Ipv4Addr::new(10, net, hi, lo))
}
#[must_use]
pub fn endpoint(addr: Ipv4Addr) -> Option<Endpoint> {
    let [a, b, hi, lo] = addr.octets();
    if a != 10 {
        return None;
    }
    let host = u32::from(u16::from_be_bytes([hi, lo]));
    if host == 0 || host > MAX_ID + 1 {
        return None;
    }
    match b {
        77 => Some(Endpoint::Node(NodeId(host - 1))),
        78 => Some(Endpoint::Client(ClientId(host - 1))),
        _ => None,
    }
}
#[must_use]
pub fn hub_link(e: Endpoint) -> String {
    match e {
        Endpoint::Node(n) => format!("tqn{}", n.0),
        Endpoint::Client(c) => format!("tqc{}", c.0),
    }
}
#[must_use]
pub fn hub_link_endpoint(name: &str) -> Option<Endpoint> {
    let (kind, id) = (name.get(..3)?, name.get(3..)?);
    if id.is_empty()
        || !id.bytes().all(|b| b.is_ascii_digit())
        || (id.len() > 1 && id.starts_with('0'))
    {
        return None;
    }
    let id: u32 = id.parse().ok()?;
    match kind {
        "tqn" => Some(Endpoint::Node(NodeId(id))),
        "tqc" => Some(Endpoint::Client(ClientId(id))),
        _ => None,
    }
}
#[must_use]
pub fn in_lab(addr: Ipv4Addr) -> bool {
    let mask = u32::MAX << (32 - LAB.1);
    u32::from(addr) & mask == u32::from(LAB.0)
}
