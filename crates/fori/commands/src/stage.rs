use crate::revision;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::{Change, Intent, PublishTrees, ReadTrees, staged};
use fori_index::{Image, StatData};
use fori_odb::ObjectStore;
use std::{
    fs::{File, Metadata},
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::Path,
};

/// Keep clean filters on the caller; only immutable, already converted bytes go to workers.
pub(super) struct BlobPage<H: HashKind, T> {
    rows: Vec<(T, Vec<u8>, Option<Id<H>>)>,
    bytes: usize,
}
impl<H: HashKind, T> BlobPage<H, T> {
    pub(super) fn new() -> Self {
        Self { rows: Vec::new(), bytes: 0 }
    }
    pub(super) fn push(&mut self, meta: T, data: &mut Vec<u8>, old: Option<Id<H>>) -> bool {
        self.bytes = self.bytes.saturating_add(data.capacity());
        self.rows.push((meta, std::mem::take(data), old));
        self.rows.len() >= 128 || self.bytes >= 4 << 20
    }
    pub(super) fn flush(
        &mut self,
        transaction: &mut fori_odb::Transaction<'_, H>,
        mut apply: impl FnMut(T, Id<H>, &[u8]) -> Result<()>,
    ) -> Result<()> {
        if self.rows.is_empty() {
            return Ok(());
        }
        let _phase = fori_core::trace::region("odb", "stage-blobs");
        let input: Vec<_> = self.rows.iter().map(|(_, bytes, old)| (bytes.as_slice(), *old)).collect();
        let ids = transaction.write_blobs(&input)?;
        for ((meta, data, _), id) in self.rows.drain(..).zip(ids) {
            apply(meta, id, &data)?;
            transaction.retain_blob(id, data);
        }
        self.bytes = 0;
        Ok(())
    }
}

pub(super) struct Snapshot<H: HashKind> {
    pub index: Image<H>,
    pub metadata: Option<Metadata>,
    pub(crate) split_request: Option<bool>,
    identity: std::rc::Rc<()>,
}

pub(super) fn needs_merge<H: HashKind>(out: &mut dyn std::io::Write, index: &Image<H>) -> Result<()> {
    let mut previous = None;
    for slot in index.conflicts() {
        let path = index.path(slot)?;
        if previous.replace(path) != Some(path) {
            out.write_all(path).and_then(|()| out.write_all(b": needs merge\n")).map_err(crate::output_error)?;
        }
    }
    Ok(())
}

// Git follows index symlinks. Do not wait for a writer if a peer substitutes a FIFO.
fn open_index(path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open};
    Ok(File::from(open(path, OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty())?))
}

