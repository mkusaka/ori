//! Discover gitlinks only in the outgoing commit set. A child must already
//! have a configured remote; never send it to a URL from .gitmodules or to
//! the literal transport endpoint supplied for the superproject.
use super::{
    Context, Decision, Error, ExitStatus, HashKind, Id, ObjectStore, Options, Result, Row, config, ranges, revision,
};
use crate::submodule::children::{Check, Child, WorktreeNames, check_refresh};
use fori_core::ObjectKind;
use fori_repo::Repository;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

#[cfg(test)]
#[path = "../../tests/transfer/children.rs"]
mod tests;

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(super) enum Recursion {
    #[default]
    No,
    Check,
    Demand,
    Only,
}

impl Recursion {
    // Git passes this option to a child to modify only its existing `only` mode.
    pub(super) fn for_child(self, warn: bool) -> Self {
        if self != Self::Only {
            return self;
        }
        if warn {
            eprintln!("warning: recursing into submodule with push.recurseSubmodules=only; using on-demand instead");
        }
        Self::Demand
    }
}

pub(super) fn parse(key: &str, value: Option<&[u8]>) -> Result<Recursion> {
    match value {
        Some(b"on-demand") => Ok(Recursion::Demand),
        Some(b"check") => Ok(Recursion::Check),
        Some(b"only") => Ok(Recursion::Only),
        _ if matches!(fori_repo::config_boolean(value), Ok(false)) => Ok(Recursion::No),
        _ => {
            Err(Error::invalid(format!("bad {key} argument: {}", String::from_utf8_lossy(value.unwrap_or(b"(null)")))))
        }
    }
}

