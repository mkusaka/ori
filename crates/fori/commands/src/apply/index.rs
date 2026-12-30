use super::{Change, Options, files, parse::Patch};
use crate::{
    Context,
    stage::Snapshot,
    working::{self, Action, LockedIndex, Updates},
};
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use fori_odb::{ObjectStore, Prefix};
use std::{
    io::Write,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

pub(super) fn save_mail_ancestor<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    patches: &[Patch<'_>],
) -> Result<()> {
    let edits = ancestor_entries(ctx, store, None, patches)?;
    let trees = SparseTrees::new(store);
    let encoded = mail_index(&trees, &edits)?;
    trees.commit()?;
    crate::effects::sequence::Apply::save(ctx, "patch-merge-index", &encoded)
}

pub(super) fn ancestor(ctx: &Context<'_>, path: &Path, bytes: &[u8]) -> Result<()> {
    let mut lock = fori_core::Lock::take(path, fori_core::FileMode::Normal)?;
    lock.write_all(bytes).map_err(|e| Error::io("write ancestor index", path, e))?;
    sync_ancestor(ctx, lock.file(), path)?;
    lock.commit()
}

fn sync_ancestor(ctx: &Context<'_>, file: &std::fs::File, path: &Path) -> Result<()> {
    let storage = ctx.storage()?;
    if storage.fsync_index {
        fori_core::fsync_with(file, storage.fsync_method).map_err(|e| Error::io("sync ancestor index", path, e))?;
    }
    Ok(())
}

pub(super) fn check_ancestor<H: HashKind>(
    ctx: &Context<'_>,
    base: &Snapshot<H>,
    opts: &Options,
    patches: &[Patch<'_>],
) -> Result<()> {
    let Some(name) = &opts.ancestor else { return Ok(()) };
    let path = name.as_bytes();
    fori_core::RepoPath::new(path)?;
    if ctx.repo.layout.worktree.as_ref() != Some(&ctx.cwd)
        || !opts.prefix.is_empty()
        || path.contains(&b'/')
        || base.index.has_sparse_directories()
        || ctx.repo.layout.index_file.parent() == Some(&ctx.cwd)
    {
        return Err(Error::unsupported("combined ancestor requires an ordinary index and a worktree root filename"));
    }
    let mut lock = name.clone();
    lock.push(".lock");
    for leaf in [path, lock.as_bytes()] {
        if patches
            .iter()
            .flat_map(Patch::paths)
            .any(|p| p.split(|&b| b == b'/').next().is_some_and(|part| part.eq_ignore_ascii_case(leaf)))
            || base.index.cursor().get(leaf, 0)?.is_some()
        {
            return Err(Error::unsupported("ancestor overlaps patch or index entry"));
        }
    }
    if files::leaf(&ctx.cwd, path)?.is_some() {
        return Err(Error::unsupported("combined ancestor requires a new file"));
    }
    if opts.apply && opts.target != Target::Worktree && patches.iter().any(|p| p.rename && p.index.is_none()) {
        return Err(Error::unsupported("indexed rename without explicit ancestor id"));
    }
    Ok(())
}

// A peer can create the destination while the primary patch is being published.
pub(super) struct PendingAncestor {
    path: PathBuf,
    lock: Option<fori_core::ClosedTemp>,
    written: std::fs::Metadata,
}
impl PendingAncestor {
    pub(super) fn stage(ctx: &Context<'_>, path: PathBuf, bytes: &[u8]) -> Result<Self> {
        let mut name = path.as_os_str().to_owned();
        name.push(".lock");
        let mut lock = fori_core::TempFile::create(name.into(), fori_core::FileMode::Normal)?;
        lock.write_all(bytes).map_err(|e| Error::io("write ancestor index", &path, e))?;
        sync_ancestor(ctx, lock.file(), &path)?;
        let written = lock.file().metadata().map_err(|e| Error::io("stat ancestor lock", lock.path(), e))?;
        Ok(Self { path, lock: Some(lock.close()?), written })
    }
    fn checked_lock(&mut self) -> Result<fori_core::ClosedTemp> {
        let lock = self.lock.take().ok_or_else(|| Error::invalid("missing ancestor lock"))?;
        let now = match std::fs::symlink_metadata(lock.path()) {
            Ok(now) => now,
            Err(e) => {
                let error = Error::io("stat ancestor lock", lock.path(), e);
                lock.keep();
                return Err(error);
            }
        };
        let old = &self.written;
        if now.dev() != old.dev()
            || now.ino() != old.ino()
            || now.nlink() != 1
            || now.len() != old.len()
            || now.ctime() != old.ctime()
            || now.ctime_nsec() != old.ctime_nsec()
        {
            // Even an in-place edit retains our inode, so disarm ordinary lock cleanup.
            lock.keep();
            return Err(Error::invalid("ancestor lock changed during apply"));
        }
        Ok(lock)
    }
    pub(super) fn publish(mut self) -> Result<()> {
        self.checked_lock()?.persist_new(&self.path)
    }
}

impl Drop for PendingAncestor {
    fn drop(&mut self) {
        // A failed primary write must not discard a peer's in-place edit either.
        if self.lock.is_some() {
            let _ = self.checked_lock();
        }
    }
}

pub(super) fn ancestor_image<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    base: Option<&Snapshot<H>>,
    patches: &[Patch<'_>],
) -> Result<Option<Vec<u8>>> {
    let edits = match ancestor_entries(ctx, store, base, patches) {
        Ok(edits) => edits,
        Err(e) => {
            let fori_core::Reason::Invalid(message) = e.reason() else { return Err(e) };
            eprintln!("error: {message}");
            return Ok(None);
        }
    };
    let mut bytes = Vec::new();
    fori_index::Index::<H>::empty().splice(&edits, &Default::default())?.write(None, &mut bytes)?;
    Ok(Some(bytes))
}

fn ancestor_entries<'a, H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    base: Option<&Snapshot<H>>,
    patches: &'a [Patch<'_>],
) -> Result<Vec<fori_index::Edit<'a, H>>> {
    let mut entries = std::collections::BTreeMap::new();
    let mut fallback = None;
    for patch in patches {
        let Some(name) = patch.old.as_deref() else { continue };
        let mode = patch.before.unwrap_or(0o100644);
        let id = if patch.gitlink() {
            patch.link_id::<H>(true)?
        } else if let Some((prefix, _)) = patch.index {
            ancestor_blob(store, prefix, name)?
        } else if patch.hunks.is_empty() && patch.binary.is_none() {
            if base.is_none() && fallback.is_none() {
                fallback = Some(Snapshot::<H>::read(&ctx.repo.layout.index_file)?);
            }
            let image = base.or(fallback.as_ref()).ok_or_else(|| Error::corrupt("missing ancestor index"))?;
            image
                .index
                .cursor()
                .get(name, 0)?
                .ok_or_else(|| {
                    Error::invalid(format!(
                        "mode change for {}, which is not in current HEAD",
                        String::from_utf8_lossy(name)
                    ))
                })?
                .id
        } else {
            return Err(missing_preimage(name));
        };
        if entries.insert(name, mail_entry(name, id, mode)).is_some() {
            return Err(Error::unsupported("duplicate ancestor path"));
        }
    }
    Ok(entries.into_values().collect())
}

