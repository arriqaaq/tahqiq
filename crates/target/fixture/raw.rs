use driver::wire::{
    Answer, Capabilities, Control, Decoder, Down, Hello, Init, OpKind, Outcome, Up, Value, Version,
    encode,
};
use std::io::{Read, Write};
fn send(out: &mut impl Write, msg: &Up) {
    let frame = encode(msg).unwrap_or_default();
    if out.write_all(&frame).and_then(|()| out.flush()).is_err() {
        std::process::exit(0);
    }
}
fn opt<'a>(init: &'a Init, key: &str) -> Option<&'a Value> {
    init.engine.as_map()?.iter().find(|(k, _)| k.as_text() == Some(key)).map(|(_, v)| v)
}
struct Input {
    decoder: Decoder<Down>,
    stdin: std::io::Stdin,
    buf: Vec<u8>,
}
impl Input {
    fn next(&mut self) -> Down {
        loop {
            match self.decoder.next_message() {
                Ok(Some(m)) => return m,
                Ok(None) => {}
                Err(_) => std::process::exit(2),
            }
            match self.stdin.read(&mut self.buf) {
                Ok(0) | Err(_) => std::process::exit(0),
                Ok(n) => self.decoder.feed(&self.buf[..n]),
            }
        }
    }
}
fn main() {
    let mut input =
        Input { decoder: Decoder::new(), stdin: std::io::stdin(), buf: vec![0; 1 << 16] };
    let mut out = std::io::stdout().lock();
    let Down::Init(init) = input.next() else { std::process::exit(2) };
    let mode = opt(&init, "mode").and_then(Value::as_text).unwrap_or("").to_string();
    if mode == "note-first" {
        send(&mut out, &Up::Note { kind: "early".into(), detail: Value::Null });
    }
    let mut hello = Hello {
        pid: std::process::id(),
        product: "raw".into(),
        version: "0".into(),
        capabilities: Capabilities {
            autocommit: [OpKind::Get].into_iter().collect(),
            ..Capabilities::default()
        },
        can_abandon: true,
        ..Hello::default()
    };
    match mode.as_str() {
        "major2" => hello.wire = Version { major: 2, minor: 0 },
        "major2-odd" => {
            let odd = Value::Map(vec![
                (Value::Text("type".into()), Value::Text("hello".into())),
                (
                    Value::Text("wire".into()),
                    Value::Map(vec![
                        (Value::Text("major".into()), Value::Integer(2.into())),
                        (Value::Text("minor".into()), Value::Integer(0.into())),
                    ]),
                ),
                (Value::Text("shape".into()), Value::Text("of version two".into())),
            ]);
            let frame = encode(&odd).unwrap_or_default();
            let _ = out.write_all(&frame).and_then(|()| out.flush());
            loop {
                let _ = input.next();
            }
        }
        _ => {}
    }
    send(&mut out, &Up::Hello(Box::new(hello)));
    match input.next() {
        Down::Control { action: Control::Open, .. } => send(&mut out, &Up::Ready),
        _ => std::process::exit(2),
    }
    let mut first = true;
    loop {
        match input.next() {
            Down::Call { id, .. } => {
                let was_first = std::mem::replace(&mut first, false);
                match mode.as_str() {
                    "stray-id" if was_first => {
                        let reply = Up::Reply { id: id + 1000, outcome: null() };
                        send(&mut out, &reply);
                        continue;
                    }
                    "after-restart" | "restart-exit" | "linger-restart" if was_first => {
                        send(&mut out, &Up::Restart { reason: mode.clone() });
                        match mode.as_str() {
                            "after-restart" => {
                                send(&mut out, &Up::Reply { id, outcome: null() });
                            }
                            "restart-exit" => std::process::exit(3),
                            _ => {}
                        }
                        loop {
                            std::thread::park();
                        }
                    }
                    "late" if was_first => loop {
                        match input.next() {
                            Down::Abandon { .. } => break,
                            Down::Call { .. } => std::process::exit(4),
                            Down::Control { id, action: Control::Shutdown } => {
                                send(
                                    &mut out,
                                    &Up::Reply { id, outcome: Outcome::ok(Answer::Done) },
                                );
                                std::process::exit(0);
                            }
                            _ => {}
                        }
                    },
                    _ => {}
                }
                send(&mut out, &Up::Reply { id, outcome: null() });
            }
            Down::Control { id, action: Control::Shutdown } => {
                send(&mut out, &Up::Reply { id, outcome: Outcome::ok(Answer::Done) });
                std::process::exit(0);
            }
            Down::Abandon { .. } | Down::Control { .. } | Down::Init(_) => {}
        }
    }
}
fn null() -> Outcome {
    Outcome::ok(Answer::Value { value: None })
}
