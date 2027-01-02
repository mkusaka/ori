use crate::{Context, ranges, revision, stage};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::{
    ReadTrees,
    merge::{self, Attributes, Base, DirectoryRenames, MergeDriver, Merged, Options, Renames},
    text::merge::Style,
};
use fori_odb::ObjectStore;
use fori_repo::{Attribute, Config};
use std::cell::RefCell;

pub(super) mod checkout;
mod children;
mod commit;
mod describe;
pub(crate) mod restore;
mod squash;
pub(crate) mod stat;
mod verify;
pub(crate) use checkout::Overlay;
mod forward;
mod options;
pub(crate) mod preflight;
mod rules;
pub(crate) use forward::{preflight_pull, pull, run};
mod messages;
pub(super) use messages::{conflicts, display, display_with_children, submodule_advice};

/// Explicit patterns replace the built-in defaults; an empty entry
/// clears patterns accumulated from earlier configuration sources.
pub(crate) fn append_destination(config: &Config, dest: &[u8], title: &mut Vec<u8>) {
    let mut suppressed = None;
    for word in config.all("merge.suppressdest") {
        suppressed = Some(match word {
            None | Some(b"") => false,
            Some(pattern) => suppressed == Some(true) || fori_repo::Pattern::new(pattern, true, false).matches(dest),
        });
    }
    if !suppressed.unwrap_or(matches!(dest, b"main" | b"master")) {
        title.extend_from_slice(b" into ");
        title.extend_from_slice(dest);
    }
}

pub(super) fn settings(config: &Config) -> Result<Options<'static>> {
    let style = match config.get("merge.conflictstyle") {
        None | Some(b"merge") => Style::Merge,
        Some(b"diff3") => Style::Diff3,
        Some(b"zdiff3") => Style::ZDiff3,
        _ => return Err(Error::invalid("unknown conflict style")),
    };
    let enabled = if config.raw("merge.renames").is_some() {
        config.boolean("merge.renames", true)?
    } else {
        config.get("diff.renames") == Some(b"copies") || config.boolean("diff.renames", true)?
    };
    let renames = if enabled {
        let directories = match config.raw("merge.directoryrenames") {
            None | Some(Some(b"conflict")) => DirectoryRenames::Conflict,
            _ if config.boolean("merge.directoryrenames", false)? => DirectoryRenames::Apply,
            _ => DirectoryRenames::Disabled,
        };
        let limit = config.integer("merge.renamelimit", config.integer("diff.renamelimit", 7000)?)?;
        Some(Renames { directories, limit: usize::try_from(limit).unwrap_or(7000), ..Renames::default() })
    } else {
        None
    };
    if config.boolean("merge.renormalize", false)? {
        return Err(Error::unsupported("merge renormalization"));
    }
    let max_depth = usize::try_from(config.integer("core.maxtreedepth", 2048)?)
        .map_err(|_| Error::invalid("invalid core.maxTreeDepth"))?;
    Ok(Options { style, renames, max_depth, ..Options::default() })
}

#[test]
fn valueless_rename_settings_override_defaults() -> Result<()> {
    let mut config = Config::default();
    config.parse(
        fori_repo::Source { scope: fori_repo::Scope::Local, file: None },
        b"[diff]\nrenames = false\n[merge]\nrenames\ndirectoryRenames\n",
    )?;
    assert_eq!(settings(&config)?.renames.map(|r| r.directories), Some(DirectoryRenames::Apply));
    Ok(())
}

struct Source<'a, 'out, H: HashKind, F, T> {
    objects: &'a ObjectStore<H>,
    trees: T,
    driver_root: Option<&'a std::path::Path>,
    pending: Option<&'a merge::Plan<H>>,
    children: Option<children::Children<'a, 'out, H>>,
    attrs: RefCell<F>,
}
impl<H: HashKind, F, T: ReadTrees<H>> ReadTrees<H> for Source<'_, '_, H, F, T> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if let Some(data) = self.pending.and_then(|p| p.trees.get(&id)) {
            out.clear();
            out.extend_from_slice(data);
            return Ok(());
        }
        self.trees.read_tree(id, out)
    }
}
impl<'a, H: HashKind, F: FnMut(&[u8]) -> Result<Attributes<'a>>, T: ReadTrees<H>> merge::Objects<H>
    for Source<'a, '_, H, F, T>
{
    fn custom(&self, command: &[u8], input: merge::DriverInput<'_>) -> Result<fori_diff::text::merge::Outcome> {
        let root = self.driver_root.ok_or_else(|| Error::unsupported("custom merge driver"))?;
        crate::effects::driver::run(root, command, input)
    }
    fn read_blob(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if let Some(data) = self.pending.and_then(|p| p.blobs.get(&id)) {
            out.clear();
            out.extend_from_slice(data);
            return Ok(());
        }
        read_blob(self.objects, id, out)
    }
    fn submodule(&self, path: &[u8]) -> Result<Option<&dyn merge::Submodule<H>>> {
        match &self.children {
            Some(children) => children.get(path),
            None => Ok(None),
        }
    }
    fn attributes(&self, path: &[u8], _: bool) -> Result<Attributes<'_>> {
        self.attrs.borrow_mut()(path)
    }
}