fn read_shared<H: HashKind>(index: &Path, id: Id<H>) -> Result<Vec<u8>> {
    let path = index.with_file_name(format!("sharedindex.{id}"));
    let err = |e| Error::io("read shared index", &path, e);
    let file = open_index(&path).map_err(err)?;
    let meta = file.metadata().map_err(err)?;
    if !meta.is_file() {
        return Err(Error::invalid("shared index is not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(meta.len()).read_to_end(&mut bytes).map_err(err)?;
    Ok(bytes)
}

/// Keep the physical input alive even when a plan replaces its logical image.
pub(crate) struct IndexBase(Option<(File, Metadata)>);

impl IndexBase {
    fn observe(path: &Path, before: &Metadata) -> Result<Self> {
        let err = |e| Error::io("verify index", path, e);
        let file = open_index(path).map_err(err)?;
        if !same(before, &file.metadata().map_err(err)?) || !same(before, &path.metadata().map_err(err)?) {
            return Err(Error::invalid("index changed during preflight"));
        }
        Ok(Self(Some((file, before.clone()))))
    }

    pub(crate) fn verify(path: &Path, before: &Metadata, original: &[u8]) -> Result<Self> {
        let err = |e| Error::io("verify index", path, e);
        let changed = || Error::invalid("index changed during preflight");
        if !before.is_file() || before.len() != original.len() as u64 {
            return Err(changed());
        }
        let mut file = open_index(path).map_err(err)?;
        if !same(before, &file.metadata().map_err(err)?) {
            return Err(changed());
        }
        // Split-index callers supply bytes from a different image, not a
        // snapshot that was already matched to this metadata.
        let mut buf = vec![0; original.len().clamp(1, 256 * 1024)];
        for chunk in original.chunks(buf.len()) {
            let out = buf.get_mut(..chunk.len()).ok_or_else(changed)?;
            file.read_exact(out).map_err(err)?;
            if out != chunk {
                return Err(changed());
            }
        }
        if !same(before, &file.metadata().map_err(err)?) || !same(before, &path.metadata().map_err(err)?) {
            return Err(changed());
        }
        Ok(Self(Some((file, before.clone()))))
    }

    pub(crate) fn check(&self, target: &Path) -> Result<()> {
        match (&self.0, target.symlink_metadata()) {
            (None, Err(e)) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            (Some(pin), Ok(m)) if m.is_file() && same(&pin.1, &m) => Ok(()),
            (_, Err(e)) if e.kind() != io::ErrorKind::NotFound => Err(Error::io("inspect index", target, e)),
            _ => Err(Error::invalid("index changed while locked")),
        }
    }

    pub(crate) fn absent(&self) -> bool {
        self.0.is_none()
    }
}

fn same_bytes(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.size() == b.size()
        && a.mtime() == b.mtime()
        && a.mtime_nsec() == b.mtime_nsec()
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    same_bytes(a, b) && a.ctime() == b.ctime() && a.ctime_nsec() == b.ctime_nsec()
}

fn read_open_index(path: &Path, mut file: File, before: &Metadata) -> Result<Option<Vec<u8>>> {
    let err = |e| Error::io("read index", path, e);
    if !before.is_file() {
        return Err(Error::invalid("index is not a regular file"));
    }
    // Bound the read to the size of the opened image, not the current name.
    let len = usize::try_from(before.len()).map_err(|_| Error::invalid("index too large"))?;
    let mut bytes = fori_index::buffers::take_bytes();
    bytes.try_reserve_exact(len).map_err(|_| Error::invalid("index too large"))?;
    (&mut file).take(before.len()).read_to_end(&mut bytes).map_err(err)?;
    let after = file.metadata().map_err(err)?;
    // Unlinking the old index can change ctime without changing its bytes.
    // Only readers accept the detached image; IndexBase still checks ctime and the name.
    let detached = before.nlink() != 0 && after.nlink() == 0 && same_bytes(before, &after);
    Ok(crate::effects::index::order::readable(bytes.len() == len, same(before, &after), detached).then_some(bytes))
}

impl<H: HashKind> Snapshot<H> {
    pub(super) fn projected(&self, index: Image<H>) -> Self {
        Self { index, metadata: self.metadata.clone(), identity: Default::default(), split_request: None }
    }

    pub(crate) fn identity(&self) -> std::rc::Rc<()> {
        self.identity.clone()
    }
    /// Existing non-skipped leaves can be replaced or removed by the normal
    /// splice without exposing an entry hidden below a sparse directory.
    pub(super) fn materialized(&self, path: &[u8]) -> Result<bool> {
        Ok(self.index.cursor().get(path, 0)?.is_some_and(|e| !e.flags.skip_worktree && e.mode != fori_diff::DIRECTORY))
    }
    pub(super) fn sparse_rules(
        &self,
        ctx: &crate::Context<'_>,
        explicit: bool,
    ) -> Result<Option<crate::sparse_checkout::Rules>> {
        if !explicit {
            return Ok(None);
        }
        Ok(self.sparse_rules_with_patterns(ctx)?.map(|(rules, _)| rules))
    }
    pub(super) fn sparse_rules_with_patterns(
        &self,
        ctx: &crate::Context<'_>,
    ) -> Result<Option<(crate::sparse_checkout::Rules, Vec<u8>)>> {
        if self.index.extension(b"sdir").is_none() {
            return Ok(None);
        }
        // Do not introduce incompatible extensions on write.
        if ctx.repo.config.raw("core.fsmonitor").is_some()
            || !ctx.repo.config.boolean("core.sparsecheckoutcone", false)?
        {
            return Err(Error::unsupported("sparse index edit with monitor or non-cone rules"));
        }
        let rules = crate::sparse_checkout::Rules::snapshot(&ctx.repo)?
            .ok_or_else(|| Error::unsupported("sparse index without checkout rules"))?;
        Ok(Some(rules))
    }
    pub(super) fn unchanged(&self, path: &Path) -> bool {
        self.pin(path).is_some()
    }

    pub(crate) fn pin(&self, path: &Path) -> Option<IndexBase> {
        let Some(before) = &self.metadata else {
            return matches!(path.try_exists(), Ok(false)).then_some(IndexBase(None));
        };
        IndexBase::observe(path, before).ok()
    }

    pub(super) fn read(path: &Path) -> Result<Self> {
        Self::read_for_replacement(path, false)
    }

    pub(super) fn read_for_scan(path: &Path) -> Result<Self> {
        Self::load(path, false, |bytes, time| Image::open_for_scan(bytes, time, |id| read_shared(path, id)))
    }

    pub(super) fn read_for_replacement(path: &Path, allow_empty: bool) -> Result<Self> {
        Self::load(path, allow_empty, |bytes, time| {
            if allow_empty {
                // Every stat will be discarded, but keep validation and the
                // original bytes for the under-lock comparison.
                Image::open_for_diff_with(bytes, |id| read_shared(path, id))
            } else {
                Image::open_with(bytes, time, false, |id| read_shared(path, id))
            }
        })
    }

    /// Name lookups need validation, not worktree timestamps or eager directory ranges.
    pub(super) fn read_for_lookup(path: &Path) -> Result<Self> {
        Self::load(path, false, |bytes, _| Image::open_for_diff_with(bytes, |id| read_shared(path, id)))
    }

    fn load(
        path: &Path,
        allow_empty: bool,
        decode: impl FnOnce(Vec<u8>, fori_index::Timestamp) -> Result<Image<H>>,
    ) -> Result<Self> {
        // Coarse racy slots form a superset; refine under the configured stat policy.
        Self::read_with(path, |bytes, before| {
            if allow_empty && bytes.is_empty() {
                return Ok(Image::empty_file());
            }
            let image = decode(bytes, StatData::from(before).mtime)?;
            if let Some(shared) = image.shared_base() {
                shared.verify_checksum()?;
                if shared.checksum().is_null()
                    || image.extension(b"sdir").is_some()
                    || image.extension(b"FSMN").is_some()
                {
                    return Err(Error::unsupported("split index with sparse directories, monitor or missing checksum"));
                }
            }
            Ok(image)
        })
    }

    pub(super) fn read_for_diff(path: &Path) -> Result<Self> {
        Self::read_with(path, |bytes, _| Image::open_for_diff_with(bytes, |id| read_shared(path, id)))
    }

    pub(super) fn read_with(path: &Path, open: impl FnOnce(Vec<u8>, &Metadata) -> Result<Image<H>>) -> Result<Self> {
        let _region = fori_core::trace::region_path("index", "do_read_index", Some(path));
        let err = |e| Error::io("read index", path, e);
        for _ in 0..3 {
            let file = match open_index(path) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    return Ok(Self {
                        index: Image::empty(),
                        metadata: None,
                        identity: Default::default(),
                        split_request: None,
                    });
                }
                Err(e) => return Err(err(e)),
            };
            let before = file.metadata().map_err(err)?;
            let Some(bytes) = read_open_index(path, file, &before)? else { continue };
            let index = open(bytes, &before)?;
            fori_core::trace::number("index", "read/version", index.version());
            fori_core::trace::number("index", "read/cache_nr", index.len());
            if index.extension(b"link").is_some() {
                return Err(Error::unsupported("split index"));
            }
            return Ok(Self { index, metadata: Some(before), identity: Default::default(), split_request: None });
        }
        Err(Error::invalid("index changed while reading"))
    }
}

#[cfg(test)]
#[test]
fn opened_index_survives_atomic_replacement() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("fori-open-index-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let index = dir.join("index");
    let peer = dir.join("peer");
    fs::write(&index, b"old")?;
    fs::write(&peer, b"replacement")?;
    let open = open_index(&index)?;
    let before = open.metadata()?;
    let writer = IndexBase::observe(&index, &before)?;
    fs::rename(&peer, &index)?;
    assert_eq!(read_open_index(&index, open, &before)?.as_deref(), Some(b"old".as_slice()));
    let current = open_index(&index)?;
    let stat = current.metadata()?;
    assert_eq!(read_open_index(&index, current, &stat)?.as_deref(), Some(b"replacement".as_slice()));
    assert!(writer.check(&index).is_err());
    assert!(IndexBase::observe(&index, &before).is_err());
    fs::remove_dir_all(dir)?;
    Ok(())
}

pub(super) struct Store<'a, H: HashKind>(pub &'a ObjectStore<H>);

