pub mod campaign;
pub mod escape;
pub mod facts;
pub mod html;
pub mod records;
pub mod sections;
pub mod svg;
pub use facts::Facts;
pub use html::Html;
pub use records::Records;
use serde::Serialize;
use std::path::Path;
pub const FORMAT: u32 = 1;
pub const HTML_FILE: &str = "report.html";
pub const JSON_FILE: &str = "report.json";
pub const BUDGET: usize = 5 * 1024 * 1024;
pub const SHARES: [(&str, usize); 10] = [
    ("summary", 128 * 1024),
    ("findings", 1536 * 1024),
    ("linear", 1280 * 1024),
    ("reproduction", 64 * 1024),
    ("timeline", 768 * 1024),
    ("load", 384 * 1024),
    ("properties", 192 * 1024),
    ("journal", 192 * 1024),
    ("network", 192 * 1024),
    ("logs", 128 * 1024 + 128 * 1024),
];
pub const TABLE_ROWS: usize = 500;
#[must_use]
pub fn json(v: &impl Serialize) -> serde_json::Value {
    serde_json::to_value(v)
        .unwrap_or_else(|e| serde_json::json!({ "error" : format!("not serializable: {e}") }))
}
fn share(id: &str) -> usize {
    SHARES.iter().find(|(s, _)| *s == id).map_or(128 * 1024, |(_, n)| *n)
}
#[derive(Debug)]
pub struct Part {
    pub data: serde_json::Value,
    pub body: Html,
}
pub trait Section {
    fn id(&self) -> &'static str;
    fn title(&self) -> &'static str;
    fn build(&self, r: &Records, f: &Facts) -> Option<Part>;
}
#[must_use]
pub fn sections() -> Vec<Box<dyn Section>> {
    vec![
        Box::new(sections::summary::Summary),
        Box::new(sections::findings::Findings),
        Box::new(sections::linear::Linear),
        Box::new(sections::reproduction::Reproduction),
        Box::new(sections::timeline::Timeline),
        Box::new(sections::load::Load),
        Box::new(sections::properties::Properties),
        Box::new(sections::journal::Journals),
        Box::new(sections::network::Network),
        Box::new(sections::logs::Logs),
    ]
}
#[derive(Debug, Serialize)]
struct JsonSection<'a> {
    id: &'a str,
    title: &'a str,
    data: serde_json::Value,
}
#[derive(Debug, Serialize)]
struct JsonReport<'a> {
    format: u32,
    run: &'a str,
    sections: Vec<JsonSection<'a>>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub html: String,
    pub json: String,
}
const STYLE: &str = include_str!("style.css");
#[must_use]
pub fn render(r: &Records) -> Rendered {
    let facts = Facts::of(&r.history);
    let built: Vec<(Box<dyn Section>, Part)> = sections()
        .into_iter()
        .filter_map(|s| {
            let mut p = s.build(r, &facts)?;
            let limit = share(s.id());
            if p.body.len() > limit {
                let mut h = Html::new();
                h.leaf(
                    "p",
                    &[("class", "bad")],
                    &format!(
                        "This section drew {} bytes, more than its share of the page ({} bytes \
                         of {BUDGET}); it is left out here, and what it drew is in report.json.",
                        p.body.len(),
                        limit
                    ),
                );
                p.body = h;
            }
            Some((s, p))
        })
        .collect();
    let parts: Vec<(&'static str, &'static str, &Part)> =
        built.iter().map(|(s, p)| (s.id(), s.title(), p)).collect();
    let html = frame(&format!("Tahqiq run {}", r.name), &format!("Run {}", r.name), &parts);
    let json = JsonReport {
        format: FORMAT,
        run: &r.name,
        sections: built
            .iter()
            .map(|(s, p)| JsonSection { id: s.id(), title: s.title(), data: p.data.clone() })
            .collect(),
    };
    let json = serde_json::to_string_pretty(&json).unwrap_or_else(|e| {
        format!("{{\"format\": {FORMAT}, \"error\": {:?}}}", format!("not serializable: {e}"))
    }) + "\n";
    Rendered { html, json }
}
pub(crate) fn frame(
    title: &str,
    heading: &str,
    parts: &[(&'static str, &'static str, &Part)],
) -> String {
    let mut h = Html::new();
    h.own("<!DOCTYPE html>\n");
    h.el("html", &[("lang", "en"), ("xmlns", "http://www.w3.org/1999/xhtml")], |h| {
        h.el("head", &[], |h| {
            h.void("meta", &[("charset", "utf-8")]);
            h.void(
                "meta",
                &[("name", "viewport"), ("content", "width=device-width, initial-scale=1")],
            );
            h.leaf("title", &[], title);
            h.el("style", &[], |h| h.own(STYLE));
        });
        h.el("body", &[], |h| {
            h.el("header", &[], |h| {
                h.leaf("h1", &[], heading);
                h.el("nav", &[], |h| {
                    for (id, t, _) in parts {
                        h.leaf("a", &[("href", &format!("#{id}"))], t);
                    }
                });
            });
            h.el("main", &[], |h| {
                for (id, t, p) in parts {
                    h.el("section", &[("id", id)], |h| {
                        h.leaf("h2", &[], t);
                        h.append(&p.body);
                    });
                }
            });
        });
    });
    h.finish()
}
pub(crate) fn persist(
    dir: &Path,
    out: &Rendered,
) -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
    let temp = |text: &str| -> Result<tempfile::NamedTempFile, String> {
        use std::io::Write as _;
        let mut t = tempfile::Builder::new()
            .prefix(".report.")
            .tempfile_in(dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        t.write_all(text.as_bytes())
            .and_then(|()| t.as_file().sync_all())
            .map_err(|e| format!("{}: {e}", t.path().display()))?;
        Ok(t)
    };
    let json_tmp = temp(&out.json)?;
    let html_tmp = temp(&out.html)?;
    let json = dir.join(JSON_FILE);
    let html = dir.join(HTML_FILE);
    json_tmp.persist(&json).map_err(|e| format!("{}: {}", json.display(), e.error))?;
    html_tmp.persist(&html).map_err(|e| format!("{}: {}", html.display(), e.error))?;
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok((html, json))
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub html: std::path::PathBuf,
    pub json: std::path::PathBuf,
    pub bytes: usize,
    pub problems: Vec<String>,
}
pub fn write(dir: &Path) -> Result<Written, String> {
    let r = Records::read(dir)?;
    if r.manifest.is_none() && r.result.is_none() && r.history.is_empty() {
        return Err(format!(
            "{}: not a run directory (no manifest.toml, result.json or history.wh), nor a \
             campaign's (no runs.json)",
            dir.display()
        ));
    }
    let out = render(&r);
    let (html, json) = persist(dir, &out)?;
    Ok(Written { html, json, bytes: out.html.len(), problems: r.problems })
}
