//! Recursive fetch is planned against private object stores. Negotiation,
//! connectivity and gitlink discovery for every descendant precede publication.
use super::{Context, ExitStatus, Options, Request, config, effects, fetch_head, receive, report, transfer, updates};
use crate::{
    revision,
    stage::Snapshot,
    submodule::children::{self, FetchLink},
};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_odb::ObjectStore;
use fori_repo::Repository;
use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsString,
    io::{self, Write},
};

mod stage;
pub(crate) use stage::Pending;
pub(crate) use stage::update::{PreparedUpdate, PublishedTarget, UpdateTarget, prepare_update};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Yes,
    Demand,
    No,
}
impl Mode {
    pub(super) fn parse(raw: Option<&[u8]>) -> Result<Self> {
        if raw.is_some_and(|s| s.eq_ignore_ascii_case(b"on-demand")) {
            return Ok(Self::Demand);
        }
        Ok(if fori_repo::config_boolean(raw)? { Self::Yes } else { Self::No })
    }
}

pub(super) fn needed<H: HashKind>(ctx: &Context<'_>, opts: &Options) -> Result<bool> {
    if opts.integrate != super::Integration::None {
        return Ok(true);
    }
    if opts.no_recurse || ctx.repo.layout.worktree.is_none() {
        return Ok(false);
    }
    let modules = ctx.repo.layout.common_dir.join("modules");
    if modules.try_exists().map_err(|e| Error::io("inspect", &modules, e))? {
        return Ok(true);
    }
    let snapshot = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    for slot in snapshot.index.slots() {
        if snapshot.index.entry(slot)?.mode == 0o160000 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn jobs(ctx: &Context<'_>, opts: &Options) -> Result<usize> {
    let config = &ctx.repo.config;
    let value = match opts.jobs {
        Some(n) => n,
        None => usize::try_from(config.integer("submodule.fetchjobs", config.integer("fetch.parallel", 1)?)?)
            .map_err(|_| Error::invalid("invalid submodule fetch jobs"))?,
    };
    Ok(if value == 0 { std::thread::available_parallelism().map_or(1, usize::from) } else { value })
}

struct Changed<H: HashKind> {
    link: FetchLink,
    at: Id<H>,
    commits: Vec<Id<H>>,
}

// Inspect intermediate commits, not just the two endpoint trees. Names,
// rather than paths, identify a submodule across a recorded rename.
fn changes<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    mut tips: Vec<Id<H>>,
    shallow: Option<&transfer::shallow::Boundary<H>>,
) -> Result<BTreeMap<Vec<u8>, Changed<H>>> {
    let existing = ctx.objects::<H>()?;
    let mut changed = BTreeMap::new();
    let mut seen = HashSet::new();
    let mut buf = Vec::new();
    while let Some(id) = tips.pop() {
        if !seen.insert(id) || existing.contains(&id)? {
            continue;
        }
        let (id, kind) = fori_history::peel(store, id, fori_history::Peel::Tags, &mut buf)?;
        if kind != ObjectKind::Commit {
            continue;
        }
        store.read(&id, &mut buf)?;
        let commit = fori_history::Commit::<H>::parse(&buf)?;
        let tree = commit.tree;
        // Git's combined diff has no changed paths at a shallow root.
        if shallow.is_some_and(|b| b.current().contains(&id)) {
            continue;
        }
        let parents = commit.parents().collect::<Vec<_>>();
        tips.extend_from_slice(&parents);
        let before = parents.first().map(|p| revision::tree(store, *p, &mut buf)).transpose()?;
        let mut cfg = None;
        fori_diff::tree_to_tree(&crate::stage::Store(store), before, Some(tree), |change| {
            let Some(item) = change.after.filter(|item| item.mode == 0o160000) else { return Ok(()) };
            let cfg = match &cfg {
                Some(c) => c,
                None => cfg.insert(children::tree_manifest(store, tree)?),
            };
            let link = FetchLink::new(ctx, cfg, change.path)?;
            let row = changed.entry(link.name.clone()).or_insert_with(|| Changed { link, at: id, commits: Vec::new() });
            row.commits.push(item.id);
            Ok(())
        })?;
    }
    Ok(changed)
}

// The task's actual options also form the reflog action. Keep the
// inherited default separate from an explicit recursion override.
fn task_args(opts: &Options, mode: Mode) -> Vec<OsString> {
    use std::os::unix::ffi::OsStringExt;
    let mut args = Vec::new();
    super::forward_options(&mut args, opts);
    args.push("--recurse-submodules-default".into());
    args.push(if mode == Mode::Yes { "yes" } else { "on-demand" }.into());
    args.push(OsString::from_vec([b"--submodule-prefix=".as_slice(), &opts.prefix].concat()));
    args
}

struct Task<H: HashKind> {
    repo: Repository,
    overrides: Vec<OsString>,
    opts: Options,
    wants: Vec<Id<H>>,
    remote: Option<Vec<u8>>,
    label: Vec<u8>,
}

impl<H: HashKind> Task<H> {
    fn context<'a>(repo: Repository, overrides: Vec<OsString>, out: &'a mut dyn Write) -> Context<'a> {
        let cwd = repo.layout.worktree.as_ref().unwrap_or(&repo.layout.git_dir).clone();
        Context {
            repo,
            cwd,
            out,
            optional_locks: false,
            overrides,
            git_dir: None,
            storage: Default::default(),
            author_env: None,
            paging: false,
        }
    }

    fn plan(self, depth: usize) -> Result<Child<H>> {
        let mut sink = io::sink();
        let mut ctx = Self::context(self.repo, self.overrides, &mut sink);
        let mut opts = self.opts;
        let strict = opts.strict_children;
        let mut wants = Vec::new();
        let pending = (|| {
            let args = task_args(&opts, opts.default_mode.unwrap_or(Mode::Demand));
            fori_core::trace::builtin("fetch", &args);
            let action = super::action(b"fetch", &args);
            let config = &ctx.repo.config;
            opts.configure(config)?;
            if config.boolean("fetch.writecommitgraph", false)? {
                return Err(Error::unsupported("recursive child fetch policy"));
            }
            let remote = config::fetch_remote(config, Some(&ctx.repo.layout), None)?;
            if !config::names(config).contains(remote.name) {
                return Err(Error::invalid("missing configured submodule remote"));
            }
            super::forced_updates(config, &mut opts, None)?;
            super::remote_policy(&ctx, &remote, &mut opts)?;
            let configured = configured_specs::<H>(config, &remote, &opts)?;
            let follow = opts.follow_head::<H>(&ctx, &remote, &[], &configured)?;
            let observed = updates::fetch_tracking(&*effects::refs::store::<H>(&ctx)?, &[], &configured, opts.tags)?;
            let mut peer = opts.open_fetch(&ctx, &remote)?;
            super::automatic_filter(config, &mut opts, &mut peer)?;
            // A leaf's second, by-ID fetch needs no descendant preflight. Run it
            // after publication, against the objects the first fetch installed.
            let late = !strict
                && !opts.dry_run
                && self.remote.as_deref() == Some(remote.name)
                && opts.filter.is_none()
                && !opts.existing_promises
                && !needed::<H>(&ctx, &opts)?;
            let required = if late {
                wants = self.wants;
                Vec::new()
            } else {
                self.wants
            };
            let request =
                Request { action: &action, opts, remote: &remote, specs: Vec::new(), configured, observed, follow };
            stage::prepare(&ctx, request, peer, required, self.remote.as_deref(), depth, None)?
                .ok_or_else(|| Error::invalid("submodule fetch rejected"))
        })();
        // A failed child cannot invalidate a verified standalone parent. Unsupported
        // operations and pull still have to fail before any publication.
        let pending = match pending {
            Err(error) if strict || matches!(error.reason(), fori_core::Reason::Unsupported(_)) => return Err(error),
            result => result,
        };
        Ok(Child {
            repo: ctx.repo,
            overrides: std::mem::take(&mut ctx.overrides),
            label: self.label,
            pending,
            wants,
            remote: self.remote,
        })
    }
}

