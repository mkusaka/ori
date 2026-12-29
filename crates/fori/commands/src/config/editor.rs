use crate::Context;
use fori_core::{Error, Result};
use std::{ffi::OsString, fs, os::unix::ffi::OsStringExt, path::Path};

pub(crate) fn comment<'a>(ctx: &'a Context<'_>) -> Result<&'a [u8]> {
    let config = &ctx.repo.config;
    let prefix = config.get("core.commentstring").or_else(|| config.get("core.commentchar")).unwrap_or(b"#");
    if prefix.is_empty() || prefix.contains(&b'\n') {
        return Err(Error::invalid("invalid comment prefix"));
    }
    Ok(if prefix.eq_ignore_ascii_case(b"auto") { b"#" } else { prefix })
}

fn program(config: &fori_repo::Config) -> Result<OsString> {
    crate::var::editor(config)
        .map(OsString::from_vec)
        .ok_or_else(|| Error::invalid("Terminal is dumb, but EDITOR unset"))
}

pub(super) fn edit_config(config: &fori_repo::Config, cwd: &Path, path: &Path) -> Result<()> {
    launch(program(config)?, cwd, path, None)
}

pub(crate) fn launch(editor: OsString, cwd: &Path, path: &Path, ctx: Option<&Context<'_>>) -> Result<()> {
    launch_in(editor, cwd, path, ctx.map(|ctx| &ctx.repo))
}

fn launch_in(editor: OsString, cwd: &Path, path: &Path, repo: Option<&fori_repo::Repository>) -> Result<()> {
    if editor == ":" {
        return Ok(());
    }
    let mut command = fori_core::child::shell(&editor, true);
    command.arg(path).current_dir(cwd);
    if let Some(repo) = repo {
        repo.child_env(&mut command);
    }
    let status = fori_core::child::status(&mut command, "editor").map_err(|e| Error::io("run editor", path, e))?;
    fori_core::child::report_signal(&editor, status);
    if !status.success() {
        return Err(Error::invalid("there was a problem with the editor"));
    }
    Ok(())
}

pub(crate) fn edit(ctx: &Context<'_>, file: &'static str, template: &[u8]) -> Result<Vec<u8>> {
    edit_in(&ctx.repo, file, template)
}

pub(crate) fn edit_in(repo: &fori_repo::Repository, file: &'static str, template: &[u8]) -> Result<Vec<u8>> {
    let editor = program(&repo.config)?;
    let dir = &repo.layout.git_dir;
    if file == "addp-hunk-edit.diff" {
        let draft = crate::effects::message::Message::patch(dir, template)?;
        launch_in(editor, repo.layout.worktree.as_deref().unwrap_or(dir), draft.path(), Some(repo))?;
        // An editor may save by rename. Read the opened replacement, never a symlink or pipe.
        return crate::effects::message::Message::budget().regular_file(draft.path());
    }
    let draft = crate::effects::message::Message::template(dir, file, template)?;
    let path = draft.path();
    launch_in(editor, repo.layout.worktree.as_deref().unwrap_or(dir), path, Some(repo))?;
    if matches!(file, "COMMIT_EDITMSG" | "MERGE_MSG") {
        return draft.read();
    }
    fs::read(path).map_err(|e| Error::io("read", path, e))
}

pub(crate) fn strip(raw: &[u8], comment: Option<&[u8]>, out: &mut Vec<u8>) {
    let start = out.len();
    let mut blank = false;
    for line in raw.split(|&b| b == b'\n') {
        if comment.is_some_and(|prefix| line.starts_with(prefix)) {
            continue;
        }
        let line = line.trim_ascii_end();
        if line.is_empty() {
            blank = out.len() != start;
            continue;
        }
        if blank {
            out.push(b'\n');
            blank = false;
        }
        out.extend_from_slice(line);
        out.push(b'\n');
    }
}
