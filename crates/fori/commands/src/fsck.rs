mod diagnose;
mod labels;
use crate::{Context, ExitStatus, count_objects, ranges, revision, verify_pack};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_core::{FileMode, Format, Sha1, Sha256, TempFile};
use fori_diff::TreeIter;
use fori_history::{Commit, Tag};
use fori_index::Image;
use fori_odb::{Fsck, FsckScope, Inspection, ObjectStore, PackIndex};
use fori_refs::{Files, RefName, RefStore, Reftable};
use fori_repo::{Layout, RefStorage};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read, Write, stderr};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Default)]
struct Options {
    full: bool,
    strict: bool,
    connectivity: bool,
    unreachable: bool,
    dangling: bool,
    lost_found: bool,
    logs: bool,
    cache: bool,
    references: bool,
    tags: bool,
    root: bool,
    verbose: bool,
    name_objects: bool,
    progress: bool,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options { full: true, logs: true, dangling: true, references: true, ..Options::default() };
    let mut tips = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let raw = arg.as_bytes();
        if matches!(raw, b"--" | b"--end-of-options") {
            tips.extend(args.map(|arg| arg.as_bytes()));
            break;
        }
        let Some(flag) = raw.strip_prefix(b"--") else {
            if let [b'-', flag, ..] = raw {
                eprintln!("error: unknown switch `{}'", char::from(*flag));
                return crate::help::usage_error(b"fsck");
            }
            tips.push(raw);
            continue;
        };
        let (flag, on) = flag.strip_prefix(b"no-").map_or((flag, true), |f| (f, false));
        match flag {
            b"full" => opts.full = on,
            b"strict" => opts.strict = on,
            b"connectivity-only" => opts.connectivity = on,
            b"unreachable" => opts.unreachable = on,
            b"dangling" => opts.dangling = on,
            b"lost-found" => opts.lost_found = on,
            b"reflogs" => opts.logs = on,
            b"cache" => opts.cache = on,
            b"progress" => opts.progress = on,
            b"references" => opts.references = on,
            b"tags" => opts.tags = on,
            b"root" => opts.root = on,
            b"verbose" => opts.verbose = on,
            b"name-objects" => opts.name_objects = on,
            _ => {
                eprintln!(
                    "error: unknown option `{}'",
                    String::from_utf8_lossy(raw.strip_prefix(b"--").unwrap_or(raw))
                );
                return crate::help::usage_error(b"fsck");
            }
        }
    }
    if opts.lost_found {
        opts.logs = false;
        opts.full = true;
    }
    opts.cache |= tips.is_empty();
    match ctx.repo.layout.format {
        Format::Sha1 => check::<Sha1>(ctx, opts, &tips),
        Format::Sha256 => check::<Sha256>(ctx, opts, &tips),
    }
}

pub(super) fn has_promisor(ctx: &Context<'_>) -> Result<bool> {
    let mut configured = ctx.repo.layout.partial_clone.is_some();
    for (_, key, value) in ctx.repo.config.entries() {
        let Some(remote) = key.strip_prefix(b"remote.") else { continue };
        if remote.starts_with(b"/") {
            continue;
        }
        if remote.ends_with(b".promisor") {
            configured |= fori_repo::config_boolean(value)?;
        } else if remote.ends_with(b".partialclonefilter") {
            if value.is_none() {
                return Err(Error::invalid("missing partial clone filter"));
            }
            configured = true;
        }
    }
    Ok(configured)
}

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
                if let Some(kind) = stored_kind(item.mode) {
                    visit(item.id, kind);
                }
            }
        }
        ObjectKind::Commit => {
            let commit = Commit::<H>::parse(bytes)?;
            visit(commit.tree, ObjectKind::Tree);
            if !shallow {
                for parent in commit.parents() {
                    visit(parent, ObjectKind::Commit);
                }
            }
        }
        ObjectKind::Tag => {
            let tag = Tag::<H>::parse(bytes)?;
            visit(tag.target, tag.kind);
        }
    }
    Ok(())
}

fn empty_tree_name<H: HashKind>(mut data: &[u8]) -> bool {
    while let Some(end) = data.iter().position(|&b| b == 0) {
        let Some((entry, tail)) = data.split_at_checked(end) else { break };
        if entry.strip_suffix(b" ").is_some_and(|mode| !mode.is_empty() && mode.iter().all(u8::is_ascii_digit)) {
            return true;
        }
        let Some(next) = tail.get(1 + H::LEN..) else { break };
        data = next;
    }
    false
}

fn optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("read", path, e)),
    }
}

#[derive(Clone, Copy)]
pub(super) enum IndexSource<'a> {
    Entry(&'a [u8]),
    Undo(usize, &'a [u8]),
    CacheTree,
}

// Expanding a sparse index recomputes the cache tree. Recognize those
// trees if stored, without creating new objects in fsck or a dry run.
struct SparseTrees<'a, H: HashKind> {
    source: crate::stage::Store<'a, H>,
    built: std::cell::RefCell<Vec<Id<H>>>,
}

impl<H: HashKind> fori_diff::ReadTrees<H> for SparseTrees<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        self.source.read_tree(id, out)
    }
}

impl<H: HashKind> fori_diff::PublishTrees<H> for SparseTrees<'_, H> {
    fn verify(&self, ids: &[Id<H>]) -> Result<()> {
        self.source.verify(ids)
    }
    fn store(&self, data: &[u8]) -> Result<Id<H>> {
        let id = fori_core::hash_object::<H>(ObjectKind::Tree, data)?;
        if self.source.0.contains(&id)? {
            self.built.try_borrow_mut().map_err(|_| Error::invalid("nested sparse tree visit"))?.push(id);
        }
        Ok(id)
    }
}