pub(super) struct Child<H: HashKind> {
    repo: Repository,
    overrides: Vec<OsString>,
    label: Vec<u8>,
    pending: Result<Pending<H>>,
    wants: Vec<Id<H>>,
    remote: Option<Vec<u8>>,
}

impl<H: HashKind> Child<H> {
    fn publish(self, out: &mut Vec<u8>, opts: &Options, failed: &mut Vec<Vec<u8>>) -> Result<()> {
        let mut sink = io::sink();
        let ctx = Task::<H>::context(self.repo, self.overrides, &mut sink);
        if !opts.quiet {
            eprintln!("Fetching submodule {}", String::from_utf8_lossy(&self.label));
        }
        let tags = self.pending.as_ref().map_or(opts.tags, |plan| plan.opts.tags);
        match self.pending.and_then(|plan| plan.publish(&ctx, out)) {
            Ok(ExitStatus::Success) => (),
            Err(error) if opts.strict_children => return Err(error),
            Err(error) => {
                failed.push(self.label.clone());
                if !child_error(&error) {
                    return Ok(());
                }
            }
            Ok(_) => {
                failed.push(self.label);
                return Ok(());
            }
        }
        if !self.wants.is_empty()
            && let Some(name) = self.remote
            && let Err(error) = fetch_gitlinks(&ctx, &name, self.wants, opts, tags, out)
        {
            child_error(&error);
            failed.push(self.label);
        }
        Ok(())
    }
}

