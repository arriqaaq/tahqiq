use super::event::FsEvent;
use super::state::{Inode, StableModel};
use types::FsOpKind;
pub(crate) struct Touched(Vec<Inode>);
impl StableModel {
    fn node_at(&self, path: &str) -> Option<Inode> {
        if path.is_empty() {
            return Some(Inode::ROOT);
        }
        self.lookup(&self.current, path).ok().flatten()
    }
    fn dir_of(&self, path: &str) -> Option<Inode> {
        self.node_at(path.rsplit_once('/').map_or("", |(d, _)| d))
    }
    pub(crate) fn touched_before(&self, ev: &FsEvent) -> Touched {
        let mut any = Vec::new();
        match ev {
            FsEvent::Create { path } | FsEvent::Mkdir { path } => {
                any.extend(self.dir_of(path));
            }
            FsEvent::Link { from, to } => {
                any.extend(self.node_at(from));
                any.extend(self.dir_of(to));
            }
            FsEvent::Unlink { path, .. } | FsEvent::Rmdir { path } => {
                any.extend(self.node_at(path));
                any.extend(self.dir_of(path));
            }
            FsEvent::Rename { from, to, .. } if self.node_at(from) == self.node_at(to) => {}
            FsEvent::Rename { from, to, .. } => {
                any.extend(self.node_at(from));
                any.extend(self.node_at(to));
                any.extend(self.dir_of(from));
                any.extend(self.dir_of(to));
            }
            FsEvent::Write { path, .. } | FsEvent::Truncate { path, .. } => {
                any.extend(self.file_id(path));
            }
            _ => {}
        }
        Touched(any)
    }
    pub(crate) fn note_touched(&mut self, ev: &FsEvent, before: Touched, sizes_before: usize) {
        let Touched(mut any) = before;
        let mut data = Vec::new();
        match ev {
            FsEvent::Create { path } | FsEvent::Mkdir { path } => {
                let n = self.node_at(path);
                any.extend(n);
                data.extend(n);
            }
            FsEvent::Link { to, .. } => any.extend(self.node_at(to)),
            _ => {}
        }
        let resized: Vec<Inode> =
            self.sizes.iter().skip(sizes_before.min(self.sizes.len())).map(|s| s.file).collect();
        any.extend(&resized);
        data.extend(resized);
        self.dirty.extend(any);
        self.data_dirty.extend(data);
    }
    pub(crate) fn commits(&self, node: Inode, datasync: bool) -> bool {
        let changed =
            if datasync { self.data_dirty.contains(&node) } else { self.dirty.contains(&node) };
        changed || self.size_to_write_back(node)
    }
    pub(crate) fn size_to_write_back(&self, node: Inode) -> bool {
        let writes = self.sizes.iter().filter(|s| s.file == node && s.op == FsOpKind::Write);
        let allocated = writes.clone().filter(|s| s.journaled).map(|s| s.seq).max();
        writes.filter(|s| !s.journaled).any(|s| allocated.is_none_or(|a| s.seq > a))
    }
    pub(crate) fn commit(&mut self) -> bool {
        self.dirty.clear();
        self.data_dirty.clear();
        if self.next_seq > self.committed {
            self.committed = self.next_seq;
            true
        } else {
            false
        }
    }
}
