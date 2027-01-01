//! A sibling can still refuse after an earlier fetch has finished. Keep all
//! downloads private until the entire group's checkouts have been inspected.
use super::{Context, Destination, Error, HashKind, Id, Move, PreparedUpdate, Result, prepare_update, switch};
use crate::{prune_packed::Stamp, revision, submodule::children};
use fori_core::RepoPath;
use fori_repo::Repository;
use fori_work::{FileStat, checkout::Worktree};
use std::{ffi::OsString, io, path::Path};

// Force applies to the inspected index, not a peer's new staging while
// a fetch or an earlier sibling's checkout was running.
pub(super) struct Checkout<H: HashKind> {
    name: Vec<u8>,
    tracking: Option<(Vec<u8>, fori_refs::Resolved<H>)>,
    discard: Vec<(Vec<u8>, Option<Stamp>)>,
    flat: Vec<(Vec<u8>, Option<FileStat>)>,
    index: Option<Stamp>,
    alternates: Option<Stamp>,
    pub(super) location: children::Location,
}

const DISCARD_LIMIT: usize = 65_536;

// Populated children can already have a symlink to an alternates file.
// Watch the file the object reader follows without imposing clone policy here.
fn alternates(objects: &Path) -> Result<Option<Stamp>> {
    let path = objects.join("info/alternates");
    match path.metadata() {
        Ok(meta) => Ok(Some(Stamp::from_metadata(&meta))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("inspect", path, e)),
    }
}

impl<H: HashKind> Checkout<H> {
    pub(super) fn capture(repo: &Repository, name: Vec<u8>) -> Result<Self> {
        let layout = &repo.layout;
        Ok(Self {
            name,
            tracking: None,
            discard: Vec::new(),
            flat: Vec::new(),
            index: Stamp::get(&layout.index_file)?,
            alternates: alternates(&layout.objects_dir)?,
            location: children::Location::capture(repo)?,
        })
    }

    // Even without force, checkout can displace ignored files, symlinks and
    // directories. Use the checkout engine's no-follow view of those paths.
    fn watch_flat(&mut self, work: &Worktree, path: &[u8], mode: u32, fetched: bool) -> Result<()> {
        let name = RepoPath::new(path)?;
        let (name, stat) = match work.stat(name) {
            Ok(stat) => (name, stat),
            Err(e) => {
                let blocker = work.blocker(name)?.ok_or(e)?;
                (blocker, work.stat(blocker)?)
            }
        };
        let directory = stat.is_some_and(|s| s.mode & 0o170000 == 0o040000);
        // A gitlink keeps a directory, but checkout can remove a file at its path.
        if fetched && stat.is_some() && !(directory && mode == 0o160000) {
            return Err(Error::unsupported("untracked file at fetched submodule destination"));
        }
        if self.flat.len() >= DISCARD_LIMIT {
            return Err(Error::unsupported("large submodule checkout"));
        }
        self.flat.push((name.as_bytes().to_vec(), stat));
        if directory
            && mode != 0o160000
            && !work.inspect_entries(name, |child, stat| {
                if self.flat.len() >= DISCARD_LIMIT || RepoPath::new(child).is_err() {
                    return false;
                }
                self.flat.push((child.to_owned(), Some(stat)));
                true
            })?
        {
            return Err(Error::unsupported("unsafe or large submodule obstruction"));
        }
        Ok(())
    }

    fn watch(&mut self, root: &Path, path: &[u8], require_absent: bool) -> Result<()> {
        if self.discard.len() >= DISCARD_LIMIT {
            return Err(Error::unsupported("large recursive forced checkout"));
        }
        let (file, _) = super::mapping::status_path(root, path)?;
        let stamp = Stamp::get(&file)?;
        if require_absent && stamp.is_some() {
            return Err(Error::unsupported("untracked file at fetched submodule destination"));
        }
        self.discard.push((path.to_owned(), stamp));
        Ok(())
    }

