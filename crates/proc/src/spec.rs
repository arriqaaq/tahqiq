use std::ffi::OsString;
use std::path::{Path, PathBuf};
#[derive(Debug, Clone)]
pub struct Spec {
    pub(crate) name: String,
    pub(crate) program: PathBuf,
    pub(crate) args: Vec<OsString>,
    pub(crate) env_clear: bool,
    pub(crate) env: Vec<(OsString, Option<OsString>)>,
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) stderr: Option<PathBuf>,
    pub(crate) pipes: bool,
    #[cfg(target_os = "linux")]
    pub(crate) namespaces: Vec<crate::Namespace>,
}
impl Spec {
    #[must_use]
    pub fn new(name: impl Into<String>, program: impl AsRef<Path>) -> Spec {
        Spec {
            name: name.into(),
            program: program.as_ref().to_path_buf(),
            args: Vec::new(),
            env_clear: false,
            env: Vec::new(),
            cwd: None,
            stderr: None,
            pipes: true,
            #[cfg(target_os = "linux")]
            namespaces: Vec::new(),
        }
    }
    #[must_use]
    pub fn arg(mut self, arg: impl Into<OsString>) -> Spec {
        self.args.push(arg.into());
        self
    }
    #[must_use]
    pub fn args<I, A>(mut self, args: I) -> Spec
    where
        I: IntoIterator<Item = A>,
        A: Into<OsString>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }
    #[must_use]
    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Spec {
        self.env.push((key.into(), Some(value.into())));
        self
    }
    #[must_use]
    pub fn env_remove(mut self, key: impl Into<OsString>) -> Spec {
        self.env.push((key.into(), None));
        self
    }
    #[must_use]
    pub fn env_clear(mut self) -> Spec {
        self.env_clear = true;
        self.env.clear();
        self
    }
    #[must_use]
    pub fn cwd(mut self, dir: impl AsRef<Path>) -> Spec {
        self.cwd = Some(dir.as_ref().to_path_buf());
        self
    }
    #[must_use]
    pub fn stderr(mut self, file: impl AsRef<Path>) -> Spec {
        self.stderr = Some(file.as_ref().to_path_buf());
        self
    }
    #[must_use]
    pub fn no_pipes(mut self) -> Spec {
        self.pipes = false;
        self
    }
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn enter(mut self, namespace: crate::Namespace) -> Spec {
        self.namespaces.retain(|n| n.kind() != namespace.kind());
        self.namespaces.push(namespace);
        self.namespaces.sort_by_key(crate::Namespace::kind);
        self
    }
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
    #[must_use]
    pub fn program(&self) -> &Path {
        &self.program
    }
}
