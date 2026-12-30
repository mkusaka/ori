use crate::Context;
use fori_core::{Error, Result};
use std::{ffi::OsString, fs, os::unix::ffi::OsStringExt, path::Path};

pub(crate) fn comment<'a>(ctx: &'a Context<'_>) -> Result<&'a [u8]> {
    comment_prefix(&ctx.repo.config)
}

pub(crate) fn comment_prefix(config: &fori_repo::Config) -> Result<&[u8]> {
    // Both spellings set the same value; only scan for order when both occur.
    let prefix = match (config.get("core.commentstring"), config.get("core.commentchar")) {
        (Some(_), Some(_)) => config.entries().rev().find_map(|(_, key, value)| {
            matches!(key, b"core.commentchar" | b"core.commentstring").then_some(value).flatten()
        }),
        (string, character) => string.or(character),
    }
    .unwrap_or(b"#");
    if prefix.is_empty() || prefix.contains(&b'\n') {
        return Err(Error::invalid("invalid comment prefix"));
    }
    Ok(if prefix.eq_ignore_ascii_case(b"auto") { b"#" } else { prefix })
}

pub(crate) fn program(config: &fori_repo::Config) -> Result<OsString> {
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
        let (draft, original) = crate::effects::message::Message::patch(dir, template)?;
        launch_in(editor, repo.layout.worktree.as_deref().unwrap_or(dir), draft.path(), Some(repo))?;
        return crate::effects::message::Message::read_patch(draft, original);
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
