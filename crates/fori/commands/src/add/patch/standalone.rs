//! Each edited section is bound to a file and index image we showed.
use super::{Context, Selection, Stage, Style, Target, Whitespace};
use crate::{bounded::Budget, config::editor, effects::message::Message, restore::patch::WhitespaceErrors};
use fori_core::{ClosedTemp, Error, HashKind, Result};
use std::{
    collections::HashMap,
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

fn edit<'a>(ctx: &Context<'_>, slot: &'a mut Option<Draft>, template: &[u8]) -> Result<&'a [u8]> {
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

struct File<'a, H: HashKind> {
    entry: fori_index::Entry<'a, H>,
    work_mode: u32,
    style: Style,
    header: std::ops::Range<usize>,
    mode_len: usize,
    content: bool,
}

pub(super) struct Batch<'a, H: HashKind> {
    template: Vec<u8>,
    files: HashMap<Vec<u8>, File<'a, H>>,
    budget: Budget,
}

fn first_line(bytes: &[u8]) -> &[u8] {
    bytes.split_inclusive(|&b| b == b'\n').next().unwrap_or_default()
}

impl<'a, H: HashKind> Batch<'a, H> {
    pub(super) fn new() -> Self {
        Self { template: Vec::new(), files: HashMap::new(), budget: Message::budget() }
    }

    pub(super) fn push(
        &mut self,
        entry: fori_index::Entry<'a, H>,
        work_mode: u32,
        style: Style,
        header: &[u8],
        patch: &[u8],
        mode: Option<&[u8]>,
    ) -> Result<()> {
        self.budget.charge(header.len())?;
        self.budget.charge(patch.len())?;
        let start = self.template.len();
        self.template.extend_from_slice(header);
        let file = File {
            entry,
            work_mode,
            style,
            header: start..self.template.len(),
            mode_len: mode.map_or(0, <[u8]>::len),
            content: !patch.is_empty(),
        };
        if self.files.insert(first_line(header).to_vec(), file).is_some() {
            return Err(Error::invalid("ambiguous patch header"));
        }
        self.template.extend_from_slice(patch);
        Ok(())
    }

    pub(super) fn apply(
        mut self,
        ctx: &Context<'_>,
        store: &fori_odb::ObjectStore<H>,
        slot: &mut Option<Draft>,
    ) -> Result<Vec<Selection<'a, H>>> {
        let mut input = edit(ctx, slot, &self.template)?;
        let source = ctx.repo.layout.git_dir.join("ADD_EDIT.patch");
        let label = source.strip_prefix(ctx.root()?).unwrap_or(&source);
        let failed = || Error::invalid(format!("could not apply '{}'", label.display()));
        let mut selected = Vec::new();
        let mut errors = WhitespaceErrors::default();
        let mut policy = Whitespace::Warn;
        let mut offset = 0;
        let mut old = Vec::new();
        let mut retained = Budget::new(128 << 20);
        // A hunk body line always has a prefix. Only a bare diff header starts a section.
        let delimiter = memchr::memmem::Finder::new(b"\ndiff --git ");
        while !input.is_empty() {
            let end = delimiter.find(input).map_or(input.len(), |n| n + 1);
            let section = &input[..end];
            input = &input[end..];
            let key = first_line(section);
            let file = self.files.remove(key).ok_or_else(|| Error::invalid("unknown or repeated edited file"))?;
            let mut header = self.template[file.header].to_vec();
            let mut mode = file.work_mode;
            let mut content = file.content;
            if file.mode_len != 0 {
                let end = key.len() + file.mode_len;
                if section == &header[..end] {
                    header.truncate(end);
                    content = false;
                } else if content && !section.starts_with(&header) {
                    header.drain(key.len()..end);
                    mode = file.entry.mode;
                }
            }
            let hunks = section
                .strip_prefix(header.as_slice())
                .ok_or_else(|| Error::invalid("edited patch changes the selected file header"))?;
            if hunks.is_empty() && content {
                return Err(Error::invalid("no patch hunks"));
            }
            let path = file.entry.path;
            let mut stage = Stage::new(&ctx.repo.config, path, &header, file.style)?;
            stage.header_lines += offset;
            offset += memchr::memchr_iter(b'\n', section).count();
            policy = stage.policy.unwrap_or(Whitespace::Warn);
            old.clear();
            if !file.entry.flags.intent_to_add {
                store.read(&file.entry.id, &mut old)?;
            }
            let target = Target::File(label.as_os_str().as_bytes(), &mut errors);
            let data = stage.apply(&old, hunks, target, None)?.ok_or_else(failed)?;
            if mode == 0 && !data.is_empty() {
                return Err(Error::invalid("removal patch leaves file contents"));
            }
            retained.charge(data.len())?;
            selected.push(Selection { path, tip: None, mode, data, stat: Default::default() });
        }
        errors.report(policy)?;
        if policy == Whitespace::Error && errors.count != 0 {
            return Err(failed());
        }
        Ok(selected)
    }
}
