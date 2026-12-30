//! Discover gitlinks only in the outgoing commit set. A child must already
//! have a configured remote; never send it to a URL from .gitmodules or to
//! the literal transport endpoint supplied for the superproject.
use super::{
    Context, Decision, Error, ExitStatus, HashKind, Id, ObjectStore, Options, Result, Row, config, ranges, revision,
};
use crate::submodule::children::{check_refresh, merge_child};
use fori_core::ObjectKind;
use fori_repo::Repository;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(super) enum Recursion {
    #[default]
    No,
    Check,
    Demand,
    Only,
}

pub(super) fn parse(value: Option<&[u8]>) -> Result<Recursion> {
    match value {
        Some(b"on-demand" | b"only-is-on-demand") => Ok(Recursion::Demand),
        Some(b"check") => Ok(Recursion::Check),
        Some(b"only") => Ok(Recursion::Only),
        _ if matches!(fori_repo::config_boolean(value), Ok(false)) => Ok(Recursion::No),
        _ => Err(Error::invalid("bad push recursion argument")),
    }
}

pub(super) fn configured(repo: &Repository) -> Result<Recursion> {
    let mut mode = Recursion::No;
    for (_, key, value) in repo.config.entries() {
        match key {
            b"push.recursesubmodules" => mode = parse(value)?,
            b"submodule.recurse" => {
                mode = if fori_repo::config_boolean(value)? { Recursion::Demand } else { Recursion::No }
            }
            _ => (),
        }
    }
    Ok(mode)
}

fn gitlinks<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    ids: &[Id<H>],
    remote: Option<&[u8]>,
) -> Result<BTreeMap<Vec<u8>, Vec<Id<H>>>> {
    let mut changes = BTreeMap::<Vec<u8>, Vec<Id<H>>>::new();
    let mut buf = Vec::new();
    let mut tips = Vec::new();
    for &id in ids {
        let (id, kind) = fori_history::peel(objects, id, fori_history::Peel::Tags, &mut buf)?;
        if kind == ObjectKind::Commit {
            tips.push(id);
        }
    }
    // Exclude local remote-tracking history, not the server's advertised
    // pack bases. A literal destination has no matching tracking namespace.
    let mut known = Vec::new();
    if let Some(name) = remote {
        let refs = revision::refs::<H>(&ctx.repo.layout)?;
        let prefix = [b"refs/remotes/".as_slice(), name, b"/"].concat();
        ranges::ref_pages(&*refs, &prefix, |page| {
            known.extend(page.rows().filter(|r| r.symbolic.is_none()).map(|r| r.id));
            Ok(())
        })?;
    }
    let mut history = ranges::history(ctx, objects)?;
    for commit in history.excluding(&tips, &known, Default::default())? {
        objects.read(&commit?, &mut buf)?;
        let commit = fori_history::Commit::<H>::parse(&buf)?;
        let tree = commit.tree;
        let parent = commit.parents().next().map(|p| revision::tree(objects, p, &mut Vec::new())).transpose()?;
        fori_diff::tree_to_tree(&crate::stage::Store(objects), parent, Some(tree), |change| {
            if let Some(item) = change.after.filter(|item| item.mode == 0o160000) {
                if let Some(ids) = changes.get_mut(change.path) {
                    ids.push(item.id);
                } else {
                    changes.insert(change.path.to_vec(), vec![item.id]);
                }
            }
            Ok(())
        })?;
    }
    Ok(changes)
}