fn gitlinks<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    ids: &[Id<H>],
    remote: Option<&[u8]>,
) -> Result<BTreeMap<Vec<u8>, Vec<Id<H>>>> {
    let mut changes = BTreeMap::<Vec<u8>, Vec<Id<H>>>::new();
    // Bare senders skip submodule discovery, but --only still suppresses the parent send.
    if ctx.repo.layout.worktree.is_none() {
        return Ok(changes);
    }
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
    let mut missing = HashSet::new();
    for &id in required {
        let kind = store.header(&id)?.0;
        if kind != ObjectKind::Commit {
            let label = if kind == ObjectKind::Tag { "tag" } else { "non-commit object" };
            return Err(Error::invalid(format!("submodule entry {id} is a {label}, not a commit")));
        }
        missing.insert(id);
    }
    for tip in tips {
        missing.remove(tip);
    }
    if missing.is_empty() {
        return Ok(true);
    }
    // Walk the union once, not one history for each gitlink and tracking tip.
    let mut roots = Vec::new();
    let mut seen = HashSet::new();
    for &tip in tips {
        if !tip.is_null() && seen.insert(tip) && store.contains(&tip)? && store.header(&tip)?.0 == ObjectKind::Commit {
            roots.push(tip);
        }
    }
    let mut history = ranges::history(ctx, &store)?;
    for id in history.walk(&roots, Default::default())? {
        if missing.remove(&id?) && missing.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn tracked<H: HashKind>(child: &Context<'_>, required: &[Id<H>]) -> Result<bool> {
    let refs = revision::refs::<H>(&child.repo.layout)?;
    let mut tips = Vec::new();
    ranges::ref_pages(&*refs, b"refs/remotes/", |page| {
        tips.extend(page.rows().filter(|row| row.symbolic.is_none()).map(|row| row.id));
        Ok(())
    })?;
    covered(child, required, &tips)
}

struct Command<H: HashKind> {
    source: Vec<u8>,
    rejected: bool,
    old: Id<H>,
    new: Id<H>,
}

#[derive(Default)]
pub(super) struct Preview<H: HashKind> {
    required: Vec<Id<H>>,
    pub(super) sole_child: bool,
    pub(super) capability_error: Option<&'static str>,
    pub(super) atomic_error: Option<Error>,
    pub(super) custom: Option<super::send::LocalSelection<H>>,
    // Different URLs of one remote need not advertise the same destinations.
    selections: VecDeque<HashMap<Vec<u8>, Command<H>>>,
    // When the child itself recurses, keep one descendant plan per URL, even if empty.
    descendants: VecDeque<Plan<H>>,
}

impl<H: HashKind> Preview<H> {
    pub(super) fn descendants(
        &mut self,
        preview: bool,
        prepare: impl FnOnce() -> Result<Plan<H>>,
    ) -> Result<Option<Plan<H>>> {
        if preview {
            self.descendants.push_back(prepare()?);
            return Ok(None);
        }
        // Never authorize new work by repeating discovery after an ancestor hook.
        self.descendants.pop_front().map(Some).ok_or_else(|| Error::invalid("missing recursive push preflight"))
    }

    pub(super) fn allows_lease(&self, local: &[u8], source: &[u8], change: &super::Update<'_, H>) -> bool {
        if let Some(selection) = &self.custom {
            return selection.tracking.get(local).copied().unwrap_or_else(Id::null) == change.old;
        }
        self.selections
            .front()
            .and_then(|commands| commands.get(change.name))
            .is_some_and(|cmd| !cmd.rejected && cmd.source == source && cmd.old == change.old && cmd.new == change.new)
    }

    fn selection(&mut self, rows: &[Row<'_, H>], advertised: &HashMap<&[u8], Id<H>>, preview: bool) -> Result<()> {
        if preview {
            self.selections.push_back(
                rows.iter()
                    .map(|row| {
                        let command = Command {
                            source: row.source.to_vec(),
                            rejected: matches!(row.decision, Decision::Reject(_)),
                            old: row.change.old,
                            new: row.change.new,
                        };
                        (row.change.name.to_vec(), command)
                    })
                    .collect(),
            );
            return Ok(());
        }
        let message = if self.required.is_empty() {
            "recursive push selection changed after preflight"
        } else {
            "submodule push selection changed after preflight"
        };
        let changed = || Error::invalid(message);
        let mut expected = self.selections.pop_front().ok_or_else(changed)?;
        for row in rows {
            let cmd = expected.remove(row.change.name).ok_or_else(changed)?;
            if cmd.source != row.source
                || cmd.new != row.change.new
                || cmd.rejected != matches!(row.decision, Decision::Reject(_))
                || (cmd.old != row.change.old && row.change.old != cmd.new)
            {
                return Err(changed());
            }
        }
        // An earlier URL may have delivered a followed tag, removing it from selection.
        if expected.iter().any(|(name, cmd)| advertised.get(name.as_slice()) != Some(&cmd.new)) {
            return Err(changed());
        }
        Ok(())
    }

    pub(super) fn verify(
        &mut self,
        ctx: &Context<'_>,
        rows: &[Row<'_, H>],
        bases: &[Id<H>],
        advertised: &HashMap<&[u8], Id<H>>,
        preview: bool,
    ) -> Result<()> {
        self.selection(rows, advertised, preview)?;
        // Top-level URLs may have mixed results. Only child pushes owe coverage to a parent.
        if self.required.is_empty() {
            return Ok(());
        }
        // A sole rejected child can run its real hooks and report failure without
        // publishing anything. Mixed batches still have to fail during preflight.
        if self.sole_child && !rows.is_empty() && rows.iter().all(|r| matches!(r.decision, Decision::Reject(_))) {
            return Ok(());
        }
        let mut tips = bases.to_vec();
        for row in rows {
            if matches!(row.decision, Decision::Reject(_)) {
                return Err(Error::invalid("submodule push rejected"));
            }
            tips.push(row.change.new);
        }
        if !covered(ctx, &self.required, &tips)? {
            return Err(Error::invalid("push would leave submodule commits unpublished"));
        }
        Ok(())
    }
}

struct Task<H: HashKind> {
    path: Vec<u8>,
    repo: Repository,
    head: Option<fori_refs::Resolved<H>>,
    preview: Preview<H>,
    urls: Vec<super::Check<H>>,
}

impl<H: HashKind> Task<H> {
    fn reopen<'a>(&self, parent: &'a Context<'_>) -> Result<Child<'a>> {
        let layout = &self.repo.layout;
        let cwd = layout.worktree.as_deref().ok_or_else(|| Error::invalid("no submodule worktree"))?;
        check_refresh(&parent.repo, &self.repo, &self.path)?;
        let child = Child::open(cwd, H::FORMAT, &parent.overrides, Check::Exclusive)?;
        let current = &child.repo.layout;
        if current.git_dir != layout.git_dir
            || current.ref_storage != layout.ref_storage
            || current.ref_dirs() != layout.ref_dirs()
        {
            return Err(Error::invalid("submodule changed during push"));
        }
        Ok(child)
    }

    fn is_tracked(&self, child: Child<'_>) -> Result<bool> {
        let cwd = child.repo.layout.worktree.clone().ok_or_else(|| Error::invalid("no submodule worktree"))?;
        let mut sink = std::io::sink();
        tracked(&child.context(cwd, &mut sink), &self.preview.required)
    }

    fn check(&self, parent: &Context<'_>) -> Result<()> {
        if !self.is_tracked(self.reopen(parent)?)? {
            return Err(Error::invalid(format!(
                "The following submodule paths contain changes that can not be found on any remote:\n  {}",
                String::from_utf8_lossy(&self.path)
            )));
        }
        Ok(())
    }

    fn open<'a>(&self, parent: &'a Context<'_>) -> Result<Child<'a>> {
        let child = self.reopen(parent)?;
        // A hook can change the destination, helper policy or checked-out branch
        // after the preview. Equal values from a different scope need not be trusted.
        let entries = child.repo.config.entries().map(|(s, k, v)| (s.scope, &s.file, k, v));
        let head = revision::head::<H>(&child.repo.layout)?;
        if !entries.eq(self.repo.config.entries().map(|(s, k, v)| (s.scope, &s.file, k, v)))
            || self.head.as_ref().is_none_or(|old| head.name != old.name || head.id != old.id)
        {
            return Err(Error::invalid("submodule changed during push"));
        }
        Ok(child)
    }
}

pub(super) enum Plan<H: HashKind> {
    Ready(Prepared<H>),
    Refused { path: Vec<u8>, error: Error },
}

pub(super) struct Prepared<H: HashKind> {
    tasks: Vec<Task<H>>,
    checks: Vec<Task<H>>,
    request: Request,
}

// The preview's repository and any borrowed configuration are gone at dispatch.
struct Request {
    name: Option<Vec<u8>>,
    specs: Vec<Vec<u8>>,
    options: Vec<Vec<u8>>,
    depth: usize,
}

impl<H: HashKind> Plan<H> {
    pub(super) fn prepare(
        ctx: &Context<'_>,
        objects: &ObjectStore<H>,
        ids: &[Id<H>],
        opts: &Options<'_, H>,
        name: &[u8],
        specs: Vec<Vec<u8>>,
        options: &[&[u8]],
    ) -> Result<Self> {
        if opts.depth >= 32 {
            return Err(Error::unsupported("recursive push depth"));
        }
        let name = config::names(&ctx.repo.config).contains(name).then_some(name);
        let specs = if name.is_some() { specs } else { Vec::new() };
        let mut tasks = Vec::new();
        let mut checks = Vec::new();
        let mut modules = WorktreeNames::default();
        let mut refusal = None;
        'paths: for (path, mut required) in gitlinks(ctx, objects, ids, name)? {
            let mut sink = std::io::sink();
            let Some(child) = modules.merge_child(ctx, &path, &mut sink)? else { continue };
            modules.check_refresh(&ctx.repo, &child.repo, &path)?;
            let names = config::names(&child.repo.config);
            if names.is_empty() {
                continue;
            }
            required.sort_unstable();
            required.dedup();
            // An initially unknown gitlink is optional. Losing a known commit later is not.
            let store = child.objects::<H>()?;
            let mut known = Vec::new();
            for id in required {
                if store.contains(&id)? {
                    known.push(id);
                }
            }
            let required = known;
            if required.is_empty() {
                continue;
            }
            let preview = Preview { required, ..Preview::default() };
            if opts.recursion == Recursion::Check || tracked(&child, &preview.required)? {
                checks.push(Task { path, repo: child.repo, head: None, preview, urls: Vec::new() });
                continue;
            }
            if let Some(name) = name.filter(|name| !names.contains(*name)) {
                let error = Error::invalid(format!("remote '{}' not configured", String::from_utf8_lossy(name)));
                refusal = Some((path, error));
                break;
            }
            let refs = revision::refs::<H>(&child.repo.layout)?;
            let head = refs.resolve(fori_refs::RefName::new(b"HEAD")?)?;
            for spec in &specs {
                let raw = spec.strip_prefix(b"+").unwrap_or(spec);
                if raw == b":" || raw.contains(&b'*') {
                    continue;
                }
                // The source itself may contain a colon, as in HEAD:path:dst.
                let src = raw.iter().rposition(|&c| c == b':').map_or(raw, |at| &raw[..at]);
                let name = src.strip_prefix(b"^").unwrap_or(src);
                if matches!(name, b"HEAD" | b"@") {
                    if head.name == b"HEAD" || revision::head::<H>(&ctx.repo.layout)?.name != head.name {
                        let error = Error::invalid("HEAD does not match the named branch in the superproject");
                        refusal = Some((path, error));
                        break 'paths;
                    }
                } else if !src.starts_with(b"^")
                    && (name.is_empty()
                        || Id::<H>::from_hex(name).is_some()
                        || !super::send::child_source(&*refs, name)?)
                {
                    refusal = Some((path, super::send::child_source_error(name)));
                    break 'paths;
                }
            }
            tasks.push(Task { path, repo: child.repo, head: Some(head), preview, urls: Vec::new() });
        }
        modules.finish()?;
        if let Some((path, error)) = refusal {
            // Git runs the parent hook before push-check. Retain only the failure:
            // a hook cannot authorize a child that never passed preflight.
            if opts.preview || opts.multiple || opts.depth != 0 {
                return Err(error);
            }
            return Ok(Self::Refused { path, error });
        }
        let request = Request {
            name: name.map(<[u8]>::to_vec),
            specs,
            options: options.iter().map(|v| v.to_vec()).collect(),
            depth: opts.depth + 1,
        };
        let mut plan = Prepared { tasks, checks, request };
        if !opts.multiple
            && opts.depth == 0
            && let [task] = plan.tasks.as_mut_slice()
        {
            task.preview.sole_child = true;
        }
        for task in &mut plan.tasks {
            if plan.request.run(ctx, task, true, true)? != ExitStatus::Success {
                return Err(Error::invalid(format!(
                    "failed to push submodule '{}'",
                    String::from_utf8_lossy(&task.path)
                )));
            }
        }
        Ok(Self::Ready(plan))
    }
}

impl Request {
    fn run<H: HashKind>(
        &self,
        parent: &Context<'_>,
        task: &mut Task<H>,
        dry: bool,
        preview: bool,
    ) -> Result<ExitStatus> {
        let cwd = task.repo.layout.worktree.clone().ok_or_else(|| Error::invalid("no submodule worktree"))?;
        let mut sink = std::io::sink();
        let child = task.open(parent)?.context(cwd, &mut sink);
        if !preview {
            if tracked(&child, &task.preview.required)? {
                if let Some(message) = task.preview.capability_error {
                    return Err(Error::invalid(message));
                }
                return Ok(ExitStatus::Success);
            }
            // An excluded ref can be created by the parent hook without changing the preview.
            super::send::check_child_exclusions::<H>(&child.repo.layout, &self.specs)?;
            eprintln!("Pushing submodule '{}'", String::from_utf8_lossy(&task.path));
        }
        let mut opts = super::upstream::defaults::<H>(&child.repo.config, &child.cwd, false)?;
        opts.dry = dry;
        opts.preview = preview;
        // Even a single URL must consume the original preflight, not start another.
        opts.multiple = true;
        opts.recursion = opts.recursion.for_child(!preview);
        opts.depth = self.depth;
        if !self.options.is_empty() {
            opts.push_options = self.options.iter().map(Vec::as_slice).collect();
        }
        super::push::<H>(
            &child,
            opts,
            self.name.as_deref(),
            self.specs.iter().map(Vec::as_slice).collect(),
            &mut super::Receipts::default(),
            Some(&mut task.preview),
            &mut task.urls,
        )
    }
}

impl<H: HashKind> Prepared<H> {
    // A parent hook may supply an excluded name. Recheck again at dispatch
    // because a later callback can remove it before the child sends.
    pub(super) fn missing_exclusion(&self, ctx: &Context<'_>) -> Result<Option<(&[u8], Error)>> {
        let specs = &self.request.specs;
        if super::send::child_exclusions(specs).next().is_some() {
            for task in &self.tasks {
                let child = task.open(ctx)?;
                if let Some(name) = super::send::missing_child_exclusion::<H>(&child.repo.layout, specs)?
                    && !task.is_tracked(child)?
                {
                    return Ok(Some((&task.path, super::send::child_source_error(name))));
                }
            }
        }
        Ok(None)
    }

    // Check mode reports every uncovered path, in gitlink order, before send-pack.
    pub(super) fn unpushed(&self, ctx: &Context<'_>) -> Result<bool> {
        use std::io::Write;

        let mut missing = Vec::new();
        for task in &self.checks {
            if !task.is_tracked(task.reopen(ctx)?)? {
                missing.push(&task.path);
            }
        }
        if missing.is_empty() {
            return Ok(false);
        }
        let mut err = std::io::stderr().lock();
        let _ = writeln!(err, "The following submodule paths contain changes that can\nnot be found on any remote:");
        for path in missing {
            let _ = err.write_all(b"  ");
            let _ = err.write_all(path);
            let _ = err.write_all(b"\n");
        }
        let _ = writeln!(
            err,
            "\nPlease try\n\n\tgit push --recurse-submodules=on-demand\n\nor cd to the path and use\n\n\tgit push\n\nto push them to a remote.\n"
        );
        Ok(true)
    }

    pub(super) fn publish(&mut self, ctx: &Context<'_>, dry: bool) -> Result<ExitStatus> {
        // Git checks tracking history after pre-push, even for --dry-run --check.
        for task in &self.checks {
            task.check(ctx)?;
        }
        // Check later siblings before the first send, then reopen each at use.
        for task in self.tasks.iter().skip(1) {
            let child = task.open(ctx)?;
            super::send::check_child_exclusions::<H>(&child.repo.layout, &self.request.specs)?;
        }
        for task in &mut self.tasks {
            if self.request.run(ctx, task, dry, false)? != ExitStatus::Success {
                eprintln!("Unable to push submodule '{}'", String::from_utf8_lossy(&task.path));
                return Ok(ExitStatus::Fatal);
            }
        }
        // A sibling hook can invalidate earlier evidence. An accepted child
        // update also need not have a matching local tracking refspec.
        if !dry && !self.tasks.is_empty() {
            self.check_coverage(ctx)?;
        }
        Ok(ExitStatus::Success)
    }

    pub(super) fn check_coverage(&self, ctx: &Context<'_>) -> Result<()> {
        for task in self.checks.iter().chain(&self.tasks) {
            task.check(ctx)?;
        }
        Ok(())
    }
}
