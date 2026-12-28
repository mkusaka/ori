//! Populate the index from a tree. A plain read drops cached stat information;
//! a one-tree merge preserves it on entries that already match.
use crate::{
    Context, ExitStatus,
    effects::index::{Action, LockedIndex, Updates},
    revision,
    stage::Store,
};
use fori_core::{Error, Format, HashKind, Id, RepoPath, Result, Sha1, Sha256};
use fori_diff::{DIRECTORY, Item, ReadTrees, TreeIter};
use fori_index::{Cursor, Entry, StatData};
use std::{ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

#[derive(Default)]
struct Options<'a> {
    tree: Option<&'a [u8]>,
    merge: bool,
    reset: bool,
    dry_run: bool,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut empty = false;
    let mut index_only = false;
    let mut literal = false;
    for arg in args {
        let arg = arg.as_bytes();
        if !literal && arg.starts_with(b"-") {
            match arg {
                b"--" => literal = true,
                b"--empty" => empty = true,
                b"--reset" => opts.reset = true,
                b"-i" => index_only = true,
                b"-m" => opts.merge = true,
                b"-mi" | b"-im" => {
                    opts.merge = true;
                    index_only = true;
                }
                b"--dry-run" | b"-n" => opts.dry_run = true,
                _ => return Err(Error::unsupported("read-tree option")),
            }
        } else if opts.tree.replace(arg).is_some() {
            return Err(Error::unsupported("read-tree with multiple trees"));
        }
    }
    if empty && opts.tree.is_some() {
        return Err(Error::invalid("passing trees as arguments contradicts --empty"));
    }
    if opts.merge && opts.reset {
        return Err(Error::invalid("which one? -m, --reset, or --prefix?"));
    }
    if opts.merge || opts.reset {
        if opts.tree.is_none() {
            return Err(Error::invalid("you must specify at least one tree to merge"));
        }
        if opts.merge && !index_only {
            return Err(Error::unsupported("read-tree worktree verification"));
        }
    } else if index_only {
        return Err(Error::invalid("-i is meaningless without -m, --reset, or --prefix"));
    } else if !empty && opts.tree.is_none() {
        eprintln!("warning: read-tree: emptying the index with no arguments is deprecated; use --empty");
    }
    match ctx.repo.layout.format {
        Format::Sha1 => apply::<Sha1>(ctx, opts),
        Format::Sha256 => apply::<Sha256>(ctx, opts),
    }
}

fn apply<H: HashKind>(ctx: &Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    let lock = LockedIndex::<H>::take(ctx)?;
    let base = lock.base();
    let objects = ctx.objects::<H>()?;
    let root = opts
        .tree
        .map(|name| {
            let id = revision::resolve::<H>(ctx, name)?.id;
            revision::tree(&objects, id, &mut Vec::new())
        })
        .transpose()?;
    let empty = fori_core::hash_object::<H>(fori_core::ObjectKind::Tree, b"")?;
    let root = root.filter(|id| *id != empty);
    let mut updates = Updates::for_image(base);
    updates.force_write = true;
    updates.discard_undo = true;
    // unpack_trees marks the result updated even for an index-only read.
    updates.updated_workdir = true;
    let mut cursor = base.index.cursor();
    let mut current = cursor.advance()?;
    let payload = unpack(&Store(&objects), root, |path, item| {
        remove_until(&mut cursor, &mut current, Some(path), &mut updates, opts.merge)?;
        let matching = current.filter(|e| e.path == path);
        if matching.is_some_and(|e| e.stage != 0) && opts.merge {
            return Err(Error::invalid("you need to resolve your current index first"));
        }
        if let Some(entry) = matching {
            while current.is_some_and(|e| e.path == entry.path) {
                current = cursor.advance()?;
            }
            if (opts.merge || opts.reset) && entry.stage == 0 && entry.id == item.id && entry.mode == item.mode {
                return Ok(());
            }
        }
        updates.push(path, Action::Stage(0, item.id, item.mode, StatData::default(), Default::default()));
        Ok(())
    })?;
    remove_until(&mut cursor, &mut current, None, &mut updates, opts.merge)?;
    if !opts.dry_run {
        let mut checked = lock.check(ctx, updates)?;
        checked.prime(ctx, &payload)?;
        checked.publish(ctx)?;
    }
    Ok(ExitStatus::Success)
}

