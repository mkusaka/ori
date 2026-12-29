use crate::Context;
use fori_core::{Error, FileMode, Result, TempFile};
use std::{ffi::OsString, fs, io::Write, os::unix::ffi::OsStringExt, path::Path, process::Command};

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
    if editor == ":" {
        return Ok(());
    }
    let mut command = Command::new("/bin/sh");
    let mut script = editor.clone();
    script.push(" \"$@\"");
    command.arg("-c").arg(script).arg(editor).arg(path).current_dir(cwd);
    if let Some(ctx) = ctx {
        ctx.repo.child_env(&mut command);
    }
    if !fori_core::child::status(&mut command, "editor").map_err(|e| Error::io("run editor", path, e))?.success() {
        return Err(Error::invalid("there was a problem with the editor"));
    }
    Ok(())
}

pub(crate) fn edit(ctx: &Context<'_>, file: &str, template: &[u8]) -> Result<Vec<u8>> {
    let editor = program(&ctx.repo.config)?;
    let dir = &ctx.repo.layout.git_dir;
    let path = dir.join(file);
    let mut temp = TempFile::new(dir, if file == "TAG_EDITMSG" { FileMode::Private } else { FileMode::Normal })?;
    temp.write_all(template).map_err(|e| Error::io("write", &path, e))?;
    temp.persist(&path)?;
    launch(editor, ctx.repo.layout.worktree.as_deref().unwrap_or(dir), &path, Some(ctx))?;
    if matches!(file, "COMMIT_EDITMSG" | "MERGE_MSG") {
        return crate::effects::message::Message::budget().file(&path);
    }
    fs::read(&path).map_err(|e| Error::io("read", path, e))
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
