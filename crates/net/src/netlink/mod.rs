pub(crate) mod rtnl;
pub(crate) const HDRLEN: usize = 16;
pub(crate) const NLMSG_ERROR: u16 = 2;
pub(crate) const NLMSG_DONE: u16 = 3;
pub(crate) const NLM_F_REQUEST: u16 = 0x1;
pub(crate) const NLM_F_ACK: u16 = 0x4;
pub(crate) const NLM_F_DUMP_INTR: u16 = 0x10;
pub(crate) const NLM_F_DUMP: u16 = 0x300;
pub(crate) const NLM_F_REPLACE: u16 = 0x100;
pub(crate) const NLM_F_EXCL: u16 = 0x200;
pub(crate) const NLM_F_CREATE: u16 = 0x400;
const NLM_F_CAPPED: u16 = 0x100;
const NLM_F_ACK_TLVS: u16 = 0x200;
const NLMSGERR_ATTR_MSG: u16 = 1;
pub(crate) const NLA_F_NESTED: u16 = 0x8000;
const NLA_TYPE_MASK: u16 = 0x3fff;
const fn align(n: usize) -> usize {
    (n + 3) & !3
}
#[derive(Debug, Clone)]
pub(crate) struct Builder {
    buf: Vec<u8>,
    overflow: bool,
}
#[must_use]
#[derive(Clone, Copy)]
pub(crate) struct Nest(usize);
impl Builder {
    pub(crate) fn new(ty: u16, flags: u16) -> Builder {
        let mut buf = vec![0; HDRLEN];
        buf[4..6].copy_from_slice(&ty.to_ne_bytes());
        buf[6..8].copy_from_slice(&flags.to_ne_bytes());
        Builder { buf, overflow: false }
    }
    fn pad(&mut self) {
        self.buf.resize(align(self.buf.len()), 0);
    }
    pub(crate) fn fixed(&mut self, bytes: &[u8]) -> &mut Builder {
        self.buf.extend_from_slice(bytes);
        self.pad();
        self
    }
    pub(crate) fn attr(&mut self, ty: u16, payload: &[u8]) -> &mut Builder {
        match u16::try_from(4 + payload.len()) {
            Ok(len) => {
                self.buf.extend_from_slice(&len.to_ne_bytes());
                self.buf.extend_from_slice(&ty.to_ne_bytes());
                self.buf.extend_from_slice(payload);
                self.pad();
            }
            Err(_) => self.overflow = true,
        }
        self
    }
    pub(crate) fn u8(&mut self, ty: u16, v: u8) -> &mut Builder {
        self.attr(ty, &[v])
    }
    pub(crate) fn u32(&mut self, ty: u16, v: u32) -> &mut Builder {
        self.attr(ty, &v.to_ne_bytes())
    }
    pub(crate) fn u64(&mut self, ty: u16, v: u64) -> &mut Builder {
        self.attr(ty, &v.to_ne_bytes())
    }
    pub(crate) fn i64(&mut self, ty: u16, v: i64) -> &mut Builder {
        self.attr(ty, &v.to_ne_bytes())
    }
    pub(crate) fn str(&mut self, ty: u16, s: &str) -> &mut Builder {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        self.attr(ty, &b)
    }
    pub(crate) fn begin(&mut self, ty: u16, nested: bool) -> Nest {
        let at = self.buf.len();
        let ty = if nested { ty | NLA_F_NESTED } else { ty };
        self.buf.extend_from_slice(&[0, 0]);
        self.buf.extend_from_slice(&ty.to_ne_bytes());
        Nest(at)
    }
    pub(crate) fn end(&mut self, nest: Nest) -> &mut Builder {
        self.pad();
        match u16::try_from(self.buf.len() - nest.0) {
            Ok(len) => self.buf[nest.0..nest.0 + 2].copy_from_slice(&len.to_ne_bytes()),
            Err(_) => self.overflow = true,
        }
        self
    }
    pub(crate) fn finish(mut self, seq: u32) -> Option<Vec<u8>> {
        let len = u32::try_from(self.buf.len()).ok()?;
        if self.overflow {
            return None;
        }
        self.buf[0..4].copy_from_slice(&len.to_ne_bytes());
        self.buf[8..12].copy_from_slice(&seq.to_ne_bytes());
        Some(self.buf)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("malformed netlink {0}")]
pub(crate) struct Malformed(pub(crate) &'static str);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Message<'a> {
    pub(crate) ty: u16,
    pub(crate) flags: u16,
    pub(crate) seq: u32,
    pub(crate) payload: &'a [u8],
}
pub(crate) fn messages(mut buf: &[u8]) -> impl Iterator<Item = Result<Message<'_>, Malformed>> {
    std::iter::from_fn(move || {
        if buf.is_empty() {
            return None;
        }
        let r = (|| {
            let h = buf.get(..HDRLEN).ok_or(Malformed("header"))?;
            let len = u32::from_ne_bytes([h[0], h[1], h[2], h[3]]) as usize;
            if len < HDRLEN || len > buf.len() {
                return Err(Malformed("message length"));
            }
            let m = Message {
                ty: u16::from_ne_bytes([h[4], h[5]]),
                flags: u16::from_ne_bytes([h[6], h[7]]),
                seq: u32::from_ne_bytes([h[8], h[9], h[10], h[11]]),
                payload: &buf[HDRLEN..len],
            };
            buf = buf.get(align(len)..).unwrap_or(&[]);
            Ok(m)
        })();
        if r.is_err() {
            buf = &[];
        }
        Some(r)
    })
}
pub(crate) fn attrs(mut buf: &[u8]) -> impl Iterator<Item = Result<(u16, &[u8]), Malformed>> {
    std::iter::from_fn(move || {
        if buf.is_empty() {
            return None;
        }
        let r = (|| {
            let h = buf.get(..4).ok_or(Malformed("attribute header"))?;
            let len = usize::from(u16::from_ne_bytes([h[0], h[1]]));
            if len < 4 || len > buf.len() {
                return Err(Malformed("attribute length"));
            }
            let ty = u16::from_ne_bytes([h[2], h[3]]) & NLA_TYPE_MASK;
            let payload = &buf[4..len];
            buf = buf.get(align(len)..).unwrap_or(&[]);
            Ok((ty, payload))
        })();
        if r.is_err() {
            buf = &[];
        }
        Some(r)
    })
}
pub(crate) fn find(buf: &[u8], ty: u16) -> Result<Option<&[u8]>, Malformed> {
    for a in attrs(buf) {
        let (t, p) = a?;
        if t == ty {
            return Ok(Some(p));
        }
    }
    Ok(None)
}
pub(crate) fn as_u32(p: &[u8]) -> Result<u32, Malformed> {
    let b: [u8; 4] = p.try_into().map_err(|_| Malformed("u32 attribute"))?;
    Ok(u32::from_ne_bytes(b))
}
pub(crate) fn as_u64(p: &[u8]) -> Result<u64, Malformed> {
    let b: [u8; 8] = p.try_into().map_err(|_| Malformed("u64 attribute"))?;
    Ok(u64::from_ne_bytes(b))
}
pub(crate) fn as_i64(p: &[u8]) -> Result<i64, Malformed> {
    let b: [u8; 8] = p.try_into().map_err(|_| Malformed("s64 attribute"))?;
    Ok(i64::from_ne_bytes(b))
}
pub(crate) fn as_str(p: &[u8]) -> Result<&str, Malformed> {
    let p = p.strip_suffix(&[0]).unwrap_or(p);
    std::str::from_utf8(p).map_err(|_| Malformed("string attribute"))
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reply<'a> {
    Data(Message<'a>),
    Ack,
    Error { errno: i32, message: Option<String> },
    Done { errno: i32 },
}
pub(crate) fn reply(m: Message<'_>) -> Result<Reply<'_>, Malformed> {
    match m.ty {
        NLMSG_ERROR => {
            let e = m.payload.get(..4).ok_or(Malformed("error code"))?;
            let errno = -i32::from_ne_bytes([e[0], e[1], e[2], e[3]]);
            if errno == 0 {
                return Ok(Reply::Ack);
            }
            let mut message = None;
            if m.flags & NLM_F_ACK_TLVS != 0 {
                let echoed = m.payload.get(4..4 + HDRLEN).ok_or(Malformed("echoed header"))?;
                let len = if m.flags & NLM_F_CAPPED != 0 {
                    HDRLEN
                } else {
                    u32::from_ne_bytes([echoed[0], echoed[1], echoed[2], echoed[3]]) as usize
                };
                let tlvs = m.payload.get(4 + align(len)..).unwrap_or(&[]);
                if let Some(text) = find(tlvs, NLMSGERR_ATTR_MSG)? {
                    message = Some(as_str(text)?.to_string());
                }
            }
            Ok(Reply::Error { errno, message })
        }
        NLMSG_DONE => {
            let errno = match m.payload.get(..4) {
                Some(e) => -i32::from_ne_bytes([e[0], e[1], e[2], e[3]]),
                None => 0,
            };
            Ok(Reply::Done { errno })
        }
        _ => Ok(Reply::Data(m)),
    }
}