// Read replacement contents without changing logical IDs in cache trees or commits.
pub(super) struct Materialize<'a, H: HashKind>(Store<'a, H>, fori_history::Overrides<H>);

impl<'a, H: HashKind> Store<'a, H> {
    // A replacement can synthesize ancestors that were never written to the ODB.
    pub(super) fn repair(&self, cache: &mut fori_index::CacheTree<'_, H>) -> Result<()> {
        for child in &mut cache.children {
            self.repair(child)?;
            if child.valid.is_none() {
                cache.valid = None;
            }
        }
        if let Some((_, id)) = cache.valid
            && !self.0.stored(&id)?
        {
            cache.valid = None;
        }
        Ok(())
    }

    pub(super) fn materialize(&self, ctx: &crate::Context<'_>) -> Result<Materialize<'a, H>> {
        Ok(Materialize(Store(self.0), crate::ranges::replacements(ctx)?))
    }
}

impl<H: HashKind> Materialize<'_, H> {
    pub(super) fn resolve(&self, id: Id<H>) -> Result<Id<H>> {
        self.1.resolve(id)
    }

    pub(super) fn can_skip_subtrees(&self) -> bool {
        self.1.allows_graph()
    }
}

impl<H: HashKind> ReadTrees<H> for Materialize<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        self.0.read_tree(self.1.resolve(id)?, out)
    }
}

