use crate::act::FaultCall;
use disk::policy::OpCtx;
use random::{Choices, Stream};
use std::collections::BTreeMap;
#[must_use]
pub fn op_key(ctx: &OpCtx) -> String {
    format!("{}/{:?}/{}/{}", ctx.incarnation, ctx.key.op, ctx.key.nth, ctx.key.path)
}
#[must_use]
pub fn at_op(root: &Stream, ctx: &OpCtx) -> Choices {
    Choices::live(root.fork(&op_key(ctx)))
}
#[derive(Debug, Clone)]
pub struct Calls {
    root: Stream,
    made: BTreeMap<&'static str, u64>,
}
impl Calls {
    #[must_use]
    pub fn new(root: Stream) -> Calls {
        Calls { root, made: BTreeMap::new() }
    }
    pub fn next(&mut self, call: &FaultCall) -> Choices {
        let n = self.made.entry(call.kind()).or_default();
        let at = self.root.fork(call.kind()).fork(&n.to_string());
        *n += 1;
        Choices::live(at)
    }
}
#[derive(Debug, Clone)]
pub struct ByName<K: Ord + Copy + std::fmt::Debug> {
    root: Stream,
    by: BTreeMap<K, Choices>,
}
impl<K: Ord + Copy + std::fmt::Debug> ByName<K> {
    #[must_use]
    pub fn new(root: Stream) -> ByName<K> {
        ByName { root, by: BTreeMap::new() }
    }
    pub fn of(&mut self, k: K) -> &mut Choices {
        let root = &self.root;
        self.by.entry(k).or_insert_with(|| Choices::live(root.fork(&format!("{k:?}"))))
    }
}
