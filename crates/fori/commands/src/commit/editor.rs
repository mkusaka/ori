//! Resolve the editor and load the optional draft before taking the index lock.
use super::message::{Cleanup, Options};
use crate::{
    Context,
    config::editor::{comment, strip},
};
use fori_core::{Error, Result};
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
    path::Path,
};

// Only the last setting selects auto, but clearing it can expose earlier values.
pub(crate) fn warn_auto(ctx: &Context<'_>) {
    use std::env;
    let settings = || {
        ctx.repo.config.entries().filter_map(|(source, key, value)| {
            let key = match key {
                b"core.commentchar" => "core.commentChar",
                b"core.commentstring" => "core.commentString",
                _ => return None,
            };
            Some((source, key, value == Some(b"auto")))
        })
    };
    let Some((_, key, true)) = settings().next_back() else { return };
    if env::var_os("GIT_AUTO_COMMENT_CHAR_CONFIG_WARNING_GIVEN")
        .is_some_and(|v| fori_repo::config_boolean(Some(v.as_bytes())).unwrap_or(false))
    {
        return;
    }
    eprintln!("warning: Support for '{key}=auto' is deprecated and will be removed in Git 3.0");
    let home = env::var_os("HOME").map(std::path::PathBuf::from);
    let global = env::var_os("GIT_CONFIG_GLOBAL")
        .map(std::path::PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".gitconfig")));
    let mut files = Vec::new();
    let mut file_auto = false;
    for (source, key, auto) in settings() {
        let Some(file) = source.file.as_ref() else { continue };
        file_auto = auto;
        if let Some((_, _, repeated)) = files.iter_mut().find(|(path, name, _)| *path == file && *name == key) {
            *repeated = true;
        } else {
            files.push((file, key, false));
        }
    }
    if !file_auto {
        return;
    }
    let layout = &ctx.repo.layout;
    let mut last = String::new();
    eprintln!("hint:\nhint: To use the default comment string (#) please run\nhint:");
    for (file, key, repeated) in files {
        let scope = if file == &layout.git_dir.join("config") {
            String::new()
        } else if file == &layout.common_dir.join("config.worktree") {
            "--worktree ".into()
        } else if Some(file) == global.as_ref() {
            "--global ".into()
        } else {
            let (prefix, path) =
                home.as_ref().and_then(|h| file.strip_prefix(h).ok()).map_or(("", file.as_path()), |rest| ("~/", rest));
            let path = path.to_string_lossy();
            if path.bytes().all(|c| c.is_ascii_alphanumeric() || b"_./-".contains(&c)) {
                format!("--file {prefix}{path} ")
            } else {
                format!("--file {prefix}'{}' ", path.replace('\'', "'\\''"))
            }
        };
        let all = if repeated { "--all " } else { "" };
        eprintln!("hint:     git config unset {scope}{all}{key}");
        last = format!("{scope}{key}");
    }
    eprintln!(
        "hint:\nhint: To set a custom comment string please run\nhint:\nhint:     git config set {last} <comment string>\nhint:\nhint: where '<comment string>' is the string you wish to use."
    );
}

pub(crate) fn template_path(ctx: &Context<'_>) -> Result<Option<std::path::PathBuf>> {
    let Some(raw) = ctx.repo.config.get("commit.template") else { return Ok(None) };
    let optional = raw.strip_prefix(b":(optional)");
    let name = optional.unwrap_or(raw);
    let path = if let Some(rest) = name.strip_prefix(b"~/") {
        std::path::PathBuf::from(std::env::var_os("HOME").ok_or_else(|| Error::invalid("missing home directory"))?)
            .join(OsStr::from_bytes(rest))
    } else {
        ctx.root()?.join(OsStr::from_bytes(name))
    };
    if optional.is_some() && !path.try_exists().map_err(|e| Error::io("stat", &path, e))? {
        return Ok(None);
    }
    Ok(Some(path))
}

pub(crate) fn read_template(path: &Path) -> Result<Vec<u8>> {
    // Follow user-selected symlinks, but never block on a FIFO substituted by a hook.
    let resolved = path.canonicalize().map_err(|e| Error::io("read", path, e))?;
    if resolved == Path::new("/dev/null") {
        return Ok(Vec::new());
    }
    Ok(crate::effects::message::Message::budget().regular_file(&resolved)?.0)
}

// Git wt-status.c:wt_status_append_cut_line and wt_status_locate_end.
const CUT: &[u8] = b" ------------------------ >8 ------------------------\n";

pub(crate) fn append_cut(text: &mut Vec<u8>, prefix: &[u8]) {
    for line in [CUT, b" Do not modify or remove the line above.\n", b" Everything below it will be ignored.\n"] {
        text.extend_from_slice(prefix);
        text.extend_from_slice(line);
    }
}

pub(crate) fn cut_at(text: &[u8], prefix: &[u8]) -> usize {
    text.split_inclusive(|&b| b == b'\n')
        .take_while(|line| line.strip_prefix(prefix) != Some(CUT))
        .map(<[u8]>::len)
        .sum()
}