fn fetch_gitlinks<H: HashKind>(
    ctx: &Context<'_>,
    name: &[u8],
    ids: Vec<Id<H>>,
    parent: &Options,
    tags: super::Tags,
    out: &mut Vec<u8>,
) -> Result<()> {
    use std::os::unix::ffi::OsStringExt;
    let mut found = Vec::new();
    ctx.objects::<H>()?.probe(&ids, &mut found)?;
    let missing: Vec<_> =
        ids.into_iter().zip(found).filter(|(_, present)| !present).map(|(id, _)| id.to_string()).collect();
    if missing.is_empty() {
        return Ok(());
    }
    let mut opts = Options {
        no_recurse: true,
        prune: Some(false),
        prune_tags: Some(false),
        // Only --no-tags skips discovery. A destinationless retry must not install extra tags.
        tags: if tags == super::Tags::None { super::Tags::None } else { super::Tags::Auto },
        keep: parent.keep,
        family: parent.family,
        quiet: parent.quiet,
        no_head: parent.no_head,
        ..Default::default()
    };
    let mut args = task_args(&opts, Mode::Demand);
    args.push(OsString::from_vec(name.to_vec()));
    args.extend(missing.iter().map(OsString::from));
    fori_core::trace::builtin("fetch", &args);
    let action = super::action(b"fetch", &args);
    let specs = missing.iter().map(|id| super::Spec::fetch(id.as_bytes())).collect::<Result<_>>()?;
    let remote = config::fetch_remote(&ctx.repo.config, Some(&ctx.repo.layout), Some(name))?;
    opts.negotiation_defaults(&ctx.repo.config, &remote)?;
    let peer = opts.open_fetch(ctx, &remote)?;
    let request = Request {
        action: &action,
        opts,
        remote: &remote,
        specs,
        configured: Vec::new(),
        observed: Default::default(),
        follow: None,
    };
    let plan = stage::prepare::<H>(ctx, request, peer, Vec::new(), None, 0, None)?
        .ok_or_else(|| Error::invalid("submodule fetch rejected"))?;
    plan.publish(ctx, out)?;
    Ok(())
}

