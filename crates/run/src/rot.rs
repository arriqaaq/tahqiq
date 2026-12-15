use crate::replay::RecordedDamage;
use disk::policy::Matches;
use disk::rot::{Change, Choice, Rest};
use faults::rot::RotPackage;
use std::sync::{Arc, Mutex, PoisonError};
use types::{Incarnation, Rot};
pub(crate) trait Between: Send {
    fn after_kill(&mut self, incarnation: Incarnation) -> bool;
}
pub(crate) struct DrawnRot(pub(crate) Arc<Mutex<RotPackage>>);
impl Between for DrawnRot {
    fn after_kill(&mut self, _: Incarnation) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).down()
    }
}
pub(crate) struct RecordedBetween(pub(crate) std::collections::BTreeSet<u64>);
impl Between for RecordedBetween {
    fn after_kill(&mut self, incarnation: Incarnation) -> bool {
        self.0.remove(&u64::from(incarnation.0))
    }
}
pub(crate) struct RecordedRot {
    queues: std::collections::BTreeMap<(u64, When), std::collections::VecDeque<RecordedDamage>>,
    total: u64,
    exact: u64,
    by_class: u64,
}
impl RecordedRot {
    pub(crate) fn new(damage: &[RecordedDamage]) -> RecordedRot {
        let mut queues: std::collections::BTreeMap<_, std::collections::VecDeque<_>> =
            std::collections::BTreeMap::new();
        for d in damage {
            let when = match (&d.anchor, d.read) {
                _ if d.how.on_write() => When::Write,
                (_, Some(_)) => When::Read,
                (Some(_), None) => When::Live,
                (None, None) => When::Down,
            };
            queues.entry((d.incarnation, when)).or_default().push_back(d.clone());
        }
        RecordedRot { queues, total: damage.len() as u64, exact: 0, by_class: 0 }
    }
    pub(crate) fn matches(&self) -> Matches {
        Matches {
            exact: self.exact,
            by_class: self.by_class,
            unmatched: self.total - self.exact - self.by_class,
        }
    }
}
fn meta_for(rest: &Rest<'_>, path: &str, d: &RecordedDamage) -> Option<Change> {
    use disk::model::MetaChange;
    if !rest.wholly_at_rest(path) {
        return None;
    }
    let size = rest.size(path)?;
    let change = match d.how {
        Rot::Vanish => MetaChange::Vanish,
        Rot::Unopenable => MetaChange::Unopenable,
        Rot::Short if d.offset < size => MetaChange::Resize { size: d.offset },
        Rot::Long => MetaChange::Resize { size: size + d.len },
        _ => return None,
    };
    Some(Change::Meta(change))
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum When {
    Down,
    Live,
    Read,
    Write,
}
fn change_for(rest: &Rest<'_>, path: &str, d: &RecordedDamage) -> Option<Change> {
    if d.how.on_meta() {
        return meta_for(rest, path, d);
    }
    let range = d.offset..d.offset + d.len;
    if !rest.at_rest(path, range.clone()) {
        return None;
    }
    if let Some(r) = rest.when().reading()
        && (range.start < r.start || range.end > r.end)
    {
        return None;
    }
    if d.how == Rot::Unreadable {
        return Some(Change::Unreadable(d.len));
    }
    let now = rest.read(path, range.clone()).ok()?;
    let after = match d.how {
        Rot::Zero => vec![0; now.len()],
        Rot::Revert => {
            let page = d.offset / disk::model::PAGE;
            let runs = rest.previous_synced(path, page).ok()??;
            let mut bytes = now.clone();
            for (o, b) in runs {
                for (i, byte) in b.into_iter().enumerate() {
                    let at = o + i as u64;
                    if range.contains(&at) {
                        bytes[usize::try_from(at - d.offset).ok()?] = byte;
                    }
                }
            }
            bytes
        }
        _ if now == d.before => d.after.clone(),
        _ => now.iter().zip(d.before.iter().zip(&d.after)).map(|(n, (b, a))| n ^ (b ^ a)).collect(),
    };
    (after != now).then_some(Change::Bytes(after))
}
impl disk::rot::Damager for RecordedRot {
    fn choose(&mut self, rest: &Rest<'_>) -> Option<Choice> {
        let when = match rest.when() {
            disk::rot::When::Down => When::Down,
            disk::rot::When::Live { .. } => When::Live,
            disk::rot::When::Read { .. } => When::Read,
            disk::rot::When::Write { .. } => When::Write,
        };
        let d = self.queues.get_mut(&(rest.incarnation(), when))?.pop_front()?;
        if let disk::rot::When::Write { at, offset, len, how } = rest.when() {
            if d.how != *how || d.len != *len {
                return None;
            }
            let (to, change) = match how {
                Rot::Misdirect => (d.offset, Change::Landed(*len)),
                _ => (*offset, Change::Dropped(*len)),
            };
            if at.path == d.path {
                self.exact += 1;
            } else {
                self.by_class += 1;
            }
            return Some(Choice { path: at.path.clone(), offset: to, how: d.how, change });
        }
        let read_path = match rest.when() {
            disk::rot::When::Read { at, .. } => Some(at.path.clone()),
            _ => None,
        };
        let here = read_path.as_ref().is_none_or(|p| *p == d.path);
        if here && let Some(change) = change_for(rest, &d.path, &d) {
            self.exact += 1;
            return Some(Choice { path: d.path.clone(), offset: d.offset, how: d.how, change });
        }
        let other = rest
            .files()
            .into_iter()
            .filter(|f| f.path != d.path && d.class.is_some() && f.class == d.class)
            .filter(|f| read_path.as_ref().is_none_or(|p| *p == f.path))
            .find_map(|f| change_for(rest, &f.path, &d).map(|c| (f.path, c)));
        let (path, change) = other?;
        self.by_class += 1;
        Some(Choice { path, offset: d.offset, how: d.how, change })
    }
}