pub(super) fn read_blob<H: HashKind>(objects: &ObjectStore<H>, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
    match objects.read(&id, out) {
        Ok(ObjectKind::Blob) => Ok(()),
        Err(err) if !matches!(err.reason(), fori_core::Reason::Missing(_)) => Err(err),
        _ => Err(Error::invalid(format!("unable to read blob object {id}"))),
    }
}

fn select(resolved: &fori_repo::Resolved<'_>, config: &Config) -> Result<Attributes<'static>> {
    selection(resolved, config, None)
}

pub(super) fn selection<'a>(
    resolved: &fori_repo::Resolved<'_>,
    config: &Config,
    external: Option<&'a Config>,
) -> Result<Attributes<'a>> {
    let driver = match resolved.get(b"merge") {
        Attribute::Unset => MergeDriver::Binary,
        Attribute::Set => MergeDriver::Text,
        attr => match if let Attribute::Value(name) = attr { Some(name) } else { config.get("merge.default") } {
            None | Some(b"text") => MergeDriver::Text,
            Some(b"union") => MergeDriver::Union,
            Some(b"binary") => MergeDriver::Binary,
            Some(name) => {
                let config = external.ok_or_else(|| Error::unsupported("custom merge driver"))?;
                let name = std::str::from_utf8(name).map_err(|_| Error::unsupported("merge driver name"))?;
                if config.raw(&format!("merge.{name}.recursive")).is_some() {
                    return Err(Error::unsupported("recursive merge driver override"));
                }
                let command = config
                    .get(&format!("merge.{name}.driver"))
                    .ok_or_else(|| Error::unsupported("custom merge driver"))?;
                MergeDriver::Custom(command)
            }
        },
    };
    let marker_size = match resolved.get(b"conflict-marker-size") {
        Attribute::Value(v) => {
            u16::try_from(revision::number(v)?).map_err(|_| Error::unsupported("large conflict marker"))?
        }
        _ => 7,
    };
    Ok(Attributes { driver, marker_size })
}

// The private merge planner can reuse a trivial tree without opening it.
// The command must not advertise a missing root as a successful result.
fn verify_trivial<H: HashKind>(objects: &ObjectStore<H>, [base, left, right]: [Id<H>; 3]) -> Result<()> {
    if base != left && base != right && left != right {
        return Ok(());
    }
    for id in [base, left, right] {
        if id == fori_core::hash_object(ObjectKind::Tree, b"")? {
            continue;
        }
        match objects.header(&id) {
            Ok((ObjectKind::Tree, _)) => (),
            Err(e) if !matches!(e.reason(), fori_core::Reason::Missing(_)) => return Err(e),
            _ => {
                eprintln!(
                    "error: Could not read {id}\nerror: collecting merge info failed for trees {base}, {left}, {right}"
                );
                return Err(Error::invalid("failure to merge"));
            }
        }
    }
    Ok(())
}

pub(super) enum Input<H: HashKind> {
    Trees([Id<H>; 3]),
    Heads([Id<H>; 2], bool),
    Resolved([Id<H>; 2], Vec<Id<H>>),
}

// Diffstat, merge drivers and checkout must see the same available inputs.
// Use only stored tree pairs here, never objects created by the merge.
pub(super) fn prepare_blobs<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    pairs: impl IntoIterator<Item = (Option<Id<H>>, Id<H>)>,
) -> Result<Option<ObjectStore<H>>> {
    if !crate::submodule::children::partial(&ctx.repo) {
        return Ok(None);
    }
    let pairs: Vec<_> = pairs.into_iter().collect();
    let roots = crate::checkout_index::promised(ctx, objects, || {
        Ok(pairs.iter().flat_map(|&(from, to)| from.into_iter().chain([to])).collect())
    })?;
    let objects = roots.as_ref().unwrap_or(objects);
    let blobs = crate::checkout_index::promised(ctx, objects, || {
        let mut ids = Vec::new();
        for (from, to) in pairs {
            fori_diff::tree_to_tree(&stage::Store(objects), from, Some(to), |change| {
                for item in [change.before, change.after].into_iter().flatten() {
                    if item.mode != 0o160000 {
                        ids.push(item.id);
                    }
                }
                Ok(())
            })?;
        }
        Ok(ids)
    })?;
    Ok(blobs.or(roots))
}

