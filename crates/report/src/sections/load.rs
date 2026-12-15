use super::note;
use crate::facts::{End, Facts};
use crate::html::Html;
use crate::records::Records;
use crate::svg::{self, LEFT, Scale, WIDTH, num};
use crate::{Part, Section};
use serde::Serialize;
use std::collections::BTreeMap;
#[derive(Debug, Clone, Copy)]
pub struct Load;
pub const POINTS: usize = 3000;
pub const BINS: usize = 200;
const CHART: f64 = 160.0;
#[derive(Debug, Serialize)]
struct Bin {
    start_ns: u64,
    ok: u64,
    fail: u64,
    info: u64,
    latency: BTreeMap<String, (u64, u64, u64)>,
}
#[derive(Debug, Serialize)]
struct Data {
    bin_ns: u64,
    bins: Vec<Bin>,
    points: bool,
}
fn backdrop(h: &mut Html, f: &Facts, s: &Scale, top: f64, height: f64, end: u64) {
    for l in &f.lives {
        let ready = l.ready.unwrap_or(l.end.unwrap_or(end));
        if ready > l.start {
            let x0 = s.x(l.start);
            svg::rect(
                h,
                x0,
                top,
                s.x(ready) - x0,
                height,
                "band",
                Some(format!("node {} incarnation {} not ready", l.node, l.incarnation).as_bytes()),
            );
        }
    }
    for b in &f.bands {
        let x0 = s.x(b.start);
        let class = if b.kind == "partition" { "part" } else { "band" };
        svg::rect(
            h,
            x0,
            top,
            s.x(b.end.unwrap_or(end)) - x0,
            height,
            class,
            Some(b.label.as_bytes()),
        );
    }
    for m in f.marks.iter().filter(|m| m.kind == "kill" || m.kind == "power-loss") {
        let x = s.x(m.at);
        svg::line(
            h,
            (x, top),
            (x, top + height),
            "mark",
            Some(
                &[format!("{} at entry {}: ", m.kind, m.index).as_bytes(), m.label.as_bytes()]
                    .concat(),
            ),
        );
    }
}
fn median(v: &mut [u64]) -> (u64, u64, u64) {
    v.sort_unstable();
    (v[0], v[v.len() / 2], v[v.len() - 1])
}
impl Section for Load {
    fn id(&self) -> &'static str {
        "load"
    }
    fn title(&self) -> &'static str {
        "Latency and throughput"
    }
    #[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
    fn build(&self, _: &Records, f: &Facts) -> Option<Part> {
        let (t0, t1) = f.span?;
        let done: Vec<(u64, u64, End)> = f
            .ops
            .iter()
            .filter_map(|o| o.end.map(|e| (e, e.saturating_sub(o.start), o.how)))
            .collect();
        if done.is_empty() {
            return None;
        }
        let s = Scale::new(t0, t1);
        let width = (t1 - t0).div_ceil(BINS as u64).max(1);
        let mut bins: BTreeMap<u64, Vec<(u64, End)>> = BTreeMap::new();
        for &(at, lat, how) in &done {
            bins.entry(at.saturating_sub(t0) / width).or_default().push((lat, how));
        }
        let name = |e: End| e.name().to_string();
        let empty = Vec::new();
        let data_bins: Vec<Bin> = (0..=(t1 - t0) / width)
            .map(|b| (b, bins.get(&b).unwrap_or(&empty)))
            .map(|(b, xs)| {
                let mut by: BTreeMap<String, Vec<u64>> = BTreeMap::new();
                for &(lat, how) in xs {
                    by.entry(name(how)).or_default().push(lat);
                }
                let count = |e: End| xs.iter().filter(|x| x.1 == e).count() as u64;
                Bin {
                    start_ns: b * width,
                    ok: count(End::Ok),
                    fail: count(End::Fail),
                    info: count(End::Info),
                    latency: by.into_iter().map(|(k, mut v)| (k, median(&mut v))).collect(),
                }
            })
            .collect();
        let points = done.len() <= POINTS;
        let max_lat = done.iter().map(|d| d.1).max().unwrap_or(1).max(1);
        let min_lat = done.iter().map(|d| d.1).filter(|&l| l > 0).min().unwrap_or(1).max(1);
        let lo_decade = svg::decade(min_lat);
        let (llo, lhi) =
            (f64::from(lo_decade), f64::from(svg::decade_up(max_lat).max(lo_decade + 1)));
        let ly = |lat: u64, top: f64| {
            let v = svg::log10(lat).clamp(llo, lhi);
            top + CHART - (v - llo) / (lhi - llo) * CHART
        };
        let mut h = Html::new();
        if !points {
            note(
                &mut h,
                &format!(
                    "{} completions: each bin of {} shows its least, median and most latency by outcome.",
                    done.len(),
                    svg::duration(width)
                ),
            );
        }
        let top = 10.0;
        svg::figure(&mut h, CHART + 40.0, "latency over time", |h| {
            backdrop(h, f, &s, top, CHART, t1);
            let mut e = llo;
            while e <= lhi {
                let y = top + CHART - (e - llo) / (lhi - llo) * CHART;
                svg::line(h, (LEFT, y), (WIDTH - 10.0, y), "grid", None);
                let decade = u32::try_from(e as i64).ok().and_then(|d| 10u64.checked_pow(d));
                svg::text(h, 4.0, y + 4.0, "tick", &decade.map_or_else(String::new, svg::duration));
                e += 1.0;
            }
            let class = |e: End| match e {
                End::Ok => "ok",
                End::Fail => "fail",
                End::Info => "info",
                End::Open => "open",
            };
            if points {
                for &(at, lat, how) in &done {
                    h.void(
                        "circle",
                        &[
                            ("cx", &num(s.x(at))),
                            ("cy", &num(ly(lat, top))),
                            ("r", "1.6"),
                            ("class", class(how)),
                        ],
                    );
                }
            } else {
                for b in &data_bins {
                    let x = s.x(t0.saturating_add(b.start_ns).saturating_add(width / 2));
                    for (k, (lo, mid, hi)) in &b.latency {
                        let c = format!("line-{k}");
                        svg::line(
                            h,
                            (x, ly(*lo, top)),
                            (x, ly(*hi, top)),
                            &c,
                            Some(
                                format!(
                                    "{k}: least {}, median {}, most {}",
                                    svg::duration(*lo),
                                    svg::duration(*mid),
                                    svg::duration(*hi)
                                )
                                .as_bytes(),
                            ),
                        );
                        h.void(
                            "circle",
                            &[
                                ("cx", &num(x)),
                                ("cy", &num(ly(*mid, top))),
                                ("r", "1.8"),
                                ("class", k),
                            ],
                        );
                    }
                }
            }
            svg::axis(h, &s, top + CHART + 4.0, t0, svg::duration);
        });
        let most = data_bins.iter().map(|b| b.ok.max(b.fail).max(b.info)).max().unwrap_or(1).max(1);
        svg::figure(&mut h, CHART + 40.0, "throughput over time", |h| {
            backdrop(h, f, &s, top, CHART, t1);
            svg::text(h, 4.0, top + 8.0, "tick", &format!("{most} per {}", svg::duration(width)));
            svg::text(h, 4.0, top + CHART, "tick", "0");
            for (e, k) in [(End::Ok, "ok"), (End::Fail, "fail"), (End::Info, "info")] {
                let pts: Vec<String> = data_bins
                    .iter()
                    .map(|b| {
                        let n = match e {
                            End::Ok => b.ok,
                            End::Fail => b.fail,
                            _ => b.info,
                        };
                        let x = s.x(t0.saturating_add(b.start_ns).saturating_add(width / 2));
                        let y = top + CHART - n as f64 / most as f64 * CHART;
                        format!("{},{}", num(x), num(y))
                    })
                    .collect();
                if data_bins.iter().any(|b| match e {
                    End::Ok => b.ok > 0,
                    End::Fail => b.fail > 0,
                    _ => b.info > 0,
                }) {
                    h.el(
                        "polyline",
                        &[("points", &pts.join(" ")), ("class", &format!("line-{k}"))],
                        |h| {
                            h.leaf(
                                "title",
                                &[],
                                &format!("{k} completions per {}", svg::duration(width)),
                            );
                        },
                    );
                }
            }
            svg::axis(h, &s, top + CHART + 4.0, t0, svg::duration);
        });
        let d = Data { bin_ns: width, bins: data_bins, points };
        Some(Part { data: crate::json(&d), body: h })
    }
}
