//! The index lock protects only the optional TREE write-back (cache-tree.c).
use crate::{
    Context, ExitStatus,
    effects::index::{LockedIndex, Updates},
    stage::{Snapshot, Store},
};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_diff::{DIRECTORY, ReadTrees, TreeIter};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut prefix = &b""[..];
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--prefix" => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                prefix = value.as_bytes();
            }
            b"--" if args.len() == 0 => break,
            b"--missing-ok" | b"--ignore-cache-tree" => return Err(Error::unsupported("write-tree option")),
            bytes => {
                let Some(value) = bytes.strip_prefix(b"--prefix=") else { return Ok(ExitStatus::Usage) };
                prefix = value;
            }
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => write::<Sha1>(ctx, prefix),
        Format::Sha256 => write::<Sha256>(ctx, prefix),
    }
}

fn write<H: HashKind>(ctx: &mut Context<'_>, prefix: &[u8]) -> Result<ExitStatus> {
    let objects = ctx.objects::<H>()?;
    let store = Store(&objects);
    let path = &ctx.repo.layout.index_file;
    let snapshot = Snapshot::read(path)?;
    let id = if let Some(lock) = LockedIndex::optional(ctx, snapshot) {
        let updates = Updates::for_image(lock.base());
        let mut checked = lock.check(ctx, updates)?;
        let root = checked.tree(ctx, &objects)?;
        let id = subtree(&store, root, prefix)?;
        // As in write_index_as_tree, failure to cache a finished tree isn't fatal.
        let _ = checked.refresh(ctx);
        id
    } else {
        let index = Snapshot::<H>::read(path)?;
        subtree(&store, fori_diff::trees_from_index(&store, &index.index)?, prefix)?
    };
    ctx.line(id.hex().as_bytes())?;
    Ok(ExitStatus::Success)
}

fn subtree<H: HashKind>(store: &impl ReadTrees<H>, mut root: Id<H>, prefix: &[u8]) -> Result<Id<H>> {
    let mut data = Vec::new();
    for part in prefix.split(|&b| b == b'/').filter(|p| !p.is_empty()) {
        store.read_tree(root, &mut data)?;
        let mut child = None;
        for entry in TreeIter::<H>::new(&data) {
            let entry = entry?;
            if entry.name == part && entry.item.mode == DIRECTORY {
                child = Some(entry.item.id);
                break;
            }
        }
        root = child.ok_or_else(|| {
            Error::invalid(format!("git-write-tree: prefix {} not found", String::from_utf8_lossy(prefix)))
        })?;
    }
    Ok(root)
}
