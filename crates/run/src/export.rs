use history::Reader;
pub use history::Tail;
use std::io::{BufReader, Write};
use std::path::Path;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exported {
    pub entries: u64,
    pub tail: Tail,
}
pub fn jsonl(path: &Path, mut out: impl Write) -> Result<Exported, String> {
    let file = if path.is_dir() { path.join("history.wh") } else { path.to_path_buf() };
    let f = std::fs::File::open(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut r = Reader::new(BufReader::with_capacity(1 << 20, f)).map_err(|e| e.to_string())?;
    let mut entries = 0;
    while let Some(e) = r.next_entry().map_err(|e| e.to_string())? {
        let cbor = ciborium::Value::serialized(&e).map_err(|e| e.to_string())?;
        serde_json::to_writer(&mut out, &json(cbor)).map_err(|e| e.to_string())?;
        out.write_all(b"\n").map_err(|e| e.to_string())?;
        entries += 1;
    }
    out.flush().map_err(|e| e.to_string())?;
    Ok(Exported { entries, tail: r.tail().unwrap_or(Tail::Clean) })
}
pub fn entry_json(e: &history::Entry) -> Result<serde_json::Value, String> {
    Ok(json(ciborium::Value::serialized(e).map_err(|e| e.to_string())?))
}
fn json(v: ciborium::Value) -> serde_json::Value {
    use ciborium::Value as C;
    use serde_json::Value as J;
    match v {
        C::Null => J::Null,
        C::Bool(b) => J::Bool(b),
        C::Integer(i) => {
            let i = i128::from(i);
            i64::try_from(i)
                .map(J::from)
                .or_else(|_| u64::try_from(i).map(J::from))
                .unwrap_or_else(|_| J::String(i.to_string()))
        }
        C::Float(f) => serde_json::Number::from_f64(f).map_or(J::Null, J::Number),
        C::Text(t) => J::String(t),
        C::Bytes(b) => J::Array(b.into_iter().map(J::from).collect()),
        C::Array(a) => J::Array(a.into_iter().map(json).collect()),
        C::Map(m) => J::Object(
            m.into_iter()
                .map(|(k, v)| {
                    let key = match k {
                        C::Text(t) => t,
                        other => json(other).to_string(),
                    };
                    (key, json(v))
                })
                .collect(),
        ),
        C::Tag(_, inner) => json(*inner),
        _ => J::Null,
    }
}