fn missing_preimage(name: &[u8]) -> Error {
    Error::invalid(format!("sha1 information is lacking or useless ({}).", String::from_utf8_lossy(name)))
}

fn ancestor_blob<H: HashKind>(store: &ObjectStore<H>, prefix: &[u8], name: &[u8]) -> Result<Id<H>> {
    match store.find_prefix(prefix)? {
        Prefix::One(id) if store.header(&id)?.0 == ObjectKind::Blob => Ok(id),
        Prefix::One(_) => Err(Error::invalid("expected blob preimage")),
        Prefix::None => Err(missing_preimage(name)),
        Prefix::Ambiguous => {
            let mut blob = None;
            for id in crate::revision::ambiguity::candidates(store, prefix)? {
                if store.header(&id)?.0 == ObjectKind::Blob && blob.replace(id).is_some() {
                    return Err(Error::invalid("ambiguous patch preimage"));
                }
            }
            blob.ok_or_else(|| Error::invalid("unknown patch preimage"))
        }
    }
}

fn mail_index<H: HashKind>(trees: &SparseTrees<'_, H>, edits: &[fori_index::Edit<'_, H>]) -> Result<Vec<u8>> {
    let index = fori_index::Index::empty();
    let plan = index.splice(edits, &Default::default())?;
    let (_, cache) = fori_diff::trees_for_splice(trees, &plan)?;
    let mut encoded = Vec::new();
    plan.write(Some(&cache), &mut encoded)?;
    Ok(encoded)
}

#[derive(Default, PartialEq, Clone, Copy)]
pub(super) enum Target {
    #[default]
    Worktree,
    Both,
    Cached,
}

pub(super) struct Source {
    pub identity: Option<files::Identity>,
    pub mode: Option<u32>,
    pub bytes: Vec<u8>,
}
pub(super) enum Preimage {
    Ready(Source),
    Missing,
    Mismatch,
}

// Check the source first, then the index before the worktree at the destination.
pub(super) fn obstruction<H: HashKind>(
    root: &Path,
    index: Option<&Snapshot<H>>,
    name: &[u8],
    target: Target,
) -> Result<Option<&'static [u8]>> {
    if target != Target::Worktree
        && let Some(index) = index
        && let Some(entry) = index.index.cursor().get(name, 0)?
    {
        if !entry.flags.intent_to_add {
            return Ok(Some(b"already exists in index"));
        }
        if target != Target::Cached {
            return Ok(Some(b"does not match index"));
        }
    }
    if target != Target::Cached && files::leaf(root, name)?.is_some() {
        return Ok(Some(b"already exists in working directory"));
    }
    Ok(None)
}