    // Capture indexed files before any sibling starts a private fetch.
    fn inspect_index(&mut self, repo: &Repository, recursive: bool) -> Result<crate::stage::Snapshot<H>> {
        let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing submodule worktree"))?;
        let image = crate::stage::Snapshot::<H>::read(&repo.layout.index_file)?;
        let flat = (!recursive).then(|| Worktree::open(root, &repo.config)).transpose()?;
        for slot in image.index.slots() {
            let entry = image.index.entry(slot)?;
            if let Some(work) = &flat {
                self.watch_flat(work, entry.path, entry.mode, false)?;
                continue;
            }
            if entry.stage != 0 || entry.flags != fori_index::Flags::default() {
                return Err(Error::unsupported("special recursive forced index entry"));
            }
            match entry.mode {
                0o160000 => (),
                0o100644 | 0o100755 => {
                    self.watch(root, entry.path, false)?;
                    if entry.path == b".gitmodules" {
                        // A rewritten manifest would invalidate the descendant plan.
                        let (bytes, mode) = super::mapping::contents(root)?
                            .ok_or_else(|| Error::unsupported("missing recursive forced manifest"))?;
                        if fori_core::hash_object::<H>(super::ObjectKind::Blob, &bytes)? != entry.id
                            || (std::os::unix::fs::PermissionsExt::mode(&mode) & 0o100 != 0) != (entry.mode == 0o100755)
                        {
                            return Err(Error::unsupported("modified recursive forced manifest"));
                        }
                    }
                }
                _ => return Err(Error::unsupported("special recursive forced path")),
            }
        }
        Ok(image)
    }

    pub(super) fn inspect_local(&mut self, ctx: &Context<'_>, target: Id<H>, opts: &super::Options) -> Result<()> {
        let image = if opts.force {
            self.inspect_index(&ctx.repo, opts.recursive)?
        } else {
            crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?
        };
        self.inspect_target(ctx, &ctx.objects::<H>()?, target, &image.index, false, opts)
    }

    fn inspect_target(
        &mut self,
        ctx: &Context<'_>,
        objects: &fori_odb::ObjectStore<H>,
        target: Id<H>,
        index: &fori_index::Image<H>,
        fetched: bool,
        opts: &super::Options,
    ) -> Result<()> {
        let root = ctx.root()?;
        let flat = (!(opts.force && opts.recursive)).then(|| Worktree::open(root, &ctx.repo.config)).transpose()?;
        let tree = revision::tree(objects, target, &mut Vec::new())?;
        fori_diff::staged(&crate::stage::Store(objects), Some(tree), index, fori_diff::Intent::Show, |change| {
            let link = |item: fori_diff::Item<H>| item.mode == 0o160000;
            if let Some(work) = &flat {
                if !change.unmerged
                    && let Some(item) = change.before
                    && (change.after.is_none() || change.after.is_some_and(link) && !link(item))
                {
                    self.watch_flat(work, change.path, item.mode, fetched && opts.force)?;
                }
                return Ok(());
            }
            if change.before.is_some_and(link) != change.after.is_some_and(link) {
                return Err(Error::unsupported("changing recursive forced gitlink layout"));
            }
            if let Some(item) = change.before
                && !link(item)
            {
                if !matches!(item.mode, 0o100644 | 0o100755) {
                    return Err(Error::unsupported("special recursive forced target"));
                }
                if change.after.is_none() {
                    // A new path discovered after transport cannot authorize discarding an existing file.
                    self.watch(root, change.path, fetched)?;
                }
            }
            Ok(())
        })?;
        if fetched && !opts.force {
            // The incoming names were unknown before transport. Only tracked
            // obstructions have an earlier preimage for switch to check.
            let mut cursor = index.cursor();
            for (path, stat) in &self.flat {
                let Some(stat) = stat else { continue };
                let tracked = if stat.mode & 0o170000 == 0o040000 {
                    !cursor.directory(path)?.is_empty()
                } else {
                    cursor.get(path, 0)?.is_some_and(|entry| entry.mode != 0o160000)
                };
                if !tracked {
                    return Err(Error::unsupported("untracked file at fetched submodule destination"));
                }
            }
        }
        Ok(())
    }

    // Keep both the selected tracking ref and its terminal name: remote HEAD
    // can be redirected to a different branch at the same commit.
    pub(super) fn cached_target(
        &mut self,
        repo: &Repository,
        remote: &[u8],
        branch: &[u8],
        path: &[u8],
    ) -> Result<Id<H>> {
        let full = [b"refs/remotes/".as_slice(), remote, b"/", branch].concat();
        let resolved = revision::refs::<H>(&repo.layout)?.resolve(fori_refs::RefName::new(&full)?)?;
        let id = resolved.id.ok_or_else(|| {
            Error::invalid(format!(
                "Unable to find {} revision in submodule path '{}'",
                String::from_utf8_lossy(&full),
                String::from_utf8_lossy(path)
            ))
        })?;
        self.tracking = Some((full, resolved));
        Ok(id)
    }

