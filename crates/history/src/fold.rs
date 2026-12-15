use crate::event::Entry;
use std::any::Any;
use std::marker::PhantomData;
pub trait Fold {
    type Output;
    fn step(&mut self, entry: &Entry);
    fn finish(self) -> Self::Output;
}
pub trait Merge: Fold + Sized {
    #[must_use]
    fn fresh(&self) -> Self;
    fn merge(&mut self, next: Self);
}
pub fn run<'a, F: Fold>(mut fold: F, entries: impl IntoIterator<Item = &'a Entry>) -> F::Output {
    for e in entries {
        fold.step(e);
    }
    fold.finish()
}
#[derive(Debug, Clone)]
pub struct FnFold<S, F> {
    state: S,
    step: F,
}
pub fn fold_fn<S, F: FnMut(&mut S, &Entry)>(init: S, step: F) -> FnFold<S, F> {
    FnFold { state: init, step }
}
impl<S, F: FnMut(&mut S, &Entry)> Fold for FnFold<S, F> {
    type Output = S;
    fn step(&mut self, entry: &Entry) {
        (self.step)(&mut self.state, entry);
    }
    fn finish(self) -> S {
        self.state
    }
}
macro_rules! tuple_fold {
    ($($name:ident $idx:tt),+) => {
        impl <$($name : Fold),+> Fold for ($($name,)+) { type Output = ($($name
        ::Output,)+); fn step(& mut self, entry : & Entry) { $(self.$idx .step(entry);)+
        } fn finish(self) -> Self::Output { ($(self.$idx .finish(),)+) } } impl <$($name
        : Merge),+> Merge for ($($name,)+) { fn fresh(& self) -> Self { ($(self.$idx
        .fresh(),)+) } fn merge(& mut self, next : Self) { $(self.$idx .merge(next
        .$idx);)+ } }
    };
}
tuple_fold!(A 0);
tuple_fold!(A 0, B 1);
tuple_fold!(A 0, B 1, C 2);
tuple_fold!(A 0, B 1, C 2, D 3);
tuple_fold!(A 0, B 1, C 2, D 3, E 4);
tuple_fold!(A 0, B 1, C 2, D 3, E 4, F 5);
tuple_fold!(A 0, B 1, C 2, D 3, E 4, F 5, G 6);
tuple_fold!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);
trait ErasedFold: Send {
    fn step(&mut self, entry: &Entry);
    fn finish(self: Box<Self>) -> Box<dyn Any + Send>;
}
struct Erased<F>(F);
impl<F> ErasedFold for Erased<F>
where
    F: Fold + Send + 'static,
    F::Output: Send + 'static,
{
    fn step(&mut self, entry: &Entry) {
        self.0.step(entry);
    }
    fn finish(self: Box<Self>) -> Box<dyn Any + Send> {
        Box::new(self.0.finish())
    }
}
#[derive(Default)]
pub struct FoldSet {
    folds: Vec<Box<dyn ErasedFold>>,
}
impl core::fmt::Debug for FoldSet {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("FoldSet").field("folds", &self.folds.len()).finish()
    }
}
#[derive(Debug)]
pub struct Handle<T> {
    slot: usize,
    _output: PhantomData<fn() -> T>,
}
impl FoldSet {
    #[must_use]
    pub fn new() -> FoldSet {
        FoldSet::default()
    }
    pub fn register<F>(&mut self, fold: F) -> Handle<F::Output>
    where
        F: Fold + Send + 'static,
        F::Output: Send + 'static,
    {
        self.folds.push(Box::new(Erased(fold)));
        Handle { slot: self.folds.len() - 1, _output: PhantomData }
    }
    #[must_use]
    pub fn len(&self) -> usize {
        self.folds.len()
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.folds.is_empty()
    }
}
impl Fold for FoldSet {
    type Output = Outputs;
    fn step(&mut self, entry: &Entry) {
        for f in &mut self.folds {
            f.step(entry);
        }
    }
    fn finish(self) -> Outputs {
        Outputs { slots: self.folds.into_iter().map(|f| Some(f.finish())).collect() }
    }
}
pub struct Outputs {
    slots: Vec<Option<Box<dyn Any + Send>>>,
}
impl core::fmt::Debug for Outputs {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Outputs").field("slots", &self.slots.len()).finish()
    }
}
impl Outputs {
    pub fn take<T: 'static>(&mut self, handle: &Handle<T>) -> Option<T> {
        let slot = self.slots.get_mut(handle.slot)?;
        match slot.take()?.downcast::<T>() {
            Ok(t) => Some(*t),
            Err(other) => {
                *slot = Some(other);
                None
            }
        }
    }
}