impl<H: HashKind> ReadTrees<H> for Store<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if self.0.read(&id, out)? != ObjectKind::Tree {
            return Err(Error::corrupt("expected tree"));
        }
        Ok(())
    }
}

impl<H: HashKind> PublishTrees<H> for Store<'_, H> {
    fn verify(&self, ids: &[Id<H>]) -> Result<()> {
        let mut present = Vec::new();
        self.0.probe(ids, &mut present)?;
        for (id, found) in ids.iter().zip(present) {
            if !found {
                self.0.require_stored(id)?;
            }
        }
        Ok(())
    }

    fn store(&self, data: &[u8]) -> Result<Id<H>> {
        self.0.write(ObjectKind::Tree, data)
    }
}

/// Tree construction for plans that must not publish objects on refusal.
pub(super) struct PrivateTrees<'a, H: HashKind> {
    pub(super) store: Store<'a, H>,
    pub(super) trees: std::cell::RefCell<std::collections::BTreeMap<Id<H>, Vec<u8>>>,
    pub(super) blobs: Option<&'a std::collections::BTreeMap<Id<H>, Vec<u8>>>,
}

impl<H: HashKind> ReadTrees<H> for PrivateTrees<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        self.store.read_tree(id, out)
    }
}

impl<H: HashKind> PublishTrees<H> for PrivateTrees<'_, H> {
    fn verify(&self, ids: &[Id<H>]) -> Result<()> {
        match self.blobs {
            None => self.store.verify(ids),
            Some(blobs) => {
                self.store.verify(&ids.iter().copied().filter(|id| !blobs.contains_key(id)).collect::<Vec<_>>())
            }
        }
    }
    fn store(&self, data: &[u8]) -> Result<Id<H>> {
        let id = fori_core::hash_object::<H>(ObjectKind::Tree, data)?;
        self.trees.borrow_mut().entry(id).or_insert_with(|| data.to_vec());
        Ok(id)
    }
}

// The builder reads only existing objects. Name the new trees in memory,
// then stage their bodies together before a hook can see the candidate.
struct TreeBatch<'a, H: HashKind> {
    existing: Store<'a, H>,
    drafts: std::cell::RefCell<fori_odb::TreeDrafts<H>>,
    presence: std::cell::RefCell<(fori_odb::TreePresence<'a, H>, Vec<bool>)>,
}
impl<H: HashKind> ReadTrees<H> for TreeBatch<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        self.existing.read_tree(id, out)
    }
}
impl<H: HashKind> PublishTrees<H> for TreeBatch<'_, H> {
    fn verify(&self, ids: &[Id<H>]) -> Result<()> {
        let (presence, found) = &mut *self.presence.borrow_mut();
        presence.probe(ids, found)?;
        for (id, present) in ids.iter().zip(found.iter()) {
            if !present {
                self.existing.0.require_stored(id)?;
            }
        }
        Ok(())
    }
    fn store(&self, data: &[u8]) -> Result<Id<H>> {
        self.drafts.borrow_mut().push(data)
    }
}
impl<'a, H: HashKind> TreeBatch<'a, H> {
    fn new(objects: &'a ObjectStore<H>) -> Self {
        Self {
            existing: Store(objects),
            drafts: Default::default(),
            presence: std::cell::RefCell::new((objects.tree_presence(), Vec::new())),
        }
    }

