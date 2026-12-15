use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let id = arg(&args, "--id").unwrap_or_default();
    let listen = arg(&args, "--listen").unwrap_or_else(|| "127.0.0.1:7000".into());
    let data = PathBuf::from(arg(&args, "--data").unwrap_or_else(|| ".".into()));
    eprintln!("peers {}", arg(&args, "--peers").unwrap_or_default());
    if data.join("REFUSE").exists() {
        eprintln!("refusing the data in {}", data.display());
        std::process::exit(3);
    }
    if let Some(ms) = arg(&args, "--slow-start-ms").and_then(|m| m.parse().ok()) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    if args.iter().any(|a| a == "--never-listen") {
        loop {
            std::thread::park();
        }
    }
    let log = data.join("log");
    let mut map = BTreeMap::new();
    if let Ok(text) = std::fs::read_to_string(&log) {
        for line in text.lines() {
            if let Some((k, v)) = line.split_once(' ') {
                map.insert(k.to_string(), v.to_string());
            }
        }
    }
    let map = Arc::new(Mutex::new(map));
    let file = Arc::new(Mutex::new(
        std::fs::OpenOptions::new().create(true).append(true).open(&log).expect("open the log"),
    ));
    let listener = TcpListener::bind(&listen).expect("bind");
    eprintln!("listening on {listen}");
    for conn in listener.incoming() {
        let Ok(conn) = conn else { continue };
        let (map, file, id) = (Arc::clone(&map), Arc::clone(&file), id.clone());
        std::thread::spawn(move || {
            let mut out = conn.try_clone().expect("clone the connection");
            for line in BufReader::new(conn).lines() {
                let Ok(line) = line else { return };
                let mut w = line.splitn(3, ' ');
                let reply = match (w.next(), w.next(), w.next()) {
                    (Some("PUT"), Some(k), Some(v)) => {
                        let mut f = file.lock().expect("log");
                        writeln!(f, "{k} {v}").expect("append");
                        map.lock().expect("map").insert(k.to_string(), v.to_string());
                        "OK".to_string()
                    }
                    (Some("GET"), Some(k), None) => match map.lock().expect("map").get(k) {
                        Some(v) => format!("VAL {v}"),
                        None => "NONE".into(),
                    },
                    (Some("PING"), None, None) => format!("PONG {id}"),
                    (Some("EXIT"), Some(code), None) => {
                        std::process::exit(code.parse().unwrap_or(1))
                    }
                    _ => "ERR".into(),
                };
                if writeln!(out, "{reply}").is_err() {
                    return;
                }
            }
        });
    }
}
