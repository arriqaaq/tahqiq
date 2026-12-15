#![allow(unsafe_code)]
use crate::LabError;
use crate::netlink::{self, Builder, NLM_F_DUMP_INTR, Reply};
use rustix::io::Errno;
use rustix::net::RecvFlags;
use rustix::net::netlink::SocketAddrNetlink;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
const SOL_NETLINK: i32 = 270;
const NETLINK_CAP_ACK: i32 = 10;
const NETLINK_EXT_ACK: i32 = 11;
const NETLINK_GET_STRICT_CHK: i32 = 12;
const BUFFER: usize = 64 * 1024;
const DUMP_ATTEMPTS: usize = 8;
#[derive(Debug)]
pub(crate) struct Rtnl {
    fd: OwnedFd,
    seq: u32,
    buf: Vec<u8>,
    place: String,
}
fn set_int(fd: &OwnedFd, level: i32, name: i32, value: i32) -> std::io::Result<()> {
    let len = libc::socklen_t::try_from(std::mem::size_of::<i32>()).unwrap_or(4);
    let r =
        unsafe { libc::setsockopt(fd.as_raw_fd(), level, name, (&raw const value).cast(), len) };
    if r == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}
impl Rtnl {
    pub(crate) fn new(fd: OwnedFd, place: impl Into<String>) -> Result<Rtnl, LabError> {
        let place = place.into();
        let io = |what: &str, source| LabError::Io { what: format!("{place}: {what}"), source };
        rustix::net::bind(&fd, &SocketAddrNetlink::new(0, 0))
            .map_err(|e| io("bind the netlink socket", e.into()))?;
        for (name, opt) in [
            ("NETLINK_EXT_ACK", NETLINK_EXT_ACK),
            ("NETLINK_CAP_ACK", NETLINK_CAP_ACK),
            ("NETLINK_GET_STRICT_CHK", NETLINK_GET_STRICT_CHK),
        ] {
            set_int(&fd, SOL_NETLINK, opt, 1).map_err(|e| io(name, e))?;
        }
        Ok(Rtnl { fd, seq: 0, buf: vec![0; BUFFER], place })
    }
    fn send(&mut self, b: Builder, what: &str) -> Result<u32, LabError> {
        self.seq = self.seq.wrapping_add(1);
        let msg = b.finish(self.seq).ok_or_else(|| LabError::Decode {
            what: format!("{}: {what}", self.place),
            why: "the request outgrew netlink's length fields".into(),
        })?;
        let sent = loop {
            match rustix::net::send(&self.fd, &msg, rustix::net::SendFlags::empty()) {
                Err(Errno::INTR) => {}
                r => break r,
            }
        };
        let sent = sent.map_err(|e| LabError::Io {
            what: format!("{}: send {what}", self.place),
            source: e.into(),
        })?;
        if sent != msg.len() {
            return Err(LabError::Io {
                what: format!("{}: send {what}", self.place),
                source: std::io::Error::other("a partial netlink datagram"),
            });
        }
        Ok(self.seq)
    }
    fn read(
        &mut self,
        seq: u32,
        dump: bool,
        what: &str,
        mut data: impl FnMut(&[u8]) -> Result<(), netlink::Malformed>,
    ) -> Result<bool, LabError> {
        let mut interrupted = false;
        loop {
            let got = loop {
                match rustix::net::recv(self.fd.as_fd(), &mut self.buf[..], RecvFlags::TRUNC) {
                    Err(Errno::INTR) => {}
                    r => break r,
                }
            };
            let (_, len) = got.map_err(|e| LabError::Io {
                what: format!("{}: receive the reply to {what}", self.place),
                source: e.into(),
            })?;
            let decode =
                |why: String| LabError::Decode { what: format!("{}: {what}", self.place), why };
            if len > self.buf.len() {
                return Err(decode(format!("a {len}-byte reply overflowed the buffer")));
            }
            for m in netlink::messages(&self.buf[..len]) {
                let m = m.map_err(|e| decode(e.to_string()))?;
                if m.seq != seq {
                    continue;
                }
                if m.flags & NLM_F_DUMP_INTR != 0 {
                    interrupted = true;
                }
                match netlink::reply(m).map_err(|e| decode(e.to_string()))? {
                    Reply::Data(m) => data(m.payload).map_err(|e| decode(e.to_string()))?,
                    Reply::Ack if !dump => return Ok(interrupted),
                    Reply::Done { errno: 0 } if dump => return Ok(interrupted),
                    Reply::Error { errno, message } => {
                        return Err(LabError::Netlink {
                            what: format!("{}: {what}", self.place),
                            errno,
                            message,
                        });
                    }
                    Reply::Done { errno } => {
                        return Err(LabError::Netlink {
                            what: format!("{}: {what}", self.place),
                            errno,
                            message: None,
                        });
                    }
                    Reply::Ack => {
                        return Err(decode("an acknowledgement in the middle of a dump".into()));
                    }
                }
            }
        }
    }
    pub(crate) fn exec(&mut self, b: Builder, what: &str) -> Result<Vec<Vec<u8>>, LabError> {
        let seq = self.send(b, what)?;
        let mut out = Vec::new();
        self.read(seq, false, what, |p| {
            out.push(p.to_vec());
            Ok(())
        })?;
        Ok(out)
    }
    pub(crate) fn dump(&mut self, b: &Builder, what: &str) -> Result<Vec<Vec<u8>>, LabError> {
        for _ in 0..DUMP_ATTEMPTS {
            let seq = self.send(b.clone(), what)?;
            let mut out = Vec::new();
            let interrupted = self.read(seq, true, what, |p| {
                out.push(p.to_vec());
                Ok(())
            })?;
            if !interrupted {
                return Ok(out);
            }
        }
        Err(LabError::Decode {
            what: format!("{}: {what}", self.place),
            why: format!("the dump was interrupted by concurrent changes {DUMP_ATTEMPTS} times"),
        })
    }
}
