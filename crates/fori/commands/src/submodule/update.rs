//! Inspect all selected repositories before moving a checkout. At present
//! the switch driver preflights one transition, not a group of them.
use super::{
    Selection, foreach,
    fresh::{Fresh, Request},
    mapping,
};
use crate::{
    Context, ExitStatus,
    fetch::submodules::{PreparedUpdate, UpdateTarget, prepare_update},
    output_error, rev_parse, revision, sparse_checkout, switch,
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Reason, Result, Sha1, Sha256};
use fori_repo::Repository;
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::PathBuf,
};

#[derive(Clone, Copy)]
enum Strategy {
    Checkout,
    Merge,
    Rebase,
}

#[derive(Default)]
struct Options {
    quiet: bool,
    force: bool,
    strategy: Option<Strategy>,
    filter: Option<fori_net::protocol::BlobFilter>,
    recursive: bool,
    init: bool,
    remote: bool,
    no_fetch: bool,
    jobs: Option<usize>,
}
enum Destination<H: HashKind> {
    Local(Id<H>),
    Fetch(UpdateTarget<H>),
}
struct Move<H: HashKind> {
    repo: Repository,
    dir: PathBuf,
    head: Option<Id<H>>,
    target: Destination<H>,
    display: Vec<u8>,
}
struct Plan<H: HashKind> {
    opts: Options,
    change: Option<Move<H>>,
    clones: Vec<Fresh<H>>,
    register: bool,
    warnings: Vec<u8>,
}

