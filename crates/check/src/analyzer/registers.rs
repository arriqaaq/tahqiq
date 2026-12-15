use super::{Analysis, Class, Facts, KeyTree, Read, VersionOrder, show};
use history::{Key, Outcome};
#[derive(Debug, Clone, Copy, Default)]
pub struct Registers;
impl VersionOrder for Registers {
    fn tree(&self, f: &Facts<'_>, key: &Key, _: &[Read<'_>], a: &mut Analysis) -> KeyTree {
        let mut tree = KeyTree::default();
        let writes = f.installs.iter().filter(|(v, i)| {
            i.key == key
                && !f.ambiguous.contains(v)
                && (f.outcome(i.t) != Outcome::Info || f.committed.contains(&i.t))
        });
        for (&v, i) in writes {
            match i.version.prev {
                Some(p) if f.installer(p).is_some_and(|x| x.key == key) => {
                    tree.parent.insert(v, Some(p));
                }
                Some(p) if !f.unrecorded(p.0) => {
                    let d = format!(
                        "{}.{} of {} names {}.{}, which nobody wrote there",
                        v.0,
                        v.1,
                        show(key),
                        p.0,
                        p.1
                    );
                    a.report(Class::Garbage, key, f.op(i.t), d, None);
                }
                Some(_) => {}
                None if f.read_absent_first(i) => {
                    tree.parent.insert(v, None);
                }
                None => {
                    tree.undecided.get_or_insert_with(|| {
                        format!(
                            "{}.{} of {} was written blind: its place is unknown",
                            v.0,
                            v.1,
                            show(key)
                        )
                    });
                }
            }
        }
        tree
    }
}
