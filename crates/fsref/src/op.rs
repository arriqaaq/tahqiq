use serde::{Deserialize, Serialize};
use types::FsOpKind;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Ino(pub u64);
impl Ino {
    pub const ROOT: Ino = Ino(0);
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum File {
    Path(String),
    Ino(Ino),
}
impl From<&str> for File {
    fn from(p: &str) -> File {
        File::Path(p.to_string())
    }
}
impl From<String> for File {
    fn from(p: String) -> File {
        File::Path(p)
    }
}
impl From<Ino> for File {
    fn from(i: Ino) -> File {
        File::Ino(i)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Dentry {
    pub path: String,
    pub gone: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Op {
    Create {
        path: String,
    },
    Mkdir {
        path: String,
    },
    Write {
        file: File,
        offset: u64,
        data: Vec<u8>,
    },
    Truncate {
        file: File,
        size: u64,
    },
    Fsync {
        file: File,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dentry: Option<Dentry>,
    },
    Fdatasync {
        file: File,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dentry: Option<Dentry>,
    },
    Fsyncdir {
        dir: File,
    },
    Unlink {
        path: String,
    },
    Rmdir {
        path: String,
    },
    Rename {
        from: String,
        to: String,
    },
    Link {
        from: String,
        to: String,
    },
    Close {
        file: File,
    },
    WritebackFail {
        file: File,
        page: u64,
    },
}
impl Op {
    pub fn create(path: impl Into<String>) -> Op {
        Op::Create { path: path.into() }
    }
    pub fn mkdir(path: impl Into<String>) -> Op {
        Op::Mkdir { path: path.into() }
    }
    pub fn write(file: impl Into<File>, offset: u64, data: &[u8]) -> Op {
        Op::Write { file: file.into(), offset, data: data.to_vec() }
    }
    pub fn truncate(file: impl Into<File>, size: u64) -> Op {
        Op::Truncate { file: file.into(), size }
    }
    pub fn fsync(file: impl Into<File>) -> Op {
        Op::Fsync { file: file.into(), dentry: None }
    }
    pub fn fdatasync(file: impl Into<File>) -> Op {
        Op::Fdatasync { file: file.into(), dentry: None }
    }
    pub fn fsyncdir(dir: impl Into<File>) -> Op {
        Op::Fsyncdir { dir: dir.into() }
    }
    pub fn unlink(path: impl Into<String>) -> Op {
        Op::Unlink { path: path.into() }
    }
    pub fn rmdir(path: impl Into<String>) -> Op {
        Op::Rmdir { path: path.into() }
    }
    pub fn rename(from: impl Into<String>, to: impl Into<String>) -> Op {
        Op::Rename { from: from.into(), to: to.into() }
    }
    pub fn link(from: impl Into<String>, to: impl Into<String>) -> Op {
        Op::Link { from: from.into(), to: to.into() }
    }
    pub fn close(file: impl Into<File>) -> Op {
        Op::Close { file: file.into() }
    }
    pub fn writeback_fail(file: impl Into<File>, page: u64) -> Op {
        Op::WritebackFail { file: file.into(), page }
    }
    #[must_use]
    pub fn kind(&self) -> Option<FsOpKind> {
        Some(match self {
            Op::Create { .. } => FsOpKind::Create,
            Op::Mkdir { .. } => FsOpKind::Mkdir,
            Op::Write { .. } => FsOpKind::Write,
            Op::Truncate { .. } => FsOpKind::Truncate,
            Op::Fsync { .. } => FsOpKind::Fsync,
            Op::Fdatasync { .. } => FsOpKind::Fdatasync,
            Op::Fsyncdir { .. } => FsOpKind::Fsyncdir,
            Op::Unlink { .. } => FsOpKind::Unlink,
            Op::Rmdir { .. } => FsOpKind::Rmdir,
            Op::Rename { .. } => FsOpKind::Rename,
            Op::Link { .. } => FsOpKind::Link,
            Op::Close { .. } => FsOpKind::Release,
            Op::WritebackFail { .. } => return None,
        })
    }
}
pub(crate) fn check_path(p: &str) -> Result<(), String> {
    if p.is_empty() {
        return Err("the root has no name to create, remove or rename".into());
    }
    for c in p.split('/') {
        if c.is_empty() || c == "." || c == ".." || c.contains('\0') {
            return Err(format!("malformed path {p:?}"));
        }
    }
    Ok(())
}
pub(crate) fn parent(p: &str) -> &str {
    p.rsplit_once('/').map_or("", |(dir, _)| dir)
}
pub(crate) fn is_within(p: &str, ancestor: &str) -> bool {
    ancestor.is_empty()
        || p == ancestor
        || (p.len() > ancestor.len()
            && p.starts_with(ancestor)
            && p.as_bytes()[ancestor.len()] == b'/')
}