pub(super) fn integrate<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    input: Input<H>,
    options: &Options<'_>,
) -> Result<(Merged<H>, Vec<u8>)> {
    integrate_with_source(ctx, objects, input, options, None)
}

pub(super) fn integrate_with_source<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    input: Input<H>,
    options: &Options<'_>,
    attribute_tree: Option<Id<H>>,
) -> Result<(Merged<H>, Vec<u8>)> {
    // Only a real worktree merge may download inputs. Never request a blob made by the merge.
    let refreshed;
    let objects = if let Input::Resolved([left, right], bases) = &input
        && ctx.repo.layout.worktree.is_some()
        && crate::fsck::has_promisor(ctx)?
    {
        let mut buf = Vec::new();
        let left = revision::tree(objects, *left, &mut buf)?;
        let mut pairs = Vec::new();
        for &id in bases.iter().chain([right]) {
            pairs.push((Some(left), revision::tree(objects, id, &mut buf)?));
        }
        refreshed = prepare_blobs(ctx, objects, pairs)?;
        refreshed.as_ref().unwrap_or(objects)
    } else {
        objects
    };
    // Like ort's private attr_index, do not substitute a staged rules
    // file when the worktree copy has been removed.
    let index = fori_index::Image::<H>::empty();
    let mut supplied = attribute_tree
        .map(|tree| fori_work::SnapshotAttributes::from_tree(&ctx.repo, tree, |id, buf| objects.read(id, buf)))
        .transpose()?;
    let mut cleaner = ctx
        .repo
        .layout
        .worktree
        .as_ref()
        .filter(|_| supplied.is_none())
        .map(|_| fori_work::Cleaner::with_blobs(&ctx.repo, &index, |id, buf| objects.read(id, buf).map(|_| ())))
        .transpose()?;
    let mut bare =
        if cleaner.is_none() && supplied.is_none() { Some(fori_repo::Attributes::open(&ctx.repo)?) } else { None };
    // Only actual two-head merges with a worktree can run a driver.
    // In-memory tree queries and replay planning must remain effect free.
    let driver_root = match input {
        Input::Resolved(..) => ctx.repo.layout.worktree.as_deref(),
        _ => None,
    };
    let source = Source {
        objects,
        trees: stage::Store(objects).materialize(ctx)?,
        driver_root,
        pending: None,
        children: Some(children::Children::new(ctx)),
        attrs: RefCell::new(|path: &[u8]| {
            let attrs = match (&mut supplied, &mut cleaner, &mut bare) {
                (Some(a), _, _) => a.query(path, false)?,
                // The merged path can live only in a tree, including a
                // destination inferred by a directory rename.
                (_, Some(c), _) => c.checkout_attributes(path)?,
                (_, _, Some(a)) => a.query(path, false),
                _ => return Err(Error::invalid("missing attribute source")),
            };
            selection(&attrs, &ctx.repo.config, driver_root.map(|_| &ctx.repo.config))
        }),
    };
    let ([a, b], unrelated, resolved) = match input {
        Input::Trees(trees) => {
            verify_trivial(objects, trees)?;
            return Ok((merge::trees(&source, trees, options)?, Vec::new()));
        }
        Input::Heads(heads, unrelated) => (heads, unrelated, None),
        Input::Resolved(heads, bases) => (heads, true, Some(bases)),
    };
    let history = RefCell::new(ranges::history(ctx, objects)?);
    // A single explicit base needs no ancestry walk; merge-recursive can
    // receive a tree for the base or incoming side. Keep commits replacement-aware.
    let single = resolved.as_ref().is_some_and(|ids| ids.len() == 1);
    let tree_for = |id| -> Result<_> {
        if single && objects.header(&id)?.0 == ObjectKind::Tree {
            return Ok(id);
        }
        let mut history = history.borrow_mut();
        let pos = history.position(id)?;
        Ok(history.get(pos)?.tree)
    };
    let heads = [tree_for(a)?, tree_for(b)?];
    let minimum = revision::minimum(&ctx.repo.config, objects)?;
    let describe = |ids: Vec<Id<H>>| -> Result<Vec<Base<H>>> {
        ids.into_iter()
            .rev()
            .map(|commit| {
                let tree = tree_for(commit)?;
                let label = revision::abbreviated(objects, commit, &commit.hex(), minimum)?.to_vec();
                Ok(Base { commit, tree, label })
            })
            .collect()
    };
    let common = |others: &[Id<H>], first| {
        let ids = history.borrow_mut().merge_bases(first, others)?;
        describe(ids)
    };
    let bases = match resolved {
        Some(ids) => describe(ids)?,
        None => common(&[b], a)?,
    };
    if !unrelated && bases.is_empty() {
        return Err(Error::invalid("refusing to merge unrelated histories"));
    }
    if let [base] = bases.as_slice() {
        verify_trivial(objects, [base.tree, heads[0], heads[1]])?;
    }
    let merged = merge::recursive(&source, heads, &bases, options, common)?;
    let label = match bases.as_slice() {
        [] => b"empty tree".to_vec(),
        [base] => base.label.clone(),
        _ => b"merged common ancestors".to_vec(),
    };
    Ok((merged, label))
}

