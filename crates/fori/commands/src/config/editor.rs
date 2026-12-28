use crate::Context;
use fori_core::{Error, FileMode, Result, TempFile};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::Write,
    os::unix::ffi::OsStrExt,
    process::Command,
};

pub(crate) fn comment<'a>(ctx: &'a Context<'_>) -> Result<&'a [u8]> {
    let config = &ctx.repo.config;
    let prefix = config.get("core.commentstring").or_else(|| config.get("core.commentchar")).unwrap_or(b"#");
    if prefix.is_empty() || prefix.contains(&b'\n') {
        return Err(Error::invalid("invalid comment prefix"));
    }
    Ok(if prefix.eq_ignore_ascii_case(b"auto") { b"#" } else { prefix })
}

fn program(ctx: &Context<'_>) -> Result<OsString> {
    let dumb = env::var_os("TERM").is_none_or(|s| s == "dumb");
    env::var_os("GIT_EDITOR")
        .or_else(|| ctx.repo.config.get("core.editor").map(|s| OsStr::from_bytes(s).to_owned()))
        .or_else(|| if dumb { None } else { env::var_os("VISUAL") })
        .or_else(|| env::var_os("EDITOR"))
        .or_else(|| (!dumb).then(|| OsString::from("vi")))
        .ok_or_else(|| Error::invalid("Terminal is dumb, but EDITOR unset"))
}

pub(crate) fn edit(ctx: &Context<'_>, file: &str, template: &[u8]) -> Result<Vec<u8>> {
    let editor = program(ctx)?;
    let dir = &ctx.repo.layout.git_dir;
    let path = dir.join(file);
    let mut temp = TempFile::new(dir, if file == "TAG_EDITMSG" { FileMode::Private } else { FileMode::Normal })?;
    temp.write_all(template).map_err(|e| Error::io("write", &path, e))?;
    temp.persist(&path)?;
    if editor != ":" {
        let mut command = Command::new("/bin/sh");
        let mut script = editor.clone();
        script.push(" \"$@\"");
        command.arg("-c").arg(script).arg(editor).arg(&path);
        command.current_dir(ctx.repo.layout.worktree.as_deref().unwrap_or(dir));
        ctx.repo.child_env(&mut command);
        if !command.status().map_err(|e| Error::io("run editor", &path, e))?.success() {
            return Err(Error::invalid("there was a problem with the editor"));
        }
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