/// Prime TREE from the input itself: no leaf probes, object writes or second
/// walk. Rebuilding from the index would also lose explicit empty subtrees.
pub(super) fn unpack<H: HashKind>(
    store: &impl ReadTrees<H>,
    root: Option<Id<H>>,
    mut emit: impl FnMut(&[u8], Item<H>) -> Result<()>,
) -> Result<Vec<u8>> {
    let Some(root) = root else {
        let mut payload = Vec::new();
        let empty = fori_core::hash_object::<H>(fori_core::ObjectKind::Tree, b"")?;
        fori_index::CacheTree { name: b"", valid: Some((0, empty)), children: Vec::new() }.encode(&mut payload)?;
        return Ok(payload);
    };
    let mut scratch = Walk::default();
    let (_, result) = scratch.directory(store, root, b"", &mut emit, 0)?;
    Ok(result)
}

#[derive(Default)]
struct Walk {
    path: Vec<u8>,
    buffers: Vec<Vec<u8>>,
}

impl Walk {
    fn directory<H: HashKind>(
        &mut self,
        store: &impl ReadTrees<H>,
        id: Id<H>,
        name: &[u8],
        emit: &mut impl FnMut(&[u8], Item<H>) -> Result<()>,
        depth: u8,
    ) -> Result<(usize, Vec<u8>)> {
        if depth >= 128 {
            return Err(Error::unsupported("tree nesting exceeds 128 levels"));
        }
        let mut raw = self.buffers.pop().unwrap_or_default();
        raw.clear();
        store.read_tree(id, &mut raw)?;
        let mut children = Vec::new();
        let mut count = 0usize;
        let prefix = self.path.len();
        for entry in TreeIter::<H>::new(&raw) {
            let entry = entry?;
            self.path.truncate(prefix);
            self.path.extend_from_slice(entry.name);
            let n = if entry.item.mode == DIRECTORY {
                self.path.push(b'/');
                let (n, child) = self.directory(store, entry.item.id, entry.name, emit, depth + 1)?;
                children.push((entry.name, child));
                n
            } else {
                let path = RepoPath::new(&self.path)?;
                if entry.item.mode == 0o120000 && entry.name.eq_ignore_ascii_case(b".gitmodules") {
                    return Err(Error::invalid("invalid symbolic link for .gitmodules"));
                }
                emit(path.as_bytes(), entry.item)?;
                1
            };
            count = count.checked_add(n).ok_or_else(|| Error::corrupt("tree entry count"))?;
        }
        let mut payload = self.buffers.pop().unwrap_or_default();
        payload.clear();
        payload.extend_from_slice(name);
        payload.push(0);
        writeln!(payload, "{count} {}", children.len()).map_err(|_| Error::invalid("cache tree header"))?;
        payload.extend_from_slice(id.as_bytes());
        children.sort_unstable_by_key(|(key, _)| (key.len(), *key));
        for (_, child) in children {
            payload.extend_from_slice(&child);
            self.buffers.push(child);
        }
        self.buffers.push(raw);
        Ok((count, payload))
    }
}

fn remove_until<'a, H: HashKind>(
    cursor: &mut Cursor<'a, H>,
    current: &mut Option<Entry<'a, H>>,
    end: Option<&[u8]>,
    updates: &mut Updates<H>,
    merge: bool,
) -> Result<()> {
    while let Some(entry) = current.filter(|entry| end.is_none_or(|path| entry.path < path)) {
        if entry.stage != 0 && merge {
            return Err(Error::invalid("you need to resolve your current index first"));
        }
        updates.push(entry.path, Action::Remove);
        while current.is_some_and(|e| e.path == entry.path) {
            *current = cursor.advance()?;
        }
    }
    Ok(())
}
