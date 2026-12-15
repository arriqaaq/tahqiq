pub mod findings;
pub mod journal;
pub mod linear;
pub mod load;
pub mod logs;
pub mod network;
pub mod properties;
pub mod reproduction;
pub mod summary;
pub mod timeline;
use crate::html::Html;
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Cell {
    Text(String),
    Bytes(Vec<u8>),
    Num(u64),
    Shown(crate::facts::Text),
}
impl From<crate::facts::Text> for Cell {
    fn from(t: crate::facts::Text) -> Cell {
        Cell::Shown(t)
    }
}
impl From<String> for Cell {
    fn from(s: String) -> Cell {
        Cell::Text(s)
    }
}
impl From<&str> for Cell {
    fn from(s: &str) -> Cell {
        Cell::Text(s.to_string())
    }
}
impl From<u64> for Cell {
    fn from(n: u64) -> Cell {
        Cell::Num(n)
    }
}
pub(crate) fn table(h: &mut Html, head: &[&str], rows: &[Vec<Cell>]) {
    h.el("table", &[], |h| {
        h.el("thead", &[], |h| {
            h.el("tr", &[], |h| {
                for c in head {
                    h.leaf("th", &[], c);
                }
            });
        });
        h.el("tbody", &[], |h| {
            for row in rows {
                h.el("tr", &[], |h| {
                    for c in row {
                        match c {
                            Cell::Text(t) => h.leaf("td", &[], t),
                            Cell::Bytes(b) => {
                                h.el("td", &[("class", "mono")], |h| h.bytes(b));
                            }
                            Cell::Num(n) => {
                                h.leaf("td", &[("class", "n")], &n.to_string());
                            }
                            Cell::Shown(t) => h.leaf_bytes("td", &[], t.as_bytes()),
                        }
                    }
                });
            }
        });
    });
}
pub(crate) fn note(h: &mut Html, s: &str) {
    h.leaf("p", &[("class", "muted")], s);
}
pub(crate) fn key(k: &history::Key) -> String {
    String::from_utf8_lossy(&k.0).into_owned()
}
pub(crate) fn op_name(invoke: u64) -> String {
    format!("op {invoke}")
}
pub(crate) fn place(facts: &crate::facts::Facts, at: u64) -> Option<u64> {
    (at > 0 || facts.ops.first().is_some_and(|o| o.invoke == 0)).then_some(at)
}