pub(super) fn index_roots<H: HashKind>(
    store: &ObjectStore<H>,
    dir: &Path,
    path: &Path,
    mut visit: impl FnMut(Id<H>, ObjectKind, IndexSource<'_>) -> Result<()>,
) -> Result<()> {
    // Retention must include every saved stage and all descendants even if
    // fsck would stop checking a cache-tree branch at a missing parent.
    visit_index(store, dir, path, false, |id, kind, source| {
        visit(id, kind, source)?;
        Ok(true)
    })
}

fn visit_index<H: HashKind>(
    store: &ObjectStore<H>,
    dir: &Path,
    path: &Path,
    diagnostic: bool,
    mut visit: impl FnMut(Id<H>, ObjectKind, IndexSource<'_>) -> Result<bool>,
) -> Result<()> {
    let Some(bytes) = optional(path)? else { return Ok(()) };
    let image = Image::<H>::open_with(bytes, Default::default(), false, |id| {
        let base = dir.join(format!("sharedindex.{id}"));
        fs::read(&base).map_err(|e| Error::io("read", base, e))
    })?;
    image.verify_checksum().map_err(|_| Error::corrupt("bad index file sha1 signature"))?;
    for slot in image.slots() {
        let entry = image.entry(slot)?;
        if let Some(kind) = stored_kind(entry.mode) {
            visit(entry.id, kind, IndexSource::Entry(entry.path))?;
        }
    }
    for row in image.resolve_undo() {
        let row = row?;
        for (stage, item) in row.stages.into_iter().enumerate() {
            if let Some((mode, id)) = item
                && (!diagnostic || mode & 0o170000 == 0o100000)
                && let Some(kind) = stored_kind(mode)
            {
                visit(id, kind, IndexSource::Undo(stage, row.path))?;
            }
        }
    }
    if image.extension(b"sdir").is_some() && image.conflicts().len() == 0 {
        let trees = SparseTrees { source: crate::stage::Store(store), built: Default::default() };
        match fori_diff::trees_from_index(&trees, &image) {
            Ok(_) => (),
            // Diagnostics report missing leaves through the normal index walk.
            // Retention cannot consume a partial sparse-tree reconstruction.
            Err(err) if diagnostic && matches!(err.reason(), fori_core::Reason::Missing(_)) => (),
            Err(err) => return Err(err),
        }
        for id in trees.built.into_inner() {
            visit(id, ObjectKind::Tree, IndexSource::CacheTree)?;
        }
    }
    let mut stack = Vec::new();
    stack.extend(image.cache_tree()?);
    while let Some(node) = stack.pop() {
        if let Some((_, id)) = node.valid
            && !visit(id, ObjectKind::Tree, IndexSource::CacheTree)?
        {
            continue;
        }
        stack.extend(node.children);
    }
    Ok(())
}

pub(super) fn worktrees(layout: &Layout) -> Result<Vec<PathBuf>> {
    let dirs = while_registered(layout, || {
        let dirs = worktree_dirs(layout, false)?;
        for dir in &dirs[1..] {
            if worktree_id(dir)?.is_none() {
                return Err(Error::invalid("worktree disappeared during discovery"));
            }
        }
        Ok(dirs)
    })?;
    #[cfg(test)]
    race_point();
    Ok(dirs)
}

#[cfg(test)]
type Race = std::collections::VecDeque<Box<dyn FnOnce()>>;

#[cfg(test)]
thread_local! {
    /// What a peer does at each successive `race_point` of this thread.
    pub(super) static RACE: std::cell::RefCell<Race> = const { std::cell::RefCell::new(Race::new()) };
}

#[cfg(test)]
pub(super) fn race_point() {
    if let Some(peer) = RACE.with_borrow_mut(Race::pop_front) {
        peer();
    }
}

/// Run again whatever saw worktrees being added or removed meanwhile.
pub(super) fn while_registered<T>(layout: &Layout, attempt: impl FnMut() -> Result<T>) -> Result<T> {
    registration_attempt(layout, true, attempt)
}

pub(super) fn retry_root_scan<T>(layout: &Layout, attempt: impl FnMut() -> Result<T>) -> Result<T> {
    registration_attempt(layout, false, attempt)
}

fn registration_attempt<T>(layout: &Layout, check_parent: bool, mut attempt: impl FnMut() -> Result<T>) -> Result<T> {
    let parent = layout.common_dir.join("worktrees");
    let stamp = || match parent.symlink_metadata() {
        Ok(meta) => Ok(Some(crate::prune_packed::Stamp::from_metadata(&meta))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("inspect worktree registrations", &parent, e)),
    };
    for attempt_number in 0..40 {
        let before = if check_parent { stamp()? } else { None };
        let result = attempt();
        // A new registration is listed before its files are complete.
        let incomplete = result.as_ref().err().is_some_and(|e| match e.reason() {
            // A worktree being removed loses its table list before its registration.
            fori_core::Reason::Invalid(text) => {
                text.starts_with("worktree ") || text.starts_with("reftable stack for worktree ")
            }
            fori_core::Reason::Io { action, path, source } => {
                source.kind() == ErrorKind::NotFound && (path.starts_with(&parent) || *action == "read reflog")
                    || *action == "read reflog" && source.kind() == ErrorKind::Interrupted
            }
            _ => false,
        });
        if !incomplete && (!check_parent || stamp()? == before) {
            return result;
        }
        if attempt_number == 39 && result.is_err() {
            return result;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    Err(Error::invalid("worktree registrations keep changing"))
}

/// Which directory this is. Its times do not matter: every command in a worktree changes them.
pub(super) fn worktree_id(path: &Path) -> Result<Option<(u64, u64)>> {
    use std::os::unix::fs::MetadataExt;
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => Ok(Some((meta.dev(), meta.ino()))),
        Ok(_) => Err(Error::invalid("unsafe worktree directory")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("inspect worktree directory", path, e)),
    }
}

fn worktree_dirs(layout: &Layout, display: bool) -> Result<Vec<PathBuf>> {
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
            let kind = match entry.file_type() {
                Ok(kind) => kind,
                Err(e) if display && e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::io("stat", entry.path(), e)),
            };
            if kind.is_symlink() {
                return Err(Error::unsupported("symlinked worktree registration"));
            }
            if kind.is_dir() {
                dirs.push(entry.path());
            }
        }
    }
    if !dirs.contains(&layout.git_dir) {
        dirs.push(layout.git_dir.clone());
    }
    Ok(dirs)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Damage {
    Decode,
    Hash,
}

#[derive(Default)]
struct Node {
    ordinal: usize,
    kind: Option<ObjectKind>,
    missing_kind: Option<ObjectKind>,
    unknown: bool,
    damaged: Option<Damage>,
    unscanned: bool,
    cache_tree: bool,
    present: bool,
    used: bool,
    reachable: bool,
    promisor_pack: bool,
    promised: bool,
}

fn lookup<H: HashKind>(nodes: &mut HashMap<Id<H>, Node>, id: Id<H>) -> &mut Node {
    let ordinal = nodes.len();
    nodes.entry(id).or_insert_with(|| Node { ordinal, ..Node::default() })
}

// Git object.c:hash_obj and insert_obj_hash. Non-reported objects also
// occupy slots; sorting just the reported hashes can put a missing object
// ahead of an earlier object that occupies the next slot.
fn report_positions<H: HashKind>(nodes: &HashMap<Id<H>, Node>) -> Result<Vec<usize>> {
    let buckets = nodes
        .len()
        .saturating_mul(2)
        .max(32)
        .checked_next_power_of_two()
        .ok_or_else(|| Error::invalid("too many objects"))?;
    let mut positions = vec![0; nodes.len()];
    #[allow(clippy::iter_over_hash_type)] // Ordinals restore discovery order.
    for (id, node) in nodes {
        let hash = id.as_bytes().first_chunk().map_or(0, |word| u32::from_ne_bytes(*word));
        let position = positions.get_mut(node.ordinal).ok_or_else(|| Error::invalid("missing fsck ordinal"))?;
        *position = hash as usize % buckets;
    }
    let mut occupied = vec![false; buckets];
    for position in &mut positions {
        while let Some(slot) = occupied.get_mut(*position) {
            if !*slot {
                *slot = true;
                break;
            }
            *position = (*position + 1) % buckets;
        }
    }
    Ok(positions)
}

#[derive(Default)]
struct Inventory<H: HashKind> {
    nodes: HashMap<Id<H>, Node>,
    inspect_order: Vec<Id<H>>,
    labels: Option<labels::Labels<H>>,
    errors: u8,
}

// Only on failure: distinguish a broken zlib header from a bad type or a
// truncated body without buffering or trying to decode the whole object.
fn diagnose_loose<H: HashKind>(path: &Path, display: &Path, id: Id<H>) {
    use std::io::Read;
    use zlib_rs::{Inflate, InflateFlush};
    let mut input = [0; 4096];
    let mut header = [0; 32];
    let mut decoder = Inflate::new(true, 15);
    let mut body = false;
    if let Ok(n) = fs::File::open(path).and_then(|mut file| file.read(&mut input))
        && let Some(chunk) = input.get(..n)
    {
        if decoder.decompress(chunk, &mut header, InflateFlush::NoFlush).is_err()
            && let Some(reason) = decoder.error_message()
        {
            let _ = writeln!(stderr().lock(), "error: inflate: data stream error ({reason})");
        }
        if let Some(bytes) = header.get(..decoder.total_out() as usize)
            && let Some(end) = bytes.iter().position(|&b| b == 0)
            && let Some(raw) = bytes.get(..end)
        {
            let name = raw.split(|&b| b == b' ').next().unwrap_or_default();
            if ObjectKind::from_name(name).is_none() {
                let _ = writeln!(
                    stderr().lock(),
                    "error: unable to parse type from header '{}' of {}",
                    String::from_utf8_lossy(raw),
                    display.display()
                );
            } else {
                body = true;
            }
        } else {
            let _ = writeln!(stderr().lock(), "error: unable to unpack header of {}", display.display());
        }
    }
    if body {
        let _ = writeln!(stderr().lock(), "error: corrupt loose object '{id}'");
        let _ = writeln!(stderr().lock(), "error: unable to unpack contents of {}", display.display());
    }
    let _ = writeln!(stderr().lock(), "error: {id}: object corrupt or missing: {}", display.display());
}

impl<H: HashKind> Inventory<H> {
    fn describe(labels: Option<&labels::Labels<H>>, id: Id<H>, buf: &mut Vec<u8>) {
        buf.extend_from_slice(id.hex().as_str().as_bytes());
        if let Some(labels) = labels {
            labels.append(id, buf);
        }
    }

    fn corrupt(&mut self, err: Error) {
        let _ = writeln!(stderr().lock(), "error: {err}");
        self.errors |= 1;
    }

    fn sidecar_error(&mut self, err: Error) -> Result<()> {
        if matches!(err.reason(), fori_core::Reason::Io { source, .. } if source.kind() == std::io::ErrorKind::IsADirectory)
        {
            return Err(err);
        }
        self.corrupt(err);
        Ok(())
    }

    fn bitmap(&mut self, ctx: &Context<'_>, path: &Path) -> Result<()> {
        if let Err(err) = fori_odb::verify_bitmap_checksum::<H>(path) {
            match err.reason() {
                fori_core::Reason::Corrupt(_) => {
                    let _ = writeln!(
                        stderr().lock(),
                        "error: bitmap file '{}' has invalid checksum",
                        diagnose::location(ctx, path).display()
                    );
                    self.errors |= 1;
                }
                _ => return self.sidecar_error(err),
            }
        }
        Ok(())
    }

    fn found(&mut self, id: Id<H>, kind: Option<ObjectKind>) {
        let node = lookup(&mut self.nodes, id);
        if !node.present && kind != Some(ObjectKind::Blob) {
            self.inspect_order.push(id);
        }
        node.present = true;
        node.kind = kind.or(node.kind);
    }

    fn loose_error(&mut self, ctx: &Context<'_>, path: &Path, id: Id<H>, err: Error) {
        let display = diagnose::location(ctx, path);
        match err.reason() {
            fori_core::Reason::Corrupt(message) if message == "garbage at end of loose object" => {
                let mut err = stderr().lock();
                let _ = writeln!(err, "error: {message} '{id}'");
                let _ = writeln!(err, "error: unable to unpack contents of {}", display.display());
                let _ = writeln!(err, "error: {id}: object corrupt or missing: {}", display.display());
            }
            fori_core::Reason::Corrupt(message) if err.is_hash_path_mismatch() => {
                let _ = writeln!(stderr().lock(), "error: {message}, found at: {}", display.display());
            }
            fori_core::Reason::Io { source, .. }
                if matches!(source.kind(), ErrorKind::InvalidData | ErrorKind::UnexpectedEof) =>
            {
                diagnose_loose(path, &display, id);
            }
            fori_core::Reason::Corrupt(message) if message == "invalid loose object" => {
                diagnose_loose(path, &display, id);
            }
            _ => return self.corrupt(err),
        }
        self.errors |= 1;
    }

    fn scan(&mut self, ctx: &Context<'_>, store: &ObjectStore<H>, opts: &Options) -> Result<()> {
        let connectivity = opts.connectivity;
        let partial = has_promisor(ctx)?;
        let mut reader = store.fsck_reader();
        let mut bytes = Vec::new();
        // Alternates later in the loop have not been inventoried yet.
        let mut loose = (opts.full && !connectivity && store.dirs().nth(1).is_none())
            .then(Box::<fori_odb::LooseInventory>::default);
        for dir in store.dirs().take(if opts.full || connectivity { usize::MAX } else { 1 }) {
            count_objects::loose_files::<H>(dir, |path, id| {
                let Some(id) = id else { return Ok(()) };
                if let Some(names) = &mut loose {
                    names.record(&id);
                }
                if connectivity {
                    self.found(id, None);
                } else {
                    match Inspection::loose(path, &id, &mut std::io::sink()) {
                        Ok(kind) => self.found(id, Some(kind)),
                        Err(err) => self.loose_error(ctx, path, id, err),
                    }
                }
                Ok(())
            })?;
            let packs = dir.join("pack");
            let entries = match fs::read_dir(&packs) {
                Ok(entries) => entries,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::io("read directory", packs, e)),
            };
            for entry in entries {
                let path = entry.map_err(|e| Error::io("read directory", &packs, e))?.path();
                if path.extension().is_none_or(|ext| ext != "idx") {
                    continue;
                }
                let pack = path.with_extension("pack");
                // Match pack discovery before crediting any IDs, even in connectivity-only mode.
                match pack.metadata() {
                    Ok(meta) if meta.is_file() => (),
                    Ok(_) => continue,
                    Err(e) if e.kind() == ErrorKind::NotFound => continue,
                    Err(e) => return Err(Error::io("stat", &pack, e)),
                }
                let promisor =
                    partial && pack.with_extension("promisor").try_exists().map_err(|e| Error::io("stat", &pack, e))?;
                if connectivity || (!opts.full && promisor) {
                    let index = verify_pack::index::<H>(&pack)?;
                    if promisor {
                        index.verify_checksum()?;
                    }
                    if connectivity {
                        self.nodes.reserve(index.count());
                        self.inspect_order.reserve(index.count());
                    }
                    for row in 0..index.count() {
                        let id = index.id(row)?;
                        if connectivity {
                            self.found(id, None);
                        }
                        // No full inspection follows in these modes. Only a
                        // member's direct links are promised, never their closure.
                        if promisor {
                            lookup(&mut self.nodes, id).promised = true;
                            if reader.header(&id)?.0 != ObjectKind::Blob {
                                let kind = reader.read(&id, &mut bytes)?;
                                links(kind, &bytes, false, |child, _| lookup(&mut self.nodes, child).promised = true)?;
                            }
                        }
                    }
                }
                if !connectivity {
                    self.bitmap(ctx, &pack.with_extension("bitmap"))?;
                    if !opts.full {
                        if pack.with_extension("rev").try_exists().map_err(|e| Error::io("stat", &pack, e))? {
                            let data = fori_odb::read_pack_index(&path).map_err(|e| Error::io("read", &path, e))?;
                            if let Err(err) = PackIndex::<H>::parse(pack, data).and_then(|idx| idx.fsck_reverse_index())
                            {
                                self.sidecar_error(err)?;
                            }
                        }
                        continue;
                    }
                    let checked = verify_pack::index(&pack).and_then(|index| {
                        reader.fsck_pack(&pack, &index, loose.as_deref(), |id, kind| {
                            self.found(id, Some(kind));
                            if promisor {
                                let node = lookup(&mut self.nodes, id);
                                node.promisor_pack = true;
                                node.promised = true;
                            }
                        })
                    });
                    match checked {
                        Ok(None) => (),
                        Ok(Some(err)) => self.sidecar_error(err)?,
                        Err(err) => {
                            self.corrupt(err);
                            // An unreadable index can also prevent further diagnostics.
                            if let Err(err) = diagnose::pack(ctx, &pack, store, self)
                                && !matches!(err.reason(), fori_core::Reason::Corrupt(_))
                            {
                                self.corrupt(err);
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn used(&mut self, child: Id<H>, expected: ObjectKind) {
        let node = lookup(&mut self.nodes, child);
        node.used = true;
        if let Some(actual) = node.kind
            && actual != expected
        {
            let _ =
                writeln!(stderr().lock(), "error: object {child} is a {}, not a {}", actual.name(), expected.name());
            self.errors |= 1;
        }
        node.kind.get_or_insert(expected);
    }

    fn inspect(
        &mut self,
        (store, reader): (&ObjectStore<H>, &mut fori_odb::Reader<'_, H>),
        mut checker: Option<Inspection<H>>,
        shallow: &HashSet<Id<H>>,
        ctx: &mut Context<'_>,
        opts: &Options,
    ) -> Result<()> {
        let mut bytes = Vec::new();
        let mut order = std::mem::take(&mut self.inspect_order);
        if checker.is_none() {
            order.retain(|id| {
                !self.nodes.get(id).is_some_and(|node| node.reachable || node.damaged == Some(Damage::Hash))
            });
            if order.len() >= 512 && !opts.verbose {
                let _ = store.sort_by_place(&mut order);
            }
        }
        for id in order {
            if checker.is_none() {
                match reader.header(&id) {
                    Ok((ObjectKind::Blob, _)) => {
                        self.found(id, Some(ObjectKind::Blob));
                        continue;
                    }
                    Ok(_) => (),
                    Err(err) if reader.corrupt_entry(&err) => return Err(err),
                    Err(err) if reader.missing_frame(&err) => {
                        // Connectivity enumerates index names, even when no frame supplies a type.
                        lookup(&mut self.nodes, id).unknown = true;
                        continue;
                    }
                    Err(err) => {
                        self.corrupt(err);
                        continue;
                    }
                }
            }
            let kind = match reader.read(&id, &mut bytes) {
                Ok(kind) => kind,
                Err(err) if checker.is_none() && reader.corrupt_entry(&err) => return Err(err),
                Err(err) => {
                    self.corrupt(err);
                    continue;
                }
            };
            self.found(id, Some(kind));
            let boundary = shallow.contains(&id);
            if let Some(policy) = checker.as_mut() {
                if opts.verbose {
                    let _ = writeln!(stderr().lock(), "Checking {} {id}", kind.name());
                }
                let promisor = self.nodes.get(&id).is_some_and(|node| node.promisor_pack);
                match policy.check(&id, kind, &bytes, |child, expected| {
                    if promisor {
                        lookup(&mut self.nodes, child).promised = true;
                    }
                    if !boundary || expected != ObjectKind::Commit {
                        self.used(child, expected);
                    }
                    Ok(())
                }) {
                    Ok(()) => {
                        if opts.root
                            && kind == ObjectKind::Commit
                            && (boundary || Commit::<H>::parse(&bytes)?.parents().next().is_none())
                        {
                            ctx.line(format!("root {id}").as_bytes())?;
                        }
                        if opts.tags && kind == ObjectKind::Tag {
                            let tag = Tag::<H>::parse(&bytes)?;
                            write!(ctx.out, "tagged {} {} (", tag.kind.name(), tag.target)
                                .map_err(crate::output_error)?;
                            ctx.out.write_all(tag.name).map_err(crate::output_error)?;
                            writeln!(ctx.out, ") in {id}").map_err(crate::output_error)?;
                        }
                        continue;
                    }
                    Err(err) => {
                        let _ = writeln!(
                            stderr().lock(),
                            "error in {} {id}: {}",
                            kind.name(),
                            Inspection::<H>::diagnostic(&err, &bytes)
                        );
                        self.errors |= 1;
                    }
                }
            }
            // An invalid object can still name other objects. Do not report
            // those as dangling merely because validation stopped early.
            if let Err(err) = links(kind, &bytes, boundary, |child, expected| self.used(child, expected)) {
                self.corrupt(err);
            }
        }
        if let Some(policy) = checker {
            policy.finish_with(store, |id, err| {
                if matches!(err.reason(), fori_core::Reason::Missing(_))
                    && self.nodes.get(&id).is_some_and(|node| node.promised)
                {
                    return Ok(());
                }
                let kind = self.nodes.get(&id).and_then(|node| node.kind).unwrap_or(ObjectKind::Blob);
                let _ = writeln!(
                    stderr().lock(),
                    "error in {} {id}: {}",
                    kind.name(),
                    Inspection::<H>::diagnostic(&err, &[])
                );
                self.errors |= 1;
                Ok(())
            })?;
        }
        Ok(())
    }

    fn walk(
        &mut self,
        ctx: &mut Context<'_>,
        reader: &mut fori_odb::Reader<'_, H>,
        mut pending: Vec<Id<H>>,
        shallow: &HashSet<Id<H>>,
        lazy: bool,
    ) -> Result<()> {
        let mut data = Vec::new();
        let mut children = Vec::new();
        let mut runs = fori_diff::TreeRuns::default();
        let reuse = self.labels.is_none() && !lazy;
        let mut settled = vec![None; if reuse { 1 << 14 } else { 0 }];
        while let Some(id) = pending.pop() {
            let node = lookup(&mut self.nodes, id);
            if node.reachable {
                continue;
            }
            node.reachable = true;
            if node.promised {
                continue;
            }
            if !node.present {
                self.errors |= 2;
                continue;
            }
            if node.kind == Some(ObjectKind::Blob) {
                continue;
            }
            let mut diagnostic = false;
            let kind = match reader.read(&id, &mut data) {
                Ok(kind) => kind,
                Err(err) if reader.corrupt_entry(&err) && err.is_hash_path_mismatch() => {
                    let _ = writeln!(stderr().lock(), "error: hash mismatch for {id}");
                    self.errors |= if node.cache_tree { 8 } else { 2 };
                    node.damaged = Some(Damage::Hash);
                    if node.kind == Some(ObjectKind::Tag) && !lazy {
                        node.reachable = false;
                    }
                    if lazy || !node.cache_tree {
                        continue;
                    }
                    let Some(bytes) = reader.take_failed_tree(&id, &err) else { continue };
                    data = bytes;
                    diagnostic = true;
                    ObjectKind::Tree
                }
                Err(err) if reader.corrupt_entry(&err) => return Err(err),
                Err(err) => {
                    self.corrupt(err);
                    continue;
                }
            };
            if node.kind.is_some_and(|expected| expected != kind) {
                self.errors |= 1;
            }
            node.kind = Some(kind);
            // --no-full parses roots but only walks edges of physically inventoried objects.
            if node.unscanned {
                continue;
            }
            children.clear();
            let linked = if kind == ObjectKind::Tree && reuse && !diagnostic {
                runs.scan(&data, |row| {
                    let Some(expected) = stored_kind(row.item.mode) else { return Ok(true) };
                    let child = row.item.id;
                    // A present, already visited object cannot change type during this walk.
                    let key = child.as_bytes().first_chunk().copied().map_or(0, u16::from_ne_bytes);
                    let slot = &mut settled[usize::from(key) % (1 << 14)];
                    if *slot == Some((child, expected)) {
                        return Ok(true);
                    }
                    if self.nodes.get(&child).is_some_and(|n| n.present && n.reachable && n.kind == Some(expected)) {
                        *slot = Some((child, expected));
                        return Ok(true);
                    }
                    children.push((child, expected));
                    Ok(false)
                })
            } else {
                links(kind, &data, shallow.contains(&id), |child, expected| children.push((child, expected)))
            };
            if let Err(err) = linked {
                if kind == ObjectKind::Tree && empty_tree_name::<H>(&data) {
                    let mut err = stderr().lock();
                    let _ = writeln!(err, "error: empty filename in tree entry");
                    let _ = writeln!(err, "error: could not parse tree {id}");
                    self.errors |= 1;
                } else {
                    self.corrupt(err);
                }
            }
            if let Some(labels) = self.labels.as_mut() {
                // Invalid trees were already diagnosed by links above.
                let _ = labels.children(id, kind, &data, &children);
            }
            for &(child, expected) in &children {
                let node = lookup(&mut self.nodes, child);
                // A rejected cache tree can explain a missing edge, never establish reachability.
                if diagnostic && (node.present || node.promised) {
                    continue;
                }
                if node.promised {
                    node.reachable = true;
                    continue;
                }
                // A reachable edge of the wrong type also fails connectivity, even for a visited child.
                if node.present && node.kind.is_some_and(|actual| actual != expected) {
                    node.missing_kind = Some(expected);
                    self.errors |= 2;
                }
                if lazy && !node.present && !node.reachable {
                    // A link into an unscanned pack requires membership, not a recursive walk.
                    match reader.header(&child) {
                        Ok(_) => node.present = true,
                        Err(err) if reader.corrupt_entry(&err) => continue,
                        Err(err) if matches!(err.reason(), fori_core::Reason::Missing(_)) => (),
                        Err(err) => return Err(err),
                    }
                    if node.present {
                        node.reachable = true;
                        continue;
                    }
                }
                // A failed physical entry was diagnosed already. It is neither a usable
                // object to traverse nor an absent name to report as a broken link.
                if node.damaged.is_some() && !node.present {
                    continue;
                }
                if !node.present && !node.reachable {
                    let mut line = format!("broken link from {:>7} ", kind.name()).into_bytes();
                    Self::describe(self.labels.as_ref(), id, &mut line);
                    write!(line, "\n              to {:>7} ", expected.name()).map_err(crate::output_error)?;
                    Self::describe(self.labels.as_ref(), child, &mut line);
                    ctx.line(&line)?;
                    node.kind = Some(expected);
                    node.reachable = true;
                    self.errors |= 2;
                } else if !node.reachable {
                    if *node.kind.get_or_insert(expected) == ObjectKind::Blob {
                        // The walk only marks blob nodes. Do it with this lookup.
                        node.reachable = true;
                    } else {
                        pending.push(child);
                    }
                }
            }
        }
        runs.trace("fsck");
        Ok(())
    }
}

fn check<H: HashKind>(ctx: &mut Context<'_>, opts: Options, tips: &[&[u8]]) -> Result<ExitStatus> {
    crate::prune_packed::restore_aside::<H>(ctx)?;
    let store = ctx.objects::<H>()?;
    let mut policy = Fsck::default();
    policy.modules = Some(crate::index_pack::modules);
    policy.configure::<H>(FsckScope::Local, &ctx.cwd, ctx.repo.config.entries().map(|(_, key, value)| (key, value)))?;
    let shallow = crate::transfer::shallow::read::<H>(&ctx.repo.layout.common_dir.join("shallow"))?
        .into_iter()
        .collect::<HashSet<_>>();
    let dirs = worktree_dirs(&ctx.repo.layout, true)?;
    let mut snapshot = Vec::new();
    let mut inventory = Inventory { labels: opts.name_objects.then(labels::Labels::default), ..Inventory::default() };
    if opts.references
        && let Err(err) = crate::refs::verify_stores::<H>(ctx, false)
    {
        let _ = writeln!(stderr().lock(), "error: {err}");
        inventory.errors |= 8;
    }
    let mut names = Names::default();
    if tips.is_empty() {
        let files = matches!(ctx.repo.layout.ref_storage, RefStorage::Files);
        collect_roots(ctx, &dirs, opts.logs && !files, Some(&mut names), false, None, |id, source, _| {
            snapshot.push((id, source));
        })?;
        if opts.logs && files {
            snapshot_file_logs(&ctx.repo.layout, &dirs, &mut names, &mut snapshot)?;
        }
    } else {
        for arg in tips {
            match revision::resolve::<H>(ctx, arg) {
                Ok(tip) => {
                    if let Some(labels) = &mut inventory.labels {
                        labels.root(tip.id, arg, 0);
                    }
                    snapshot.push((tip.id, Root::Argument));
                }
                Err(err) if revision::unresolved_operand(&err) => inventory.corrupt(Error::invalid(format!(
                    "invalid parameter: expected sha1, got '{}'",
                    String::from_utf8_lossy(arg)
                ))),
                Err(err) => inventory.corrupt(err),
            }
        }
    }
    // --no-full checks packed names on demand without giving them inventory membership.
    let lazy = !opts.full && !opts.connectivity;
    inventory.scan(ctx, &store, &opts)?;
    if !opts.connectivity {
        let check_graph = ctx.repo.config.boolean("core.commitgraph", true)?;
        let check_midx = ctx.repo.config.boolean("core.multipackindex", true)?;
        for dir in store.dirs().take(if opts.full { usize::MAX } else { 1 }) {
            if check_midx
                && crate::multi_pack_index::verify(&store, dir, opts.progress, |path| inventory.bitmap(ctx, path))?
                    != ExitStatus::Success
            {
                inventory.errors |= 1;
            }
            if check_graph
                && crate::commit_graph::verify(
                    &store,
                    dir,
                    crate::commit_graph::Check::Fsck { progress: opts.progress },
                )? != ExitStatus::Success
            {
                inventory.errors |= 1;
            }
        }
    }
    if !opts.connectivity {
        inventory.inspect(
            (&store, &mut store.fsck_reader()),
            Some(policy.inspection(opts.strict)),
            &shallow,
            ctx,
            &opts,
        )?;
    }
    if lazy {
        // Reflogs require HAS_OBJ from the physical scan. Unlike ordinary
        // refs they cannot be satisfied by a later lookup in an unscanned pack.
        snapshot.retain(|(id, source)| {
            if let Root::Log(slot, _) = source
                && !inventory.nodes.get(id).is_some_and(|node| node.present || node.promised)
            {
                let _ = writeln!(stderr().lock(), "error: {}: invalid reflog entry {id}", names.get(*slot));
                inventory.errors |= 2;
                return false;
            }
            true
        });
    }
    if let Some(labels) = &mut inventory.labels {
        // Git takes its snapshot in ref, HEAD, reflog order. The first
        // name of an object wins, regardless of later traversal order.
        for heads in [false, true] {
            for &(id, source) in &snapshot {
                if let Root::Reference(slot) = source
                    && names.raw(slot).starts_with(b"refs/") != heads
                {
                    labels.root(id, names.raw(slot), 0);
                }
            }
        }
        for &(id, source) in &snapshot {
            if let Root::Log(slot, time) = source
                && time != 0
            {
                labels.root(id, names.raw(slot), time);
            }
        }
    }
    let mut have_refs = false;
    let mut roots = Vec::with_capacity(snapshot.len());
    let mut reader = store.fsck_reader();
    for (id, source) in snapshot {
        let node = lookup(&mut inventory.nodes, id);
        if !node.present && node.promised {
            have_refs |= !matches!(source, Root::Log(..));
            continue;
        }
        if lazy && !node.present {
            node.present = store.contains(&id)?;
            node.unscanned = node.present;
        }
        if !node.present {
            if node.damaged == Some(Damage::Decode) && !matches!(source, Root::Log(..)) {
                return Err(Error::corrupt(format!("packed object {id} is corrupt")));
            }
            match source {
                Root::Argument => {
                    let _ = writeln!(stderr().lock(), "error: invalid reference to {id}");
                }
                Root::Log(slot, _) => {
                    let _ = writeln!(stderr().lock(), "error: {}: invalid reflog entry {id}", names.get(slot));
                }
                Root::Reference(slot) => {
                    // Resolving HEAD distinguishes an unreadable loose header from an absent tip.
                    if names.raw(slot) == b"HEAD"
                        && let Err(err) = reader.header(&id)
                        && matches!(err.reason(), fori_core::Reason::Io { source, .. } if matches!(source.kind(), ErrorKind::InvalidData | ErrorKind::UnexpectedEof))
                    {
                        return Err(err);
                    }
                    let _ = writeln!(stderr().lock(), "error: {}: invalid sha1 pointer {id}", names.get(slot));
                }
            }
            inventory.errors |= 2;
            continue;
        };
        if node.kind.is_none() {
            match reader.header(&id) {
                Ok((kind, _)) => node.kind = Some(kind),
                Err(err) if reader.corrupt_entry(&err) => return Err(err),
                Err(err) if opts.connectivity && reader.missing_frame(&err) && matches!(source, Root::Log(..)) => {
                    // Reflog roots use inventory membership, not a successfully parsed tip.
                    node.used = true;
                    node.reachable = true;
                    continue;
                }
                Err(err) => {
                    let _ = writeln!(stderr().lock(), "error: {err}");
                    inventory.errors |= 2;
                    continue;
                }
            }
        }
        if node.kind != Some(ObjectKind::Commit)
            && let Root::Reference(slot) = source
            && names.get(slot).starts_with("refs/heads/")
        {
            let _ = writeln!(stderr().lock(), "error: {}: not a commit", names.get(slot));
            inventory.errors |= 8;
        }
        have_refs |= !matches!(source, Root::Log(..));
        roots.push(id);
    }
    if tips.is_empty() && !have_refs {
        let _ = writeln!(stderr().lock(), "notice: No default references");
    }
    if opts.cache {
        let layout = &ctx.repo.layout;
        for dir in &dirs {
            let index = if dir == &layout.git_dir { layout.index_file.clone() } else { dir.join("index") };
            let prefix = if dir == &layout.git_dir {
                b"".as_slice()
            } else {
                index.strip_prefix(&ctx.cwd).unwrap_or(&index).as_os_str().as_bytes()
            };
            visit_index(&store, dir, &index, true, |id, expected, source| {
                let node = lookup(&mut inventory.nodes, id);
                node.cache_tree |= matches!(source, IndexSource::CacheTree);
                if !node.present
                    && let Some(damage) = node.damaged
                {
                    if matches!(source, IndexSource::Entry(_)) {
                        return Ok(false);
                    }
                    if damage == Damage::Decode {
                        return Err(Error::corrupt(format!("packed object {id} is corrupt")));
                    }
                }
                if opts.connectivity && node.present && matches!(source, IndexSource::CacheTree) {
                    match reader.header(&id) {
                        Ok((kind, _)) => node.kind = Some(kind),
                        Err(err) if reader.corrupt_entry(&err) => return Err(err),
                        Err(err) => {
                            let _ = writeln!(stderr().lock(), "error: invalid cache-tree {id}: {err}");
                            inventory.errors |= 8;
                            return Ok(false);
                        }
                    }
                }
                if let Some(labels) = &mut inventory.labels {
                    labels.index(id, prefix, source);
                }
                if lazy && !node.present {
                    match reader.header(&id) {
                        Ok((kind, _)) => {
                            node.kind = Some(kind);
                            node.present = true;
                            node.unscanned = true;
                        }
                        Err(err) if reader.corrupt_entry(&err) => {
                            if !matches!(source, IndexSource::Entry(_)) {
                                return Err(err);
                            }
                            return Ok(false);
                        }
                        Err(err) if matches!(err.reason(), fori_core::Reason::Io { .. }) => return Err(err),
                        Err(_) => (),
                    }
                }
                if !node.present && matches!(source, IndexSource::Entry(_)) {
                    // Only ordinary entries can rely on a promise. Git parses
                    // cache trees and saved regular stages before marking them.
                    if node.promised {
                        return Ok(true);
                    }
                    node.reachable = true;
                    node.kind = Some(expected);
                    inventory.errors |= 2;
                } else if !node.present || node.kind.is_some_and(|kind| kind != expected) {
                    let location = match source {
                        IndexSource::CacheTree => "cache-tree",
                        IndexSource::Undo(..) => "resolve-undo",
                        IndexSource::Entry(_) => "entry",
                    };
                    let _ = writeln!(
                        stderr().lock(),
                        "error: {id}: invalid sha1 pointer in {location} of {}",
                        index.display()
                    );
                    inventory.errors |= 8;
                    return Ok(false);
                } else {
                    node.kind = Some(expected);
                    roots.push(id);
                }
                Ok(true)
            })?;
        }
    }
    inventory.walk(ctx, &mut reader, roots, &shallow, lazy)?;
    // Connectivity checks need only the links. A reachable blob is known
    // by its incoming edge; never inflate it just to see that it exists.
    if opts.connectivity && (opts.unreachable || opts.dangling || opts.lost_found) {
        inventory.inspect((&store, &mut reader), None, &shallow, ctx, &opts)?;
    }
    let mut reports = Vec::new();
    #[allow(clippy::iter_over_hash_type)] // Sorted below, before any output or recovery.
    for (&id, node) in &inventory.nodes {
        let kind = node.missing_kind.or(node.kind);
        if kind.is_none() && !node.unknown {
            continue;
        }
        let label = if node.reachable && (!node.present || node.missing_kind.is_some()) && !node.promised {
            "missing"
        } else if node.reachable || !node.present {
            continue;
        } else if opts.unreachable && have_refs {
            "unreachable"
        } else if !node.used && (opts.dangling || opts.lost_found) {
            "dangling"
        } else {
            continue;
        };
        reports.push((id, kind, label, node.ordinal));
    }
    if reports.len() > 1 {
        let positions = report_positions(&inventory.nodes)?;
        reports.sort_unstable_by_key(|(_, _, _, ordinal)| positions.get(*ordinal).copied());
    }
    let mut recovery = store.fsck_reader();
    for (id, kind, label, _) in reports {
        if label != "dangling" || opts.dangling {
            let mut line = format!("{label} {} ", kind.map_or("unknown", ObjectKind::name)).into_bytes();
            Inventory::describe(inventory.labels.as_ref(), id, &mut line);
            ctx.line(&line)?;
        }
        if label == "dangling" && opts.lost_found {
            recover(&ctx.repo.layout.git_dir, &mut recovery, id, kind)?;
        }
    }
    Ok(if inventory.errors == 0 { ExitStatus::Success } else { ExitStatus::Code(inventory.errors) })
}

fn recover<H: HashKind>(
    dir: &Path,
    reader: &mut fori_odb::Reader<'_, H>,
    id: Id<H>,
    kind: Option<ObjectKind>,
) -> Result<()> {
    let mut dir = dir.to_owned();
    for name in ["lost-found", if kind == Some(ObjectKind::Commit) { "commit" } else { "other" }] {
        dir.push(name);
        match fs::create_dir(&dir) {
            Ok(()) => (),
            Err(e) if e.kind() == ErrorKind::AlreadyExists && dir.symlink_metadata().is_ok_and(|m| m.is_dir()) => (),
            Err(e) => return Err(Error::io("create directory", &dir, e)),
        }
    }
    let path = dir.join(id.hex().as_str());
    // An unknown object's name and a recovered blob can share this path. Never replace either.
    let open = || fori_core::open_regular(&path).map_err(|e| Error::io("open recovered object", &path, e));
    let (peer, before) = match open() {
        Err(err) if err.is_not_found() => {
            let mut file = TempFile::new(&dir, FileMode::Normal)?;
            if kind == Some(ObjectKind::Blob) {
                if reader.stream(&id, &mut file)? != ObjectKind::Blob {
                    return Err(Error::corrupt("wrong lost object type"));
                }
            } else {
                writeln!(file, "{id}").map_err(|e| Error::io("write recovered object", &path, e))?;
            }
            match file.persist_new(&path) {
                Err(err) if matches!(err.reason(), fori_core::Reason::Io { action: "link", source, .. } if source.kind() == ErrorKind::AlreadyExists) => {
                    open()?
                }
                result => return result,
            }
        }
        result => result?,
    };
    if kind == Some(ObjectKind::Blob) {
        reader.verify_blob(&id, &peer)?;
    } else {
        let expected = format!("{id}\n");
        let mut actual = Vec::new();
        (&peer)
            .take(expected.len() as u64 + 1)
            .read_to_end(&mut actual)
            .map_err(|e| Error::io("read recovered object", &path, e))?;
        if actual != expected.as_bytes() {
            return Err(Error::invalid("recovered object differs"));
        }
    }
    let after = path.symlink_metadata().map_err(|e| Error::io("stat recovered object", &path, e))?;
    let stamp = |m: &fs::Metadata| (m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec(), m.mtime(), m.mtime_nsec());
    if stamp(&before) != stamp(&after) {
        return Err(Error::invalid("recovered object changed"));
    }
    Ok(())
}

pub(super) fn worktree_refs<H: HashKind>(layout: &Layout, dir: &Path) -> Box<dyn RefStore<H>> {
    match layout.ref_storage {
        RefStorage::Files => Box::new(Files::new(dir, &layout.common_dir)),
        RefStorage::Reftable => Box::new(Reftable::with_common_dir(dir, &layout.common_dir)),
    }
}

#[derive(Clone, Copy)]
pub(super) enum Root {
    Argument,
    Reference(usize),
    Log(usize, u64),
}

// Keep diagnostic names in one buffer, shared by all entries of each log.
// Reachability-only callers need no copies of the names.
#[derive(Default)]
struct Names(Vec<u8>);
impl Names {
    fn add(&mut self, name: &[u8]) -> usize {
        let start = self.0.len();
        self.0.extend_from_slice(name);
        self.0.push(0);
        start
    }
    fn local(&mut self, layout: &Layout, dir: &Path, name: &[u8]) -> usize {
        let slot = self.0.len();
        if dir != layout.git_dir {
            if dir == layout.common_dir {
                self.0.extend_from_slice(b"main-worktree/");
            } else if let Ok(relative) = dir.strip_prefix(&layout.common_dir) {
                self.0.extend_from_slice(relative.as_os_str().as_bytes());
                self.0.push(b'/');
            }
        }
        self.add(name);
        slot
    }
    fn raw(&self, slot: usize) -> &[u8] {
        let tail = self.0.get(slot..).unwrap_or_default();
        tail.split(|b| *b == 0).next().unwrap_or_default()
    }
    fn get(&self, slot: usize) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(self.raw(slot))
    }
}

// Only diagnostic snapshots may skip malformed rows and entries newer than
// the reference snapshot. Retention and packing always use checked_entries.
fn snapshot_file_logs<H: HashKind>(
    layout: &Layout,
    dirs: &[PathBuf],
    names: &mut Names,
    snapshot: &mut Vec<(Id<H>, Root)>,
) -> Result<()> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| Error::invalid("system time"))?
        .as_secs();
    for dir in dirs {
        let refs = Files::<H>::new(dir, &layout.common_dir);
        for name in refs.reflog_names()? {
            let key = RefName::new(&name)?;
            let slot = if key.split_scope().0 == fori_refs::Scope::Current {
                names.local(layout, dir, &name)
            } else {
                names.add(&name)
            };
            for (old, new, timestamp) in refs.reflog(key)?.fsck_entries() {
                if now != 0 && timestamp > now {
                    continue;
                }
                for (id, time) in [(old, 0), (new, timestamp)] {
                    if !id.is_null() {
                        snapshot.push((id, Root::Log(slot, time)));
                    }
                }
            }
        }
    }
    Ok(())
}

pub(super) fn reference_roots<H: HashKind>(
    ctx: &Context<'_>,
    dirs: &[PathBuf],
    logs: bool,
    mut visit: impl FnMut(Id<H>, Root),
) -> Result<()> {
    collect_roots(ctx, dirs, logs, None, false, None, |id, root, _| visit(id, root))
}

pub(super) fn retention_roots<H: HashKind>(
    ctx: &Context<'_>,
    dirs: &[PathBuf],
    logs: bool,
    vanished: Option<&mut HashSet<PathBuf>>,
    mut visit: impl FnMut(Id<H>, crate::prune::root_set::Source),
) -> Result<()> {
    collect_roots(ctx, dirs, logs, None, true, vanished, |id, _, source| visit(id, source))
}

#[cfg(test)]
#[test]
fn vanished_root_is_skipped_only_for_diagnosis() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let temp = crate::effects::claim::Claimed::scratch(None)?;
    let cwd = temp.path().to_owned();
    let mut out = std::io::sink();
    crate::options::dispatch(
        &[
            "-C".into(),
            cwd.clone().into_os_string(),
            "init".into(),
            "--object-format=sha1".into(),
            "--ref-format=files".into(),
        ],
        &mut out,
    )?;
    let repo = fori_repo::Repository::discover(&cwd, &[])?;
    let dir = repo.layout.common_dir.join("worktrees/linked");
    fs::create_dir_all(&dir)?;
    let dirs = worktrees(&repo.layout)?;
    assert!(dirs.contains(&dir));
    fs::rename(&dir, cwd.join("retired"))?;
    let ctx = Context {
        repo,
        out: &mut out,
        cwd,
        optional_locks: false,
        overrides: Vec::new(),
        git_dir: None,
        storage: Default::default(),
        author_env: None,
        paging: false,
    };
    collect_roots::<Sha1>(&ctx, &dirs, true, Some(&mut Names::default()), false, None, |_, _, _| ())?;
    assert!(retention_roots::<Sha1>(&ctx, &dirs, true, None, |_, _| ()).is_err());
    let objects = ctx.objects::<Sha1>()?;
    for for_gc in [false, true] {
        fs::create_dir(&dir)?;
        let lost = dir.clone();
        RACE.with_borrow_mut(|race| race.push_back(Box::new(|| fs::remove_dir(lost).expect("retire listed worktree"))));
        // A lost root is an error for one scan; the next one lists the worktrees again.
        if for_gc {
            crate::prune::mark_for_pack(&objects, &ctx, false, &mut HashSet::new(), true, &[], None)?;
        } else {
            crate::prune::roots(&ctx, &objects)?;
        }
        assert!(RACE.with_borrow(Race::is_empty));
    }
    Ok(())
}

fn collect_roots<H: HashKind>(
    ctx: &Context<'_>,
    dirs: &[PathBuf],
    logs: bool,
    mut names: Option<&mut Names>,
    strict: bool,
    // Collects the registrations skipped for a caller that lists them again.
    mut vanished: Option<&mut HashSet<PathBuf>>,
    mut visit: impl FnMut(Id<H>, Root, crate::prune::root_set::Source),
) -> Result<()> {
    use crate::prune::root_set::Source;
    let mut scan = |i, dir: &Path, names: &mut Option<&mut Names>| -> Result<()> {
        let refs = worktree_refs::<H>(&ctx.repo.layout, dir);
        if let Some(id) = refs.resolve(RefName::new(b"HEAD")?)?.id {
            let slot = names.as_deref_mut().map_or(0, |names| names.local(&ctx.repo.layout, dir, b"HEAD"));
            visit(id, Root::Reference(slot), Source::Head);
        }
        let diagnose = names.is_some();
        let mut record = |name: &[u8]| names.as_deref_mut().map_or(0, |names| names.add(name));
        if logs {
            let mut log = |name: &[u8], log: &fori_refs::Reflog<H>| -> Result<()> {
                let slot = record(name);
                for row in log.checked_entries() {
                    let row = row?;
                    for (id, time, source) in [(row.old, 0, Source::LogOld), (row.new, row.timestamp, Source::LogNew)] {
                        if !id.is_null() {
                            visit(id, Root::Log(slot, time), source);
                        }
                    }
                }
                Ok(())
            };
            if diagnose && !strict {
                refs.display_reflogs(&mut log)?;
            } else {
                for name in refs.reflog_names()? {
                    log(&name, &refs.reflog(RefName::new(&name)?)?)?;
                }
            }
        }
        let prefixes: &[&[u8]] =
            if i == 0 { &[b"refs/"] } else { &[b"refs/bisect/", b"refs/worktree/", b"refs/rewritten/"] };
        for prefix in prefixes {
            let mut collect = |page: &mut fori_refs::RefPage<H>| {
                for row in page.rows() {
                    visit(row.id, Root::Reference(record(row.name)), Source::Reference);
                }
                for name in page.broken() {
                    if diagnose {
                        visit(Id::null(), Root::Reference(record(name)), Source::Reference);
                    } else if strict {
                        // A dangling symbolic ref contributes no ID. A direct ref
                        // reported broken is not permission to ignore its target.
                        match refs.read(RefName::for_deletion(name)?)? {
                            Some(fori_refs::Target::Symbolic(_)) => (),
                            Some(fori_refs::Target::Direct(id, _)) => {
                                visit(id, Root::Reference(0), Source::Reference);
                            }
                            None => return Err(Error::invalid("reference changed during root collection")),
                        }
                    }
                }
                Ok(())
            };
            if diagnose && !strict {
                refs.display_pages(prefix, &mut collect)?;
            } else {
                ranges::ref_pages(refs.as_ref(), prefix, collect)?;
            }
        }
        Ok(())
    };
    for (i, dir) in dirs.iter().enumerate() {
        let linked = i != 0 && *dir != ctx.repo.layout.git_dir;
        let generation = if linked { worktree_id(dir)? } else { None };
        let changed = || Error::invalid("worktree changed during root collection");
        if linked && generation.is_none() {
            if let Some(vanished) = vanished.as_deref_mut() {
                vanished.insert(dir.clone());
                continue;
            }
            if names.is_some() {
                continue;
            }
            return Err(changed());
        }
        let result = scan(i, dir, &mut names);
        if linked {
            let after = worktree_id(dir)?;
            if (names.is_some() || vanished.is_some()) && after.is_none()
                && (result.is_ok() || result.as_ref().err().is_some_and(|e| matches!(e.reason(), fori_core::Reason::Io { path, .. } if path.starts_with(dir) && e.is_not_found())))
            {
                if let Some(vanished) = vanished.as_deref_mut() {
                    vanished.insert(dir.clone());
                }
                continue;
            }
            if names.is_none() && after != generation {
                return Err(changed());
            }
        }
        result?;
    }
    Ok(())
}
