pub use history::certificate::Label;
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct LabelSet(u8);
impl core::fmt::Debug for LabelSet {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}
const fn bit(l: Label) -> u8 {
    1 << (l as u8)
}
impl LabelSet {
    pub const EMPTY: LabelSet = LabelSet(0);
    pub const DEPENDENCY: LabelSet =
        LabelSet(bit(Label::Ww) | bit(Label::Wr) | bit(Label::Wwp) | bit(Label::Wrp));
    pub const WRITE_WRITE: LabelSet = LabelSet(bit(Label::Ww) | bit(Label::Wwp));
    pub const WRITE_READ: LabelSet = LabelSet(bit(Label::Wr) | bit(Label::Wrp));
    pub const ANTI_ITEM: LabelSet = LabelSet(bit(Label::Rw));
    pub const ANTI: LabelSet = LabelSet(bit(Label::Rw) | bit(Label::Rwp));
    pub const PROCESS: LabelSet = LabelSet(bit(Label::Process));
    pub const ORDER: LabelSet = LabelSet(bit(Label::Process) | bit(Label::Realtime));
    pub const ALL: LabelSet = LabelSet(0xff);
    #[must_use]
    pub const fn of(l: Label) -> LabelSet {
        LabelSet(bit(l))
    }
    #[must_use]
    pub const fn union(self, other: LabelSet) -> LabelSet {
        LabelSet(self.0 | other.0)
    }
    #[must_use]
    pub const fn intersect(self, other: LabelSet) -> LabelSet {
        LabelSet(self.0 & other.0)
    }
    #[must_use]
    pub const fn minus(self, other: LabelSet) -> LabelSet {
        LabelSet(self.0 & !other.0)
    }
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
    #[must_use]
    pub const fn meets(self, other: LabelSet) -> bool {
        self.0 & other.0 != 0
    }
    #[must_use]
    pub const fn contains(self, l: Label) -> bool {
        self.0 & bit(l) != 0
    }
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }
    pub fn iter(self) -> impl Iterator<Item = Label> {
        Label::ALL.into_iter().filter(move |l| self.contains(*l))
    }
}
impl From<Label> for LabelSet {
    fn from(l: Label) -> Self {
        LabelSet::of(l)
    }
}
impl FromIterator<Label> for LabelSet {
    fn from_iter<T: IntoIterator<Item = Label>>(iter: T) -> Self {
        iter.into_iter().fold(LabelSet::EMPTY, |s, l| s.union(LabelSet::of(l)))
    }
}