impl Source {
    pub(super) fn local(root: &Path, patch: &Patch<'_>) -> Result<Preimage> {
        let empty = Preimage::Ready(Self { identity: None, mode: None, bytes: Vec::new() });
        let Some(old) = &patch.old else { return Ok(empty) };
        let Some(id) = preimage(root, old, patch)? else {
            return Ok(if patch.may_create { empty } else { Preimage::Missing });
        };
        Ok(Preimage::Ready(Self { identity: Some(id), mode: Some(id.mode()), bytes: files::read(root, old, id)? }))
    }
    pub(super) fn load<H: HashKind>(
        ctx: &Context<'_>,
        index: &Snapshot<H>,
        store: &ObjectStore<H>,
        patch: &Patch<'_>,
        opts: &Options,
        vacated: bool,
        mut clean: impl FnMut(&[u8], &mut Self) -> Result<()>,
    ) -> Result<Preimage> {
        let target = opts.target;
        let three = opts.mail_subject.is_some() || (opts.three && patch.old.is_none());
        let root = if target == Target::Cached { &ctx.cwd } else { ctx.root()? };
        if target == Target::Worktree {
            let mut source = Self::local(root, patch)?;
            // A patch with CRLF context describes the raw worktree preimage.
            if let (Some(name), Preimage::Ready(data)) = (&patch.old, &mut source)
                && !patch
                    .hunks
                    .iter()
                    .flat_map(|h| &h.lines)
                    .any(|l| l.kind != super::hunk::Kind::Add && l.bytes.ends_with(b"\r\n"))
            {
                clean(name, data)?;
            }
            return Ok(source);
        }
        let mut cursor = index.index.cursor();
        // An add/add merge still requires a clean indexed side.
        let addition = if three
            && patch.old.is_none()
            && (patch.binary.is_none() || opts.mail_subject.is_some())
            && !vacated
            && let Some(new) = &patch.new
        {
            cursor.get(new, 0)?.is_some()
        } else {
            false
        };
        let mut source = Self { identity: None, mode: None, bytes: Vec::new() };
        let Some(name) = (if addition { &patch.new } else { &patch.old }) else { return Ok(Preimage::Ready(source)) };
        if target != Target::Cached
            && let Some(id) = preimage(root, name, patch)?
        {
            source.bytes = files::read(root, name, id)?;
            source.identity = Some(id);
            source.mode = Some(id.mode());
        }
        let Some(entry) = cursor.get(name, 0)? else {
            let deleted = three && patch.old == patch.new && patch.index.is_some();
            return Ok(if (patch.may_create || deleted) && source.identity.is_none() {
                Preimage::Ready(source)
            } else {
                Preimage::Missing
            });
        };
        if entry.flags.intent_to_add && target == Target::Both {
            return Ok(Preimage::Mismatch);
        }
        let link = entry.mode == 0o120000 && patch.link_source();
        if link && (opts.three || entry.flags.skip_worktree && patch.before.is_none()) {
            return Err(Error::unsupported("sparse or three-way symbolic link move"));
        }
        if !link && !matches!(entry.mode, 0o100644 | 0o100755) {
            return Err(Error::unsupported("nonregular patch index entry"));
        }
        if entry.flags.skip_worktree {
            if three || !ctx.repo.config.boolean("core.sparsecheckout", false)? {
                return Err(Error::unsupported("nonregular patch index entry"));
            }
            if source.identity.is_some() {
                // A present excluded file must not be replaced using the indexed blob.
                if opts.reject || opts.multiple {
                    return Err(Error::unsupported("materialized sparse patch preimage"));
                }
                if !opts.am || ctx.repo.config.boolean("sparse.expectfilesoutsideofpatterns", false)? {
                    return Ok(Preimage::Mismatch);
                }
            }
        }
        if source.identity.is_none() {
            if store.read(&entry.id, &mut source.bytes)? != ObjectKind::Blob {
                return Err(Error::corrupt("expected patch blob"));
            }
        } else {
            if (source.mode == Some(0o120000)) != link {
                if !link || !opts.no_symlinks {
                    return Ok(Preimage::Mismatch);
                }
                // A regular placeholder contains the raw target, not text to convert.
                source.mode = Some(entry.mode);
            }
            clean(name, &mut source)?;
            let policy = working::policy(ctx)?;
            let Some(id) = source.identity else { return Ok(Preimage::Mismatch) };
            // am refreshes clean stat-only changes before applying a letter.
            if !opts.am && !entry.stat.matches(&id.stat, policy)
                || policy.file_mode && source.mode != Some(entry.mode)
                || hash_object::<H>(ObjectKind::Blob, &source.bytes)? != entry.id
            {
                return Ok(Preimage::Mismatch);
            }
        }
        source.mode = Some(entry.mode);
        Ok(Preimage::Ready(source))
    }
}
pub(super) fn preimage(root: &Path, name: &[u8], patch: &Patch<'_>) -> Result<Option<files::Identity>> {
    if patch.link_source() { files::leaf(root, name) } else { files::stat(root, name) }
}
pub(super) fn worktree(
    root: &Path,
    changes: &[Change],
    opts: &Options,
    refresh: bool,
) -> Result<Vec<(Vec<u8>, fori_index::StatData)>> {
    let prefix = &opts.prefix;
    let mut written = Vec::new();
    // Keep rename sources until the destinations are complete, except when
    // a file must first make way for its children or vice versa.
    let mut deleted = changes.iter().filter(|c| c.result.is_none()).peekable();
    let destinations = deleted.peek().map(|_| {
        super::obstructions::Removals::paths(changes.iter().filter(|c| c.result.is_some()).map(|c| c.name.as_slice()))
    });
    let remove = |change: &Change| -> Result<()> {
        if change.gitlink {
            files::gitlink(root, &change.name, false, true)?;
            files::prune_parents(root, &change.name, prefix)?;
        } else if change.expected.is_some() {
            files::write(root, &change.name, change.expected, None)?;
            files::prune_parents(root, &change.name, prefix)?;
        }
        Ok(())
    };
    let mut later = Vec::new();
    for change in deleted {
        if change.gitlink || destinations.as_ref().is_some_and(|paths| paths.clears(&change.name)) {
            remove(change)?;
        } else {
            later.push(change);
        }
    }
    for change in changes.iter().filter(|change| change.result.is_some()) {
        if change.gitlink {
            if change.expected.is_some() {
                files::write(root, &change.name, change.expected, None)?;
            }
            files::gitlink(root, &change.name, true, true)?;
            continue;
        }
        let stat = files::write(
            root,
            &change.name,
            change.expected,
            change
                .result
                .as_ref()
                .map(|(body, mode)| (change.work.as_deref().unwrap_or(body), opts.checkout_mode(*mode))),
        )?;
        if refresh
            && let Some(stat) = stat
            && !change.sides.as_ref().is_some_and(|s| s.conflict.is_some())
        {
            written.push((change.name.clone(), stat));
        }
    }
    for change in later {
        remove(change)?;
    }
    Ok(written)
}
pub(super) fn lock<H: HashKind>(
    ctx: &Context<'_>,
    mut base: Snapshot<H>,
    changes: &[Change],
    opts: &Options,
) -> Result<LockedIndex<H>> {
    if base.index.extension(b"sdir").is_none() || opts.target == Target::Worktree {
        return LockedIndex::after_preflight(ctx, base);
    }
    // For a physical leaf, first clear only its skip bit in memory. The
    // subsequent content edit need not expand unrelated sparse directories.
    let mut reveal = Updates::for_image(&base);
    for change in changes {
        if let Some(e) = base.index.cursor().get(&change.name, 0)?
            && e.flags.skip_worktree
        {
            if opts.three || e.mode == fori_diff::DIRECTORY {
                return Err(Error::unsupported("sparse patch conflict or directory"));
            }
            let flags = fori_index::Flags { skip_worktree: false, ..e.flags };
            reveal.push(e.path, Action::Stage(0, e.id, e.mode, e.stat, flags));
        }
    }
    if reveal.is_empty() {
        return LockedIndex::after_preflight(ctx, base);
    }
    let leaves = reveal.project(ctx, &base)?;
    // Validate the original bytes, not the projected skip flags, under lock.
    let reservation = LockedIndex::reserve(ctx, &base)?;
    base.index = leaves;
    reservation.bind(base)
}

