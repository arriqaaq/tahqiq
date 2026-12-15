#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KeySpace<'a> {
    pub(crate) prefix: &'a str,
}
impl KeySpace<'_> {
    pub(crate) fn key(&self, id: u64) -> Vec<u8> {
        let mut k = self.prefix.as_bytes().to_vec();
        k.extend_from_slice(format!("{id:016x}").as_bytes());
        k
    }
    pub(crate) fn id(&self, key: &[u8]) -> Option<u64> {
        let rest = key.strip_prefix(self.prefix.as_bytes())?;
        let s = std::str::from_utf8(rest).ok()?;
        let id = u64::from_str_radix(s, 16).ok()?;
        (format!("{id:016x}") == s).then_some(id)
    }
    pub(crate) fn beside(&self, n: u64) -> Option<Vec<u8>> {
        let mut k = self.prefix.as_bytes().to_vec();
        let last = k.pop()?.checked_sub(1)?;
        k.push(last);
        k.extend_from_slice(format!("~ballast/{n:016x}").as_bytes());
        Some(k)
    }
    pub(crate) fn range(&self) -> (Vec<u8>, Vec<u8>) {
        let p = self.prefix.as_bytes();
        (p.to_vec(), prefix_end(p).unwrap_or_default())
    }
}
pub(crate) fn prefix_end(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut end = prefix.to_vec();
    while let Some(last) = end.pop() {
        if last < 0xff {
            end.push(last + 1);
            return Some(end);
        }
    }
    None
}
