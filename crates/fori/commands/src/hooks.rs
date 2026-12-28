//! Hooks run at the worktree root. Only commit hooks see the candidate index and disabled editor.
use crate::Context;
use fori_core::{Error, Result, child};
use fori_repo::Hooks;
use std::{ffi::OsStr, path::Path, process::Command};

impl Context<'_> {
    pub(super) fn hook(
        &self,
        name: &str,
        args: &[&OsStr],
        index: Option<&Path>,
        input: Option<&[u8]>,
    ) -> Result<Option<i32>> {
        let layout = &self.repo.layout;
        let hooks = Hooks::new(&self.repo)?;
        let root = layout.worktree.as_deref().unwrap_or(&layout.git_dir);
        let run = |mut cmd: Command| {
            self.repo.child_env(&mut cmd);
            if let Some([name, email, date]) = &self.author_env {
                cmd.env("GIT_AUTHOR_NAME", name).env("GIT_AUTHOR_EMAIL", email).env("GIT_AUTHOR_DATE", date);
            }
            cmd.args(args).current_dir(root);
            if let Some(index) = index {
                let file = if index == layout.index_file { index.strip_prefix(root).unwrap_or(index) } else { index };
                cmd.env("GIT_INDEX_FILE", file).env("GIT_EDITOR", ":");
            }
            child::hook(cmd, input)
        };
        let mut result = None;
        for command in hooks.configured(name)? {
            let mut cmd = Command::new("/bin/sh");
            let mut script = command.to_owned();
            if !args.is_empty() {
                script.push(" \"$@\"");
            }
            cmd.arg("-c").arg(script).arg(command);
            let code = run(cmd)?;
            result = Some(code);
            if code != 0 {
                return Ok(result);
            }
        }
        if let Some(path) = hooks.find(name) {
            result = Some(run(Command::new(path.strip_prefix(root).unwrap_or(&path)))?);
        }
        Ok(result)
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
