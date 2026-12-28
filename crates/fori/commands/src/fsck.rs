use crate::{Context, ranges};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::TreeIter;
use fori_history::{Commit, Tag};
use fori_index::Image;
use fori_refs::{Files, RefName, RefStore, Reftable};
use fori_repo::{Layout, RefStorage};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

fn stored_kind(mode: u32) -> Option<ObjectKind> {
    match mode & 0o170000 {
        0o160000 => None,
        0o040000 => Some(ObjectKind::Tree),
        _ => Some(ObjectKind::Blob),
    }
}

// Reachability is about stored links. Commit-graph, replacements and grafts
// must not hide an edge from a check of the object database.
pub(super) fn links<H: HashKind>(
    kind: ObjectKind,
    bytes: &[u8],
    shallow: bool,
    mut visit: impl FnMut(Id<H>, ObjectKind),
) -> Result<()> {
    match kind {
        ObjectKind::Blob => (),
        ObjectKind::Tree => {
            for entry in TreeIter::<H>::new(bytes) {
                let item = entry?.item;
                if let Some(kind) = stored_kind(item.mode) { visit(item.id, kind); }
            }
        }
        ObjectKind::Commit => {
            let commit = Commit::<H>::parse(bytes)?;
            visit(commit.tree, ObjectKind::Tree);
            if !shallow {
                for parent in commit.parents() { visit(parent, ObjectKind::Commit); }
            }
        }
        ObjectKind::Tag => {
            let tag = Tag::<H>::parse(bytes)?;
            visit(tag.target, tag.kind);
        }
    }
    Ok(())
}

fn optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("read", path, e)),
    }
}

pub(super) fn index_roots<H: HashKind>(dir: &Path, path: &Path, mut visit: impl FnMut(Id<H>, ObjectKind)) -> Result<()> {
    let Some(bytes) = optional(path)? else { return Ok(()) };
    let image = Image::<H>::open_with(bytes, Default::default(), false, |id| {
        let base = dir.join(format!("sharedindex.{id}"));
        fs::read(&base).map_err(|e| Error::io("read", base, e))
    })?;
    image.verify_checksum()?;
    for slot in image.slots() {
        let entry = image.entry(slot)?;
        if let Some(kind) = stored_kind(entry.mode) { visit(entry.id, kind); }
    }
    for row in image.resolve_undo() {
        for (mode, id) in row?.stages.into_iter().flatten() {
            if let Some(kind) = stored_kind(mode) { visit(id, kind); }
        }
    }
    let mut stack = Vec::new();
    stack.extend(image.cache_tree()?);
    while let Some(node) = stack.pop() {
        if let Some((_, id)) = node.valid { visit(id, ObjectKind::Tree); }
        stack.extend(node.children);
    }
    Ok(())
}

pub(super) fn worktrees(layout: &Layout) -> Result<Vec<PathBuf>> {
    let mut dirs = vec![layout.common_dir.clone()];
    let worktrees = layout.common_dir.join("worktrees");
    let entries = match fs::read_dir(&worktrees) {
        Ok(entries) => Some(entries),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(Error::io("read directory", worktrees, e)),
    };
    if let Some(entries) = entries {
        for entry in entries {
            let entry = entry.map_err(|e| Error::io("read directory", &worktrees, e))?;
            let kind = entry.file_type().map_err(|e| Error::io("stat", entry.path(), e))?;
            if kind.is_symlink() { return Err(Error::unsupported("symlinked worktree registration")); }
            if kind.is_dir() { dirs.push(entry.path()); }
        }
    }
    if !dirs.contains(&layout.git_dir) { dirs.push(layout.git_dir.clone()); }
    Ok(dirs)
}

fn worktree_refs<H: HashKind>(layout: &Layout, dir: &Path) -> Box<dyn RefStore<H>> {
    match layout.ref_storage {
        RefStorage::Files => Box::new(Files::new(dir, &layout.common_dir)),
        RefStorage::Reftable => Box::new(Reftable::with_common_dir(dir, &layout.common_dir)),
    }
}

fn reference_roots<H: HashKind>(ctx: &Context<'_>, dirs: &[PathBuf], mut visit: impl FnMut(Id<H>)) -> Result<()> {
    for (i, dir) in dirs.iter().enumerate() {
        let refs = worktree_refs::<H>(&ctx.repo.layout, dir);
        if let Some(id) = refs.resolve(RefName::new(b"HEAD")?)?.id { visit(id); }
        let prefixes: &[&[u8]] = if i == 0 { &[b"refs/"] } else { &[b"refs/bisect/", b"refs/worktree/", b"refs/rewritten/"] };
        for prefix in prefixes {
            ranges::ref_pages(refs.as_ref(), prefix, |page| {
                for row in page.rows() { visit(row.id); }
                Ok(())
            })?;
        }
    }
    Ok(())
}
