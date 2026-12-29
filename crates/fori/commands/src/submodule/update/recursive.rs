//! A local checkout can accompany fresh siblings when the nested layout
//! is unchanged. Inspect the incoming gitlinks, not the old index IDs.
use super::{Context, Error, Fresh, HashKind, Id, Request, Result, Selection, foreach, mapping, revision, switch};
use crate::{stage, submodule::children};

#[derive(Default)]
pub(super) struct Descendants<H: HashKind> {
    pub(super) fresh: Vec<Fresh<H>>,
    pub(super) populated: Vec<super::Move<H>>,
}

pub(super) fn plan<H: HashKind>(
    ctx: &Context<'_>,
    from: Id<H>,
    to: Id<H>,
    no_fetch: bool,
    top: &std::path::Path,
) -> Result<Descendants<H>> {
    if ctx.repo.config.boolean("submodule.recurse", false)? || children::partial(&ctx.repo) {
        return Err(Error::unsupported("recursive child checkout policy"));
    }
    let objects = ctx.objects::<H>()?;
    let mut buf = Vec::new();
    let old = revision::tree(&objects, from, &mut buf)?;
    let new = revision::tree(&objects, to, &mut buf)?;
    switch::check_submodule_update(ctx, &objects, from, to, false)?;
    let store = stage::Store(&objects);
    fori_diff::tree_to_tree(&store, Some(old), Some(new), |change| {
        let link = |item: fori_diff::Item<H>| item.mode == 0o160000;
        if change.path == b".gitmodules" || change.before.is_some_and(link) != change.after.is_some_and(link) {
            return Err(Error::unsupported("recursive update changing nested layout"));
        }
        Ok(())
    })?;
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
    let mut requests = Vec::new();
    let mut populated = Vec::new();
    for (path, target) in &links {
        let module = modules.get(path.as_slice()).ok_or_else(|| Error::unsupported("unmapped nested gitlink"))?;
        let name = std::str::from_utf8(module.name).map_err(|_| Error::unsupported("non-UTF-8 submodule name"))?;
        let key = format!("submodule.{name}");
        let source = ctx
            .repo
            .config
            .get(&format!("{key}.url"))
            .ok_or_else(|| Error::unsupported("nested submodule registration"))?;
        if !selection.active(ctx, module.name, path)?
            || module.update.is_some()
            || ctx.repo.config.raw(&format!("{key}.update")).is_some()
        {
            return Err(Error::unsupported("recursive checkout of configured grandchild"));
        }
        let Some(dir) = foreach::populated(&ctx.repo, ctx.root()?, path, module.name)? else {
            requests.push(Request { path, name: module.name, source, target: *target });
            continue;
        };
        let repo = fori_repo::Repository::discover_child(&dir, &ctx.overrides)?;
        children::check_refresh(&ctx.repo, &repo, path)?;
        if repo.layout.format != H::FORMAT
            || children::partial(&repo)
            || repo.config.boolean("submodule.recurse", false)?
        {
            return Err(Error::unsupported("recursive submodule leaf policy"));
        }
        let mut sink = std::io::sink();
        let leaf = children::context(repo, dir.clone(), &ctx.overrides, &mut sink);
        let store = leaf.objects::<H>()?;
        if !store.contains(target)? {
            return Err(Error::unsupported("recursive submodule leaf requires fetch"));
        }
        let tree = revision::tree(&store, *target, &mut buf)?;
        fori_diff::staged(
            &stage::Store(&store),
            Some(tree),
            &fori_index::Image::empty(),
            fori_diff::Intent::Show,
            |change| {
                if change.before.is_some_and(|i| i.mode == 0o160000) {
                    return Err(Error::unsupported("deeper populated submodule transition"));
                }
                Ok(())
            },
        )?;
        let head =
            revision::head::<H>(&leaf.repo.layout)?.id.ok_or_else(|| Error::unsupported("unborn submodule leaf"))?;
        if head != *target {
            // Batch preparation records local obstructions without aborting later siblings.
            populated.push(super::Move {
                repo: leaf.repo,
                display: crate::rev_parse::relative(top, &dir),
                dir,
                head: Some(head),
                target: super::Destination::Local(*target),
            });
        }
    }
    if !requests.is_empty() && !populated.is_empty() {
        return Err(Error::unsupported("mixed nested checkout order"));
    }
    Ok(Descendants { fresh: Fresh::batch(ctx, requests, true, no_fetch, 1, None)?, populated })
}