fn child_error(error: &Error) -> bool {
    use fori_core::Reason;
    use std::io::ErrorKind;
    // Git fetch-pack.c and index-pack.c: diagnostics for incomplete pack input.
    match error.reason() {
        Reason::Io { action: "communicate with", source, .. } if source.kind() == ErrorKind::UnexpectedEof => {
            eprintln!("fetch-pack: unexpected disconnect while reading sideband packet\nfatal: early EOF");
        }
        Reason::Io { action: "receive pack", source, .. } if source.kind() == ErrorKind::StorageFull => {
            eprintln!("fatal: write error: No space left on device");
        }
        Reason::Io { action: "create", path, source }
            if source.kind() == ErrorKind::PermissionDenied
                && path.file_name().is_some_and(|s| s.as_encoded_bytes().starts_with(b"tmp_fori_")) =>
        {
            eprintln!(
                "fatal: Unable to create temporary file '{}': Permission denied",
                path.with_file_name("tmp_pack_XXXXXX").display()
            );
        }
        _ => {
            eprintln!("fatal: {error}");
            return false;
        }
    }
    eprintln!("fatal: fetch-pack: invalid index-pack output");
    true
}

fn children<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    tips: Vec<Id<H>>,
    shallow: Option<&transfer::shallow::Boundary<H>>,
    opts: &Options,
    depth: usize,
) -> Result<Vec<Child<H>>> {
    if opts.no_recurse {
        return Ok(Vec::new());
    }
    if depth >= 32 {
        return Err(Error::unsupported("submodule fetch depth"));
    }
    let image = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let cfg = children::fetch_manifest(ctx, &image)?;
    let mut changed = changes(ctx, store, tips, shallow)?;
    let mut links = Vec::new();
    let mut seen = HashSet::new();
    // An absorbed repository may still have an index after its worktree
    // vanished. Such children come from the incoming commit, not that stale
    // index (which may describe a completely different branch).
    for slot in image.index.slots().take(if ctx.repo.layout.worktree.is_some() { usize::MAX } else { 0 }) {
        let entry = image.index.entry(slot)?;
        if entry.mode != 0o160000 {
            continue;
        }
        let link = FetchLink::new(ctx, &cfg, entry.path)?;
        if seen.insert(link.name.clone()) {
            let commits = changed.remove(&link.name).map_or_else(Vec::new, |row| row.commits);
            links.push((link, commits, None));
        }
    }
    links.extend(changed.into_values().map(|row| (row.link, row.commits, Some(row.at))));
    let mut tasks = Vec::new();
    for (link, mut wants, at) in links {
        let mode = match (opts.recursion, link.policy.as_deref()) {
            (Some(mode), _) => mode,
            (_, Some(v)) => Mode::parse(Some(v))?,
            _ => opts.default_mode.unwrap_or(Mode::Demand),
        };
        if mode == Mode::No || mode == Mode::Demand && wants.is_empty() {
            continue;
        }
        let Some(repo) = link.open(ctx, at.is_none())? else { continue };
        if repo.layout.format != H::FORMAT {
            return Err(Error::unsupported("submodule fetch object format"));
        }
        if !wants.is_empty() {
            // submodule.c passes each missing gitlink once, in object ID order.
            wants.sort_unstable();
            wants.dedup();
            let objects = ObjectStore::<H>::open(
                &repo.layout.objects_dir,
                &fori_odb::StoreOptions { alternates: repo.layout.alternates.clone(), ..Default::default() },
            )?;
            let mut present = Vec::new();
            objects.probe(&wants, &mut present)?;
            let mut present = present.into_iter();
            wants.retain(|_| !present.next().unwrap_or(false));
            if wants.is_empty() && (mode == Mode::Demand || at.is_some()) {
                continue;
            }
        }
        let remote = if wants.is_empty() {
            None
        } else {
            use std::os::unix::ffi::OsStringExt;
            fori_core::trace::builtin(
                "submodule--helper",
                &["get-default-remote".into(), OsString::from_vec(link.path.clone())],
            );
            Some(link.remote(ctx, &repo)?.to_vec())
        };
        let mut label = [opts.prefix.as_slice(), &link.path].concat();
        let prefix = [label.as_slice(), b"/"].concat();
        if let Some(id) = at {
            label.extend_from_slice(b" at commit ");
            label.extend_from_slice(revision::abbreviated(
                store,
                id,
                &id.hex(),
                revision::minimum(&ctx.repo.config, store)?,
            )?);
        }
        let child = Options {
            family: opts.family,
            recursion: opts.forward_recursion(&ctx.repo.config),
            default_mode: Some(mode),
            strict_children: opts.strict_children,
            prune: opts.prune,
            prune_tags: opts.prune_tags,
            tags: opts.tags,
            force: opts.force,
            keep: opts.keep,
            update_head: opts.update_head,
            quiet: opts.quiet,
            verbose: opts.verbose,
            dry_run: opts.dry_run,
            no_head: opts.no_head || opts.dry_run,
            prefix,
            ..Default::default()
        };
        tasks.push(Task { repo, overrides: ctx.overrides.clone(), opts: child, wants, remote, label });
    }
    let parallel = jobs(ctx, opts)?;
    fori_core::trace::parallel(parallel);
    let mut planned = Vec::with_capacity(tasks.len());
    let mut tasks = tasks.into_iter();
    while tasks.len() > 0 {
        if parallel == 1 || tasks.len() == 1 {
            if let Some(task) = tasks.next() {
                planned.push(task.plan(depth + 1)?);
            }
        } else {
            std::thread::scope(|scope| -> Result<()> {
                let workers = tasks
                    .by_ref()
                    .take(parallel.min(32))
                    .map(|task| scope.spawn(move || task.plan(depth + 1)))
                    .collect::<Vec<_>>();
                for worker in workers {
                    planned.push(worker.join().map_err(|_| Error::invalid("submodule fetch worker stopped"))??);
                }
                Ok(())
            })?;
        }
    }
    Ok(planned)
}

