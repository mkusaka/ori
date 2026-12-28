use crate::Repository;
use fori_core::Result;
use rustix::fs::{Access, AtFlags, CWD, accessat};
use std::path::PathBuf;

pub struct Hooks {
    directory: PathBuf,
}
impl Hooks {
    pub fn new(repo: &Repository) -> Result<Self> {
        let layout = &repo.layout;
        let directory = match repo.config.path("core.hookspath")? {
            Some(path) => layout.worktree.as_ref().unwrap_or(&layout.git_dir).join(path),
            None => layout.common_dir.join("hooks"),
        };
        Ok(Self { directory })
    }
    pub fn find(&self, name: &str) -> Option<PathBuf> {
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
            return None;
        }
        let p = self.directory.join(name);
        (p.is_file() && accessat(CWD, &p, Access::EXEC_OK, AtFlags::empty()).is_ok()).then_some(p)
    }
}
