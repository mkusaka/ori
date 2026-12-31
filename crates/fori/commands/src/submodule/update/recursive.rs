//! Inspect incoming gitlinks before a parent checkout. New registrations
//! require --init and a fully preflighted set of fresh destinations.
use super::{Context, Error, Fresh, HashKind, Id, Request, Result, Selection, foreach, mapping, revision, switch};
use crate::{
    prune_packed::Stamp,
    stage,
    submodule::{children, remote, url},
};
use fori_repo::Repository;
use std::ffi::OsString;

// A leaf's pin belongs to its immediate parent, not the outer repository.
pub(super) struct Ancestor<H: HashKind> {
    pub(super) repo: Repository,
    pub(super) checkout: super::batch::Checkout<H>,
    pub(super) head: Id<H>,
    pub(super) manifest: Option<Stamp>,
}

impl<H: HashKind> Ancestor<H> {
    pub(super) fn check(&self, overrides: &[OsString]) -> Result<()> {
        self.checkout.check(&self.repo, overrides, Some(self.head))?;
        check_manifest(&self.repo, self.manifest)
    }
}

pub(super) fn check_manifest(repo: &Repository, expected: Option<Stamp>) -> Result<()> {
    let root = repo.layout.worktree.as_ref().ok_or_else(|| Error::invalid("missing submodule worktree"))?;
    if Stamp::get(&root.join(".gitmodules"))? != expected {
        return Err(Error::invalid("recursive submodule mapping changed"));
    }
    Ok(())
}

// Descendants are keyed by the scheduled move, never by a display prefix.
pub(super) type Groups<H> = std::collections::BTreeMap<usize, Descendants<H>>;

pub(super) struct Scope<H: HashKind> {
    pub(super) range: std::ops::Range<usize>,
    pub(super) display: Vec<u8>,
    pub(super) ancestor: Ancestor<H>,
}

#[derive(Default)]
pub(super) struct Descendants<H: HashKind> {
    pub(super) incoming: std::collections::BTreeMap<usize, Incoming<H>>,
    pub(super) populated: Vec<super::Move<H>>,
    pub(super) branches: std::collections::BTreeMap<usize, Branch<H>>,
}

pub(super) struct Incoming<H: HashKind> {
    pub(super) clones: Vec<Fresh<H>>,
    config: super::Parent,
    manifest: Option<Stamp>,
    register: bool,
}

impl<H: HashKind> Incoming<H> {
    pub(super) fn before_checkout(&self, repo: &Repository, multiple: bool) -> Result<()> {
        check_manifest(repo, self.manifest)?;
        self.check(repo, multiple)
    }

    fn check(&self, repo: &Repository, multiple: bool) -> Result<()> {
        self.config.check(repo)?;
        if multiple && self.register {
            super::check_config_lock(repo)?;
        }
        for child in &self.clones {
            child.check_destination(repo)?;
        }
        Ok(())
    }

    // Checkout intentionally replaces the parent index, HEAD and possibly its manifest.
    pub(super) fn after_checkout(self, repo: &Repository, multiple: bool) -> Result<Vec<Fresh<H>>> {
        self.check(repo, multiple)?;
        Ok(self.clones)
    }
}

// A depth-first range covers only this checkout and its dependent moves.
pub(super) struct Branch<H: HashKind> {
    pub(super) end: usize,
    pub(super) pins: Vec<(Vec<u8>, Id<H>)>,
    pub(super) manifest: Option<Stamp>,
}

pub(super) fn has_links<H: HashKind>(store: &fori_odb::ObjectStore<H>, id: Id<H>, buf: &mut Vec<u8>) -> Result<bool> {
    let kind = store.read(&id, buf)?;
    if kind != super::ObjectKind::Commit {
        return Err(Error::invalid("submodule target is not a commit"));
    }
    let tree = revision::tree_id(kind, id, buf)?;
    let mut nested = false;
    fori_diff::staged(
        &stage::Store(store),
        Some(tree),
        &fori_index::Image::empty(),
        fori_diff::Intent::Show,
        |change| {
            nested |= change.before.is_some_and(|i| i.mode == 0o160000);
            Ok(())
        },
    )?;
    Ok(nested)
}

// A fetched checkout has no descendant plan. Check both the current index
// (including staged-only links) and HEAD before opening the transport.
pub(super) fn check_fetch_source<H: HashKind>(ctx: &Context<'_>, head: Id<H>) -> Result<()> {
    let image = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    for slot in image.index.slots() {
        let entry = image.index.entry(slot)?;
        if entry.stage != 0 || matches!(entry.mode, 0o160000 | 0o040000) {
            return Err(Error::unsupported("recursive fetch with nested or unresolved index"));
        }
    }
    if has_links(&ctx.objects::<H>()?, head, &mut Vec::new())? {
        return Err(Error::unsupported("recursive fetch with existing nested gitlinks"));
    }
    Ok(())
}