    // The parent just detached. Accept the new index only if its scheduled
    // gitlinks survived checkout hooks; retain every other preflight identity.
    pub(super) fn detached(mut self, child: &Context<'_>, target: Id<H>, pins: &[(Vec<u8>, Id<H>)]) -> Result<Self> {
        let path = &child.repo.layout.index_file;
        self.discard = Vec::new();
        self.flat = Vec::new();
        self.name = b"HEAD".to_vec();
        self.index = Stamp::get(path)?;
        self.check(&child.repo, &child.overrides, Some(target))?;
        if pins.is_empty() {
            return Ok(self);
        }
        let image = crate::stage::Snapshot::<H>::read(path)?;
        let mut cursor = image.index.cursor();
        for (path, target) in pins {
            if !cursor.get(path, 0)?.is_some_and(|entry| entry.mode == 0o160000 && entry.id == *target) {
                return Err(Error::invalid("recursive submodule pin changed during checkout"));
            }
        }
        Ok(self)
    }

    pub(super) fn check_identity(&self, repo: &Repository, head: Option<Id<H>>) -> Result<()> {
        self.location.check(repo)?;
        self.check_head(repo, head)
    }

    fn check_head(&self, repo: &Repository, head: Option<Id<H>>) -> Result<()> {
        let layout = &repo.layout;
        if alternates(&layout.objects_dir)? != self.alternates {
            return Err(Error::invalid("submodule alternates changed during update"));
        }
        let resolved = revision::head::<H>(layout)?;
        if resolved.id != head || resolved.name != self.name || Stamp::get(&layout.index_file)? != self.index {
            return Err(Error::invalid("submodule HEAD or index changed during update"));
        }
        Ok(())
    }

    pub(super) fn check(&self, repo: &Repository, overrides: &[OsString], head: Option<Id<H>>) -> Result<()> {
        let layout = &repo.layout;
        self.location.check(repo)?;
        let root = layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing submodule worktree"))?;
        let current = Repository::discover_child(root, overrides)?;
        if current.layout.git_dir != layout.git_dir
            || current.layout.common_dir != layout.common_dir
            || current.layout.worktree != layout.worktree
            || current.layout.index_file != layout.index_file
            || current.layout.objects_dir != layout.objects_dir
            || current.layout.ref_storage != layout.ref_storage
            || current.layout.ref_payload != layout.ref_payload
            || !super::same_config(&current.config, &repo.config)
        {
            return Err(Error::invalid("submodule configuration changed during update"));
        }
        if !self.flat.is_empty() {
            let work = Worktree::open(root, &current.config)?;
            for (path, expected) in &self.flat {
                if work.stat(RepoPath::new(path)?)? != *expected {
                    return Err(Error::invalid("submodule file changed before checkout"));
                }
            }
        }
        for (path, expected) in &self.discard {
            let (file, _) = super::mapping::status_path(root, path)?;
            if Stamp::get(&file)? != *expected {
                return Err(Error::invalid("submodule file changed before forced checkout"));
            }
        }
        if let Some((name, expected)) = &self.tracking
            && revision::refs::<H>(&current.layout)?.resolve(fori_refs::RefName::new(name)?)? != *expected
        {
            return Err(Error::invalid("submodule tracking branch changed during update"));
        }
        self.check_head(repo, head)
    }
}

pub(super) enum Prepared<H: HashKind> {
    Local(Id<H>),
    Blocked,
    Fetch(Box<PreparedUpdate<H>>),
}

impl<H: HashKind> Move<H> {
    fn prepare(self, ctx: &Context<'_>, opts: &super::Options, group: bool) -> Result<Move<H, Prepared<H>>> {
        let force = opts.force;
        let Self { repo, dir, head, mut checkout, target, display } = self;
        let mut sink = io::sink();
        let mut child = children::context(repo, dir.clone(), &ctx.overrides, &mut sink);
        child.optional_locks = ctx.optional_locks;
        let (id, fetch) = match target {
            Destination::Blocked => {
                return Ok(Move { repo: child.repo, dir, head, checkout, target: Prepared::Blocked, display });
            }
            Destination::Local(id) => (id, None),
            Destination::Fetch(request) => {
                let (Some(before), false) = (head, child.repo.config.boolean("submodule.recurse", false)?) else {
                    return Err(Error::unsupported("recursive or unborn submodule fetch"));
                };
                checkout.check(&child.repo, &child.overrides, head)?;
                if opts.recursive {
                    super::recursive::check_fetch_source(&child, before)?;
                }
                let pending = prepare_update(&child, request)?;
                (pending.target(), Some(pending))
            }
        };
        let mut target = Prepared::Local(id);
        if (group || fetch.is_some()) && (force || head != Some(id)) {
            let before = head.ok_or_else(|| Error::unsupported("submodule update on unborn branch"))?;
            if let Some(pending) = &fetch {
                child.repo.layout.alternates.push(pending.objects().to_owned());
            }
            let objects = child.objects::<H>()?;
            if fetch.is_some() {
                if opts.recursive && super::recursive::has_links(&objects, id, &mut Vec::new())? {
                    return Err(Error::unsupported("recursive fetch would introduce nested gitlinks"));
                }
                let image = crate::stage::Snapshot::<H>::read(&child.repo.layout.index_file)?;
                checkout.inspect_target(&child, &objects, id, &image.index, true, opts)?;
                let clear = switch::probe_submodule_update(&child, &objects, before, id, force)?;
                child.repo.layout.alternates.pop();
                // Git reports this checkout and exits 1 after fetching; nothing is published here.
                if !clear {
                    super::checkout_failure(id, &display)?;
                    return Ok(Move { repo: child.repo, dir, head, checkout, target: Prepared::Blocked, display });
                }
            } else if !switch::probe_submodule_update(&child, &objects, before, id, force)? {
                super::checkout_failure(id, &display)?;
                target = Prepared::Blocked;
            }
        }
        if let Some(pending) = fetch {
            target = Prepared::Fetch(Box::new(pending));
        }
        Ok(Move { repo: child.repo, dir, head, checkout, target, display })
    }
}