fn covered<H: HashKind>(ctx: &Context<'_>, required: &[Id<H>], tips: &[Id<H>]) -> Result<bool> {
    let store = ctx.objects::<H>()?;
    let mut history = ranges::history(ctx, &store)?;
    for &id in required {
        if !store.contains(&id)? {
            continue;
        }
        let kind = store.header(&id)?.0;
        if kind != ObjectKind::Commit {
            let label = if kind == ObjectKind::Tag { "tag" } else { "non-commit object" };
            return Err(Error::invalid(format!("submodule entry {id} is a {label}, not a commit")));
        }
        let mut found = false;
        for &tip in tips {
            if id == tip
                || !tip.is_null()
                    && store.contains(&tip)?
                    && store.header(&tip)?.0 == ObjectKind::Commit
                    && history.is_ancestor(id, tip)?
            {
                found = true;
                break;
            }
        }
        if !found {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn verify<H: HashKind>(
    ctx: &Context<'_>,
    required: &[Id<H>],
    rows: &[Row<'_, H>],
    bases: &[Id<H>],
) -> Result<()> {
    let mut tips = bases.to_vec();
    for row in rows {
        if matches!(row.decision, Decision::Reject(_)) {
            return Err(Error::invalid("submodule push rejected"));
        }
        tips.push(row.change.new);
    }
    if !covered(ctx, required, &tips)? {
        return Err(Error::invalid("push would leave submodule commits unpublished"));
    }
    Ok(())
}

struct Task<H: HashKind> {
    path: Vec<u8>,
    repo: Repository,
    required: Vec<Id<H>>,
    recursion: Recursion,
}

pub(super) struct Plan<'a, H: HashKind> {
    tasks: Vec<Task<H>>,
    name: Option<&'a [u8]>,
    specs: Vec<&'a [u8]>,
    options: Vec<&'a [u8]>,
    depth: usize,
}

impl<'a, H: HashKind> Plan<'a, H> {
    pub(super) fn prepare(
        ctx: &Context<'_>,
        objects: &ObjectStore<H>,
        ids: &[Id<H>],
        opts: &Options<'_, H>,
        name: &'a [u8],
        specs: Vec<&'a [u8]>,
        options: &[&'a [u8]],
    ) -> Result<Self> {
        if opts.depth >= 32 {
            return Err(Error::unsupported("recursive push depth"));
        }
        let name = config::names(&ctx.repo.config).contains(name).then_some(name);
        let specs = if name.is_some() { specs } else { Vec::new() };
        let mut tasks = Vec::new();
        for (path, mut required) in gitlinks(ctx, objects, ids, name)? {
            let mut sink = std::io::sink();
            let Some(child) = merge_child(ctx, &path, &mut sink)? else { continue };
            check_refresh(&ctx.repo, &child.repo, &path)?;
            let names = config::names(&child.repo.config);
            if names.is_empty() {
                continue;
            }
            let refs = revision::refs::<H>(&child.repo.layout)?;
            let mut tips = Vec::new();
            ranges::ref_pages(&*refs, b"refs/remotes/", |page| {
                tips.extend(page.rows().filter(|row| row.symbolic.is_none()).map(|row| row.id));
                Ok(())
            })?;
            required.sort_unstable();
            required.dedup();
            if covered(&child, &required, &tips)? {
                continue;
            }
            if opts.recursion == Recursion::Check {
                return Err(Error::invalid(format!(
                    "The following submodule paths contain changes that can not be found on any remote:\n  {}",
                    String::from_utf8_lossy(&path)
                )));
            }
            if name.is_some_and(|name| !names.contains(name)) {
                return Err(Error::invalid("missing matching submodule remote"));
            }
            for spec in &specs {
                let src = spec.split(|&c| c == b':').next().unwrap_or_default();
                let src = src.strip_prefix(b"+").unwrap_or(src);
                if Id::<H>::from_hex(src).is_some() {
                    return Err(Error::invalid("cannot propagate an object ID to a submodule"));
                }
                if src == b"HEAD"
                    && revision::head::<H>(&ctx.repo.layout)?.name != revision::head::<H>(&child.repo.layout)?.name
                {
                    return Err(Error::invalid("submodule has a different checked out branch"));
                }
            }
            let mut recursion = configured(&child.repo)?;
            if recursion == Recursion::Only {
                recursion = Recursion::Demand;
                if !opts.preview {
                    eprintln!(
                        "warning: recursing into submodule with push.recurseSubmodules=only; using on-demand instead"
                    );
                }
            }
            tasks.push(Task { path, repo: child.repo, required, recursion });
        }
        let plan = Self { tasks, name, specs, options: options.to_vec(), depth: opts.depth + 1 };
        for task in &plan.tasks {
            plan.run(ctx, task, true, true)?;
        }
        Ok(plan)
    }

    fn run(&self, parent: &Context<'_>, task: &Task<H>, dry: bool, preview: bool) -> Result<()> {
        let cwd = task.repo.layout.worktree.clone().ok_or_else(|| Error::invalid("no submodule worktree"))?;
        let repo = Repository::discover_child(&cwd, &parent.overrides)?;
        if repo.layout.git_dir != task.repo.layout.git_dir
            || repo.layout.worktree.as_ref() != Some(&cwd)
            || repo.layout.format != H::FORMAT
        {
            return Err(Error::invalid("submodule changed during push"));
        }
        let mut sink = std::io::sink();
        let child = Context {
            repo,
            cwd,
            out: &mut sink,
            optional_locks: false,
            overrides: parent.overrides.clone(),
            git_dir: None,
            storage: Default::default(),
            author_env: None,
            paging: false,
        };
        let opts = Options {
            dry,
            preview,
            recursion: task.recursion,
            depth: self.depth,
            thin: true,
            push_options: Some(self.options.clone()),
            ..Default::default()
        };
        if !preview {
            eprintln!("Pushing submodule '{}'", String::from_utf8_lossy(&task.path));
        }
        if super::push::<H>(
            &child,
            opts,
            self.name,
            self.specs.clone(),
            &mut super::Receipts::default(),
            &task.required,
            &mut Vec::new(),
        )? != ExitStatus::Success
        {
            return Err(Error::invalid(format!("failed to push submodule '{}'", String::from_utf8_lossy(&task.path))));
        }
        Ok(())
    }

    pub(super) fn publish(self, ctx: &Context<'_>, dry: bool) -> Result<()> {
        for task in &self.tasks {
            self.run(ctx, task, dry, false)?;
        }
        Ok(())
    }
}
