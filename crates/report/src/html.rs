use crate::escape::{clean, clean_lines, entities};
pub type Attr<'a> = (&'static str, &'a str);
#[derive(Debug, Default)]
pub struct Html {
    out: String,
}
impl Html {
    #[must_use]
    pub fn new() -> Html {
        Html::default()
    }
    #[must_use]
    pub fn finish(self) -> String {
        self.out
    }
    #[must_use]
    pub fn len(&self) -> usize {
        self.out.len()
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.out.is_empty()
    }
    fn attrs(&mut self, attrs: &[Attr<'_>]) {
        for (k, v) in attrs {
            self.out.push(' ');
            self.out.push_str(k);
            self.out.push_str("=\"");
            self.out.push_str(&entities(&clean(v)));
            self.out.push('"');
        }
    }
    pub fn el(&mut self, tag: &'static str, attrs: &[Attr<'_>], inner: impl FnOnce(&mut Html)) {
        self.out.push('<');
        self.out.push_str(tag);
        self.attrs(attrs);
        self.out.push('>');
        inner(self);
        self.out.push_str("</");
        self.out.push_str(tag);
        self.out.push('>');
    }
    pub fn leaf(&mut self, tag: &'static str, attrs: &[Attr<'_>], text: &str) {
        self.el(tag, attrs, |h| h.text(text));
    }
    pub fn leaf_bytes(&mut self, tag: &'static str, attrs: &[Attr<'_>], b: &[u8]) {
        self.el(tag, attrs, |h| h.bytes(b));
    }
    pub fn void(&mut self, tag: &'static str, attrs: &[Attr<'_>]) {
        self.out.push('<');
        self.out.push_str(tag);
        self.attrs(attrs);
        self.out.push_str("/>");
    }
    pub fn text(&mut self, s: &str) {
        self.out.push_str(&entities(&clean(s)));
    }
    pub fn bytes(&mut self, b: &[u8]) {
        self.out.push_str(&entities(&crate::escape::clean_bytes(b)));
    }
    pub fn lines(&mut self, b: &[u8]) {
        self.out.push_str(&entities(&clean_lines(b)));
    }
    pub(crate) fn own(&mut self, markup: &'static str) {
        self.out.push_str(markup);
    }
    pub fn append(&mut self, other: &Html) {
        self.out.push_str(&other.out);
    }
}
