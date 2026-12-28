//! Hooks run at the worktree root. Only commit hooks see the candidate index and disabled editor.
use crate::Context;
use fori_core::{Error, Result, child};
use fori_repo::Hooks;
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
    process::Command,
};

fn quote(dst: &mut Vec<u8>, value: &[u8]) {
    dst.push(b'\'');
    for &b in value {
        if matches!(b, b'\'' | b'!') {
            dst.extend_from_slice(b"'\\");
            dst.push(b);
            dst.push(b'\'');
        } else {
            dst.push(b);
        }
    }
    dst.push(b'\'');
}

fn parameters(args: &[OsString]) -> OsString {
    let mut dst = std::env::var_os("GIT_CONFIG_PARAMETERS").unwrap_or_default().into_vec();
    for arg in args {
        if !dst.is_empty() {
            dst.push(b' ');
        }
        let mut pair = arg.as_bytes().splitn(2, |c| *c == b'=');
        quote(&mut dst, pair.next().unwrap_or_default());
        dst.push(b'=');
        if let Some(value) = pair.next() {
            quote(&mut dst, value);
        }
    }
    OsString::from_vec(dst)
}

impl Context<'_> {
    pub(super) fn hook(
        &self,
        name: &str,
        args: &[&OsStr],
        index: Option<&Path>,
        input: Option<&[u8]>,
    ) -> Result<Option<i32>> {
        let layout = &self.repo.layout;
        let Some(path) = Hooks::new(&self.repo)?.find(name) else { return Ok(None) };
        let root = layout.worktree.as_deref().unwrap_or(&layout.git_dir);
        let mut cmd = Command::new(path.strip_prefix(root).unwrap_or(&path));
        child::prepare_path(&mut cmd);
        if let Some([name, email, date]) = &self.author_env {
            cmd.env("GIT_AUTHOR_NAME", name).env("GIT_AUTHOR_EMAIL", email).env("GIT_AUTHOR_DATE", date);
        }
        cmd.args(args).current_dir(root).env("GIT_PREFIX", OsStr::from_bytes(&layout.prefix));
        if self.git_dir.is_some() {
            cmd.env("GIT_DIR", &layout.git_dir);
        }
        if !self.optional_locks {
            cmd.env("GIT_OPTIONAL_LOCKS", "0");
        }
        if !self.overrides.is_empty() {
            cmd.env("GIT_CONFIG_PARAMETERS", parameters(&self.overrides));
        }
        if let Some(index) = index {
            let file = if index == layout.index_file { index.strip_prefix(root).unwrap_or(index) } else { index };
            cmd.env("GIT_INDEX_FILE", file).env("GIT_EDITOR", ":");
        }
        child::hook(cmd, input).map(Some)
    }

    pub(super) fn post_index_change(&self, workdir: bool, skip: bool) -> Result<()> {
        let flag = |set| OsStr::new(if set { "1" } else { "0" });
        if let Err(e) = self.hook("post-index-change", &[flag(workdir), flag(skip)], None, None) {
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "error: {e}");
        }
        Ok(())
    }

    pub(super) fn root(&self) -> Result<&Path> {
        self.repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("this operation must be run in a work tree"))
    }
}
