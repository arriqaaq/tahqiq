use super::{Cell, note, table};
use crate::facts::{Facts, variant};
use crate::html::Html;
use crate::records::Records;
use crate::{Part, Section};
use serde::Serialize;
#[derive(Debug, Clone, Copy)]
pub struct Summary;
type Child = (String, Option<String>, Option<types::Fingerprint>, Option<String>);
#[derive(Debug, Serialize)]
struct Data {
    seed: Option<String>,
    config: Option<String>,
    target: Option<String>,
    workload: Option<String>,
    mode: Option<String>,
    workers: Option<u32>,
    validity: Option<String>,
    overall: Option<String>,
    fingerprint: Option<types::Fingerprint>,
    expect: Option<String>,
    as_expected: Option<bool>,
    stopped: Option<String>,
    millis: Option<u64>,
    entries: u64,
    torn: Option<String>,
    children: Vec<Child>,
    findings_recorded: Option<usize>,
    findings_found: Option<u64>,
    subruns: Vec<String>,
    more_subruns: u64,
    problems: Vec<String>,
}
fn table_name(cfg: &run::Manifest, table: &str) -> Option<String> {
    cfg.config.get(table).and_then(|t| t.get("name")).and_then(|v| v.as_str()).map(str::to_string)
}
impl Section for Summary {
    fn id(&self) -> &'static str {
        "summary"
    }
    fn title(&self) -> &'static str {
        "Summary"
    }
    fn build(&self, r: &Records, _: &Facts) -> Option<Part> {
        let m = r.manifest.as_ref();
        let res = r.result.as_ref();
        let d = Data {
            seed: m.map(|m| m.seed.clone()).or_else(|| res.map(|r| r.seed.clone())),
            config: m.map(|m| m.config_path.clone()),
            target: m.and_then(|m| table_name(m, "target")),
            workload: m.and_then(|m| table_name(m, "workload")),
            mode: m.map(|m| m.mode.clone()),
            workers: m.map(|m| m.workers),
            validity: res.map(|r| variant(&r.validity)),
            overall: res.map(|r| variant(&r.overall().0)),
            fingerprint: res.and_then(|r| r.fingerprint.clone()),
            expect: res.map(|r| r.expect.to_string()),
            as_expected: res.map(|r| r.as_expected),
            stopped: res.and_then(|r| r.stopped.clone()),
            millis: res.map(|r| r.millis),
            entries: r.history.len() as u64,
            torn: r.torn.clone(),
            children: res
                .map(|r| {
                    r.children
                        .iter()
                        .map(|c| {
                            (
                                format!("child {} ({})", c.child, c.image),
                                c.validity.map(|v| variant(&v)),
                                c.fingerprint.clone(),
                                c.error.clone(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default(),
            findings_recorded: res.map(|r| r.failures.len()),
            findings_found: res.and_then(|r| r.stats.findings),
            subruns: r.subruns.clone(),
            more_subruns: r.more_subruns,
            problems: r.problems.clone(),
        };
        let mut h = Html::new();
        let opt = |s: &Option<String>| s.clone().unwrap_or_else(|| "—".into());
        let mut rows: Vec<Vec<Cell>> = vec![
            vec!["seed".into(), opt(&d.seed).into()],
            vec!["config".into(), opt(&d.config).into()],
            vec!["target".into(), opt(&d.target).into()],
            vec!["workload".into(), opt(&d.workload).into()],
            vec!["contract mode".into(), opt(&d.mode).into()],
            vec!["workers".into(), d.workers.map_or_else(|| "—".into(), |w| w.to_string()).into()],
            vec!["verdict".into(), opt(&d.validity).into()],
        ];
        if d.overall != d.validity {
            rows.push(vec!["with its fan-out's children".into(), opt(&d.overall).into()]);
        }
        rows.push(vec![
            "fingerprint".into(),
            d.fingerprint
                .as_ref()
                .map_or_else(
                    || "—".into(),
                    |f| {
                        format!(
                            "{} / {} / {} ({})",
                            f.source,
                            f.clause,
                            f.class,
                            variant(&f.family)
                        )
                    },
                )
                .into(),
        ]);
        rows.push(vec!["expected".into(), opt(&d.expect).into()]);
        rows.push(vec![
            "as expected".into(),
            d.as_expected
                .map_or_else(|| "—".into(), |b| if b { "yes".into() } else { "no".to_string() })
                .into(),
        ]);
        if let Some(s) = &d.stopped {
            rows.push(vec!["stopped".into(), s.clone().into()]);
        }
        if let Some(n) = d.findings_recorded {
            let found = d.findings_found.filter(|&f| f > n as u64);
            rows.push(vec![
                "findings".into(),
                found
                    .map_or_else(
                        || n.to_string(),
                        |f| format!("{f} found; the first {n} recorded in result.json"),
                    )
                    .into(),
            ]);
        }
        rows.push(vec!["history entries".into(), d.entries.into()]);
        if let Some(t) = &d.torn {
            rows.push(vec!["history ends".into(), t.clone().into()]);
        }
        if let Some(ms) = d.millis {
            rows.push(vec![
                "took".into(),
                crate::svg::duration(ms.saturating_mul(1_000_000)).into(),
            ]);
        }
        if let Some(st) = res.map(|r| &r.stats) {
            rows.push(vec![
                "operations".into(),
                format!("{} invoked: {} ok, {} fail, {} info", st.invoked, st.ok, st.fail, st.info)
                    .into(),
            ]);
            rows.push(vec![
                "incarnations".into(),
                format!(
                    "{} launched, {} killed, {} power losses",
                    st.incarnations, st.kills, st.power_losses
                )
                .into(),
            ]);
        }
        table(&mut h, &["", ""], &rows);
        if !d.children.is_empty() {
            h.leaf("h3", &[], "Fan-out children");
            let rows: Vec<Vec<Cell>> = d
                .children
                .iter()
                .map(|(dir, v, fp, e)| {
                    vec![
                        dir.clone().into(),
                        opt(v).into(),
                        fp.as_ref()
                            .map_or_else(String::new, |f| {
                                format!("{}/{}/{}", f.source, f.clause, f.class)
                            })
                            .into(),
                        opt(e).into(),
                    ]
                })
                .collect();
            table(&mut h, &["child", "verdict", "fingerprint", "error"], &rows);
        }
        if !d.subruns.is_empty() {
            h.leaf("h3", &[], "Runs inside this one");
            h.el("ul", &[], |h| {
                for s in &d.subruns {
                    h.el("li", &[], |h| h.leaf("code", &[], s));
                }
            });
            if d.more_subruns > 0 {
                note(
                    &mut h,
                    &format!("The first {} of {} are listed.", d.subruns.len(), d.more_subruns),
                );
            }
        }
        if !d.problems.is_empty() {
            h.leaf("h3", &[], "Records that could not be read");
            h.el("ul", &[], |h| {
                for p in &d.problems {
                    h.leaf("li", &[("class", "bad")], p);
                }
            });
        }
        if res.is_none() {
            note(
                &mut h,
                "No result.json: the run was not checked, or its result was lost. Nothing here is a verdict.",
            );
        }
        Some(Part { data: crate::json(&d), body: h })
    }
}
