pub(crate) const MAGIC: [u8; 4] = *b"TKVR";
pub(crate) const HEADER: usize = 12;
pub(crate) type Write = (Vec<u8>, Option<Vec<u8>>);
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Rec {
    WalHead { epoch: u64, base: u64, clock: u64 },
    SnapHead { epoch: u64, version: u64, clock: u64 },
    Commit { version: u64, writes: Vec<Write> },
    Clock { upto: u64 },
    Rows { rows: Vec<(Vec<u8>, Vec<u8>)> },
    End { count: u64 },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) offset: u64,
    pub(crate) epoch: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Read {
    pub(crate) rec: Rec,
    pub(crate) place: Option<Place>,
    pub(crate) end: usize,
    pub(crate) crc_ok: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bad {
    Incomplete,
    Malformed,
}
pub(crate) fn encode(rec: &Rec, place: Option<Place>) -> Vec<u8> {
    let mut p = Vec::new();
    if let Some(place) = place {
        u64s(&mut p, &[place.offset, place.epoch]);
    }
    match rec {
        Rec::WalHead { epoch, base, clock } => {
            p.push(1);
            u64s(&mut p, &[*epoch, *base, *clock]);
        }
        Rec::SnapHead { epoch, version, clock } => {
            p.push(2);
            u64s(&mut p, &[*epoch, *version, *clock]);
        }
        Rec::Commit { version, writes } => {
            p.push(3);
            u64s(&mut p, &[*version]);
            len(&mut p, writes.len());
            for (k, v) in writes {
                p.push(u8::from(v.is_some()));
                bytes(&mut p, k);
                if let Some(v) = v {
                    bytes(&mut p, v);
                }
            }
        }
        Rec::Clock { upto } => {
            p.push(4);
            u64s(&mut p, &[*upto]);
        }
        Rec::Rows { rows } => {
            p.push(5);
            len(&mut p, rows.len());
            for (k, v) in rows {
                bytes(&mut p, k);
                bytes(&mut p, v);
            }
        }
        Rec::End { count } => {
            p.push(6);
            u64s(&mut p, &[*count]);
        }
    }
    let mut out = Vec::with_capacity(HEADER + p.len());
    out.extend_from_slice(&MAGIC);
    len(&mut out, p.len());
    out.extend_from_slice(&crc(&p).to_le_bytes());
    out.extend_from_slice(&p);
    out
}
pub(crate) fn read(buf: &[u8], at: usize, located: bool) -> Result<Read, Bad> {
    let head = buf.get(at..at + HEADER).ok_or(Bad::Incomplete)?;
    if head[..4] != MAGIC {
        return Err(Bad::Malformed);
    }
    let n = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    let stored = u32::from_le_bytes([head[8], head[9], head[10], head[11]]);
    let end = at + HEADER + n;
    let payload = buf.get(at + HEADER..end).ok_or(Bad::Incomplete)?;
    let crc_ok = crc(payload) == stored;
    let mut r = Reader(payload);
    let place = if located {
        Some(Place {
            offset: r.u64().ok_or(Bad::Malformed)?,
            epoch: r.u64().ok_or(Bad::Malformed)?,
        })
    } else {
        None
    };
    let rec = r.rec().ok_or(Bad::Malformed)?;
    if !r.0.is_empty() {
        return Err(Bad::Malformed);
    }
    Ok(Read { rec, place, end, crc_ok })
}
fn crc(payload: &[u8]) -> u32 {
    let n = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    crc32c::crc32c_append(crc32c::crc32c(&n.to_le_bytes()), payload)
}
fn u64s(out: &mut Vec<u8>, xs: &[u64]) {
    for x in xs {
        out.extend_from_slice(&x.to_le_bytes());
    }
}
fn len(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(&u32::try_from(n).unwrap_or(u32::MAX).to_le_bytes());
}
fn bytes(out: &mut Vec<u8>, b: &[u8]) {
    len(out, b.len());
    out.extend_from_slice(b);
}
struct Reader<'a>(&'a [u8]);
impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> Option<u64> {
        let b: [u8; 8] = self.take(8)?.try_into().ok()?;
        Some(u64::from_le_bytes(b))
    }
    fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = self.u32()? as usize;
        self.take(n).map(<[u8]>::to_vec)
    }
    fn count(&mut self) -> Option<usize> {
        let n = self.u32()? as usize;
        (n <= self.0.len()).then_some(n)
    }
    fn rec(&mut self) -> Option<Rec> {
        Some(match self.u8()? {
            1 => Rec::WalHead { epoch: self.u64()?, base: self.u64()?, clock: self.u64()? },
            2 => Rec::SnapHead { epoch: self.u64()?, version: self.u64()?, clock: self.u64()? },
            3 => {
                let version = self.u64()?;
                let n = self.count()?;
                let mut writes = Vec::with_capacity(n);
                for _ in 0..n {
                    let put = match self.u8()? {
                        0 => false,
                        1 => true,
                        _ => return None,
                    };
                    let k = self.bytes()?;
                    writes.push((k, if put { Some(self.bytes()?) } else { None }));
                }
                Rec::Commit { version, writes }
            }
            4 => Rec::Clock { upto: self.u64()? },
            5 => {
                let n = self.count()?;
                let mut rows = Vec::with_capacity(n);
                for _ in 0..n {
                    rows.push((self.bytes()?, self.bytes()?));
                }
                Rec::Rows { rows }
            }
            6 => Rec::End { count: self.u64()? },
            _ => return None,
        })
    }
}