// A sparse leaf may be a patched blob or a newly overlaid directory tree.
pub(crate) struct SparseTrees<'a, H: HashKind> {
    existing: crate::stage::Store<'a, H>,
    leaves: std::collections::HashSet<Id<H>>,
    pending: std::cell::RefCell<fori_odb::Transaction<'a, H>>,
}

impl<'a, H: HashKind> SparseTrees<'a, H> {
    pub(crate) fn new(store: &'a fori_odb::ObjectStore<H>) -> Self {
        Self {
            existing: crate::stage::Store(store),
            leaves: Default::default(),
            pending: std::cell::RefCell::new(store.transaction()),
        }
    }
    pub(crate) fn leaf(&mut self, kind: ObjectKind, bytes: &[u8]) -> Result<Id<H>> {
        let id = self.pending.get_mut().write(kind, bytes)?;
        self.leaves.insert(id);
        Ok(id)
    }
    pub(crate) fn commit(self) -> Result<()> {
        self.pending.into_inner().commit()
    }
}

impl<H: HashKind> fori_diff::ReadTrees<H> for SparseTrees<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        self.existing.read_tree(id, out)
    }
}

impl<H: HashKind> fori_diff::PublishTrees<H> for SparseTrees<'_, H> {
    fn verify(&self, ids: &[Id<H>]) -> Result<()> {
        for batch in ids.split(|id| self.leaves.contains(id)).filter(|batch| !batch.is_empty()) {
            self.existing.verify(batch)?;
        }
        Ok(())
    }

    fn store(&self, data: &[u8]) -> Result<Id<H>> {
        self.pending.borrow_mut().write(ObjectKind::Tree, data)
    }
}

