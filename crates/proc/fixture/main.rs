#[cfg(target_os = "linux")]
mod unshare;
use proc::{Child, Launcher, Spec};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map_or("", String::as_str);
    match arg(0) {
        "sleep" => sleep(),
        "fork-sleep" => {
            #[allow(clippy::zombie_processes)]
            let grandchild = Command::new(me())
                .arg("sleep")
                .stdout(Stdio::null())
                .spawn()
                .expect("spawn the grandchild");
            println!("grandchild {}", grandchild.id());
            sleep();
        }
        "echo" => {
            eprintln!("echo: stderr line");
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                println!("{line}");
            }
        }
        "exit" => {
            eprintln!("exit: stderr line");
            std::process::exit(arg(1).parse().unwrap_or(1));
        }
        "abort" => std::process::abort(),
        "harness" => harness(arg(1)),
        #[cfg(target_os = "linux")]
        "ns-hold" => unshare::hold(std::path::Path::new(arg(1))),
        "ns-show" => {
            for ns in ["user", "mnt", "net"] {
                let link = std::fs::read_link(format!("/proc/self/ns/{ns}"))
                    .map_or_else(|e| format!("none ({e})"), |p| p.display().to_string());
                println!("{ns} {link}");
            }
            let cwd = std::env::current_dir().expect("cwd");
            println!("cwd {}", cwd.display());
            println!("marker {}", std::path::Path::new("marker").exists());
        }
        other => {
            eprintln!("tahqiq-proc-fixture: unknown role {other:?}");
            std::process::exit(2);
        }
    }
}
fn me() -> std::path::PathBuf {
    std::env::current_exe().expect("current_exe")
}
fn sleep() -> ! {
    let mut out = std::io::stdout();
    let mut i = 0u64;
    loop {
        let _ = writeln!(out, "tick {i}");
        let _ = out.flush();
        i += 1;
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn harness(variant: &str) {
    let launcher = Launcher::new();
    let mut keep: Vec<Child> = Vec::new();
    let mut plain: Vec<std::process::Child> = Vec::new();
    match variant {
        "interrupt" | "interrupt-unguarded" => {
            if variant == "interrupt" {
                launcher.shutdown_on_signals().expect("signal handlers");
                launcher.on_shutdown("hook", || {
                    eprintln!("hook ran");
                    Ok(())
                });
            }
            for n in 0..2 {
                let mut child = launcher
                    .launch(Spec::new(format!("fs-{n}"), me()).arg("fork-sleep"))
                    .expect("launch");
                let mut first = String::new();
                BufReader::new(child.take_stdout().expect("stdout"))
                    .read_line(&mut first)
                    .expect("read grandchild");
                println!("pid {}", child.pid());
                println!("pid {}", first.trim().trim_start_matches("grandchild "));
                keep.push(child);
            }
        }
        "orphan" => {
            let child = launcher.launch(Spec::new("orphan", me()).arg("sleep")).expect("launch");
            println!("pid {}", child.pid());
            keep.push(child);
        }
        "orphan-unprotected" => {
            let child = Command::new(me())
                .arg("sleep")
                .stdout(Stdio::null())
                .process_group(0)
                .spawn()
                .expect("spawn");
            println!("pid {}", child.id());
            plain.push(child);
        }
        other => {
            eprintln!("tahqiq-proc-fixture: unknown harness {other:?}");
            std::process::exit(2);
        }
    }
    println!("ready");
    let _ = std::io::stdout().flush();
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}