    fn stage(self) -> Result<fori_odb::Transaction<'a, H>> {
        let _phase = fori_core::trace::region("odb", "stage-loose");
        let mut pending = self.existing.0.transaction();
        pending.write_trees(self.drafts.into_inner(), self.presence.into_inner().0)?;
        Ok(pending)
    }
}
pub(super) fn build_trees<H: HashKind>(
    objects: &ObjectStore<H>,
    plan: &fori_index::Splice<'_, H>,
) -> Result<(Id<H>, Vec<u8>)> {
    build_trees_with(objects, plan, |_, _| {})
}

pub(super) fn build_trees_with<H: HashKind>(
    objects: &ObjectStore<H>,
    plan: &fori_index::Splice<'_, H>,
    mut remember: impl FnMut(Id<H>, &[u8]),
) -> Result<(Id<H>, Vec<u8>)> {
    let pending = prepare_trees(objects, plan)?;
    for (id, bytes) in pending.objects.tree_drafts() {
        remember(id, bytes);
    }
    pending.objects.commit()?;
    Ok((pending.root, pending.payload))
}

pub(crate) struct PendingTrees<'a, H: HashKind> {
    pub(crate) root: Id<H>,
    pub(crate) payload: Vec<u8>,
    pub(crate) objects: fori_odb::Transaction<'a, H>,
}

/// Keep new subtrees private while the caller checks index encoding and
/// worktree eligibility. Dropping the batch leaves no published objects.
pub(crate) fn prepare_trees<'a, H: HashKind>(
    objects: &'a ObjectStore<H>,
    plan: &fori_index::Splice<'_, H>,
) -> Result<PendingTrees<'a, H>> {
    let batch = TreeBatch::new(objects);
    let phase = fori_core::trace::region("index", "build-trees");
    let (root, payload) = fori_diff::trees_for_splice(&batch, plan)?;
    drop(phase);
    Ok(PendingTrees { root, payload, objects: batch.stage()? })
}
pub(super) fn index_tree<H: HashKind>(objects: &ObjectStore<H>, index: &fori_index::Index<H>) -> Result<Id<H>> {
    let batch = TreeBatch::new(objects);
    let phase = fori_core::trace::region("index", "build-trees");
    let id = fori_diff::trees_from_index(&batch, index)?;
    drop(phase);
    batch.stage()?.commit()?;
    Ok(id)
}

pub(super) fn changes<H: HashKind>(
    store: &ObjectStore<H>,
    parent: Option<Id<H>>,
    index: &Image<H>,
    detect_renames: bool,
    mut emit: impl FnMut(Change<'_, H>) -> Result<()>,
) -> Result<()> {
    let trees = crate::show::Trees::new(store);
    let old = if let Some(id) = parent {
        let mut buf = Vec::new();
        Some(revision::tree_id(trees.read(&id, &mut buf)?, id, &buf)?)
    } else {
        None
    };
    let mut added = false;
    let mut deleted = false;
    staged(&trees, old, index, Intent::Hide, |change| {
        added |= !change.unmerged && change.before.is_none();
        deleted |= !change.unmerged && change.after.is_none();
        if detect_renames && added && deleted {
            return Err(Error::unsupported("staged rename detection"));
        }
        emit(change)
    })
}

pub(super) fn letter<H: HashKind>(change: Change<'_, H>) -> u8 {
    if change.unmerged {
        return b'U';
    }
    match (change.before, change.after) {
        (None, None) => b'U',
        (None, _) => b'A',
        (_, None) => b'D',
        (Some(a), Some(b)) if (a.mode ^ b.mode) & 0o170000 != 0 => b'T',
        _ => b'M',
    }
}