fn recovery_step<'a>(names: impl Iterator<Item = &'a [u8]>, command: &str) -> Option<String> {
    use std::os::unix::ffi::OsStringExt;
    // Quote twice: the pathspec reader decodes C escapes, the shell sees only literal arguments.
    let paths = names
        .map(|name| {
            let mut path = Vec::new();
            fori_diff::quote_path(&mut path, name, true);
            std::ffi::OsString::from_vec(path)
        })
        .collect::<Vec<_>>();
    if paths.is_empty() {
        return None;
    }
    let args = crate::am::encode_options(&paths);
    Some(format!(
        "printf '%s\\n'{} | git --literal-pathspecs {command} --pathspec-from-file=-",
        String::from_utf8_lossy(&args).trim_end()
    ))
}

fn recovery(changes: &[Change], am: bool, sparse: bool) -> String {
    let mut steps = Vec::new();
    if sparse {
        // Even add --sparse cannot stage the removal of an absent skip-worktree leaf.
        let removed = changes.iter().filter(|c| c.result.is_none()).map(|c| c.name.as_slice());
        steps.extend(recovery_step(removed, "rm --cached --sparse"));
    }
    let paths = changes.iter().filter(|c| !sparse || c.result.is_some()).map(|c| c.name.as_slice());
    steps.extend(recovery_step(paths, if sparse { "add -A --sparse" } else { "add -A" }));
    if am && !steps.is_empty() {
        steps.push("git am --continue".into());
    }
    steps.join(" && ")
}

fn advise(changes: &[Change], am: bool, sparse: bool) {
    if changes.is_empty() {
        return;
    }
    let command = recovery(changes, am, sparse);
    eprintln!(
        "warning: worktree changed but index publication failed. Review the paths below and resolve any conflicts.\nhint: To finish from the repository root, run:\nhint: {command}"
    );
}

#[test]
fn recovery_quotes_literal_paths() {
    let changes = [b"a b".as_slice(), b"-x'", b"a\nb", b":(glob)*"]
        .map(|path| Change { name: path.to_vec(), ..Default::default() });
    assert_eq!(
        recovery(&changes, true, false),
        r#"printf '%s\n' 'a b' '-x'\''' '"a\nb"' ':(glob)*' | git --literal-pathspecs add -A --pathspec-from-file=- && git am --continue"#
    );
    assert!(!recovery(&changes, false, false).contains("am --continue"));
}

#[test]
fn sparse_recovery_separates_absent_paths() {
    let removed = Change { name: b"out/old".to_vec(), ..Default::default() };
    let added = Change { name: b"out/new".to_vec(), result: Some((Vec::new(), 0o100644)), ..Default::default() };
    let rm = r#"printf '%s\n' 'out/old' | git --literal-pathspecs rm --cached --sparse --pathspec-from-file=-"#;
    let add = r#"printf '%s\n' 'out/new' | git --literal-pathspecs add -A --sparse --pathspec-from-file=-"#;
    assert_eq!(recovery(std::slice::from_ref(&removed), false, true), rm);
    assert_eq!(recovery(std::slice::from_ref(&added), false, true), add);
    assert_eq!(recovery(&[added, removed], true, true), format!("{rm} && {add} && git am --continue"));
}

// Git refreshes the index before trying the first letter. Reveal tracked files
// even if a later hunk fails, without staging the worktree's content.
pub(crate) fn refresh_sparse_mail<H: HashKind>(
    ctx: &Context<'_>,
    base: Snapshot<H>,
    store: &ObjectStore<H>,
) -> Result<bool> {
    if !ctx.repo.config.boolean("core.sparsecheckout", false)?
        || ctx.repo.config.boolean("sparse.expectfilesoutsideofpatterns", false)?
    {
        return Ok(false);
    }
    // Without a write there is no lock-time check after the worktree scan.
    let unchanged = |snapshot: &Snapshot<H>| {
        if snapshot.unchanged(&ctx.repo.layout.index_file) {
            Ok(false)
        } else {
            Err(Error::invalid("index changed while refreshing am"))
        }
    };
    let work = fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)?;
    let mut stat = work.candidates(true);
    let mut present = false;
    for slot in base.index.slots() {
        let entry = base.index.entry(slot)?;
        if entry.flags.skip_worktree
            && stat(fori_core::RepoPath::new(entry.path.strip_suffix(b"/").unwrap_or(entry.path))?)?.is_some()
        {
            present = true;
            break;
        }
    }
    if !present {
        return unchanged(&base);
    }
    drop(stat);
    let rules = base.sparse_rules(ctx, true)?;
    let (base, _) = crate::sparse_checkout::expand_snapshot(ctx, base)?;
    let mut updates = Updates::for_image(&base);
    let mut cleaner = fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| store.read(id, buf).map(drop))?;
    let policy = working::policy(ctx)?;
    let mut data = Vec::new();
    let mut stat = work.candidates(true);
    for slot in base.index.slots() {
        let entry = base.index.entry(slot)?;
        if !entry.flags.skip_worktree || !matches!(entry.mode, 0o100644 | 0o100755) {
            continue;
        }
        let Some(file) = stat(fori_core::RepoPath::new(entry.path)?)? else { continue };
        if file.mode & 0o170000 != 0o100000 {
            continue;
        }
        let mut metadata = entry.stat;
        if working::mode(&file, Some(entry.mode), policy)? == entry.mode
            && matches!(cleaner.attributes(entry.path, false)?.get(b"filter"), fori_repo::Attribute::Unspecified)
        {
            let read = cleaner.read(entry.path, &file, &mut data)?;
            if hash_object::<H>(ObjectKind::Blob, &data)? == entry.id {
                metadata = read.stat.stat;
            }
        }
        let flags = fori_index::Flags { skip_worktree: false, ..entry.flags };
        updates.push(entry.path, Action::Stage(0, entry.id, entry.mode, metadata, flags));
        updates.updated_skipworktree = true;
    }
    if updates.is_empty() {
        return unchanged(&base);
    }
    working::preflight_racy(&base, &mut cleaner)?;
    drop(cleaner);
    drop(stat);
    let mut checked = LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
    if let Some(rules) = rules {
        checked.recollapse(ctx, &rules)?;
    } else {
        checked.tree(ctx, store)?;
    }
    checked.publish(ctx)?;
    Ok(true)
}