fn jobs(value: &[u8]) -> Result<usize> {
    let n = std::str::from_utf8(value)
        .ok()
        .and_then(|v| v.parse::<i32>().ok())
        .ok_or_else(|| Error::invalid("invalid submodule jobs"))?;
    usize::try_from(n).map_err(|_| Error::invalid("'--jobs' cannot be negative"))
}

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString], quiet: bool) -> Result<ExitStatus> {
    let mut opts = Options { quiet, ..Default::default() };
    let mut iter = args.iter();
    while let Some(arg) = iter.as_slice().first() {
        match arg.as_bytes() {
            b"--" => {
                iter.next();
                break;
            }
            b"--quiet" | b"-q" => opts.quiet = true,
            b"--force" | b"-f" => opts.force = true,
            b"--checkout" => opts.strategy = Some(Strategy::Checkout),
            b"--merge" => opts.strategy = Some(Strategy::Merge),
            b"--rebase" => opts.strategy = Some(Strategy::Rebase),
            b"--recursive" => opts.recursive = true,
            b"--init" => opts.init = true,
            a if a.starts_with(b"--filter=") => opts.filter = Some(crate::transfer::receive::blob_filter(&a[9..])?),
            b"--filter" => {
                iter.next();
                let Some(value) = iter.next() else { return Ok(ExitStatus::Usage) };
                opts.filter = Some(crate::transfer::receive::blob_filter(value.as_bytes())?);
                continue;
            }
            b"--jobs" | b"-j" => {
                iter.next();
                let Some(value) = iter.next() else { return Ok(ExitStatus::Usage) };
                opts.jobs = Some(jobs(value.as_bytes())?);
                continue;
            }
            [b'-', b'j', n @ ..] | [b'-', b'-', b'j', b'o', b'b', b's', b'=', n @ ..] => opts.jobs = Some(jobs(n)?),
            b"--remote" => opts.remote = true,
            b"--no-fetch" | b"-N" => opts.no_fetch = true,
            a if a.starts_with(b"-") => return Err(Error::unsupported("submodule update option")),
            _ => break,
        }
        iter.next();
    }
    if opts.filter.is_some() && !opts.init {
        eprintln!("usage: git submodule update --init --filter=<filter-spec> [--] [<path>...]");
        return Ok(ExitStatus::Usage);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, opts, iter.as_slice()),
        Format::Sha256 => execute::<Sha256>(ctx, opts, iter.as_slice()),
    }
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, opts: Options, paths: &[OsString]) -> Result<ExitStatus> {
    let mut plan = Plan::<H> { opts, change: None, clones: Vec::new(), register: false, warnings: Vec::new() };
    plan.visit(ctx, paths, 0)?;
    if plan.change.is_some() && !plan.clones.is_empty() {
        return Err(Error::unsupported("mixed submodule update and clone"));
    }
    if plan.register {
        if plan.change.is_some() {
            return Err(Error::unsupported("submodule registration with checkout"));
        }
        let mut listing = super::status::Listing { quiet: plan.opts.quiet, ..Default::default() };
        super::execute::<H>(ctx, super::Operation::Init, &mut listing, paths, 0)?;
    }
    let top = ctx.cwd.clone();
    for clone in plan.clones {
        clone.install(ctx, plan.opts.quiet, true, &top, plan.opts.filter)?;
    }
    if let Some(change) = plan.change {
        let Move { repo, dir, head, target, display } = change;
        let mut child = Context {
            repo,
            cwd: dir,
            out: &mut *ctx.out,
            optional_locks: ctx.optional_locks,
            overrides: ctx.overrides.clone(),
            git_dir: None,
            storage: Default::default(),
            author_env: None,
            paging: false,
        };
        let target = match target {
            Destination::Local(id) => id,
            Destination::Fetch(request) => {
                // Keep the fetched objects private until checkout has inspected
                // the new tree. A current --remote still updates tracking refs.
                if child.repo.config.boolean("submodule.recurse", false)? {
                    return Err(Error::unsupported("recursive submodule update fetch"));
                }
                let before = head.ok_or_else(|| Error::unsupported("submodule fetch on unborn branch"))?;
                let pending: PreparedUpdate<H> = prepare_update(&child, request)?;
                let id = pending.target();
                let checkout = plan.opts.force || before != id;
                if checkout {
                    child.repo.layout.alternates.push(pending.objects().to_owned());
                    let objects = child.objects::<H>()?;
                    switch::check_submodule_update(&child, &objects, before, id, plan.opts.force)?;
                    child.repo.layout.alternates.pop();
                }
                if revision::head::<H>(&child.repo.layout)?.id != head {
                    return Err(Error::invalid("submodule HEAD changed during fetch"));
                }
                pending.publish(&mut child)?;
                if !checkout {
                    io::stderr().write_all(&plan.warnings).map_err(output_error)?;
                    return Ok(ExitStatus::Success);
                }
                id
            }
        };
        let mut args = vec![OsString::from("-q"), OsString::from("--detach")];
        if plan.opts.force {
            args.push("-f".into());
        }
        args.push(target.to_string().into());
        let status = switch::checkout(&mut child, &args)?;
        if status != ExitStatus::Success {
            let _ = writeln!(
                io::stderr(),
                "fatal: Unable to checkout '{target}' in submodule path '{}'",
                String::from_utf8_lossy(&display)
            );
            return Ok(status);
        }
        if !plan.opts.quiet {
            ctx.out
                .write_all(b"Submodule path '")
                .and_then(|()| ctx.out.write_all(&display))
                .and_then(|()| writeln!(ctx.out, "': checked out '{target}'"))
                .map_err(output_error)?;
        }
    }
    io::stderr().write_all(&plan.warnings).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

impl<H: HashKind> Plan<H> {
    fn missing(&mut self, display: &[u8], explicit: bool) {
        if explicit {
            self.warnings.extend_from_slice(b"Submodule path '");
            self.warnings.extend_from_slice(display);
            self.warnings.extend_from_slice(b"' not initialized\nMaybe you want to use 'update --init'?\n");
        }
    }
    fn visit(&mut self, ctx: &Context<'_>, paths: &[OsString], depth: u8) -> Result<()> {
        if depth >= 32 {
            return Err(Error::invalid("submodule recursion too deep"));
        }
        let root = ctx.root()?;
        let (image, _) = sparse_checkout::read_expanded::<H>(ctx)?;
        let cfg = mapping::load(ctx, &image)?;
        let modules = mapping::by_path(&cfg)?;
        let mut selection = Selection::new(ctx, paths)?;
        let mut pending = Vec::new();
        for slot in image.index.slots() {
            let entry = image.index.entry(slot)?;
            if !selection.selected(entry.path)? || entry.mode != 0o160000 {
                continue;
            }
            if entry.stage != 0 {
                return Err(Error::unsupported("update unmerged submodule"));
            }
            let dir = mapping::directory(root, entry.path)?;
            let display = rev_parse::relative(&ctx.cwd, &dir);
            let Some(module) = modules.get(entry.path) else {
                if self.opts.init {
                    return Err(Error::invalid(format!(
                        "No url found for submodule path '{}' in .gitmodules",
                        String::from_utf8_lossy(&display)
                    )));
                }
                self.missing(&display, !paths.is_empty());
                continue;
            };
            let name = std::str::from_utf8(module.name).map_err(|_| Error::unsupported("non-UTF-8 submodule name"))?;
            let key = format!("submodule.{name}");
            let config = &ctx.repo.config;
            let mut active = selection.active(ctx, module.name, entry.path)?;
            let known = config.get(&format!("{key}.url"));
            let update = config.get(&format!("{key}.update"));
            if self.opts.init
                && (!paths.is_empty() || selection.active_paths.is_none() || active)
                && (!active || known.is_none() || (module.update.is_some() && update.is_none()))
            {
                if depth != 0 {
                    return Err(Error::unsupported("nested submodule registration"));
                }
                if known.is_none() && module.url.is_none() {
                    return Err(Error::invalid(format!(
                        "No url found for submodule path '{}' in .gitmodules",
                        String::from_utf8_lossy(&display)
                    )));
                }
                self.register = true;
                active = true;
            }
            let strategy = match (self.opts.strategy, update.or(module.update)) {
                (Some(strategy), _) => strategy,
                (_, Some(b"none")) => {
                    self.warnings.extend_from_slice(b"Skipping submodule '");
                    self.warnings.extend_from_slice(&display);
                    self.warnings.extend_from_slice(b"'\n");
                    continue;
                }
                (_, Some(b"merge")) => Strategy::Merge,
                (_, Some(b"rebase")) => Strategy::Rebase,
                (_, Some(b"checkout") | None) => Strategy::Checkout,
                _ => return Err(Error::unsupported("custom submodule update strategy")),
            };
            if !active {
                self.missing(&display, !paths.is_empty());
                continue;
            }
            if known.or(module.url).is_none() {
                return Err(Error::invalid(format!("cannot clone submodule '{name}' without a URL")));
            }
            if foreach::populated(&ctx.repo, root, entry.path, module.name)?.is_none() {
                if depth != 0 || self.opts.remote || self.opts.recursive && !self.opts.init {
                    return Err(Error::unsupported("nested or remote initial checkout"));
                }
                let source = match known {
                    Some(value) => std::borrow::Cow::Borrowed(value),
                    None => {
                        super::url::resolve(ctx, module.url.ok_or_else(|| Error::invalid("missing submodule URL"))?)?
                    }
                };
                pending.push((entry.path, module.name, source, entry.id));
                continue;
            }
            // Git checks out a newly cloned gitlink even for merge/rebase:
            // there is no local history to integrate until the next update.
            if !matches!(strategy, Strategy::Checkout) {
                return Err(Error::unsupported("merge or rebase in a populated submodule"));
            }
            let repo = Repository::discover_child(&dir, &ctx.overrides)?;
            if repo.layout.format != H::FORMAT
                || repo.layout.worktree.as_deref() != Some(&dir)
                || repo.layout.common_dir != repo.layout.git_dir
                || Repository::resolve_child_git_dir(&dir)?.as_ref() != Some(&repo.layout.git_dir)
            {
                return Err(Error::invalid("unexpected submodule repository"));
            }
            let head = revision::head::<H>(&repo.layout)?.id;
            let target = if self.opts.remote {
                let branch_key = format!("{key}.branch");
                let branch = config.get(&branch_key).or_else(|| cfg.get(&branch_key)).unwrap_or(b"HEAD");
                let inherited;
                let branch = if branch == b"." {
                    inherited = revision::head::<H>(&ctx.repo.layout)?.name;
                    inherited.strip_prefix(b"refs/heads/").ok_or_else(||Error::invalid(format!("Submodule ({name}) branch configured to inherit branch from superproject, but the superproject is not on any branch")))?
                } else {
                    branch
                };
                let remote = super::remote::name(ctx, &repo, module.url)?;
                if !self.opts.no_fetch {
                    if self.opts.recursive || self.change.is_some() {
                        return Err(Error::unsupported("multiple or recursive submodule transitions"));
                    }
                    let request = UpdateTarget::Remote { remote: remote.to_vec(), branch: branch.to_vec() };
                    self.change = Some(Move { repo, dir, head, target: Destination::Fetch(request), display });
                    continue;
                }
                let full = [b"refs/remotes/".as_slice(), remote, b"/", branch].concat();
                revision::refs::<H>(&repo.layout)?.resolve(fori_refs::RefName::new(&full)?)?.id.ok_or_else(|| {
                    Error::invalid(format!(
                        "Unable to find {} revision in submodule path '{}'",
                        String::from_utf8_lossy(&full),
                        String::from_utf8_lossy(entry.path)
                    ))
                })?
            } else {
                entry.id
            };
            if self.opts.force || head != Some(target) {
                if self.opts.recursive || self.change.is_some() {
                    return Err(Error::unsupported("multiple or recursive submodule transitions"));
                }
                let mut sink = io::sink();
                let child = Context {
                    repo,
                    cwd: dir.clone(),
                    out: &mut sink,
                    optional_locks: false,
                    overrides: ctx.overrides.clone(),
                    git_dir: None,
                    storage: Default::default(),
                    author_env: None,
                    paging: false,
                };
                let target = match child.objects::<H>()?.header(&target) {
                    Ok((ObjectKind::Commit, _)) => Destination::Local(target),
                    Ok(_) => return Err(Error::invalid("submodule target is not a commit")),
                    Err(e) if matches!(e.reason(), Reason::Missing(_)) => {
                        if self.opts.no_fetch {
                            return Err(Error::unsupported("submodule update requires fetch"));
                        }
                        Destination::Fetch(UpdateTarget::Pinned(target))
                    }
                    Err(e) => return Err(e),
                };
                self.change = Some(Move { repo: child.repo, dir, head, target, display });
            } else if self.opts.recursive {
                let mut sink = io::sink();
                let child = Context {
                    repo,
                    cwd: ctx.cwd.clone(),
                    out: &mut sink,
                    optional_locks: false,
                    overrides: ctx.overrides.clone(),
                    git_dir: None,
                    storage: Default::default(),
                    author_env: None,
                    paging: false,
                };
                self.visit(&child, &[], depth + 1)?;
            }
        }
        selection.finish()?;
        if depth == 0 {
            let limit = match self.opts.jobs {
                Some(n) => n,
                None => {
                    let key = "submodule.fetchjobs";
                    let source = if ctx.repo.config.raw(key).is_some() { &ctx.repo.config } else { &cfg };
                    usize::try_from(source.integer(key, 1)?)
                        .map_err(|_| Error::invalid("invalid submodule.fetchJobs"))?
                }
            };
            let width = if limit == 0 { std::thread::available_parallelism().map_or(1, usize::from) } else { limit };
            let requests = pending
                .iter()
                .map(|&(path, name, ref source, target)| Request { path, name, source, target })
                .collect();
            self.clones = Fresh::batch(ctx, requests, self.opts.recursive, width)?;
        }
        Ok(())
    }
}