pub(super) trait ReplayMerge<H: HashKind>:
    FnMut([Id<H>; 3], &Options<'_>, &merge::Plan<H>) -> Result<Merged<H>>
{
}
impl<H: HashKind, F> ReplayMerge<H> for F where F: FnMut([Id<H>; 3], &Options<'_>, &merge::Plan<H>) -> Result<Merged<H>> {}

/// Use an empty attribute index, as in integrate. The cursor lasts until a
/// hook takes control. Carry rename evidence across adjacent tree triples;
/// trees_with_cache invalidates it at a conflict or unrelated base.
pub(crate) fn replay_trees<'a, H: HashKind>(
    repo: &'a fori_repo::Repository,
    objects: &'a ObjectStore<H>,
    index: &'a fori_index::Image<H>,
    disk: Id<H>,
) -> Result<impl ReplayMerge<H> + 'a> {
    replay_with_children(repo, objects, index, disk, None)
}

pub(super) fn replay_with_children<'a, H: HashKind>(
    repo: &'a fori_repo::Repository,
    objects: &'a ObjectStore<H>,
    index: &'a fori_index::Image<H>,
    disk: Id<H>,
    ctx: Option<&'a Context<'_>>,
) -> Result<impl ReplayMerge<H> + 'a> {
    let mut cleaner = repo
        .layout
        .worktree
        .as_ref()
        .map(|_| fori_work::Cleaner::with_blobs(repo, index, |id, buf| objects.read(id, buf).map(|_| ())))
        .transpose()?;
    let mut bare = if cleaner.is_none() { Some(fori_repo::Attributes::open(repo)?) } else { None };
    let mut renames = merge::RenameCache::default();
    Ok(move |trees: [Id<H>; 3], options: &Options<'_>, pending: &merge::Plan<H>| {
        let mut rules = rules::Rules::new(disk, trees[1]);
        let source = Source {
            objects,
            // One verified pack reader for all three trees, scoped to this driver-free step.
            trees: crate::show::Trees::new(objects),
            driver_root: None,
            pending: Some(pending),
            children: ctx.map(children::Children::new),
            attrs: RefCell::new(|path: &[u8]| {
                // Bare replay has no worktree cursor or disk tree. Honor
                // the repository attribute stack just as integrate does.
                if let Some(attrs) = &mut bare {
                    return select(&attrs.query(path, false), &repo.config);
                }
                let cleaner = cleaner.as_mut().ok_or_else(|| Error::invalid("missing attribute source"))?;
                if disk == trees[1] {
                    return select(&cleaner.checkout_attributes(path)?, &repo.config);
                }
                rules.query(repo, objects, pending, path, |name, buf| cleaner.read_raw(name, buf))
            }),
        };
        let merged = merge::trees_with_cache(&source, trees, options, &mut renames)?;
        // Check before replay collects the private objects: its accumulated
        // tree plan does not retain the individual step's conflict map.
        if !merged.plan.clean()
            && let Some(sparse) = crate::sparse_checkout::Rules::from_repo(repo)?
            && merged.plan.conflicts.keys().any(|path| !sparse.includes(path))
        {
            return Err(Error::unsupported("replay conflict outside sparse patterns"));
        }
        Ok(merged)
    })
}

pub(super) fn install<H: HashKind>(objects: &ObjectStore<H>, plan: &merge::Plan<H>) -> Result<()> {
    let kinds = [(ObjectKind::Blob, &plan.blobs), (ObjectKind::Tree, &plan.trees)];
    // A few objects are cheaper without a private directory.
    if plan.blobs.len() + plan.trees.len() < 16 {
        for (kind, items) in kinds {
            for (id, bytes) in items {
                if objects.write(kind, bytes)? != *id {
                    return Err(Error::corrupt("merge object id mismatch"));
                }
            }
        }
        return Ok(());
    }
    let mut pending = objects.transaction();
    for (kind, items) in kinds {
        pending.write_checked(kind, items.iter().map(|(id, bytes)| (*id, bytes.as_slice())))?;
    }
    pending.commit()
}
