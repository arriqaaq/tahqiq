use types::FileClass;
use wire::FileClassSpec;
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileClasses {
    specs: Vec<(FileClass, Vec<Segment>)>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Any,
    Part(String),
}
impl FileClasses {
    #[must_use]
    pub fn new(specs: &[FileClassSpec]) -> FileClasses {
        let specs = specs
            .iter()
            .map(|s| {
                let segs = s
                    .glob
                    .split('/')
                    .filter(|p| !p.is_empty())
                    .map(|p| if p == "**" { Segment::Any } else { Segment::Part(p.to_string()) })
                    .collect();
                (s.class.clone(), segs)
            })
            .collect();
        FileClasses { specs }
    }
    #[must_use]
    pub fn class_of(&self, path: &str) -> Option<FileClass> {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        self.specs.iter().find(|(_, g)| matches(g, &parts)).map(|(c, _)| c.clone())
    }
}
fn matches(glob: &[Segment], path: &[&str]) -> bool {
    match glob.split_first() {
        None => path.is_empty(),
        Some((Segment::Any, rest)) => (0..=path.len()).any(|i| matches(rest, &path[i..])),
        Some((Segment::Part(p), rest)) => {
            path.split_first().is_some_and(|(s, tail)| segment(p, s) && matches(rest, tail))
        }
    }
}
fn segment(p: &str, s: &str) -> bool {
    let pieces: Vec<&str> = p.split('*').collect();
    let [first, middle @ .., last] = pieces.as_slice() else { return p == s };
    if pieces.len() == 1 {
        return p == s;
    }
    let Some(mut rest) = s.strip_prefix(first) else { return false };
    for m in middle {
        match rest.find(m) {
            Some(i) => rest = &rest[i + m.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}
