#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Read, Write};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut go = String::new();
    io::stdin().lock().read_line(&mut go).unwrap();
    let out = Arc::new(Mutex::new(io::stdout()));
    let say = move |line: String| {
        let mut o = out.lock().unwrap();
        writeln!(o, "{line}").unwrap();
        o.flush().unwrap();
    };
    match args.first().map(String::as_str) {
        Some("posix") => match posix() {
            Ok(()) => say("ok".into()),
            Err(e) => {
                say(format!("error: {e}"));
                std::process::exit(1);
            }
        },
        Some("writes") => {
            let n: u64 = args[2].parse().unwrap();
            let f =
                OpenOptions::new().create(true).truncate(false).write(true).open(&args[1]).unwrap();
            for i in 0..n {
                f.write_all_at(&record(i), i * 512).unwrap();
            }
            f.sync_all().unwrap();
            say("done".into());
        }
        Some("writers") => {
            let threads: u64 = args[1].parse().unwrap();
            let files: Vec<File> = (0..threads)
                .map(|t| {
                    OpenOptions::new()
                        .create(true)
                        .truncate(false)
                        .write(true)
                        .open(format!("w{t}"))
                        .unwrap()
                })
                .collect();
            say("ready".into());
            let handles: Vec<_> = files
                .into_iter()
                .map(|f| {
                    std::thread::spawn(move || {
                        for i in 0.. {
                            if f.write_all_at(&record(i), i * 512).is_err() {
                                return;
                            }
                        }
                    })
                })
                .collect();
            for h in handles {
                let _ = h.join();
            }
        }
        Some("block") => {
            let f =
                OpenOptions::new().create(true).truncate(false).write(true).open(&args[1]).unwrap();
            say("writing".into());
            let r = f.write_all_at(b"held", 0);
            say(format!("returned {r:?}"));
        }
        Some("race") => race(&args, &say),
        Some("open") => {
            let files: Vec<File> = args[1..]
                .iter()
                .map(|n| OpenOptions::new().create(true).truncate(false).write(true).open(n))
                .collect::<io::Result<_>>()
                .unwrap();
            say("open".into());
            std::mem::forget(files);
            std::process::exit(0);
        }
        Some("escape") => {
            use std::os::unix::process::CommandExt;
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["hold", &args[1]])
                .process_group(0)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            writeln!(child.stdin.take().unwrap(), "go").unwrap();
            let mut held = String::new();
            io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut held).unwrap();
            assert_eq!(held.trim(), "held");
            say("escaped".into());
            std::process::exit(0);
        }
        Some("hold") => {
            let f = OpenOptions::new().create(true).truncate(false).write(true).open(&args[1]);
            let _f = f.unwrap();
            say("held".into());
            loop {
                std::thread::park();
            }
        }
        Some("reread") => {
            let f = OpenOptions::new()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .open(&args[1])
                .unwrap();
            f.write_all_at(&[b'a'; 4096], 0).unwrap();
            f.sync_all().unwrap();
            for _ in 0..2 {
                let mut b = [0u8; 4];
                f.read_exact_at(&mut b, 0).unwrap();
                say(String::from_utf8_lossy(&b).into_owned());
            }
        }
        other => panic!("unknown command {other:?}"),
    }
}
fn record(i: u64) -> Vec<u8> {
    let mut r = format!("record {i:08}\n").into_bytes();
    r.resize(512, b'.');
    r
}
fn race(args: &[String], say: &(dyn Fn(String) + Send + Sync)) {
    let threads: u64 = args[1].parse().unwrap();
    let per: u64 = args[2].parse().unwrap();
    let f =
        Arc::new(OpenOptions::new().create(true).truncate(false).write(true).open("race").unwrap());
    let done = Arc::new(AtomicU64::new(0));
    std::thread::scope(|s| {
        for t in 0..threads {
            let (f, done) = (f.clone(), done.clone());
            s.spawn(move || {
                for k in 0..per {
                    let page = t * per + k;
                    say(format!("start {page}"));
                    f.write_all_at(&[1u8; 4096], page * 4096).unwrap();
                    say(format!("done {page}"));
                    done.fetch_add(1, Ordering::SeqCst);
                }
            });
        }
        while done.load(Ordering::SeqCst) < threads * per / 2 {
            std::thread::yield_now();
        }
        say("fsync-begin".into());
        f.sync_all().unwrap();
        say("fsync-end".into());
    });
}
fn check(ok: bool, what: &str) -> io::Result<()> {
    if ok { Ok(()) } else { Err(io::Error::other(what.to_string())) }
}
fn open_fds() -> io::Result<usize> {
    Ok(fs::read_dir("/proc/self/fd")?.count())
}
fn posix() -> io::Result<()> {
    fs::create_dir("p")?;
    std::env::set_current_dir("p")?;
    fs::create_dir("d")?;
    fs::write("d/a", b"hello")?;
    check(fs::read("d/a")? == b"hello", "read back")?;
    let mut f = OpenOptions::new().append(true).open("d/a")?;
    f.write_all(b" world")?;
    f.sync_data()?;
    drop(f);
    check(fs::read("d/a")? == b"hello world", "append")?;
    fs::rename("d/a", "d/b")?;
    check(fs::metadata("d/a").is_err(), "rename removes the old name")?;
    fs::hard_link("d/b", "c")?;
    check(fs::metadata("c")?.len() == 11, "link")?;
    let f = OpenOptions::new().read(true).write(true).open("c")?;
    fs::remove_file("c")?;
    fs::remove_file("d/b")?;
    f.write_all_at(b"!", 11)?;
    let mut s = String::new();
    (&f).read_to_string(&mut s)?;
    check(s == "hello world!", "unlinked file")?;
    f.sync_all()?;
    drop(f);
    fs::write("t", vec![7; 10_000])?;
    let t = OpenOptions::new().write(true).open("t")?;
    t.set_len(100)?;
    drop(t);
    check(fs::metadata("t")?.len() == 100, "truncate")?;
    File::open("d")?.sync_all()?;
    let mut names: Vec<String> = fs::read_dir(".")?
        .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<_>>()?;
    names.sort();
    check(names == ["d", "t"], &format!("listing {names:?}"))?;
    fs::remove_dir("d")?;
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..8u64)
            .map(|w| {
                s.spawn(move || -> io::Result<()> {
                    let f = File::create(format!("cw{w}"))?;
                    for i in 0..100 {
                        f.write_all_at(&record(i), i * 512)?;
                    }
                    Ok(())
                })
            })
            .collect();
        hs.into_iter().try_for_each(|h| h.join().unwrap())
    })?;
    for w in 0..8u64 {
        let data = fs::read(format!("cw{w}"))?;
        let want: Vec<u8> = (0..100).flat_map(record).collect();
        check(data == want, &format!("writer {w}"))?;
    }
    let before = open_fds()?;
    for _ in 0..1000 {
        drop(File::open("t")?);
    }
    check(open_fds()? == before, "descriptors leaked")?;
    Ok(())
}
