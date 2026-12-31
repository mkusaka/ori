use crate::{Context, ExitStatus};
use fori_core::{Error, Result};
use std::{
    ffi::OsString,
    fs,
    io::ErrorKind,
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
    process::Command,
};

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

// An editor may save by rename. Resolve even a dangling final link so it
// creates the target instead of replacing the link. Only the leaf may be absent.
fn config_target(path: &Path) -> Result<PathBuf> {
    let mut target = path.to_owned();
    for _ in 0..=33 {
        let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else {
            return target.canonicalize().map_err(|e| Error::io("resolve config", &target, e));
        };
        let dir = parent.canonicalize().map_err(|e| Error::io("resolve config", parent, e))?;
        let file = dir.join(name);
        match file.read_link() {
            Ok(link) => target = dir.join(link),
            Err(e) if matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::NotFound) => return Ok(file),
            Err(e) => return Err(Error::io("resolve config", file, e)),
        }
    }
    Err(Error::invalid("too many nested symlinks in config path"))
}

fn initialize_global(config: &fori_repo::Config, path: &Path) -> Result<()> {
    // A dangling symlink is an existing entry, not an invitation to seed its target.
    match path.symlink_metadata() {
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        Err(e) => return Err(Error::io("inspect global config", path, e)),
    }
    let (name, email) = config.user_defaults()?;
    let request = super::Request::UserTemplate { name: &name, email: &email };
    let timeout = config.integer("core.configlocktimeout", 1000)?;
    if crate::effects::config::apply_absent(path, request, timeout)? != super::Outcome::Changed {
        return Err(Error::invalid("could not initialize global config"));
    }
    Ok(())
}

pub(super) fn edit_config(
    config: &fori_repo::Config,
    cwd: &Path,
    path: &Path,
    global: bool,
    prepare: impl FnOnce(&mut Command),
) -> Result<ExitStatus> {
    // show_editor runs Git's default config callback even with GIT_EDITOR set.
    for (index, entry @ (_, key, value)) in config.entries().enumerate() {
        match key {
            b"core.editor" | b"user.name" | b"user.email" | b"author.name" | b"author.email" | b"committer.name"
            | b"committer.email"
                if value.is_none() =>
            {
                return Err(Error::invalid(format!("missing value for '{}'", String::from_utf8_lossy(key))));
            }
            b"core.autocrlf" if value.is_some_and(|v| v.eq_ignore_ascii_case(b"input")) => (),
            b"user.useconfigonly"
            | b"core.filemode"
            | b"core.trustctime"
            | b"core.quotepath"
            | b"core.symlinks"
            | b"core.ignorecase"
            | b"core.bare"
            | b"core.ignorestat"
            | b"core.autocrlf"
            | b"core.precomposeunicode" => {
                super::boolean(key, value)?;
            }
            _ => crate::validate_advice_entry(config, cwd, index, entry, false)?,
        }
    }
    if global {
        initialize_global(config, path)?;
    }
    let editor = match program(config) {
        Ok(editor) => editor,
        Err(e) => {
            eprintln!("error: {e}");
            return Ok(ExitStatus::Negative);
        }
    };
    if editor == ":" {
        return Ok(ExitStatus::Success);
    }
    let target = config_target(path)?;
    match invoke(&editor, cwd, &target, prepare) {
        Ok(()) => Ok(ExitStatus::Success),
        Err(e) => {
            eprintln!("error: {e}");
            Ok(ExitStatus::Negative)
        }
    }
}

pub(crate) fn launch(editor: OsString, cwd: &Path, path: &Path, ctx: Option<&Context<'_>>) -> Result<()> {
    launch_in(editor, cwd, path, ctx.map(|ctx| &ctx.repo))
}

fn launch_in(editor: OsString, cwd: &Path, path: &Path, repo: Option<&fori_repo::Repository>) -> Result<()> {
    if editor == ":" {
        return Ok(());
    }
    invoke(&editor, cwd, path, |cmd| {
        if let Some(repo) = repo {
            repo.child_env(cmd);
        }
    })
}

fn invoke(editor: &std::ffi::OsStr, cwd: &Path, path: &Path, prepare: impl FnOnce(&mut Command)) -> Result<()> {
    let mut command = fori_core::child::shell(editor, true);
    command.arg(path).current_dir(cwd);
    prepare(&mut command);
    let status = fori_core::child::status(&mut command, "editor").map_err(|e| Error::io("run editor", path, e))?;
    fori_core::child::report_signal(editor, status);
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