pub(super) fn publish_sparse<H: HashKind>(
    ctx: &Context<'_>,
    base: Snapshot<H>,
    store: &ObjectStore<H>,
    opts: &Options,
    changes: &[Change],
    rules: &crate::sparse_checkout::Rules,
    publication: Option<&mut super::mail::Publication<'_, H>>,
) -> Result<()> {
    let mut trees = SparseTrees::new(store);
    let mut updates = Updates::for_image(&base);
    // Expansion also reveals tracked siblings that are already present. Keep
    // their indexed blobs, even when the files on disk have local edits.
    if let Some(root) = &ctx.repo.layout.worktree
        && !ctx.repo.config.boolean("sparse.expectfilesoutsideofpatterns", false)?
    {
        let work = fori_work::checkout::Worktree::open(root, &ctx.repo.config)?;
        let mut stat = work.candidates(true);
        let changed: std::collections::HashSet<_> = changes.iter().map(|c| c.name.as_slice()).collect();
        for slot in base.index.slots() {
            let entry = base.index.entry(slot)?;
            if entry.flags.skip_worktree
                && !changed.contains(entry.path)
                && stat(fori_core::RepoPath::new(entry.path)?)?.is_some()
            {
                let flags = fori_index::Flags { skip_worktree: false, ..entry.flags };
                updates.push(entry.path, Action::Stage(0, entry.id, entry.mode, entry.stat, flags));
                updates.updated_skipworktree = true;
            }
        }
    }
    for change in changes {
        let action = if let Some((bytes, mode)) = &change.result {
            let id = trees.leaf(ObjectKind::Blob, bytes)?;
            Action::Stage(0, id, *mode, Default::default(), Default::default())
        } else {
            Action::Remove
        };
        updates.push(&change.name, action);
    }
    let mut replaced = false;
    let result = trees.publish_image(ctx, base, updates, rules, || {
        if opts.target != Target::Both {
            return Ok(Vec::new());
        }
        let stats = worktree(ctx.root()?, changes, opts, true)?;
        replaced = true;
        Ok(stats)
    });
    if replaced && result.is_err() {
        advise(changes, opts.am, true);
    }
    let image = result?;
    if let Some(receipt) = publication {
        (receipt.verify)(&image)?;
    }
    Ok(())
}

impl<H: HashKind> SparseTrees<'_, H> {
    pub(crate) fn publish(
        self,
        ctx: &Context<'_>,
        base: Snapshot<H>,
        updates: Updates<H>,
        rules: &crate::sparse_checkout::Rules,
        apply: impl FnOnce() -> Result<Vec<(Vec<u8>, fori_index::StatData)>>,
    ) -> Result<()> {
        self.publish_image(ctx, base, updates, rules, apply).map(drop)
    }

    fn publish_image(
        self,
        ctx: &Context<'_>,
        base: Snapshot<H>,
        updates: Updates<H>,
        rules: &crate::sparse_checkout::Rules,
        apply: impl FnOnce() -> Result<Vec<(Vec<u8>, fori_index::StatData)>>,
    ) -> Result<fori_index::Image<H>> {
        let image = updates.project(ctx, &base)?;
        let plan = image.splice(&[], &Default::default())?.discard_tree();
        let (_, payload) = fori_diff::trees_for_splice(&self, &plan)?;
        // Apply removals to the expanded base, not to an already collapsed
        // projection where the deleted leaf may now be hidden by its parent.
        let checked = LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
        checked.publish_paths_with_tree(ctx, Some(&payload), Some(|dir: &[u8]| !rules.includes(dir)), || {
            self.commit()?;
            apply()
        })?;
        Ok(image)
    }
}

