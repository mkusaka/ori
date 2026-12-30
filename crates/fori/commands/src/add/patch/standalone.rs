//! A single edited patch is bound to the file and index image we showed.
use super::{Context, Stage, Style, Target};
use crate::{config::editor, effects::message::Message};
use fori_core::{ClosedTemp, Error, Result};
use std::{
    fs::Metadata,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
};

pub(super) struct Draft {
    file: ClosedTemp,
    owned: Option<Metadata>,
    bytes: Vec<u8>,
}

impl Draft {
    pub(super) fn finish(self, ctx: &Context<'_>, published: bool) -> Result<()> {
        let path = self.file.path();
        // Publish a copy, never the editor-controlled name. Failed publication must not consume the original.
        let recovery = if !published && self.owned.is_some() {
            Message::recover_patch(&ctx.repo.layout.git_dir, &self.bytes)
        } else {
            Ok(())
        };
        let version = |m: &Metadata| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec());
        if recovery.is_ok()
            && let Some(before) = self.owned
            && path.symlink_metadata().is_ok_and(|m| version(&m) == version(&before))
        {
            return Ok(());
        }
        // An editor's atomic replacement is not our inode to unlink, even on success.
        let retained = (!published).then(|| path.to_owned());
        self.file.keep();
        if let Some(path) = retained {
            eprintln!("Edited patch left at {}", path.display());
        }
        recovery
    }
}

pub(super) fn edit<'a>(ctx: &Context<'_>, slot: &'a mut Option<Draft>, template: &[u8]) -> Result<&'a [u8]> {
    let command = editor::program(&ctx.repo.config)?;
    let (file, original) = Message::patch(&ctx.repo.layout.git_dir, template)?;
    let draft = slot.insert(Draft { file, owned: None, bytes: Vec::new() });
    editor::launch(command, ctx.root()?, draft.file.path(), Some(ctx))?;
    (draft.bytes, draft.owned) = Message::patch_bytes(&draft.file, original)?;
    if draft.bytes.is_empty() {
        return Err(Error::invalid("empty patch. aborted"));
    }
    Ok(&draft.bytes)
}

pub(super) struct Patch<'a> {
    pub path: &'a [u8],
    pub header: Vec<u8>,
    pub patch: &'a [u8],
    pub old: &'a [u8],
    pub style: Style,
    pub mode: Option<&'a [u8]>,
}

impl Patch<'_> {
    pub(super) fn apply(mut self, ctx: &Context<'_>, slot: &mut Option<Draft>) -> Result<(Vec<u8>, bool)> {
        let size = self.header.len();
        self.header.extend_from_slice(self.patch);
        let edited = edit(ctx, slot, &self.header)?;
        self.header.truncate(size);
        let mut chmod = self.mode.is_some();
        if let Some(lines) = self.mode {
            let start = memchr::memchr(b'\n', &self.header).ok_or_else(|| Error::invalid("missing patch header"))? + 1;
            let end = start + lines.len();
            if edited == &self.header[..end] {
                return Ok((self.old.to_vec(), true));
            }
            if !self.patch.is_empty() && !edited.starts_with(&self.header) {
                self.header.drain(start..end);
                chmod = false;
            }
        }
        let hunks = edited
            .strip_prefix(self.header.as_slice())
            .ok_or_else(|| Error::invalid("edited patch changes the selected file header"))?;
        if hunks.is_empty() && !self.patch.is_empty() {
            return Err(Error::invalid("no patch hunks"));
        }
        let stage = Stage::new(&ctx.repo.config, self.path, &self.header, self.style)?;
        let source = ctx.repo.layout.git_dir.join("ADD_EDIT.patch");
        let label = source.strip_prefix(ctx.root()?).unwrap_or(&source);
        let data = stage
            .apply(self.old, hunks, Target::File(label.as_os_str().as_bytes()), None)?
            .ok_or_else(|| Error::invalid(format!("could not apply '{}'", label.display())))?;
        Ok((data, chmod))
    }
}