fn configured_specs<'a, H: HashKind>(
    config: &'a fori_repo::Config,
    remote: &'a config::Remote<'a>,
    opts: &Options,
) -> Result<Vec<super::Spec<'a>>> {
    let mut configured =
        remote.field(config, b".fetch")?.into_iter().map(super::explicit_spec::<H>).collect::<Result<Vec<_>>>()?;
    if opts.prune_tags == Some(true) {
        configured.push(super::Spec::fetch(b"refs/tags/*:refs/tags/*")?);
    }
    Ok(configured)
}

/// --multiple must not truncate FETCH_HEAD or print the first remote
/// until every child of every selected remote has been checked.
pub(super) fn multiple<H: HashKind>(
    ctx: &mut Context<'_>,
    opts: &Options,
    names: &[OsString],
    inherited: Option<&[u8]>,
    jobs: usize,
    mut receipt: Option<&mut Vec<u8>>,
) -> Result<ExitStatus> {
    use std::os::unix::ffi::OsStrExt;
    let plan = |ctx: &mut Context<'_>, name: &OsString, serial: Option<&stage::Serial<H>>| {
        let config = &ctx.repo.config;
        let remote = config::fetch_remote(config, Some(&ctx.repo.layout), Some(name.as_bytes()))?;
        // Staging bypasses the child argument parser. Copy only child_args
        // options and the display/recursion defaults resolved from config.
        let mut child = Options {
            append: true,
            no_auto_gc: true,
            server: opts.server.clone(),
            family: opts.family,
            dry_run: opts.dry_run,
            prune: opts.prune,
            prune_tags: opts.prune_tags,
            update_head: opts.update_head,
            force: opts.force,
            keep: opts.keep,
            recursion: opts.recursion,
            default_mode: opts.default_mode,
            no_recurse: opts.no_recurse,
            tags: opts.tags,
            verbose: opts.verbose.min(2),
            quiet: opts.quiet,
            no_head: opts.no_head,
            porcelain: opts.porcelain,
            compact: opts.compact,
            skip_forced_check: opts.skip_forced_check,
            warn_forced: opts.warn_forced,
            strict_children: opts.strict_children,
            ..Options::default()
        };
        super::remote_policy(ctx, &remote, &mut child)?;
        let configured = configured_specs::<H>(config, &remote, &child)?;
        let mut args = super::child_args(opts, jobs > 1);
        args.push(name.clone());
        let action = super::action(b"fetch", &args);
        let follow = child.follow_head::<H>(ctx, &remote, &[], &configured)?;
        let observed = updates::fetch_tracking(&*effects::refs::store::<H>(ctx)?, &[], &configured, child.tags)?;
        let mut peer = child.open_fetch(ctx, &remote)?;
        super::automatic_filter(config, &mut child, &mut peer)?;
        let request = Request {
            follow,
            observed,
            action: inherited.unwrap_or(&action),
            opts: child,
            remote: &remote,
            specs: Vec::new(),
            configured,
        };
        stage::prepare(ctx, request, peer, Vec::new(), None, 0, serial)
    };
    // A serial Git child can see the preceding child's objects. Keep that
    // visibility private until every plan succeeds. Parallel peers never share.
    let results = if jobs == 1 {
        let mut results = Vec::with_capacity(names.len());
        let mut serial = stage::Serial::default();
        for (i, name) in names.iter().enumerate() {
            let result = plan(ctx, name, Some(&serial));
            if let Ok(Some(pending)) = &result {
                serial.remember(pending);
            }
            results.push((i, result));
        }
        results
    } else {
        super::parallel::remotes(ctx, names, jobs, |ctx, name| plan(ctx, name, None))?
    };
    let mut plans = Vec::new();
    for (i, result) in results {
        match result {
            Ok(Some(mut plan)) => {
                plan.opts.append = opts.append || !plans.is_empty();
                plans.push(plan);
            }
            Ok(None) => super::parallel::failure(&names[i], 1, jobs > 1),
            Err(error) if matches!(error.reason(), fori_core::Reason::Unsupported(_)) => return Err(error),
            Err(error) => {
                eprintln!("fatal: {error}");
                super::parallel::failure(&names[i], 128, jobs > 1);
            }
        }
    }
    if plans.len() != names.len() {
        return Ok(ExitStatus::Failure);
    }
    let mut out = Vec::new();
    if !opts.quiet {
        for name in names {
            ctx.line(&[b"Fetching ".as_slice(), name.as_bytes()].concat())?;
        }
    }
    let mut status = ExitStatus::Success;
    for plan in plans {
        if plan.publish_recorded(ctx, &mut out, receipt.as_deref_mut())? != ExitStatus::Success {
            status = ExitStatus::Failure;
        }
    }
    ctx.out.write_all(&out).map_err(crate::output_error)?;
    Ok(status)
}

pub(super) fn fetch<H: HashKind>(
    ctx: &Context<'_>,
    request: Request<'_, H>,
    peer: transfer::source::Peer,
    out: &mut Vec<u8>,
    pull: &mut super::PullFetch<H>,
) -> Result<ExitStatus> {
    let clear = !request.opts.dry_run && !request.opts.no_head && !request.opts.append;
    let url = &request.remote.url;
    let Some(pending) = stage::prepare::<H>(ctx, request, peer, Vec::new(), None, 0, None)? else {
        if clear {
            super::fetch_head::<H>(ctx, &[], url, false)?;
        }
        return Ok(ExitStatus::Failure);
    };
    if pending.replay.is_some() {
        pull.deferred = Some(pending);
    } else {
        return pending.publish_recorded(ctx, out, pull.receipt.as_mut());
    }
    Ok(ExitStatus::Success)
}