fn mail_entry<H: HashKind>(path: &[u8], id: Id<H>, mode: u32) -> fori_index::Edit<'_, H> {
    fori_index::Edit::Put(fori_index::Entry {
        path,
        stage: 0,
        id,
        mode,
        flags: Default::default(),
        stat: Default::default(),
    })
}

pub(super) fn publish<H: HashKind>(
    ctx: &Context<'_>,
    locked: Option<LockedIndex<H>>,
    store: &ObjectStore<H>,
    opts: &Options,
    changes: &[Change],
    patches: &[Patch<'_>],
    mut publication: Option<&mut super::mail::Publication<'_, H>>,
) -> Result<()> {
    let root = if opts.target == Target::Cached { &ctx.cwd } else { ctx.root()? };
    if opts.target == Target::Worktree && !opts.intent {
        return worktree(root, changes, opts, false).map(|_| ());
    }
    let locked = locked.ok_or_else(|| Error::corrupt("missing patch index lock"))?;
    let sparse = locked.base().index.extension(b"sdir").is_some();
    // Git writes the file and blob before trying to add the cache entry.
    // A gitlink is a leaf in the index even when its worktree is a directory.
    let mut cursor = locked.base().index.cursor();
    let mut conflict = None;
    for (i, change) in changes.iter().enumerate().filter(|(_, c)| c.result.is_some()) {
        for parent in super::obstructions::parents(&change.name) {
            if cursor.get(parent, 0)?.is_some_and(|entry| entry.mode == 0o160000) {
                conflict = Some((i, change.name.as_slice()));
                break;
            }
        }
        if conflict.is_some() {
            break;
        }
    }
    let changes = conflict.and_then(|(i, _)| changes.get(..=i)).unwrap_or(changes);
    let check_entry = || {
        if let Some((_, name)) = conflict {
            let name = String::from_utf8_lossy(name);
            eprintln!("error: '{name}' appears as both a file and as a directory");
            return Err(Error::invalid(format!("unable to add cache entry for {name}")));
        }
        Ok(())
    };
    let mut updates = Updates::for_image(locked.base());
    if opts.intent {
        let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
        let mut added = false;
        for change in changes {
            if change.expected.is_none()
                && let Some((_, mode)) = change.result.as_ref()
                && cursor.get(&change.name, 0)?.is_none()
            {
                let flags = fori_index::Flags { intent_to_add: true, ..Default::default() };
                updates.push(&change.name, Action::Stage(0, empty, *mode, Default::default(), flags));
                added = true;
            }
        }
        let checked = locked.check(ctx, updates)?;
        return checked.publish_after(ctx, || {
            if added {
                store.write(ObjectKind::Blob, b"")?;
            }
            worktree(root, changes, opts, false)?;
            check_entry()
        });
    }
    let fallback = opts
        .mail_subject
        .as_deref()
        .filter(|_| changes.iter().any(|c| c.sides.as_ref().is_some_and(|s| s.conflict.is_some())));
    let mut blobs = Vec::new();
    let mut incoming_edits = Vec::new();
    let mut merged_edits = Vec::new();
    // Git builds both patch-only trees even if the merge is clean or a no-op.
    let reconstruct = opts.mail_subject.is_some()
        && patches.iter().all(|p| !p.gitlink() && (p.old.is_none() || p.old == p.new && p.index.is_some()));
    let ancestor = reconstruct.then(|| ancestor_entries(ctx, store, None, patches)).transpose()?;
    if reconstruct {
        // Identical paths have no checkout edit but still belong to the incoming tree.
        let changed: std::collections::HashSet<_> = changes.iter().map(|c| c.name.as_slice()).collect();
        for patch in patches {
            if let Some(name) = &patch.new
                && !changed.contains(name.as_slice())
                && let Some(entry) = cursor.get(name, 0)?
            {
                incoming_edits.push(mail_entry(name, entry.id, entry.mode));
            }
        }
    }
    for change in changes {
        if fallback.is_some() || reconstruct {
            // The mail index contains just the incoming paths. AUTO_MERGE
            // instead overlays the conflict markers on the complete checkout.
            if let Some((data, mode)) = &change.result {
                let (incoming, incoming_mode) =
                    change.sides.as_ref().map_or((data.as_slice(), *mode), |s| (s.incoming.as_slice(), s.modes.theirs));
                incoming_edits.push(mail_entry(
                    &change.name,
                    hash_object::<H>(ObjectKind::Blob, incoming)?,
                    incoming_mode,
                ));
                let id = hash_object::<H>(ObjectKind::Blob, data)?;
                merged_edits.push(mail_entry(&change.name, id, *mode));
                blobs.push((id, data.as_slice()));
            } else {
                merged_edits.push(fori_index::Edit::Remove(&change.name));
            }
        }
        let action = if let Some((data, mode)) = &change.result {
            if change.gitlink {
                let id = Id::<H>::from_hex(data).ok_or_else(|| Error::corrupt("invalid gitlink result"))?;
                updates.push(&change.name, Action::Stage(0, id, *mode, Default::default(), Default::default()));
                continue;
            }
            if let Some(sides) = &change.sides {
                let incoming = hash_object::<H>(ObjectKind::Blob, &sides.incoming)?;
                blobs.push((incoming, sides.incoming.as_slice()));
                // Git stores the synthetic empty preimage but has no stage one for add/add.
                if sides.modes.base == 0 && opts.mail_subject.is_none() {
                    blobs.push((hash_object::<H>(ObjectKind::Blob, b"")?, b""));
                }
                if let Some((base, ours)) = &sides.conflict {
                    let base = (sides.modes.base != 0).then(|| hash_object::<H>(ObjectKind::Blob, base)).transpose()?;
                    let ours = ours.as_ref().map(|bytes| hash_object::<H>(ObjectKind::Blob, bytes)).transpose()?;
                    for (stage, id, mode) in [
                        (1, base, sides.modes.base),
                        (2, ours, sides.modes.ours),
                        (3, Some(incoming), sides.modes.theirs),
                    ] {
                        let Some(id) = id else { continue };
                        updates
                            .push(&change.name, Action::Stage(stage, id, mode, Default::default(), Default::default()));
                    }
                    continue;
                }
            }
            let id = hash_object::<H>(ObjectKind::Blob, data)?;
            blobs.push((id, data));
            Action::Stage(0, id, *mode, Default::default(), Default::default())
        } else {
            Action::Remove
        };
        updates.push(&change.name, action);
    }
    let mut trees = SparseTrees::new(store);
    let mut cache = None;
    let mut incoming = None;
    let mut merged_root = None;
    if reconstruct || fallback.is_some() {
        use fori_index::Edit;
        // These blobs are verified and committed with their trees after index validation.
        trees.leaves.extend(blobs.iter().map(|(id, _)| *id));
        if let Some(edits) = ancestor {
            let index = fori_index::Index::empty();
            let base = index.splice(&edits, &Default::default())?;
            fori_diff::trees_for_splice(&trees, &base)?;
        }
        for edits in [&mut incoming_edits, &mut merged_edits] {
            edits.sort_unstable_by_key(|edit| match edit {
                Edit::Put(entry) => entry.path,
                Edit::Remove(path) | Edit::Stat(path, _) => *path,
            });
        }
        incoming = Some(mail_index(&trees, &incoming_edits)?);
        if !merged_edits.is_empty() {
            // Git checks out the complete merge before replacing conflict paths with stages.
            let merged = locked.base().index.splice(&merged_edits, &Default::default())?;
            let (id, payload) = fori_diff::trees_for_splice(&trees, &merged)?;
            let mut tree = fori_index::Index::checkout_cache(&payload, merged.len(), id)?;
            for change in changes {
                if change.sides.as_ref().is_some_and(|s| s.conflict.is_some()) {
                    tree.invalidate(&change.name);
                }
            }
            let mut encoded = Vec::new();
            tree.encode(&mut encoded)?;
            cache = Some(encoded);
            merged_root = Some(id);
        }
    }
    let expected = publication.as_ref().map(|_| updates.project(ctx, locked.base())).transpose()?;
    let checked = locked.check(ctx, updates)?;
    let mut replaced = false;
    let edit = || {
        for (expected, bytes) in blobs {
            if trees.pending.get_mut().write(ObjectKind::Blob, bytes)? != expected {
                return Err(Error::corrupt("patch object changed"));
            }
        }
        trees.commit()?;
        if let Some(bytes) = incoming {
            crate::effects::sequence::Apply::save(ctx, "patch-merge-index", &bytes)?;
            // The index publication below can run a post-index-change hook.
            if let Some(receipt) = &mut publication {
                let path = crate::effects::sequence::Apply::at(ctx).path().join("patch-merge-index");
                receipt.progress.merge_index = Some(
                    crate::prune_packed::Stamp::get(&path)?.ok_or_else(|| Error::invalid("missing am merge index"))?,
                );
            }
        }
        if let Some(id) = merged_root {
            let labels = fallback.map(|subject| [b"constructed fake ancestor".as_slice(), b"HEAD", subject]);
            crate::effects::sequence::auto_merge(ctx, store, id, labels)?;
        }
        let written = if opts.target == Target::Both { worktree(root, changes, opts, true)? } else { Vec::new() };
        check_entry()?;
        replaced = opts.target == Target::Both;
        Ok(written)
    };
    if opts.target == Target::Both {
        let result = checked.publish_paths_with_tree(ctx, cache.as_deref(), None::<fn(&[u8]) -> bool>, edit);
        if replaced && result.is_err() {
            advise(changes, opts.am, sparse);
        }
        result?;
    } else {
        checked.publish_after(ctx, || edit().map(|_| ()))?;
    }
    if let (Some(receipt), Some(image)) = (publication, expected) {
        (receipt.verify)(&image)?;
    }
    Ok(())
}
