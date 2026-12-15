use crate::template::{Context, Template, TemplateError};
use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::Path;
use types::{Endpoint, NodeId};
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Membership {
    members: BTreeMap<NodeId, Ipv4Addr>,
    next: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MembershipError {
    #[error(transparent)]
    Plan(#[from] net::PlanError),
    #[error("node {0} is not a member")]
    NotMember(NodeId),
    #[error("node {0} is the last member")]
    Last(NodeId),
    #[error("no node id left")]
    Exhausted,
}
impl Membership {
    pub fn new(nodes: u32) -> Result<Membership, MembershipError> {
        let mut members = BTreeMap::new();
        for n in 0..nodes {
            members.insert(NodeId(n), net::plan::address(Endpoint::Node(NodeId(n)))?);
        }
        Ok(Membership { members, next: nodes })
    }
    #[must_use]
    pub fn members(&self) -> &BTreeMap<NodeId, Ipv4Addr> {
        &self.members
    }
    #[must_use]
    pub fn contains(&self, node: NodeId) -> bool {
        self.members.contains_key(&node)
    }
    #[must_use]
    pub fn address(&self, node: NodeId) -> Option<Ipv4Addr> {
        self.members.get(&node).copied()
    }
    pub fn join(&mut self) -> Result<NodeId, MembershipError> {
        let id = NodeId(self.next);
        let addr = net::plan::address(Endpoint::Node(id))?;
        self.next = self.next.checked_add(1).ok_or(MembershipError::Exhausted)?;
        self.members.insert(id, addr);
        Ok(id)
    }
    pub fn leave(&mut self, node: NodeId) -> Result<(), MembershipError> {
        if !self.contains(node) {
            return Err(MembershipError::NotMember(node));
        }
        if self.members.len() == 1 {
            return Err(MembershipError::Last(node));
        }
        self.members.remove(&node);
        Ok(())
    }
    pub fn endpoints(&self, endpoint: &Template) -> Result<Vec<wire::Endpoint>, TemplateError> {
        self.members
            .keys()
            .map(|&node| {
                let (engine, buggify) = (wire::Value::Null, BTreeMap::new());
                let ctx = Context {
                    node,
                    data: Path::new(""),
                    members: &self.members,
                    endpoint,
                    engine: &engine,
                    buggify: &buggify,
                    seed: 0,
                };
                Ok(wire::Endpoint { node, addr: endpoint.render(&ctx)? })
            })
            .collect()
    }
}
#[must_use]
pub fn serving(detail: &wire::Value) -> Vec<NodeId> {
    let Some(map) = detail.as_map() else { return Vec::new() };
    map.iter()
        .find(|(k, _)| k.as_text() == Some("serving"))
        .and_then(|(_, v)| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_integer().and_then(|i| u32::try_from(i128::from(i)).ok()))
                .map(NodeId)
                .collect()
        })
        .unwrap_or_default()
}