pub(super) fn plan<H: HashKind>(
    ctx: &Context<'_>,
    from: Id<H>,
    to: Id<H>,
    options: &super::Options,
    top: &std::path::Path,
    depth: u8,
    start: usize,
) -> Result<Option<Descendants<H>>> {
    if depth >= 32 || start >= 32 {
        return Err(Error::unsupported("large recursive submodule update"));
    }
    if ctx.repo.config.boolean("submodule.recurse", false)? || children::partial(&ctx.repo) {
        return Err(Error::unsupported("recursive child checkout policy"));
    }
    let init = options.init;
    let objects = ctx.objects::<H>()?;
    let mut buf = Vec::new();
    let old = revision::tree(&objects, from, &mut buf)?;
    let new = revision::tree(&objects, to, &mut buf)?;
    // A local obstruction skips this entire subtree, not independent siblings.
    if (options.force || from != to) && !switch::probe_submodule_update(ctx, &objects, from, to, options.force)? {
        return Ok(None);
    }
    let store = stage::Store(&objects);
    let mut changed = false;
    fori_diff::tree_to_tree(&store, Some(old), Some(new), |change| {
        let link = |item: fori_diff::Item<H>| item.mode == 0o160000;
        if change.path == b".gitmodules" || change.before.is_some_and(link) != change.after.is_some_and(link) {
            if options.force || !init || change.before.is_some_and(link) || change.after.is_none() {
                return Err(Error::unsupported("recursive update removing or replacing nested layout"));
            }
            changed = true;
        }
        Ok(())
    })?;
    let manifest = Stamp::get(&ctx.root()?.join(".gitmodules"))?;
    if from == to && !options.force {
        // Git uses this intermediate's index. Only use its tree when the
        // gitlinks and both copies of the manifest agree with that tree.
        Fresh::<H>::check_checkout(ctx, to)?;
    }
    let cfg = children::tree_manifest(&objects, new)?;
    let modules = mapping::by_path(&cfg)?;
    let selection = Selection::new(ctx, &[])?;
    let mut links = Vec::new();
    fori_diff::staged(&store, Some(new), &fori_index::Image::empty(), fori_diff::Intent::Show, |change| {
        if let Some(item) = change.before.filter(|i| i.mode == 0o160000) {
            links.push((change.path.to_vec(), item.id));
        }
        Ok(())
    })?;
    if options.force && !links.is_empty() {
        Fresh::<H>::check_checkout(ctx, from)?;
    }
    if options.remote && !links.is_empty() && from != to {
        let actual = mapping::read(ctx.root()?)?.ok_or_else(|| Error::unsupported("missing nested manifest"))?;
        if changed || !super::same_config(&actual, &cfg) {
            return Err(Error::unsupported("changing nested remote configuration"));
        }
    }
    let mut requests = Vec::new();
    let gitdirs = mapping::Gitdirs::new(&ctx.repo)?;
    let mut register = false;
    let mut populated = Vec::new();
    let mut incoming = std::collections::BTreeMap::new();
    let mut branches = std::collections::BTreeMap::new();
    let mut pins = Vec::new();
    // The incoming tree is not authoritative for existing gitfiles.
    let mut current = children::WorktreeNames::default();
    for (path, pin) in &links {
        let module = modules.get(path.as_slice()).ok_or_else(|| Error::unsupported("unmapped nested gitlink"))?;
        let name = std::str::from_utf8(module.name).map_err(|_| Error::unsupported("non-UTF-8 submodule name"))?;
        let key = format!("submodule.{name}");
        let known = ctx.repo.config.get(&format!("{key}.url"));
        let registering = init
            && known.is_none()
            && selection.active_paths.is_none()
            && ctx.repo.config.raw(&format!("{key}.active")).is_none();
        if (!registering && !selection.active(ctx, module.name, path)?)
            || module.update.is_some()
            || ctx.repo.config.raw(&format!("{key}.update")).is_some()
        {
            return Err(Error::unsupported("recursive checkout of configured grandchild"));
        }
        let Some(dir) = foreach::populated(&ctx.repo, ctx.root()?, path, module.name)? else {
            if options.remote || options.force {
                return Err(Error::unsupported("nested remote or forced initial checkout"));
            }
            let source = match known {
                Some(source) => std::borrow::Cow::Borrowed(source),
                // Registration runs after checkout has detached the moving parent.
                None if registering => url::resolve_relative(
                    ctx,
                    module.url.ok_or_else(|| Error::invalid("missing nested URL"))?,
                    false,
                    (from != to).then_some(b"HEAD"),
                )?,
                None => return Err(Error::unsupported("nested submodule registration")),
            };
            if registering && ctx.repo.layout.submodule_paths {
                return Err(Error::unsupported("nested submodule registration with configured gitdirs"));
            }
            register |= registering;
            requests.push((path, module.name, gitdirs.existing(module.name)?, source, *pin));
            continue;
        };
        if changed || registering {
            return Err(Error::unsupported("changing populated nested layout"));
        }
        let repo = fori_repo::Repository::discover_child(&dir, &ctx.overrides)?;
        current.check_refresh(&ctx.repo, &repo, path)?;
        if repo.layout.format != H::FORMAT
            || children::partial(&repo)
            || repo.config.boolean("submodule.recurse", false)?
        {
            return Err(Error::unsupported("recursive submodule leaf policy"));
        }
        let mut sink = std::io::sink();
        let leaf = children::context(repo, dir.clone(), &ctx.overrides, &mut sink);
        let resolved = revision::head::<H>(&leaf.repo.layout)?;
        let head = resolved.id.ok_or_else(|| Error::unsupported("unborn submodule leaf"))?;
        let mut checkout = super::batch::Checkout::capture(&leaf.repo, resolved.name)?;
        // The parent index keeps its gitlink even when --remote selects another commit.
        let target = if options.remote {
            let detaching = options.force || from != to;
            let branch = remote::branch(ctx, &cfg, name, detaching)?;
            if detaching
                && module.url.is_some_and(|u| u.starts_with(b"../") || u.starts_with(b"./"))
                && url::default_remote(&ctx.repo)? != url::remote_for_branch(&ctx.repo, b"HEAD")?
            {
                return Err(Error::unsupported("relative submodule URL with changing default remote"));
            }
            let remote = remote::name(ctx, &leaf.repo, module.url)?;
            checkout.cached_target(&leaf.repo, remote, &branch, path)?
        } else {
            *pin
        };
        let store = leaf.objects::<H>()?;
        let missing = !store.contains(&target)?;
        if missing && (options.no_fetch || options.remote) {
            return Err(Error::unsupported("recursive submodule leaf requires fetch"));
        }
        let nested = !missing && has_links(&store, target, &mut buf)?;
        if !options.force && !missing && head == target && !nested {
            continue;
        }
        let position = start + 1 + populated.len();
        if position >= 32 {
            return Err(Error::unsupported("large submodule update group"));
        }
        if !missing && (options.force || head != target) {
            checkout.inspect_local(&leaf, target, options)?;
        }
        let display = super::display_path(&options.super_prefix, top, &dir);
        let mut children = Vec::new();
        let destination = if missing {
            // Probe only once the private fetch has supplied the target tree.
            super::Destination::Fetch(super::UpdateTarget::Pinned(target))
        } else if nested {
            drop(store);
            if let Some(tree) = plan(&leaf, head, target, options, top, depth + 1, position)? {
                if !options.force && head == target && tree.populated.is_empty() && tree.incoming.is_empty() {
                    continue;
                }
                if tree.populated.iter().any(|m| matches!(m.target, super::Destination::Blocked)) {
                    super::recurse_failure(&display)?;
                }
                incoming.extend(tree.incoming);
                branches.extend(tree.branches);
                children = tree.populated;
                super::Destination::Local(target)
            } else {
                super::Destination::Blocked
            }
        } else if switch::probe_submodule_update(&leaf, &store, head, target, options.force)? {
            super::Destination::Local(target)
        } else {
            super::Destination::Blocked
        };
        if matches!(destination, super::Destination::Blocked) {
            super::checkout_failure(target, &display)?;
        }
        pins.push((path.clone(), *pin));
        populated.push(super::Move { checkout, repo: leaf.repo, display, dir, head: Some(head), target: destination });
        populated.extend(children);
    }
    current.finish()?;
    if !requests.is_empty() && !populated.is_empty() {
        return Err(Error::unsupported("mixed nested checkout order"));
    }
    let requests = requests
        .iter()
        .map(|&(path, name, ref storage, ref source, target)| Request {
            path,
            name,
            storage: storage.clone(),
            source,
            target,
        })
        .collect();
    let mut fresh =
        Fresh::batch(ctx, requests, true, options.no_fetch, 1, None, (!options.ignore_shallow).then_some(&cfg))?;
    options.bind_pools(ctx, &mut fresh)?;
    if changed && fresh.iter().any(Fresh::retained) {
        return Err(Error::unsupported("changing retained nested layout"));
    }
    if !populated.is_empty() {
        branches.insert(start, Branch { end: start + 1 + populated.len(), pins, manifest });
    }
    if !fresh.is_empty() {
        let mut config = super::Parent::configs(&ctx.repo.layout)?;
        config.watch_pointer(ctx)?;
        incoming.insert(start, Incoming { clones: fresh, config, manifest, register });
    }
    Ok(Some(Descendants { incoming, populated, branches }))
}
