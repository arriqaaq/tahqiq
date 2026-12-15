use super::note;
use crate::facts::{Band, End, Facts, Mark};
use crate::html::Html;
use crate::records::Records;
use crate::svg::{self, LEFT, Scale, WIDTH};
use crate::{Part, Section};
use serde::Serialize;
use std::collections::BTreeMap;
#[derive(Debug, Clone, Copy)]
pub struct Timeline;
pub const DETAIL: usize = 2500;
pub const BINS: usize = 400;
pub const MARKS: usize = 600;
pub const FOUND: usize = 16;
const ROW: f64 = 16.0;
#[derive(Debug, Serialize)]
struct Data {
    span_ns: u64,
    workers: usize,
    nodes: Vec<u32>,
    incarnations: usize,
    operations: usize,
    binned: bool,
    bands: Vec<Band>,
    marks: BTreeMap<String, u64>,
}
fn lane_ops(h: &mut Html, s: &Scale, y: f64, ops: &[&crate::facts::Op], end: u64, binned: bool) {
    let class = |e: End| match e {
        End::Ok => "op-ok",
        End::Fail => "op-fail",
        End::Info => "op-info",
        End::Open => "op-open",
    };
    if !binned {
        for o in ops {
            let x0 = s.x(o.start);
            let x1 = s.x(o.end.unwrap_or(end));
            let tip = format!(
                "op {}: {}{} ({})",
                o.invoke,
                o.how.name(),
                o.error.as_ref().map(|e| format!(", {e}")).unwrap_or_default(),
                svg::duration(o.end.unwrap_or(end).saturating_sub(o.start))
            );
            svg::rect(h, x0, y + 2.0, x1 - x0, ROW - 5.0, class(o.how), Some(tip.as_bytes()));
        }
        return;
    }
    let (lo, hi) = s.span();
    let width = (hi - lo).div_ceil(BINS as u64).max(1);
    let last = (hi - lo) / width;
    let mut diff: BTreeMap<u64, [i64; 4]> = BTreeMap::new();
    for o in ops {
        let b0 = o.start.saturating_sub(lo) / width;
        let b1 = o.end.unwrap_or(end).max(o.start).saturating_sub(lo) / width;
        let i = match o.how {
            End::Ok => 0,
            End::Fail => 1,
            End::Info => 2,
            End::Open => 3,
        };
        diff.entry(b0).or_default()[i] += 1;
        diff.entry(b1.min(last) + 1).or_default()[i] -= 1;
    }
    let mut bins: BTreeMap<u64, [u64; 4]> = BTreeMap::new();
    let mut now = [0i64; 4];
    let marks: Vec<u64> = diff.keys().copied().collect();
    for (k, b) in marks.iter().enumerate() {
        for (n, d) in now.iter_mut().zip(diff[b]) {
            *n += d;
        }
        if now.iter().all(|&n| n == 0) {
            continue;
        }
        let next = marks.get(k + 1).copied().unwrap_or(last + 1).min(last + 1);
        let c = now.map(|n| u64::try_from(n).unwrap_or(0));
        for bin in *b..next {
            bins.insert(bin, c);
        }
    }
    let worst = |c: &[u64; 4]| {
        if c[2] > 0 || c[3] > 0 {
            if c[2] >= c[3] { End::Info } else { End::Open }
        } else if c[1] > 0 {
            End::Fail
        } else {
            End::Ok
        }
    };
    let mut run: Option<(u64, u64, End, [u64; 4])> = None;
    let flush = |h: &mut Html, r: (u64, u64, End, [u64; 4])| {
        let (b0, b1, e, c) = r;
        let x0 = s.x(lo.saturating_add(b0.saturating_mul(width)));
        let x1 = s.x(lo.saturating_add((b1 + 1).saturating_mul(width)));
        let tip = format!(
            "at most {} operations in flight in a bin: {} ok, {} fail, {} info, {} open",
            c.iter().sum::<u64>(),
            c[0],
            c[1],
            c[2],
            c[3]
        );
        svg::rect(h, x0, y + 2.0, x1 - x0, ROW - 5.0, class(e), Some(tip.as_bytes()));
    };
    for (&b, c) in &bins {
        let e = worst(c);
        run = match run {
            Some((b0, b1, re, mut rc)) if re == e && b1 + 1 == b => {
                for k in 0..4 {
                    rc[k] = rc[k].max(c[k]);
                }
                Some((b0, b, re, rc))
            }
            Some(r) => {
                flush(h, r);
                Some((b, b, e, *c))
            }
            None => Some((b, b, e, *c)),
        };
    }
    if let Some(r) = run {
        flush(h, r);
    }
}
fn lane_marks(h: &mut Html, s: &Scale, y: f64, marks: &[&Mark]) {
    let mut by_kind: BTreeMap<&str, Vec<&Mark>> = BTreeMap::new();
    for m in marks {
        by_kind.entry(m.kind.as_str()).or_default().push(m);
    }
    for (kind, ms) in by_kind {
        let class = if kind == "note" { "note" } else { "mark" };
        if ms.len() <= MARKS {
            for m in ms {
                let x = s.x(m.at);
                let tip =
                    [format!("{} at entry {}: ", m.kind, m.index).as_bytes(), m.label.as_bytes()]
                        .concat();
                if class == "note" {
                    let pts = format!(
                        "{},{} {},{} {},{} {},{}",
                        svg::num(x),
                        svg::num(y + 1.0),
                        svg::num(x + 4.0),
                        svg::num(y + ROW / 2.0),
                        svg::num(x),
                        svg::num(y + ROW - 2.0),
                        svg::num(x - 4.0),
                        svg::num(y + ROW / 2.0)
                    );
                    h.el("polygon", &[("points", &pts), ("class", "note")], |h| {
                        h.leaf_bytes("title", &[], &tip);
                    });
                } else {
                    svg::line(h, (x, y), (x, y + ROW), "mark", Some(&tip));
                }
            }
        } else {
            let (lo, hi) = s.span();
            let width = (hi - lo).div_ceil(BINS as u64).max(1);
            let mut bins: BTreeMap<u64, u64> = BTreeMap::new();
            for m in &ms {
                *bins.entry(m.at.saturating_sub(lo) / width).or_default() += 1;
            }
            for (b, n) in bins {
                let x = s.x(lo.saturating_add(b.saturating_mul(width)));
                svg::line(
                    h,
                    (x, y),
                    (x, y + ROW),
                    "mark",
                    Some(format!("{n} × {kind}").as_bytes()),
                );
            }
        }
    }
}
impl Section for Timeline {
    fn id(&self) -> &'static str {
        "timeline"
    }
    fn title(&self) -> &'static str {
        "Timeline"
    }
    #[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
    fn build(&self, r: &Records, f: &Facts) -> Option<Part> {
        let (t0, t1) = f.span?;
        let s = Scale::new(t0, t1);
        let binned = f.ops.len() > DETAIL;
        let partitions: Vec<&Band> = f.bands.iter().filter(|b| b.node.is_none()).collect();
        let global: Vec<&Mark> = f.marks.iter().filter(|m| m.node.is_none()).collect();
        let lanes = f.nodes.len() + 1 + f.workers.len();
        let height = 20.0 + lanes as f64 * ROW + 30.0;
        let top = 20.0;
        let mut h = Html::new();
        if let Some(res) = &r.result
            && res.failures.len() > FOUND
        {
            note(
                &mut h,
                &format!(
                    "The first {FOUND} of {} findings are marked (dashed); all are listed in Findings.",
                    res.failures.len()
                ),
            );
        }
        if binned {
            note(
                &mut h,
                &format!(
                    "{} operations, drawn binned ({BINS} bins a lane): hover a bin for its counts.",
                    f.ops.len()
                ),
            );
        }
        svg::figure(&mut h, height, "the run over time", |h| {
            let bottom = top + lanes as f64 * ROW;
            for (i, p) in f.phases.iter().enumerate() {
                let x0 = s.x(p.start);
                let x1 = s.x(p.end.unwrap_or(t1));
                let class = if i % 2 == 0 { "phase-a" } else { "phase-b" };
                svg::rect(
                    h,
                    x0,
                    top,
                    x1 - x0,
                    bottom - top,
                    class,
                    Some(&[b"phase ", p.label.as_bytes()].concat()),
                );
                svg::text(
                    h,
                    x0 + 2.0,
                    top - 6.0,
                    "label",
                    &String::from_utf8_lossy(p.label.as_bytes()),
                );
            }
            let mut y = top;
            for &n in &f.nodes {
                svg::text(h, 4.0, y + 12.0, "label", &format!("node {n}"));
                for l in f.lives.iter().filter(|l| l.node == n) {
                    let x0 = s.x(l.start);
                    let x1 = s.x(l.end.unwrap_or(t1));
                    let tip = format!(
                        "incarnation {} ({}): launched at {}{}{}",
                        l.incarnation,
                        l.binary,
                        svg::duration(l.start.saturating_sub(t0)),
                        l.ready
                            .map(|r| format!(
                                ", ready after {}",
                                svg::duration(r.saturating_sub(l.start))
                            ))
                            .unwrap_or_else(|| ", never ready".into()),
                        l.ended.as_ref().map(|e| format!(", {e}")).unwrap_or_default()
                    );
                    svg::rect(h, x0, y + 3.0, x1 - x0, ROW - 6.0, "life", Some(tip.as_bytes()));
                    let ready = l.ready.unwrap_or(l.end.unwrap_or(t1));
                    svg::rect(h, x0, y + 3.0, s.x(ready) - x0, ROW - 6.0, "down", None);
                }
                for b in f.bands.iter().filter(|b| b.node == Some(n)) {
                    let x0 = s.x(b.start);
                    let x1 = s.x(b.end.unwrap_or(t1));
                    svg::rect(h, x0, y, x1 - x0, ROW, "band", Some(b.label.as_bytes()));
                }
                let marks: Vec<&Mark> = f.marks.iter().filter(|m| m.node == Some(n)).collect();
                lane_marks(h, &s, y, &marks);
                y += ROW;
            }
            svg::text(h, 4.0, y + 12.0, "label", "network, faults");
            for b in &partitions {
                let x0 = s.x(b.start);
                let x1 = s.x(b.end.unwrap_or(t1));
                svg::rect(h, x0, y, x1 - x0, ROW, "part", Some(b.label.as_bytes()));
            }
            lane_marks(h, &s, y, &global);
            y += ROW;
            let mut by_worker: BTreeMap<u32, Vec<&crate::facts::Op>> = BTreeMap::new();
            for o in &f.ops {
                by_worker.entry(o.worker).or_default().push(o);
            }
            for (w, ops) in &by_worker {
                svg::text(h, 4.0, y + 12.0, "label", &format!("worker {w}"));
                lane_ops(h, &s, y, ops, t1, binned);
                y += ROW;
            }
            if let Some(res) = &r.result {
                for (i, x) in res.failures.iter().take(FOUND).enumerate() {
                    if let Some(t) = super::place(f, x.at).and_then(|at| f.time(at)) {
                        let px = s.x(t);
                        let tip = format!(
                            "finding {i}: {} / {} / {} at entry {}",
                            x.fingerprint.source, x.fingerprint.clause, x.fingerprint.class, x.at
                        );
                        svg::line(h, (px, top), (px, bottom), "found", Some(tip.as_bytes()));
                    }
                }
            }
            svg::axis(h, &s, bottom + 6.0, t0, svg::duration);
            let _ = (LEFT, WIDTH);
        });
        let mut marks: BTreeMap<String, u64> = BTreeMap::new();
        for m in &f.marks {
            *marks.entry(m.kind.clone()).or_default() += 1;
        }
        let d = Data {
            span_ns: t1.saturating_sub(t0),
            workers: f.workers.len(),
            nodes: f.nodes.clone(),
            incarnations: f.lives.len(),
            operations: f.ops.len(),
            binned,
            bands: f.bands.iter().chain(&f.phases).cloned().collect(),
            marks,
        };
        Some(Part { data: crate::json(&d), body: h })
    }
}
