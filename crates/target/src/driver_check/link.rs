use proc::{Child, Exit, Launcher, Spec};
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{ChildStdin, ChildStdout};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use wire::{Decoder, FrameError, Up};
#[derive(Debug)]
pub(crate) enum Incoming {
    Payload(Vec<u8>),
    Broken(FrameError),
    Eof(Option<FrameError>),
}
#[derive(Debug)]
pub(crate) struct Link {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Incoming>,
    reader: Option<JoinHandle<()>>,
    ended: bool,
}
impl Link {
    pub(crate) fn launch(
        launcher: &Launcher,
        name: String,
        program: &Path,
        stderr: &Path,
    ) -> Result<Link, String> {
        let mut child =
            launcher.launch(Spec::new(name, program).stderr(stderr)).map_err(|e| e.to_string())?;
        let stdin = child.take_stdin().ok_or("the driver has no stdin pipe")?;
        let stdout = child.take_stdout().ok_or("the driver has no stdout pipe")?;
        let (tx, rx) = mpsc::channel();
        let reader = thread::Builder::new()
            .name("driver-check-reader".into())
            .spawn(move || read_loop(stdout, &tx))
            .map_err(|e| format!("cannot start the reader thread: {e}"))?;
        Ok(Link { child, stdin: Some(stdin), rx, reader: Some(reader), ended: false })
    }
    pub(crate) fn pid(&self) -> u32 {
        self.child.pid()
    }
    pub(crate) fn write(&mut self, frame: &[u8]) -> io::Result<()> {
        match &mut self.stdin {
            Some(s) => s.write_all(frame).and_then(|()| s.flush()),
            None => Err(io::Error::new(io::ErrorKind::BrokenPipe, "stdin is closed")),
        }
    }
    pub(crate) fn close_stdin(&mut self) {
        self.stdin = None;
    }
    pub(crate) fn recv(&mut self, deadline: Instant) -> Option<Incoming> {
        if self.ended {
            return Some(Incoming::Eof(None));
        }
        let wait = deadline.saturating_duration_since(Instant::now());
        match self.rx.recv_timeout(wait) {
            Ok(i) => {
                self.ended = matches!(i, Incoming::Eof(_) | Incoming::Broken(_));
                Some(i)
            }
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => {
                self.ended = true;
                Some(Incoming::Eof(None))
            }
        }
    }
    pub(crate) fn wait_exit(&self, timeout: Duration) -> Option<Exit> {
        self.child.wait_timeout(timeout).ok().flatten()
    }
    pub(crate) fn kill(&self) -> Result<Exit, String> {
        self.child.kill().map_err(|e| e.to_string())
    }
}
impl Drop for Link {
    fn drop(&mut self) {
        self.stdin = None;
        let _ = self.child.kill();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}
fn read_loop(mut stdout: ChildStdout, tx: &Sender<Incoming>) {
    let mut decoder = Decoder::<Up>::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        loop {
            match decoder.next_frame() {
                Ok(Some(payload)) => {
                    if tx.send(Incoming::Payload(payload)).is_err() {
                        return;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = tx.send(Incoming::Broken(e));
                    return;
                }
            }
        }
        match stdout.read(&mut buf) {
            Ok(0) => {
                let _ = tx.send(Incoming::Eof(decoder.finish().err()));
                return;
            }
            Ok(n) => decoder.feed(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => {
                let _ = tx.send(Incoming::Eof(None));
                return;
            }
        }
    }
}
