use std::collections::BTreeSet;
use wire::{ControlKind, Hello, Init, OpKind, Value, names};
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Finding {
    pub(crate) rule: Option<&'static str>,
    pub(crate) detail: String,
}
impl Finding {
    fn rule(rule: &'static str, detail: String) -> Finding {
        Finding { rule: Some(rule), detail }
    }
    fn warn(detail: String) -> Finding {
        Finding { rule: None, detail }
    }
}
pub(crate) const REQUIRED: [&str; 14] = [
    "wire",
    "pid",
    "product",
    "version",
    "capabilities",
    "contract",
    "options",
    "refusals",
    "file_classes",
    "maintenance",
    "option_ranges",
    "can_abandon",
    "retries",
    "log_patterns",
];
pub(crate) fn missing_fields(payload: &[u8]) -> Vec<&'static str> {
    let Ok(v) = wire::decode::<Value>(payload) else { return Vec::new() };
    let Some(map) = v.as_map() else { return Vec::new() };
    let present: BTreeSet<&str> = map.iter().filter_map(|(k, _)| k.as_text()).collect();
    REQUIRED.into_iter().filter(|f| !present.contains(f)).collect()
}
pub(crate) fn check(hello: &Hello, payload: &[u8], init: &Init, pid: u32) -> Vec<Finding> {
    let mut out = Vec::new();
    if let Err(m) = wire::negotiate(init.wire, hello.wire) {
        out.push(Finding::rule("version", format!("{m}: the majors must match")));
    }
    buggify(hello, init, &mut out);
    refusals(hello, &mut out);
    capabilities(hello, payload, &mut out);
    if hello.pid != pid {
        out.push(Finding::warn(format!(
            "hello.pid is {}, but the process launched is {pid} (a wrapper script?): the harness \
             names the driver by the pid it launched",
            hello.pid
        )));
    }
    if hello.product.is_empty() || hello.version.is_empty() {
        out.push(Finding::warn("hello.product or hello.version is empty".into()));
    }
    contract(hello, &mut out);
    maintenance(hello, &mut out);
    file_classes(hello, &mut out);
    out
}
fn buggify(hello: &Hello, init: &Init, out: &mut Vec<Finding>) {
    if let Some(w) = hello.buggify.windows(2).find(|w| w[0] >= w[1]) {
        let what = if w[0] == w[1] { "lists a name twice" } else { "is not sorted" };
        out.push(Finding::rule(
            "hello-buggify-known",
            format!("hello.buggify {what} ({:?} then {:?}): {:?}", w[0], w[1], hello.buggify),
        ));
    }
    for name in init.buggify.keys() {
        if !hello.buggify.contains(name) {
            out.push(Finding::rule(
                "hello-buggify-known",
                format!(
                    "init enables the planted defect {name:?}, which hello.buggify does not \
                     list; the driver answered hello instead of failing, so a control would run \
                     planting nothing"
                ),
            ));
        }
    }
}
fn refusals(hello: &Hello, out: &mut Vec<Finding>) {
    let mut seen = BTreeSet::new();
    for r in &hello.refusals {
        if names::is_reserved(&r.name) {
            out.push(Finding::rule(
                "declared-refusals",
                format!("hello.refusals declares {:?}, a reserved name no driver declares", r.name),
            ));
        }
        if !seen.insert(r.name.as_str()) {
            out.push(Finding::rule(
                "declared-refusals",
                format!("hello.refusals declares {:?} twice", r.name),
            ));
        }
    }
}
fn capabilities(hello: &Hello, payload: &[u8], out: &mut Vec<Finding>) {
    let caps = &hello.capabilities;
    for op in caps.autocommit.iter().filter(|op| !op.is_data()) {
        out.push(Finding::rule(
            "autocommit",
            format!(
                "capabilities.autocommit lists {op}, which manages transactions: only data \
                 operations run outside one"
            ),
        ));
    }
    let has = |k: OpKind| caps.ops.contains(&k);
    if !caps.ops.is_empty() && !has(OpKind::Begin) {
        out.push(Finding::warn(
            "capabilities.ops lists operations but not begin, so no transaction can start".into(),
        ));
    }
    if has(OpKind::Begin) && caps.modes.is_empty() {
        out.push(Finding::warn("begin is declared but capabilities.modes is empty".into()));
    }
    if has(OpKind::Begin) && !(has(OpKind::Commit) || has(OpKind::Abort) || has(OpKind::Publish)) {
        out.push(Finding::warn(
            "begin is declared but nothing ends a transaction (commit, abort or publish)".into(),
        ));
    }
    if !caps.modes.is_empty() && !has(OpKind::Begin) {
        out.push(Finding::warn("capabilities.modes is not empty but begin is not declared".into()));
    }
    for c in [ControlKind::Open, ControlKind::Shutdown] {
        if caps.controls.contains(&c) {
            out.push(Finding::warn(format!(
                "capabilities.controls lists {c:?}, which every driver serves undeclared"
            )));
        }
    }
    let raw = wire::decode::<Value>(payload).ok();
    let lists = raw.as_ref().and_then(|v| entry(v, "capabilities")).and_then(Value::as_map);
    for (k, v) in lists.into_iter().flatten() {
        let (Some(name), Some(items)) = (k.as_text(), v.as_array()) else { continue };
        let mut seen = BTreeSet::new();
        for item in items {
            let text = wire::diag::diagnostic(item);
            if !seen.insert(text.clone()) {
                out.push(Finding::warn(format!(
                    "capabilities.{name} lists {text} twice: each list is a set"
                )));
            }
        }
    }
}
fn contract(hello: &Hello, out: &mut Vec<Finding>) {
    let c = &hello.contract;
    for mode in &hello.capabilities.modes {
        if c.model(mode).is_none() {
            out.push(Finding::warn(format!(
                "mode {mode:?} has no consistency clause in the contract, so it promises nothing"
            )));
        }
    }
    if !hello.capabilities.autocommit.is_empty() && c.model("autocommit").is_none() {
        out.push(Finding::warn(
            "operations are served as autocommit but the contract has no clause for the mode \
             \"autocommit\", under which they are checked"
                .into(),
        ));
    }
}
fn maintenance(hello: &Hello, out: &mut Vec<Finding>) {
    let declared = hello.capabilities.controls.contains(&ControlKind::Maintain);
    if declared && hello.maintenance.is_empty() {
        out.push(Finding::warn("maintain is declared but hello.maintenance is empty".into()));
    }
    if !declared && !hello.maintenance.is_empty() {
        out.push(Finding::warn(format!(
            "hello.maintenance lists {:?} but the maintain control is not declared",
            hello.maintenance
        )));
    }
}
fn file_classes(hello: &Hello, out: &mut Vec<Finding>) {
    for fc in &hello.file_classes {
        let g = &fc.glob;
        if fc.class.0.is_empty()
            || g.is_empty()
            || g.starts_with('/')
            || g.contains('\\')
            || g.split('/').any(|s| s == "..")
        {
            out.push(Finding::warn(format!(
                "file class {:?} has the glob {g:?}: a glob is relative to data_dir, with / \
                 separators and no ..",
                fc.class.0
            )));
        }
    }
}
fn entry<'v>(v: &'v Value, key: &str) -> Option<&'v Value> {
    v.as_map()?.iter().find(|(k, _)| k.as_text() == Some(key)).map(|(_, v)| v)
}
