use super::{Cell, note, op_name, table};
use crate::facts::{Facts, Text, cbor_text, variant};
use crate::html::Html;
use crate::records::Records;
use crate::svg::{self, num};
use crate::{Part, Section};
use history::certificate::{
    Certificate, CycleCertificate, DirectCertificate, Finding as CertFinding,
};
use serde::Serialize;
#[derive(Debug, Clone, Copy)]
pub struct Findings;
pub const DRAWN: usize = 32;
pub const VERTICES: usize = 24;
pub const ROWS: usize = 64;
#[derive(Debug, Serialize)]
struct Edge {
    from: u64,
    to: u64,
    label: String,
}
#[derive(Debug, Serialize)]
struct Cert {
    kind: String,
    class: Option<String>,
    era: Option<u32>,
    edges: Vec<Edge>,
    drawn: bool,
}
#[derive(Debug, Serialize)]
struct Item {
    fingerprint: types::Fingerprint,
    validity: Option<String>,
    at: u64,
    detail: String,
    validation: String,
    certificate: Option<Cert>,
    linear: bool,
}
fn validation_name(v: &check::verdict::Validation) -> &'static str {
    match v {
        check::verdict::Validation::Accepted => "accepted",
        check::verdict::Validation::Rejected { .. } => "rejected",
        check::verdict::Validation::NotApplicable => "not-applicable",
    }
}
fn evidence_text(e: &history::certificate::Evidence) -> Text {
    ciborium::Value::serialized(e).map_or_else(|e| format!("({e})").into(), |v| cbor_text(&v))
}
fn version(v: Option<&history::VersionRef>) -> String {
    v.map_or_else(|| "absent".into(), |v| format!("{}.{}", v.writer, v.seq))
}
fn bend(a: (f64, f64), b: (f64, f64), r: f64) -> (String, String, (f64, f64)) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = (dx * dx + dy * dy).sqrt().max(1.0);
    let (ux, uy) = (dx / len, dy / len);
    let c = ((a.0 + b.0) / 2.0 - uy * 28.0, (a.1 + b.1) / 2.0 + ux * 28.0);
    let rim = |p: (f64, f64), q: (f64, f64)| {
        let (tx, ty) = (q.0 - p.0, q.1 - p.1);
        let l = (tx * tx + ty * ty).sqrt().max(1.0);
        (p.0 + tx / l * r, p.1 + ty / l * r)
    };
    let s = rim(a, c);
    let e = rim(b, c);
    let path = format!(
        "M {} {} Q {} {} {} {}",
        num(s.0),
        num(s.1),
        num(c.0),
        num(c.1),
        num(e.0),
        num(e.1)
    );
    let (tx, ty) = (e.0 - c.0, e.1 - c.1);
    let l = (tx * tx + ty * ty).sqrt().max(1.0);
    let (tx, ty) = (tx / l, ty / l);
    let back = (e.0 - tx * 9.0, e.1 - ty * 9.0);
    let head = format!(
        "{},{} {},{} {},{}",
        num(e.0),
        num(e.1),
        num(back.0 - ty * 4.5),
        num(back.1 + tx * 4.5),
        num(back.0 + ty * 4.5),
        num(back.1 - tx * 4.5)
    );
    let mid = (0.25 * s.0 + 0.5 * c.0 + 0.25 * e.0, 0.25 * s.1 + 0.5 * c.1 + 0.25 * e.1);
    (path, head, mid)
}
fn draw_cycle(h: &mut Html, c: &CycleCertificate, facts: &Facts) {
    let mut vertices: Vec<u64> = Vec::new();
    for e in &c.edges {
        for v in [e.from.0, e.to.0] {
            if !vertices.contains(&v) {
                vertices.push(v);
            }
        }
    }
    let n = vertices.len();
    #[allow(clippy::cast_precision_loss)]
    let radius = (50.0 + 14.0 * n as f64).min(200.0);
    let height = 2.0 * radius + 70.0;
    let (cx, cy) = (svg::WIDTH / 2.0, radius + 35.0);
    let at = |i: usize| {
        let (s, c) = svg::sin_cos_turn(i as u64, n as u64);
        (cx + radius * s, cy - radius * c)
    };
    let pos = |v: u64| at(vertices.iter().position(|x| *x == v).unwrap_or(0));
    let worker =
        |v: u64| facts.ops.binary_search_by_key(&v, |o| o.invoke).ok().map(|i| facts.ops[i].worker);
    let name = format!("{} cycle of {} operations", c.class.name(), n);
    svg::figure(h, height, &name, |h| {
        for e in &c.edges {
            let (path, head, mid) = bend(pos(e.from.0), pos(e.to.0), 17.0);
            let label = variant(&e.label);
            let tip = Text::cat(&[
                format!("{} → {}: {label}: ", op_name(e.from.0), op_name(e.to.0)).as_bytes(),
                evidence_text(&e.evidence).as_bytes(),
            ]);
            h.el("g", &[], |h| {
                h.leaf_bytes("title", &[], tip.as_bytes());
                h.void("path", &[("d", &path), ("class", "edge")]);
                h.void("polygon", &[("points", &head), ("class", "arrow")]);
                svg::text(h, mid.0, mid.1, "label", &label);
            });
        }
        for &v in &vertices {
            let (x, y) = pos(v);
            let tip = match worker(v) {
                Some(w) => format!("{} (worker {w})", op_name(v)),
                None => format!("{} (not an operation of this history)", op_name(v)),
            };
            h.el("g", &[], |h| {
                h.leaf("title", &[], &tip);
                h.void(
                    "circle",
                    &[("cx", &num(x)), ("cy", &num(y)), ("r", "17"), ("class", "vertex")],
                );
                svg::text(h, x - 12.0, y + 4.0, "", &v.to_string());
            });
        }
    });
}
fn cycle(h: &mut Html, c: &CycleCertificate, facts: &Facts, draw: bool) -> Cert {
    let edges: Vec<Edge> = c
        .edges
        .iter()
        .map(|e| Edge { from: e.from.0, to: e.to.0, label: variant(&e.label) })
        .collect();
    let vertices = c.edges.len();
    let drawn = draw && vertices <= VERTICES;
    if !draw {
        h.leaf(
            "p",
            &[],
            &format!(
                "A {} cycle of {} edges in the view of era {} (shown in full for the first \
                 {DRAWN} cycles; its certificate is whole in result.json).",
                c.class.name(),
                vertices,
                c.view.era
            ),
        );
        return Cert {
            kind: "cycle".into(),
            class: Some(c.class.name().to_string()),
            era: Some(c.view.era),
            edges: Vec::new(),
            drawn: false,
        };
    }
    h.el("p", &[], |h| {
        h.text(&format!("A {} cycle in the view of era {}, over ", c.class.name(), c.view.era));
        for (i, k) in c.keys.iter().enumerate() {
            if i > 0 {
                h.text(", ");
            }
            h.el("code", &[], |h| h.bytes(&k.0));
        }
        if c.keys.is_empty() {
            h.text("no key");
        }
        if !c.dirty_keys.is_empty() {
            h.text(&format!("; {} of its keys carry a direct anomaly", c.dirty_keys.len()));
        }
        h.text(".");
    });
    if drawn {
        draw_cycle(h, c, facts);
    } else if draw {
        note(h, &format!("{vertices} edges: too many to draw; listed below."));
    }
    let rows: Vec<Vec<Cell>> = c
        .edges
        .iter()
        .take(ROWS)
        .map(|e| {
            vec![
                op_name(e.from.0).into(),
                op_name(e.to.0).into(),
                variant(&e.label).into(),
                evidence_text(&e.evidence).into(),
            ]
        })
        .collect();
    table(h, &["from", "to", "label", "evidence"], &rows);
    if c.edges.len() > ROWS {
        note(h, &format!("The first {ROWS} of its {} edges are listed.", c.edges.len()));
    }
    if !c.view.present.is_empty() || !c.view.windows.is_empty() {
        note(
            h,
            &format!(
                "Its view: {} loss windows, {} operations of earlier eras present.",
                c.view.windows.len(),
                c.view.present.len()
            ),
        );
    }
    Cert {
        kind: "cycle".into(),
        class: Some(c.class.name().to_string()),
        era: Some(c.view.era),
        edges,
        drawn,
    }
}
fn direct(h: &mut Html, d: &DirectCertificate) -> Cert {
    let mut rows: Vec<Vec<Cell>> = vec![
        vec!["anomaly".into(), variant(&d.kind).into()],
        vec!["key".into(), Cell::Bytes(d.key.0.clone())],
        vec!["operation".into(), format!("{}, mop {}", op_name(d.op.0), d.mop).into()],
    ];
    if d.version.is_some() {
        rows.push(vec!["version".into(), version(d.version.as_ref()).into()]);
    }
    if d.kind == history::certificate::DirectKind::Internal {
        rows.push(vec!["expected".into(), version(d.expected.as_ref()).into()]);
        rows.push(vec!["got".into(), version(d.got.as_ref()).into()]);
    }
    if let Some(o) = d.other {
        let mop = d.other_mop.map(|m| format!(", mop {m}")).unwrap_or_default();
        rows.push(vec!["other operation".into(), format!("{}{mop}", op_name(o.0)).into()]);
    }
    if !d.commits.is_empty() {
        rows.push(vec![
            "commit shown in".into(),
            format!("{} later views", d.commits.len()).into(),
        ]);
    }
    table(h, &["", ""], &rows);
    Cert {
        kind: "direct".into(),
        class: Some(variant(&d.kind)),
        era: None,
        edges: Vec::new(),
        drawn: true,
    }
}
fn certificate(h: &mut Html, c: &Certificate, facts: &Facts, draw: bool) -> Cert {
    match &c.finding {
        CertFinding::Cycle(cy) => cycle(h, cy, facts, draw),
        CertFinding::Direct(d) => direct(h, d),
    }
}
impl Section for Findings {
    fn id(&self) -> &'static str {
        "findings"
    }
    fn title(&self) -> &'static str {
        "Findings"
    }
    fn build(&self, r: &Records, facts: &Facts) -> Option<Part> {
        let res = r.result.as_ref()?;
        if res.failures.is_empty() {
            return None;
        }
        let mut h = Html::new();
        let found = res.stats.findings.filter(|&n| n > res.failures.len() as u64);
        note(
            &mut h,
            &format!(
                "{}, in the verdict's order; the first is the run's fingerprint. Each is drawn \
                 as recorded: nothing here is re-checked.",
                found.map_or_else(
                    || "Every finding the checker recorded".to_string(),
                    |n| format!(
                        "The first {} of the {n} findings the checker found (result.json keeps \
                         at most {})",
                        res.failures.len(),
                        run::checker::MAX_FAILURES
                    )
                )
            ),
        );
        let mut items = Vec::new();
        let mut drawn = 0;
        let mut linear = 0;
        for (i, f) in res.failures.iter().enumerate() {
            let validity = f.validity.map(|v| variant(&v));
            let class = match validity.as_deref() {
                Some("invalid") => "finding invalid",
                Some("unknown") => "finding unknown",
                _ => "finding",
            };
            let fp = &f.fingerprint;
            let id = format!("finding-{i}");
            let mut cert = None;
            h.el(
                "div",
                &[("class", class), ("id", &id)],
                |h| {
                    h.leaf(
                        "h3",
                        &[],
                        &format!(
                            "{} / {} / {} ({})", fp.source, fp.clause, fp.class,
                            variant(& fp.family)
                        ),
                    );
                    h.el(
                        "p",
                        &[],
                        |h| {
                            if let Some(v) = &validity {
                                h.leaf("strong", &[], v);
                                h.text(" · ");
                            }
                            match super::place(facts, f.at).and_then(|at| facts.time(at))
                            {
                                None if super::place(facts, f.at).is_none() => {
                                    h.text(
                                        "not placed in the history (the checker names no entry)",
                                    );
                                }
                                Some(t) => {
                                    h.text(
                                        &format!(
                                            "at entry {} ({} into the run)", f.at, svg::duration(t
                                            .saturating_sub(facts.span.map_or(0, | s | s.0)))
                                        ),
                                    );
                                }
                                None => {
                                    h.text(
                                        &format!(
                                            "at entry {}, which the history does not hold", f.at
                                        ),
                                    );
                                }
                            }
                        },
                    );
                    h.leaf("p", &[], &f.detail);
                    match &f.validation {
                        check::verdict::Validation::Accepted => {
                            h.leaf(
                                "p",
                                &[("class", "good")],
                                "Its certificate was accepted by the independent validator.",
                            );
                        }
                        check::verdict::Validation::Rejected { reason } => {
                            h.leaf(
                                "p",
                                &[("class", "bad")],
                                &format!(
                                    "Its certificate was rejected by the independent validator: {reason}"
                                ),
                            );
                        }
                        check::verdict::Validation::NotApplicable => {}
                    }
                    if let Some(c) = &f.certificate {
                        let draw = drawn < DRAWN;
                        let x = certificate(h, c, facts, draw);
                        if x.kind == "cycle" {
                            drawn += 1;
                        }
                        cert = Some(x);
                    } else if f.validation != check::verdict::Validation::NotApplicable {
                        note(
                            h,
                            "The validator judged a certificate this record does not hold (written before certificates were recorded).",
                        );
                    }
                    if let Some(a) = &f.linear {
                        h.el(
                            "p",
                            &[],
                            |h| {
                                h.text("The search's longest partial linearization of ");
                                h.el("code", &[], |h| h.bytes(&a.key.0));
                                if linear < super::linear::DRAWN {
                                    h.text(" is drawn in ");
                                    h.leaf(
                                        "a",
                                        &[("href", &format!("#linear-{linear}"))],
                                        "Linearizability",
                                    );
                                } else {
                                    h.text(" is listed in ");
                                    h.leaf("a", &[("href", "#linear")], "Linearizability");
                                }
                                h.text(".");
                            },
                        );
                        linear += 1;
                    }
                },
            );
            items.push(Item {
                fingerprint: fp.clone(),
                validity,
                at: f.at,
                detail: f.detail.clone(),
                validation: validation_name(&f.validation).into(),
                certificate: cert,
                linear: f.linear.is_some(),
            });
        }
        Some(Part { data: crate::json(&items), body: h })
    }
}
