//! A partial merge omits unresolved notes. Files left in the worktree at
//! --commit replace entries in that tree; a removed file means deletion.
use super::{blob, tree};
use crate::{Context, ExitStatus, effects::refs, worktree};
use fori_core::{Error, FileMode, HashKind, Id, Lock, ObjectKind, Result};
use fori_diff::text::merge::{Merger, Settings};
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName, Target};
use rustix::fs::{self, AtFlags, Dir, Mode, OFlags};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};

const TARGET: &[u8] = b"NOTES_MERGE_REF";
const PARTIAL: &[u8] = b"NOTES_MERGE_PARTIAL";
const DIRECTORY: &str = "NOTES_MERGE_WORKTREE";

pub(super) struct Conflicts<'a, H: HashKind> {
    pub local: &'a [u8],
    pub remote: &'a [u8],
    pub files: Vec<(Id<H>, Vec<u8>)>,
}

impl<H: HashKind> Conflicts<'_, H> {
    pub(super) fn add(
        &mut self,
        objects: &ObjectStore<H>,
        key: Id<H>,
        ids: [Option<Id<H>>; 3],
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let [old, left, right] = ids;
        writeln!(out, "Auto-merging notes for {key}").map_err(crate::output_error)?;
        let bytes = match (left, right) {
            (Some(a), Some(b)) => {
                let reason = if old.is_some() { "content" } else { "add/add" };
                writeln!(out, "CONFLICT ({reason}): Merge conflict in notes for object {key}")
                    .map_err(crate::output_error)?;
                let base = old.map(|id| blob(objects, id)).transpose()?.unwrap_or_default();
                let settings = Settings { ours: self.local, theirs: self.remote, ..Settings::low_level() };
                Merger::default().merge(&base, &blob(objects, a)?, &blob(objects, b)?, settings).data
            }
            (Some(id), None) | (None, Some(id)) => {
                let (deleted, modified) =
                    if left.is_none() { (self.local, self.remote) } else { (self.remote, self.local) };
                let deleted = String::from_utf8_lossy(deleted);
                let modified = String::from_utf8_lossy(modified);
                writeln!(out,"CONFLICT (delete/modify): Notes for object {key} deleted in {deleted} and modified in {modified}. Version from {modified} left in tree.").map_err(crate::output_error)?;
                blob(objects, id)?
            }
            _ => return Err(Error::corrupt("missing conflicting notes")),
        };
        self.files.push((key, bytes));
        Ok(())
    }

    pub(super) fn prepare(&self, ctx: &Context<'_>, message: &mut Vec<u8>) -> Result<Lock> {
        if ctx.repo.config.get("merge.conflictstyle").is_some() || ctx.repo.config.get("merge.default").is_some() {
            return Err(Error::unsupported("configured notes conflict driver"));
        }
        let lock = Lock::take(&ctx.repo.layout.common_dir.join("NOTES_MERGE"), FileMode::Normal)?;
        let path = ctx.repo.layout.git_dir.join(DIRECTORY);
        let store = refs::store::<H>(ctx)?;
        if store.read(RefName::new(TARGET)?)?.is_some()
            || store.read(RefName::new(PARTIAL)?)?.is_some()
            || path.try_exists().map_err(|e| Error::io("check notes worktree", &path, e))?
                && !entries(&directory(&path)?, &path)?.is_empty()
        {
            return Err(Error::invalid("You have not concluded your notes merge (.git/NOTES_MERGE_* exists)."));
        }
        for registration in worktree::registrations(ctx)? {
            if registration.dir == ctx.repo.layout.git_dir {
                continue;
            }
            let other = refs::worktree_store::<H>(ctx, &registration.dir)?;
            if let Some(Target::Symbolic(name)) = other.read(RefName::new(TARGET)?)?
                && name == self.local
            {
                return Err(Error::invalid(format!(
                    "a notes merge into {} is already in-progress at {}",
                    String::from_utf8_lossy(&name),
                    registration.root.display()
                )));
            }
        }
        message.extend_from_slice(b"\n\nConflicts:\n");
        for (key, _) in &self.files {
            writeln!(message, "\t{key}").map_err(crate::output_error)?;
        }
        Ok(lock)
    }

    pub(super) fn publish(self, ctx: &Context<'_>, partial: Id<H>, _lock: Lock) -> Result<ExitStatus> {
        let path = ctx.repo.layout.git_dir.join(DIRECTORY);
        match std::fs::create_dir(&path) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(Error::io("create notes worktree", &path, e)),
        }
        let dir = directory(&path)?;
        for (key, data) in self.files {
            let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW;
            let file = fs::openat(&dir, key.hex().as_bytes(), flags, Mode::from_raw_mode(0o666))
                .map_err(|e| Error::io("create note", &path, e.into()))?;
            File::from(file).write_all(&data).map_err(|e| Error::io("write note", &path, e))?;
        }
        let edits = [
            Edit {
                name: RefName::new(PARTIAL)?,
                expected: Expected::Missing,
                change: Change::Set(partial),
                follow: Follow::NoDeref,
                message: b"",
            },
            Edit {
                name: RefName::new(TARGET)?,
                expected: Expected::Missing,
                change: Change::Symbolic(RefName::new(self.local)?),
                follow: Follow::NoDeref,
                message: b"",
            },
        ];
        let store = refs::store::<H>(ctx)?;
        // The two updates are separate reference-transaction hook events.
        for edit in edits {
            refs::publish(ctx, &*store, &[edit], false)?;
        }
        eprintln!(
            "Automatic notes merge failed. Fix conflicts in {} and commit the result with 'git notes merge --commit', or abort the merge with 'git notes merge --abort'.",
            path.display()
        );
        Ok(ExitStatus::Failure)
    }
}