type PreparedGroup<H> = Vec<Move<H, Prepared<H>>>;

pub(super) fn prepare<H: HashKind>(
    ctx: &Context<'_>,
    mut changes: Vec<Move<H>>,
    descendants: &mut super::recursive::Groups<H>,
    opts: &super::Options,
) -> Result<Vec<PreparedGroup<H>>> {
    let count = changes.len() + descendants.values().map(|group| group.populated.len()).sum::<usize>();
    if count > 32 {
        return Err(Error::unsupported("large submodule update group"));
    }
    // Only a descendant may nest under its own planned ancestors. Check
    // across groups before preparing any fetch, including custom gitdirs.
    let mut seen: Vec<&Move<H>> = Vec::with_capacity(count);
    for (i, change) in changes.iter().enumerate() {
        let first = seen.len();
        let tree = descendants.get(&i);
        let leaves = tree.into_iter().flat_map(|group| &group.populated);
        for (position, item) in std::iter::once(change).chain(leaves).enumerate() {
            let admin = &item.repo.layout.git_dir;
            for (j, prior) in seen.iter().enumerate() {
                let ancestor =
                    j >= first && tree.and_then(|t| t.branches.get(&(j - first))).is_some_and(|b| position < b.end);
                let path = &prior.repo.layout.git_dir;
                if path.starts_with(admin)
                    || prior.dir.starts_with(&item.dir)
                    || !ancestor && (admin.starts_with(path) || item.dir.starts_with(&prior.dir))
                {
                    return Err(Error::invalid("overlapping submodule destinations"));
                }
            }
            seen.push(item);
        }
    }
    // A lone local switch already checks its preimages. Pin every waiting
    // sibling before the first transport, probe or checkout can run hooks.
    if !opts.recursive && count > 1 {
        let mut sink = io::sink();
        for mut item in std::mem::take(&mut changes) {
            if let Destination::Local(id) = item.target {
                let child = children::context(item.repo, item.dir.clone(), &ctx.overrides, &mut sink);
                item.checkout.inspect_local(&child, id, opts)?;
                item.repo = child.repo;
            }
            changes.push(item);
        }
    }
    let mut fetching = false;
    for item in changes.iter_mut().chain(descendants.values_mut().flat_map(|tree| &mut tree.populated)) {
        if matches!(item.target, Destination::Fetch(_)) {
            if opts.force {
                item.checkout.inspect_index(&item.repo, opts.recursive)?;
            }
            fetching = true;
        }
    }
    let mut ready = Vec::with_capacity(changes.len());
    for (i, change) in changes.into_iter().enumerate() {
        // recursive::plan already probed each recursive parent and its leaves.
        let tree = descendants.get_mut(&i);
        let mut group = vec![change.prepare(ctx, opts, count > 1 && tree.is_none())?];
        if let Some(tree) = tree {
            for leaf in tree.populated.drain(..) {
                group.push(leaf.prepare(ctx, opts, false)?);
            }
        }
        ready.push(group);
    }
    // A transport may have run while another checkout was waiting. Check the
    // entire batch before publishing even the first parent or sibling.
    if fetching {
        for item in ready.iter().flatten() {
            item.checkout.check(&item.repo, &ctx.overrides, item.head)?;
        }
    }
    Ok(ready)
}