pub(super) fn automatic(ctx: &Context<'_>) -> bool {
    ctx.repo
        .config
        .entries()
        .rev()
        .find_map(|(_, key, value)| {
            matches!(key, b"core.commentchar" | b"core.commentstring").then_some(value).flatten()
        })
        .is_some_and(|v| v.eq_ignore_ascii_case(b"auto"))
}

// Git builtin/commit.c:adjust_comment_line_char. The first byte always counts,
// but trailing hints and everything below the original cut do not reserve a character.
pub(super) fn choose_comment(text: &[u8]) -> Result<u8> {
    if !text.contains(&b'#') {
        return Ok(b'#');
    }
    let mut choices = *b"#;@!$%^&|:";
    let end = super::message::message_end(&text[..cut_at(text, b"#")], b"#");
    for line in text[..end.max(1).min(text.len())].split(|&b| matches!(b, b'\r' | b'\n')) {
        if let Some(ch) = line.first()
            && let Some(slot) = choices.iter_mut().find(|s| **s == *ch)
        {
            *slot = 0;
        }
    }
    choices.into_iter().find(|&ch| ch != 0).ok_or_else(|| {
        Error::invalid("unable to select a comment character that is not used\nin the current commit message")
    })
}

pub(crate) fn draft_prefix(ctx: &Context<'_>, text: &[u8]) -> Result<Vec<u8>> {
    if automatic(ctx) { Ok(vec![choose_comment(text)?]) } else { Ok(comment(ctx)?.to_vec()) }
}

// Git sequencer.c:rest_is_empty ignores blank lines and sign-off trailers.
pub(crate) fn message_is_empty(message: &[u8]) -> bool {
    message.split(|&b| b == b'\n').all(|line| line.trim_ascii().is_empty() || line.starts_with(b"Signed-off-by: "))
}

pub(crate) fn untouched(message: &[u8], path: &Path, comment: Option<&[u8]>) -> Result<bool> {
    // The editor and message hooks can change or remove the template itself.
    let template = match read_template(path) {
        Ok(bytes) if bytes.is_empty() => return Ok(false),
        Ok(bytes) => bytes,
        Err(e) if e.is_not_found() => return Ok(false),
        Err(e) => return Err(e),
    };
    let mut initial = Vec::new();
    strip(&template, comment, &mut initial);
    Ok(message.strip_prefix(initial.as_slice()).is_some_and(message_is_empty))
}

pub(crate) fn instructions(text: &mut Vec<u8>, mode: Cleanup, prefix: &[u8], allow_empty: bool) {
    text.push(b'\n');
    if mode == Cleanup::Scissors {
        return;
    }
    text.extend_from_slice(prefix);
    text.extend_from_slice(b" Please enter the commit message for your changes. Lines starting\n");
    text.extend_from_slice(prefix);
    text.extend_from_slice(b" with '");
    text.extend_from_slice(prefix);
    if mode != Cleanup::Strip {
        text.extend_from_slice(b"' will be kept; you may remove them yourself if you want to.\n");
        if !allow_empty {
            text.extend_from_slice(prefix);
            text.extend_from_slice(b" An empty message aborts the commit.\n");
        }
    } else if allow_empty {
        text.extend_from_slice(b"' will be ignored.\n");
    } else {
        text.extend_from_slice(b"' will be ignored, and an empty message aborts the commit.\n");
    }
}

// Keep raw patches out of automatic comment-prefix substitution.
#[derive(Default)]
pub(super) struct Draft {
    pub(super) comments: Vec<u8>,
    staged: Vec<u8>,
    unstaged: Vec<u8>,
}

