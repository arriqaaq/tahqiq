use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::Path;
use types::NodeId;
#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Text(String),
    Node,
    Data,
    Addr,
    ClientAddr,
    List { others: bool, item: Vec<Word> },
    Engine(String),
    Buggify,
    Seed,
}
#[derive(Debug, Clone, PartialEq, Eq)]
enum Word {
    Text(String),
    Node,
    Addr,
    ClientAddr,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    source: String,
    parts: Vec<Part>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    Server,
    Endpoint,
}
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("template {template:?}: {why}")]
pub struct TemplateError {
    pub template: String,
    pub why: String,
}
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    pub engine: &'a wire::Value,
    pub buggify: &'a BTreeMap<String, f64>,
    pub seed: u64,
    pub node: NodeId,
    pub data: &'a Path,
    pub members: &'a BTreeMap<NodeId, Ipv4Addr>,
    pub endpoint: &'a Template,
}
fn word(name: &str) -> Option<Word> {
    match name {
        "node" => Some(Word::Node),
        "addr" => Some(Word::Addr),
        "client_addr" => Some(Word::ClientAddr),
        _ => None,
    }
}
fn item(text: &str) -> Vec<Word> {
    let mut out: Vec<Word> = Vec::new();
    let mut literal = String::new();
    let mut chars = text.char_indices().peekable();
    while let Some(&(i, c)) = chars.peek() {
        if c.is_alphanumeric() || c == '_' {
            let mut end = i;
            while let Some(&(j, d)) = chars.peek() {
                if d.is_alphanumeric() || d == '_' {
                    end = j + d.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            let w = &text[i..end];
            match word(w) {
                Some(placeholder) => {
                    if !literal.is_empty() {
                        out.push(Word::Text(std::mem::take(&mut literal)));
                    }
                    out.push(placeholder);
                }
                None => literal.push_str(w),
            }
        } else {
            literal.push(c);
            chars.next();
        }
    }
    if !literal.is_empty() {
        out.push(Word::Text(literal));
    }
    out
}
impl Template {
    pub fn parse(source: &str, usage: Use) -> Result<Template, TemplateError> {
        let err = |why: String| TemplateError { template: source.to_string(), why };
        let mut parts = Vec::new();
        let mut text = String::new();
        let mut rest = source;
        while let Some(i) = rest.find(['{', '}']) {
            text.push_str(&rest[..i]);
            let tail = &rest[i..];
            if tail.starts_with("{{") || tail.starts_with("}}") {
                text.push_str(&tail[..1]);
                rest = &tail[2..];
                continue;
            }
            if tail.starts_with('}') {
                return Err(err("a `}` without its `{` (write `}}` for a brace)".into()));
            }
            let close = tail.find('}').ok_or_else(|| err("a `{` without its `}`".into()))?;
            let inside = &tail[1..close];
            if inside.contains('{') {
                return Err(err(format!("a `{{` inside the placeholder {{{inside}}}")));
            }
            let part = match inside.split_once(':') {
                Some(("peers", it)) => Part::List { others: true, item: item(it) },
                Some(("nodes", it)) => Part::List { others: false, item: item(it) },
                Some(("engine", name)) => {
                    let ok = !name.is_empty()
                        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
                    if !ok {
                        return Err(err(format!("{{engine:{name}}}: an option's name")));
                    }
                    Part::Engine(name.to_string())
                }
                Some((name, _)) => {
                    return Err(err(format!("no list named {name:?} (peers, nodes)")));
                }
                None => match inside {
                    "node" => Part::Node,
                    "data" => Part::Data,
                    "addr" => Part::Addr,
                    "client_addr" => Part::ClientAddr,
                    "buggify" => Part::Buggify,
                    "seed" => Part::Seed,
                    _ => {
                        return Err(err(format!(
                            "no placeholder {{{inside}}} (node, data, addr, client_addr, \
                             peers:ITEM, nodes:ITEM, engine:NAME, buggify, seed)"
                        )));
                    }
                },
            };
            if let Part::List { item, .. } = &part
                && !item.iter().any(|w| !matches!(w, Word::Text(_)))
            {
                return Err(err(format!("the list {{{inside}}} names nothing of its nodes")));
            }
            if usage == Use::Endpoint && !matches!(part, Part::Node | Part::Addr) {
                return Err(err(format!(
                    "a client endpoint may use only {{node}} and {{addr}}, not {{{inside}}}"
                )));
            }
            if !text.is_empty() {
                parts.push(Part::Text(std::mem::take(&mut text)));
            }
            parts.push(part);
            rest = &tail[close + 1..];
        }
        text.push_str(rest);
        if !text.is_empty() {
            parts.push(Part::Text(text));
        }
        Ok(Template { source: source.to_string(), parts })
    }
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }
    #[must_use]
    pub fn uses_membership(&self) -> bool {
        self.parts.iter().any(|p| matches!(p, Part::List { .. }))
    }
    pub fn render(&self, ctx: &Context<'_>) -> Result<String, TemplateError> {
        let err = |why: String| TemplateError { template: self.source.clone(), why };
        let addr_of = |n: NodeId| {
            ctx.members.get(&n).copied().ok_or_else(|| err(format!("node {n} has no address")))
        };
        let endpoint_of = |n: NodeId| -> Result<String, TemplateError> {
            let own = Context { node: n, ..*ctx };
            ctx.endpoint.render(&own)
        };
        let mut out = String::new();
        for p in &self.parts {
            match p {
                Part::Text(t) => out.push_str(t),
                Part::Node => out.push_str(&ctx.node.to_string()),
                Part::Data => {
                    out.push_str(
                        ctx.data
                            .to_str()
                            .ok_or_else(|| err(format!("{} is not text", ctx.data.display())))?,
                    );
                }
                Part::Addr => out.push_str(&addr_of(ctx.node)?.to_string()),
                Part::ClientAddr => out.push_str(&endpoint_of(ctx.node)?),
                Part::Engine(name) => {
                    let v = ctx
                        .engine
                        .as_map()
                        .and_then(|m| m.iter().find(|(k, _)| k.as_text() == Some(name)))
                        .map(|(_, v)| v)
                        .ok_or_else(|| err(format!("[target.engine] has no option {name:?}")))?;
                    out.push_str(&scalar(v).ok_or_else(|| {
                        err(format!("option {name:?} is not a string, number or boolean"))
                    })?);
                }
                Part::Buggify => {
                    let items: Vec<String> =
                        ctx.buggify.iter().map(|(n, r)| format!("{n}={r}")).collect();
                    out.push_str(&items.join(","));
                }
                Part::Seed => out.push_str(&ctx.seed.to_string()),
                Part::List { others, item } => {
                    let mut first = true;
                    for (&n, &a) in ctx.members {
                        if *others && n == ctx.node {
                            continue;
                        }
                        if !first {
                            out.push(',');
                        }
                        first = false;
                        for w in item {
                            match w {
                                Word::Text(t) => out.push_str(t),
                                Word::Node => out.push_str(&n.to_string()),
                                Word::Addr => out.push_str(&a.to_string()),
                                Word::ClientAddr => out.push_str(&endpoint_of(n)?),
                            }
                        }
                    }
                }
            }
        }
        Ok(out)
    }
}
fn scalar(v: &wire::Value) -> Option<String> {
    if let Some(t) = v.as_text() {
        return Some(t.to_string());
    }
    if let Some(i) = v.as_integer() {
        return Some(i128::from(i).to_string());
    }
    if let Some(f) = v.as_float() {
        return Some(f.to_string());
    }
    v.as_bool().map(|b| b.to_string())
}
