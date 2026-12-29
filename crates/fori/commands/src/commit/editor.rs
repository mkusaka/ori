//! Resolve the editor and load the optional draft before taking the index lock.
use super::message::Options;
use crate::{
    Context,
    config::editor::{comment, strip},
};
use fori_core::{Error, Result};
use std::{
    ffi::{OsStr, OsString},
    fs,
    os::unix::ffi::OsStrExt,
    path::Path,
    process::Command,
};

pub(super) struct Editor {
    program: OsString,
    prefix: Vec<u8>,
    pub(super) template: Option<Vec<u8>>,
}
impl Editor {
    pub(super) fn prepare(ctx: &Context<'_>, opts: &Options) -> Result<Option<Self>> {
        if !opts.edit {
            return Ok(None);
        }
        let program =
            crate::var::editor(&ctx.repo.config).ok_or_else(|| Error::invalid("Terminal is dumb, but EDITOR unset"))?;
        let mut template = None;
        if !opts.supplied
            && opts.reuse.is_none()
            && let Some(raw) =
                opts.template.as_deref().map(OsStr::as_bytes).or_else(|| ctx.repo.config.get("commit.template"))
        {
            let optional = raw.strip_prefix(b":(optional)");
            let name = optional.unwrap_or(raw);
            let path = if let Some(rest) = name.strip_prefix(b"~/") {
                std::path::PathBuf::from(
                    std::env::var_os("HOME").ok_or_else(|| Error::invalid("missing home directory"))?,
                )
                .join(OsStr::from_bytes(rest))
            } else {
                ctx.cwd.join(OsStr::from_bytes(name))
            };
            match fs::read(&path) {
                Ok(bytes) => template = Some(bytes),
                Err(e) if optional.is_some() && e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(Error::io("read template", path, e)),
            }
        }
        Ok(Some(Self { program: OsStr::from_bytes(&program).to_owned(), prefix: comment(ctx)?.to_vec(), template }))
    }
    pub(super) fn instructions(&self, text: &mut Vec<u8>, allow_empty: bool) {
        if !text.is_empty() && !text.ends_with(b"\n") {
            text.push(b'\n');
        }
        text.push(b'\n');
        text.extend_from_slice(&self.prefix);
        text.extend_from_slice(b" Please enter the commit message for your changes. Lines starting\n");
        text.extend_from_slice(&self.prefix);
        text.extend_from_slice(b" with '");
        text.extend_from_slice(&self.prefix);
        text.extend_from_slice(if allow_empty {
            b"' will be ignored.\n"
        } else {
            b"' will be ignored, and an empty message aborts the commit.\n"
        });
    }
    pub(super) fn run(&self, ctx: &Context<'_>, index: &Path, path: &Path) -> Result<bool> {
        if self.program == ":" {
            return Ok(true);
        }
        let mut command = Command::new("/bin/sh");
        let mut line = self.program.clone();
        line.push(" \"$@\"");
        command.arg("-c").arg(line).arg(&self.program).arg(path).current_dir(ctx.root()?);
        ctx.repo.child_env(&mut command);
        command.env("GIT_INDEX_FILE", index);
        if let Some([name, email, date]) = &ctx.author_env {
            command.env("GIT_AUTHOR_NAME", name).env("GIT_AUTHOR_EMAIL", email).env("GIT_AUTHOR_DATE", date);
        }
        Ok(command.status().map_err(|e| Error::io("run editor", path, e))?.success())
    }
    pub(super) fn cleanup(&self, message: &mut Vec<u8>) -> bool {
        let draft = std::mem::take(message);
        strip(&draft, Some(&self.prefix), message);
        let Some(template) = &self.template else { return false };
        let mut initial = Vec::new();
        strip(template, Some(&self.prefix), &mut initial);
        message.strip_prefix(initial.as_slice()).is_some_and(|rest| {
            rest.split(|&b| b == b'\n').all(|line| line.trim_ascii().is_empty() || line.starts_with(b"Signed-off-by: "))
        })
    }
}
