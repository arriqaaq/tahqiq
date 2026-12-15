use crate::facts::Facts;
use crate::html::Html;
use crate::records::{LOG_BYTES, LOG_LINES, Records};
use crate::{Part, Section};
use serde::Serialize;
#[derive(Debug, Clone, Copy)]
pub struct Logs;
pub const NAMED: usize = 128;
pub const NOTE_ROOM: usize = 16 * 1024;
#[derive(Debug, Serialize)]
struct Data {
    process: String,
    lines: u64,
    shown: usize,
    cut: u64,
}
impl Section for Logs {
    fn id(&self) -> &'static str {
        "logs"
    }
    fn title(&self) -> &'static str {
        "Logs"
    }
    fn build(&self, r: &Records, _: &Facts) -> Option<Part> {
        let logs: Vec<&crate::records::Log> = r.logs.iter().filter(|l| l.lines > 0).collect();
        if logs.is_empty() {
            return None;
        }
        let mut h = Html::new();
        let mut data = Vec::new();
        let room = crate::SHARES
            .iter()
            .find(|(id, _)| *id == "logs")
            .map_or(0, |(_, n)| *n)
            .saturating_sub(NOTE_ROOM);
        let mut left_out = Vec::new();
        for l in logs {
            let shown = l.tail.split(|&b| b == b'\n').count().min(LOG_LINES);
            let mut one = Html::new();
            one.el("details", &[], |h| {
                let cut = if l.cut > 0 {
                    format!(
                        ", {} bytes of them cut from the front (at most {LOG_BYTES} kept)",
                        l.cut
                    )
                } else {
                    String::new()
                };
                h.leaf(
                    "summary",
                    &[],
                    &format!("{}: {} lines, the last {shown} shown{cut}", l.process, l.lines),
                );
                h.el("pre", &[], |h| {
                    h.own("\n");
                    h.lines(&l.tail);
                });
            });
            if h.len() + one.len() > room {
                left_out.push(l);
                data.push(Data {
                    process: l.process.clone(),
                    lines: l.lines,
                    shown: 0,
                    cut: l.cut,
                });
                continue;
            }
            h.append(&one);
            data.push(Data { process: l.process.clone(), lines: l.lines, shown, cut: l.cut });
        }
        if !left_out.is_empty() {
            let named: Vec<String> = left_out
                .iter()
                .take(NAMED)
                .map(|l| format!("{} ({} lines)", l.process, l.lines))
                .collect();
            let more = if left_out.len() > NAMED {
                format!(" and {} more", left_out.len() - NAMED)
            } else {
                String::new()
            };
            super::note(
                &mut h,
                &format!(
                    "Not shown, for the page's budget (each is in the run directory): {}{more}.",
                    named.join(", ")
                ),
            );
        }
        Some(Part { data: crate::json(&data), body: h })
    }
}
