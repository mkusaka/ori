//! Each edited section is bound to a file and index image we showed.
use super::{Context, Selection, Stage, Style, Target, Whitespace};
use crate::{bounded::Budget, config::editor, effects::message::Message, restore::patch::WhitespaceErrors, revision};
use fori_core::{ClosedTemp, Error, HashKind, Result};
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs::Metadata,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
};

// setup_revisions sees the operands left by add's option parser, not its consumed `--`.
pub(in crate::add) fn edit_paths<'a>(ctx: &Context<'_>, paths: &'a [&'a [u8]]) -> Result<&'a [&'a [u8]]> {
    let separator = paths.iter().position(|arg| *arg == b"--");
    let mut start = 0;
    for (i, &arg) in paths.iter().enumerate() {
        if Some(i) == separator {
            start = i + 1;
            break;
        }
        if arg.starts_with(b"-") {
            if i != start {
                return Err(Error::invalid(format!(
                    "option '{}' must come before non-option arguments",
                    String::from_utf8_lossy(arg)
                )));
            }
            return Err(Error::unsupported("revision option in patch paths"));
        }
        let pattern = arg.starts_with(b":(") || has_glob(arg);
        let rev = arg.strip_prefix(b"^").unwrap_or(arg);
        let revision =
            i == start && (!pattern || revision::message_search(arg)) && crate::rev_list::resolves(ctx, rev)?;
        if separator.is_some() || i == start && arg.starts_with(b"^") {
            if !revision {
                return Err(Error::invalid(format!("bad revision '{}'", String::from_utf8_lossy(arg))));
            }
            start += 1;
            continue;
        }
        if !revision && pattern {
            continue;
        }
        let (base, name) = match arg {
            [b':', b'/', name @ ..] => (ctx.root()?, name),
            [b':', b'!' | b'^', name @ ..] => (ctx.cwd.as_path(), name),
            _ => (ctx.cwd.as_path(), arg),
        };
        let path = base.join(OsStr::from_bytes(name));
        let exists = match path.symlink_metadata() {
            Ok(_) => !arg.is_empty(),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => false,
            Err(e) => return Err(Error::io("failed to stat", &path, e)),
        };
        if revision {
            if exists {
                return Err(revision::ambiguous_argument(arg, "both revision and filename"));
            }
            start += 1;
        } else if !exists {
            return Err(if i == start {
                revision::unknown_argument(arg)
            } else {
                Error::invalid(format!(
                    "{}: no such path in the working tree.\nUse 'git <command> -- <path>...' to specify paths that do not exist locally.",
                    String::from_utf8_lossy(arg)
                ))
            });
        }
    }
    // Do not turn an apparent path into an unbounded selection on revision lookup alone.
    if start == paths.len() && separator.unwrap_or(start) != 0 {
        return Err(Error::unsupported("revision-only standalone patch selection"));
    }
    Ok(&paths[start..])
}

fn has_glob(arg: &[u8]) -> bool {
    let mut bytes = arg.iter();
    while let Some(byte) = bytes.next() {
        match byte {
            b'\\' => {
                bytes.next();
            }
            b'*' | b'?' | b'[' => return true,
            _ => (),
        }
    }
    false
}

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

pub(super) enum Change<H: HashKind> {
    Text(usize), // Length of the optional mode lines.
    Binary(super::Binary<H>),
}

struct File<'a, H: HashKind> {
    entry: fori_index::Entry<'a, H>,
    work_mode: u32,
    style: Style,
    header: std::ops::Range<usize>,
    change: Change<H>,
    content: bool,
}

pub(super) struct Batch<'a, H: HashKind> {
    template: Vec<u8>,
    files: HashMap<Vec<u8>, File<'a, H>>,
    budget: Budget,
}

// A type change has the same diff line twice. Only the generated creation
// header can claim the second section; ordinary duplicate keys still fail.
fn section_key(bytes: &[u8]) -> (&[u8], bool) {
    let mut lines = bytes.split_inclusive(|&b| b == b'\n');
    let first = lines.next().unwrap_or_default();
    if let Some(second) = lines.next().filter(|line| line.starts_with(b"new file mode ")) {
        (&bytes[..first.len() + second.len()], true)
    } else {
        (first, false)
    }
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
        change: Change<H>,
    ) -> Result<()> {
        self.budget.charge(header.len())?;
        self.budget.charge(patch.len())?;
        let start = self.template.len();
        self.template.extend_from_slice(header);
        let file =
            File { entry, work_mode, style, header: start..self.template.len(), change, content: !patch.is_empty() };
        if self.files.insert(section_key(header).0.to_vec(), file).is_some() {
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
            let (key, create) = section_key(section);
            let file = self.files.remove(key).ok_or_else(|| Error::invalid("unknown or repeated edited file"))?;
            let mut header = self.template[file.header].to_vec();
            let mut mode = file.work_mode;
            let mut content = file.content;
            if let Change::Text(mode_len) = &file.change
                && *mode_len != 0
            {
                let end = key.len() + mode_len;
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
            let data = if let Change::Binary(notice) = file.change {
                if !hunks.is_empty() {
                    return Err(Error::invalid("edited binary patch has extra data"));
                }
                notice.data(store)?
            } else {
                old.clear();
                if !file.entry.flags.intent_to_add {
                    store.read(&file.entry.id, &mut old)?;
                }
                let target = Target::File(label.as_os_str().as_bytes(), &mut errors);
                stage.apply(&old, hunks, target, None)?.ok_or_else(failed)?
            };
            if mode == 0 && !data.is_empty() {
                return Err(Error::invalid("removal patch leaves file contents"));
            }
            retained.charge(data.len())?;
            let choice = Selection { path, tip: None, mode, data, stat: Default::default() };
            if !choice.append(&mut selected, create)? {
                return Err(failed());
            }
        }
        errors.report(policy)?;
        if policy == Whitespace::Error && errors.count != 0 {
            return Err(failed());
        }
        Ok(selected)
    }
}