fn directory(path: &Path) -> Result<File> {
    fs::open(path, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW, Mode::empty())
        .map(File::from)
        .map_err(|e| Error::io("open notes worktree", path, e.into()))
}

fn entries(dir: &File, path: &Path) -> Result<Vec<Vec<u8>>> {
    let mut names = Vec::new();
    let fail = |e: rustix::io::Errno| Error::io("list notes worktree", path, e.into());
    for entry in Dir::read_from(dir).map_err(fail)? {
        let entry = entry.map_err(fail)?;
        let name = entry.file_name().to_bytes();
        if !matches!(name, b"." | b"..") {
            names.push(name.to_vec());
        }
    }
    names.sort_unstable();
    Ok(names)
}

pub(super) fn finish<H: HashKind>(ctx: &Context<'_>, commit: bool) -> Result<ExitStatus> {
    let store = refs::store::<H>(ctx)?;
    refs::log_policy(ctx)?;
    let partial_ref = RefName::new(PARTIAL)?;
    let target_ref = RefName::new(TARGET)?;
    let Some(Target::Direct(partial, _)) = store.read(partial_ref)? else {
        return Err(Error::invalid("failed to read ref NOTES_MERGE_PARTIAL"));
    };
    let Some(Target::Symbolic(target)) = store.read(target_ref)? else {
        return Err(Error::invalid("failed to resolve NOTES_MERGE_REF"));
    };
    if !target.starts_with(b"refs/notes/") {
        return Err(Error::invalid("invalid merge target"));
    }
    let name = RefName::new(&target)?;
    let path = ctx.repo.layout.git_dir.join(DIRECTORY);
    let dir = directory(&path)?;
    let files = entries(&dir, &path)?;
    for file in &files {
        if Id::<H>::from_hex(file).is_none() {
            return Err(Error::unsupported("extra notes merge worktree entries"));
        }
    }
    let objects = ctx.objects::<H>()?;
    let mut raw = Vec::new();
    if objects.read(&partial, &mut raw)? != ObjectKind::Commit {
        return Err(Error::invalid("invalid partial notes merge"));
    }
    let parsed = fori_history::Commit::<H>::parse(&raw)?;
    let mut parents = parsed.parents();
    let (Some(head), Some(tip), None) = (parents.next(), parents.next(), parents.next()) else {
        return Err(Error::invalid("invalid notes merge parents"));
    };
    let mut notes = tree::load(&objects, Some(partial))?;
    let mut resolved = Vec::new();
    if commit {
        if ctx.repo.config.get("i18n.commitencoding").is_some_and(|e| !e.eq_ignore_ascii_case(b"UTF-8")) {
            return Err(Error::unsupported("notes commit encoding"));
        }
        for file in &files {
            let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
            let mut input = File::from(
                fs::openat(&dir, file.as_slice(), flags, Mode::empty())
                    .map_err(|e| Error::io("open note", &path, e.into()))?,
            );
            if !input.metadata().map_err(|e| Error::io("stat note", &path, e))?.is_file() {
                return Err(Error::invalid("expected regular note file"));
            }
            let mut bytes = Vec::new();
            input.read_to_end(&mut bytes).map_err(|e| Error::io("read note", &path, e))?;
            resolved.push((Id::<H>::parse(file)?, bytes));
        }
    }
    let _guard = Lock::take(&ctx.repo.layout.common_dir.join("NOTES_MERGE"), FileMode::Normal)?;
    let edits = [
        Edit {
            name: partial_ref,
            expected: Expected::Id(partial),
            change: Change::Delete,
            follow: Follow::NoDeref,
            message: b"",
        },
        Edit {
            name: target_ref,
            expected: Expected::Symbolic(name),
            change: Change::Delete,
            follow: Follow::NoDeref,
            message: b"",
        },
    ];
    if commit {
        if let Some(Target::Direct(actual, _)) = store.read(name)?
            && actual != head
        {
            return Err(Error::invalid(format!(
                "cannot lock ref '{}': is at {actual} but expected {head}",
                String::from_utf8_lossy(&target)
            )));
        }
        let author = ctx.repo.config.author()?;
        let committer = ctx.repo.config.committer()?;
        for (id, bytes) in resolved {
            notes.insert(id, objects.write(ObjectKind::Blob, &bytes)?);
        }
        let result = super::merge::save(&objects, notes, [head, tip], &author, &committer, parsed.message())?;
        let subject = parsed.message().split(|&b| b == b'\n').next().unwrap_or_default();
        let log = [b"notes: ".as_slice(), subject].concat();
        let update = Edit {
            name,
            expected: Expected::Id(head),
            change: Change::Set(result),
            follow: Follow::NoDeref,
            message: &log,
        };
        refs::publish_as(ctx, &*store, &[update], &committer)?;
    }
    for edit in edits {
        refs::publish(ctx, &*store, &[edit], false)?;
    }
    for file in files {
        fs::unlinkat(&dir, file.as_slice(), AtFlags::empty()).map_err(|e| Error::io("remove note", &path, e.into()))?;
    }
    Ok(ExitStatus::Success)
}