pub(super) struct Editor {
    program: OsString,
    pub(super) prefix: Vec<u8>,
}
impl Editor {
    pub(super) fn prepare(ctx: &Context<'_>, opts: &Options) -> Result<Option<Self>> {
        if !opts.edit {
            return Ok(None);
        }
        let program =
            crate::var::editor(&ctx.repo.config).ok_or_else(|| Error::invalid("Terminal is dumb, but EDITOR unset"))?;
        Ok(Some(Self { program: OsStr::from_bytes(&program).to_owned(), prefix: comment(ctx)?.to_vec() }))
    }
    pub(super) fn set_prefix(&mut self, ch: u8, status: &mut [u8]) {
        if self.prefix == [ch] {
            return;
        }
        for line in status.split_inclusive_mut(|&b| b == b'\n') {
            if line.starts_with(b"#") {
                line[0] = ch;
            }
        }
        self.prefix.clear();
        self.prefix.push(ch);
    }
    pub(super) fn status<H: fori_core::HashKind>(
        &self,
        ctx: &mut Context<'_>,
        opts: &Options,
        old_tree: Option<fori_core::Id<H>>,
        author: &[u8],
        committer: &[u8],
    ) -> Result<Draft> {
        if !opts.include_status {
            return Ok(Draft::default());
        }
        let mut out = Vec::new();
        out.extend_from_slice(&self.prefix);
        out.push(b'\n');
        let start = out.len();
        if let Some(end) = author.iter().rposition(|&b| b == b'>')
            && let Some(identity) = author.get(..=end)
        {
            if !committer.starts_with(identity) {
                out.extend_from_slice(&self.prefix);
                out.extend_from_slice(b" Author:    ");
                out.extend_from_slice(identity);
                out.push(b'\n');
            }
            if opts.show_date() {
                out.extend_from_slice(&self.prefix);
                out.extend_from_slice(b" Date:      ");
                let date = author.get(identity.len()..).unwrap_or_default().trim_ascii();
                crate::for_each_ref::object::date_value(date, b"normal", &mut out)?;
                out.push(b'\n');
            }
        }
        // ident.c considers the committer sufficiently specified on Unix
        // when the address was explicitly configured or supplied.
        if std::env::var_os("GIT_COMMITTER_EMAIL").is_none()
            && ctx.repo.config.get("committer.email").is_none()
            && ctx.repo.config.get("user.email").is_none()
            && let Some(end) = committer.iter().rposition(|&b| b == b'>')
            && let Some(identity) = committer.get(..=end)
        {
            out.extend_from_slice(&self.prefix);
            out.extend_from_slice(b" Committer: ");
            out.extend_from_slice(identity);
            out.push(b'\n');
        }
        if out.len() != start {
            out.extend_from_slice(&self.prefix);
            out.push(b'\n');
        }
        out.extend_from_slice(&crate::status::draft(ctx, &opts.status, opts.all, opts.amend, &self.prefix)?);
        if opts.verbose > 0 && opts.cleanup != Cleanup::Scissors {
            append_cut(&mut out, &self.prefix);
        }
        let mut draft = Draft { comments: out, ..Draft::default() };
        if opts.verbose > 0 {
            let twice = opts.verbose > 1;
            let baseline = match old_tree {
                Some(id) => id,
                None => fori_core::hash_object(fori_core::ObjectKind::Tree, b"")?,
            };
            crate::diff_tree::status_patch(ctx, !opts.all, twice, Some(baseline), &mut draft.staged)?;
            if twice && !opts.all {
                crate::diff_tree::status_patch::<H>(ctx, false, true, None, &mut draft.unstaged)?;
            }
        }
        Ok(draft)
    }
    pub(super) fn append_status(&self, text: &mut Vec<u8>, opts: &Options, draft: Draft, has_cut: bool) {
        if !text.is_empty() && !text.ends_with(b"\n") {
            text.push(b'\n');
        }
        let add_cut = opts.cleanup == Cleanup::Scissors && !has_cut;
        if opts.picked {
            if add_cut {
                append_cut(text, &self.prefix);
            }
            for line in [
                "",
                " It looks like you may be committing a cherry-pick.",
                " If this is not correct, please run",
                "\tgit update-ref -d CHERRY_PICK_HEAD",
                " and try again.",
            ] {
                text.extend_from_slice(&self.prefix);
                text.extend_from_slice(line.as_bytes());
                text.push(b'\n');
            }
            text.push(b'\n');
        }
        instructions(text, opts.cleanup, &self.prefix, opts.allow_empty_message);
        if !opts.picked && add_cut {
            append_cut(text, &self.prefix);
        }
        text.extend_from_slice(&draft.comments);
        if opts.verbose > 1 && !draft.staged.is_empty() {
            text.extend_from_slice(&self.prefix);
            text.push(b'\n');
            text.extend_from_slice(&self.prefix);
            text.extend_from_slice(b" Changes to be committed:\n");
        }
        text.extend_from_slice(&draft.staged);
        if !draft.unstaged.is_empty() {
            text.extend_from_slice(&self.prefix);
            text.extend_from_slice(b" --------------------------------------------------\n");
            text.extend_from_slice(&self.prefix);
            text.extend_from_slice(b" Changes not staged for commit:\n");
            text.extend_from_slice(&draft.unstaged);
        }
    }
    pub(super) fn run(&self, ctx: &Context<'_>, index: &Path, path: &Path) -> Result<bool> {
        if self.program == ":" {
            return Ok(true);
        }
        let mut command = fori_core::child::shell(&self.program, true);
        command.arg(path).current_dir(ctx.root()?);
        ctx.repo.child_env(&mut command);
        command.env("GIT_INDEX_FILE", index);
        if let Some([name, email, date]) = &ctx.author_env {
            command.env("GIT_AUTHOR_NAME", name).env("GIT_AUTHOR_EMAIL", email).env("GIT_AUTHOR_DATE", date);
        }
        let status = fori_core::child::status(&mut command, "editor").map_err(|e| Error::io("run editor", path, e))?;
        fori_core::child::report_signal(&self.program, status);
        Ok(status.success())
    }
}
