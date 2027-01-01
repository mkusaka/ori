//! Inspect all selected repositories before moving a checkout.
use super::{
    Selection, display_path, foreach,
    fresh::{Fresh, Parent, Request},
    mapping,
    options::{integer, usage},
};
use crate::{
    Context, ExitStatus,
    fetch::submodules::{PreparedUpdate, PublishedTarget, UpdateTarget, prepare_update},
    output_error, revision, sparse_checkout, switch,
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Reason, Result, Sha1, Sha256};
use fori_repo::Repository;
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::PathBuf,
};

mod batch;
mod recursive;

#[derive(Clone)]
enum Strategy {
    Checkout,
    Merge,
    Rebase,
    Command(OsString),
}

#[derive(Default)]
struct Options {
    quiet: bool,
    super_prefix: Vec<u8>,
    force: bool,
    strategy: Option<Strategy>,
    clone: crate::clone::modules::Policy,
    references: crate::clone::modules::References,
    recursive: bool,
    init: bool,
    remote: bool,
    no_fetch: bool,
    ignore_shallow: bool,
    single: Option<bool>,
    jobs: Option<usize>,
}

impl Options {
    fn relative_pools(&self) -> bool {
        self.recursive && self.references.paths.iter().any(|p| p.is_relative())
    }

    fn bind_pools<H: HashKind>(&self, ctx: &Context<'_>, plans: &mut [Fresh<H>]) -> Result<()> {
        if self.relative_pools() {
            Fresh::bind_pools(plans, ctx, ctx.root()?, self.clone, &self.references)?;
        }
        Ok(())
    }

    fn listing(&self) -> super::status::Listing {
        super::status::Listing { quiet: self.quiet, super_prefix: self.super_prefix.clone(), ..Default::default() }
    }
}

enum Destination<H: HashKind> {
    Blocked,
    Local(Id<H>),
    Fetch(UpdateTarget<H>),
}
struct Move<H: HashKind, T = Destination<H>> {
    repo: Repository,
    dir: PathBuf,
    head: Option<Id<H>>,
    checkout: batch::Checkout<H>,
    target: T,
    display: Vec<u8>,
}
#[derive(Default)]
struct Initial<H: HashKind> {
    register: bool,
    clones: Vec<Fresh<H>>,
    inputs: Option<(crate::stage::Snapshot<H>, fori_repo::Config)>,
}

struct Nested<H: HashKind> {
    repo: Repository,
    checkout: batch::Checkout<H>,
    path: Vec<u8>,
    head: Id<H>,
    initial: Initial<H>,
}

struct Plan<H: HashKind> {
    opts: Options,
    changes: Vec<Move<H>>,
    strategy: Option<Strategy>,
    nested: Vec<Nested<H>>,
    descendants: recursive::Groups<H>,
    warnings: Vec<u8>,
    parents: Vec<recursive::Scope<H>>,
    last_blocked: Option<usize>,
}

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString], quiet: bool) -> Result<ExitStatus> {
    let mut opts = Options { quiet, ..Default::default() };
    // git-submodule collects one value per option, then invokes the helper in fixed order.
    let mut storage = b"files".as_slice();
    let (mut refs, mut reference, mut filter, mut depth, mut jobs) = (None, None, None, None, None);
    let mut iter = args.iter();
    while let Some(arg) = iter.as_slice().first().filter(|a| a.as_bytes().starts_with(b"-")) {
        if arg == "--" {
            iter.next();
            break;
        }
        match arg.as_bytes() {
            b"--quiet" | b"-q" => opts.quiet = true,
            b"--verbose" | b"-v" => opts.quiet = false,
            b"--force" | b"-f" => opts.force = true,
            b"--checkout" => opts.strategy = Some(Strategy::Checkout),
            b"--merge" | b"-m" => {
                if !matches!(opts.strategy, Some(Strategy::Checkout)) {
                    opts.strategy = Some(Strategy::Merge);
                }
            }
            b"--rebase" | b"-r" => {
                if opts.strategy.is_none() {
                    opts.strategy = Some(Strategy::Rebase);
                }
            }
            b"--recursive" => opts.recursive = true,
            b"--single-branch" | b"--no-single-branch" => opts.single = Some(arg == "--single-branch"),
            b"--init" | b"-i" | b"--require-init" => opts.init = true,
            b"--recommend-shallow" | b"--no-recommend-shallow" => opts.ignore_shallow = arg == "--no-recommend-shallow",
            b"--dissociate" => opts.references.dissociate = true,
            [b'-', b'j', n @ ..] if !n.is_empty() => jobs = Some(("switch `j'", n)),
            b"--progress" => opts.clone.progress = true,
            b"--remote" => opts.remote = true,
            b"--no-fetch" | b"-N" => opts.no_fetch = true,
            a => {
                let mut pair = a.splitn(2, |&c| c == b'=');
                let key = pair.next().unwrap_or_default();
                let value = match pair.next() {
                    Some(value) => value,
                    None => {
                        iter.next();
                        let Some(value) = iter.as_slice().first().filter(|v| !v.is_empty()) else { return usage() };
                        value.as_bytes()
                    }
                };
                match key {
                    b"--reference" => reference = Some(value),
                    b"--ref-storage-format" | b"--ref-format" => refs = Some(value),
                    b"--object-storage-format" => storage = value,
                    b"--filter" => filter = Some(value),
                    b"--depth" => depth = Some(value),
                    b"--jobs" | b"-j" => jobs = Some(("option `jobs'", value)),
                    _ => return usage(),
                }
            }
        }
        iter.next();
    }
    if let Some(path) = reference {
        opts.references.paths.push(PathBuf::from(std::ffi::OsStr::from_bytes(path)));
    }
    if let Some(value) = depth {
        let Some(n) = integer("option `depth'", value) else { return Ok(ExitStatus::Usage) };
        opts.clone.depth =
            std::num::NonZeroU32::new(u32::try_from(n).map_err(|_| Error::invalid("depth must be a positive number"))?);
    }
    if let Some((label, value)) = jobs {
        let Some(n) = integer(label, value) else { return Ok(ExitStatus::Usage) };
        opts.jobs = Some(usize::try_from(n).map_err(|_| Error::invalid("'--jobs' cannot be negative"))?);
    }
    super::options::filter(&mut opts.clone.filter, filter)?;
    finish(ctx, opts, iter.as_slice(), refs, storage)
}

const USAGE: &str = "usage: git submodule [--quiet] update [--init [--filter=<filter-spec>]] [--remote] [-N|--no-fetch] [-f|--force] [--checkout|--merge|--rebase] [--[no-]recommend-shallow] [--reference <repository>] [--recursive] [--[no-]single-branch] [--] [<path>...]

    -f, --[no-]force      force checkout updates
    -i, --[no-]init       initialize uninitialized submodules before update
    --[no-]remote         use SHA-1 of submodule's remote tracking branch
    --[no-]recursive      traverse submodules recursively
    -N, --no-fetch        don't fetch new objects from the remote site
    --fetch               opposite of --no-fetch
    --[no-]checkout       use the 'checkout' update strategy (default)
    -m, --[no-]merge      use the 'merge' update strategy
    -r, --[no-]rebase     use the 'rebase' update strategy
    --[no-]reference <repo>
                          reference repository
    --[no-]ref-storage-format <format>
                          specify the reference storage format to use
    --[no-]object-storage-format <format>
                          specify the object storage format to use
    --[no-]dissociate     use --reference only while cloning
    --[no-]depth <n>      create a shallow clone truncated to the specified number of revisions
    -j, --[no-]jobs <n>   parallel jobs
    --[no-]recommend-shallow
                          whether the initial clone should follow the shallow recommendation
    -q, --[no-]quiet      don't print cloning progress
    --[no-]progress       force cloning progress
    --[no-]require-init   disallow cloning into non-empty directory, implies --init
    --[no-]single-branch  clone only one branch, HEAD or --branch
    --[no-]filter <args>  object filtering\n\n";

// Unlike the script, the helper parses each occurrence in order, even after a path.
pub(super) fn direct(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    use crate::options::{Argument, Flags, long_option, no_value};
    const NAMES: &[&[u8]] = &[
        b"super-prefix",
        b"force",
        b"init",
        b"remote",
        b"recursive",
        b"fetch",
        b"checkout",
        b"merge",
        b"rebase",
        b"reference",
        b"ref-format",
        b"object-storage-format",
        b"dissociate",
        b"depth",
        b"jobs",
        b"recommend-shallow",
        b"quiet",
        b"progress",
        b"require-init",
        b"single-branch",
        b"filter",
    ];
    // Typo suggestions use declared names, except that -j consumes the rest of its word first.
    let typos: Vec<_> = NAMES
        .iter()
        .copied()
        .filter(|&n| n != b"fetch" && n != b"jobs")
        .chain([b"no-fetch".as_slice(), b"ref-storage-format"])
        .collect();
    let mut flags = Flags::with_dash_operand(args);
    let mut opts = Options::default();
    let mut paths = Vec::new();
    let (mut refs, mut storage, mut jobs, mut depth) = (None, b"files".as_slice(), None, 0);
    let mut require_init = false;
    loop {
        if flags.path_typo(&typos) {
            return Ok(ExitStatus::Usage);
        }
        let arg = match flags.next_with_end_of_options() {
            None => break,
            Some(Argument::Operand(path)) => {
                paths.push(path.clone());
                continue;
            }
            Some(Argument::Flag(arg)) => arg,
        };
        let mut attached = None;
        let (name, on): (&[u8], bool) = match arg {
            b"h" | b"--help" | b"--help-all" => {
                if arg == b"--help-all" {
                    let full = USAGE.replace("    -f,", "    --[no-]super-prefix <prefix>\n                          prefixed path to initial superproject\n    -f,")
                        .replace("    --[no-]object-storage", "    --[no-]ref-format <format>\n                          alias of --ref-storage-format\n    --[no-]object-storage");
                    ctx.out.write_all(full.as_bytes()).map_err(output_error)?;
                } else {
                    ctx.out.write_all(USAGE.as_bytes()).map_err(output_error)?;
                }
                return Ok(ExitStatus::Success);
            }
            b"q" => (b"quiet", true),
            b"f" => (b"force", true),
            b"i" => (b"init", true),
            b"N" => (b"fetch", false),
            b"m" => (b"merge", true),
            b"r" => (b"rebase", true),
            b"j" => (b"jobs", true),
            [b'-', b'-', long @ ..] => {
                let mut parts = long.splitn(2, |&c| c == b'=');
                let key = parts.next().unwrap_or_default();
                attached = parts.next();
                // Git declares no-fetch, so its positive spelling negates the declared option.
                if key == b"f"
                    && !std::env::var_os("GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS")
                        .map(|v| fori_repo::config_boolean(Some(v.as_bytes())))
                        .transpose()?
                        .unwrap_or(false)
                {
                    eprint!(
                        "error: ambiguous option: {} (could be --no-no-fetch or --filter)\n{USAGE}",
                        String::from_utf8_lossy(long)
                    );
                    return Ok(ExitStatus::Usage);
                }
                // Count the hidden ref-format alias and its target as a single candidate.
                let prefix = key.strip_prefix(b"no-").unwrap_or(key);
                let names: &[&[u8]] = if prefix.starts_with(b"ref-s") {
                    &[b"ref-storage-format"]
                } else if prefix.starts_with(b"no-") {
                    &[b"no-fetch"]
                } else {
                    NAMES
                };
                let Some(pair) = long_option(long, names)? else {
                    eprint!("{USAGE}");
                    return Ok(ExitStatus::Usage);
                };
                pair
            }
            _ => {
                eprint!("error: unknown switch `{}'\n{USAGE}", String::from_utf8_lossy(arg));
                return Ok(ExitStatus::Usage);
            }
        };
        let takes_value = matches!(
            name,
            b"super-prefix"
                | b"reference"
                | b"ref-format"
                | b"ref-storage-format"
                | b"object-storage-format"
                | b"depth"
                | b"jobs"
                | b"filter"
        );
        let value = if on && takes_value {
            let Some(value) = attached.or_else(|| flags.value()) else {
                if arg == b"j" {
                    eprintln!("error: switch `j' requires a value");
                } else {
                    eprintln!("error: option `{}' requires a value", String::from_utf8_lossy(name));
                }
                return Ok(ExitStatus::Usage);
            };
            value
        } else if attached.is_some() {
            return if name == b"fetch" { no_value(b"no-fetch", !on) } else { no_value(name, on) };
        } else {
            b"".as_slice()
        };
        match name {
            b"force" => opts.force = on,
            b"init" => opts.init = on,
            b"remote" => opts.remote = on,
            b"recursive" => opts.recursive = on,
            b"fetch" => opts.no_fetch = !on,
            b"no-fetch" => opts.no_fetch = on,
            b"checkout" => opts.strategy = on.then_some(Strategy::Checkout),
            b"merge" => opts.strategy = on.then_some(Strategy::Merge),
            b"rebase" => opts.strategy = on.then_some(Strategy::Rebase),
            b"reference" if on => opts.references.paths.push(PathBuf::from(std::ffi::OsStr::from_bytes(value))),
            b"reference" => opts.references.paths.clear(),
            b"ref-format" | b"ref-storage-format" => refs = on.then_some(value),
            b"object-storage-format" => storage = if on { value } else { b"files" },
            b"dissociate" => opts.references.dissociate = on,
            b"depth" | b"jobs" => {
                let label = if arg == b"j" {
                    "switch `j'"
                } else if name == b"jobs" {
                    "option `jobs'"
                } else {
                    "option `depth'"
                };
                let Some(n) = (if on { integer(label, value) } else { Some(0) }) else { return Ok(ExitStatus::Usage) };
                if name == b"jobs" {
                    jobs = Some(n);
                } else {
                    depth = n;
                }
            }
            b"recommend-shallow" => opts.ignore_shallow = !on,
            b"quiet" => opts.quiet = on,
            b"single-branch" => opts.single = Some(on),
            b"filter" => super::options::filter(&mut opts.clone.filter, on.then_some(value))?,
            b"progress" => opts.clone.progress = on,
            b"require-init" => require_init = on,
            b"super-prefix" => opts.super_prefix = value.to_vec(),
            _ => return Err(Error::unsupported("submodule update option")),
        }
    }
    if !opts.super_prefix.is_empty() && !ctx.repo.layout.prefix.is_empty() {
        return Err(Error::unsupported("submodule with both prefix and super-prefix"));
    }
    // All fresh and retained clones already require an empty destination.
    // Apply the implication after parsing, independently of --no-init.
    opts.init |= require_init;
    if let Some(n) = jobs {
        opts.jobs = Some(usize::try_from(n).map_err(|_| Error::invalid("'--jobs' cannot be negative"))?);
    }
    opts.clone.depth =
        std::num::NonZeroU32::new(u32::try_from(depth).map_err(|_| Error::invalid("depth must be a positive number"))?);
    finish(ctx, opts, &paths, refs, storage)
}

fn finish(
    ctx: &mut Context<'_>,
    mut opts: Options,
    paths: &[OsString],
    refs: Option<&[u8]>,
    storage: &[u8],
) -> Result<ExitStatus> {
    if opts.clone.filter.is_some() && !opts.init {
        eprint!("{USAGE}");
        return Ok(ExitStatus::Usage);
    }
    opts.clone.refs = refs.map(super::options::refs).transpose()?;
    super::check_object_storage(storage)?;
    // Recursive updates resolve relative references anew at each superproject.
    if !opts.recursive {
        super::options::anchor_references(ctx, &mut opts.references)?;
    }
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, opts, paths),
        Format::Sha256 => execute::<Sha256>(ctx, opts, paths),
    }
}

fn failure(message: &[u8], display: &[u8]) -> Result<()> {
    io::stderr()
        .write_all(&[b"fatal: ".as_slice(), message, b" submodule path '", display, b"'\n"].concat())
        .map_err(output_error)
}

fn checkout_failure<H: HashKind>(id: Id<H>, display: &[u8]) -> Result<()> {
    failure(format!("Unable to checkout '{id}' in").as_bytes(), display)
}

fn recurse_failure(display: &[u8]) -> Result<()> {
    failure(b"Failed to recurse into", display)
}

fn check_config_lock(repo: &Repository) -> Result<()> {
    let lock = repo.layout.common_dir.join("config.lock");
    match lock.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io("inspect", lock, e)),
        Ok(_) => Err(Error::invalid("nested submodule config is locked")),
    }
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, opts: Options, paths: &[OsString]) -> Result<ExitStatus> {
    let mut plan = Plan::<H> {
        opts,
        changes: Vec::new(),
        strategy: None,
        nested: Vec::new(),
        descendants: recursive::Groups::new(),
        warnings: Vec::new(),
        parents: Vec::new(),
        last_blocked: None,
    };
    let mut initial = Initial::default();
    // Pin the inputs before planning, but do not require a writable layout for a no-op.
    let parent = Parent::update(ctx);
    if !plan.visit(ctx, paths, 0, &mut initial)? {
        return Ok(ExitStatus::Failure);
    }
    if plan.nested.is_empty() && plan.changes.is_empty() && !initial.needed() && plan.strategy.is_none() {
        io::stderr().write_all(&plan.warnings).map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    let mut parent = parent?;
    parent.check(&ctx.repo)?;
    if !plan.nested.is_empty() {
        if initial.needed() || !plan.changes.is_empty() || plan.strategy.is_some() {
            return Err(Error::unsupported("mixed nested submodule initialization"));
        }
        let mut staged = 0;
        for nested in &mut plan.nested {
            let count = nested.initial.check_references(ctx, &plan.opts, &[])?;
            if count == 0 {
                continue;
            }
            staged += count;
            if staged > 32 {
                return Err(Error::unsupported("too many staged submodules"));
            }
            let repo = nested.reopen(ctx)?;
            let mut child = super::children::context(repo, ctx.cwd.clone(), &ctx.overrides, ctx.out);
            nested.initial.stage(&mut child, &plan.opts)?;
        }
        // Validate later siblings before publishing the first registration.
        for nested in plan.nested.iter().skip(1) {
            nested.reopen(ctx)?;
            if nested.initial.register {
                check_config_lock(&nested.repo)?;
            }
        }
        for nested in plan.nested {
            // A private fetch or an earlier checkout hook can change the outer pins.
            initial.check_inputs(ctx)?;
            parent.check(&ctx.repo)?;
            let repo = nested.reopen(ctx)?;
            let mut child = super::children::context(repo, ctx.cwd.clone(), &ctx.overrides, ctx.out);
            let mut inputs = Parent::capture(&child)?;
            let verify = |repo: &Repository| {
                parent.check(&ctx.repo).map_err(|e| match e.reason() {
                    Reason::Invalid(_) => Error::invalid(format!("nested submodule inputs changed: {e}")),
                    _ => e,
                })?;
                nested.checkout.check_identity(repo, Some(nested.head))
            };
            let guard = super::InitGuard { parent: &mut inputs, verify: &verify };
            if !nested.initial.install(&mut child, &plan.opts, &[], guard)? {
                return Ok(ExitStatus::Failure);
            }
        }
        io::stderr().write_all(&plan.warnings).map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    if !plan.changes.is_empty() && initial.needed() && (plan.changes.len() != 1 || !plan.descendants.contains_key(&0)) {
        return Err(Error::unsupported("mixed submodule update and registration or clone"));
    }
    if matches!(plan.strategy, Some(Strategy::Command(_))) && plan.changes.is_empty() {
        if initial.register || initial.clones.len() != 1 || !plan.descendants.is_empty() {
            return Err(Error::unsupported("mixed initial custom submodule update"));
        }
        let retained = initial.clones.pop().ok_or_else(|| Error::invalid("missing retained submodule"))?;
        let (repo, dir, target) = retained.reconnect_command(ctx)?;
        let display = display_path(&plan.opts.super_prefix, &ctx.cwd, &dir);
        let resolved = revision::head::<H>(&repo.layout)?;
        let checkout = batch::Checkout::capture(&repo, resolved.name)?;
        plan.schedule(Move { repo, dir, head: resolved.id, checkout, target: Destination::Local(target), display })?;
    }
    // Never follow an arbitrary command with a planned write. A leading merge
    // or rebase may precede disjoint, preflighted ordinary checkouts.
    if plan.strategy.is_some()
        && (!plan.descendants.is_empty()
            || matches!(plan.strategy, Some(Strategy::Command(_))) && plan.changes.len() != 1)
    {
        return Err(Error::unsupported("multiple submodule strategy transitions"));
    }
    let references = &plan.opts.references;
    let multiple = plan.changes.len() > 1 || plan.descendants.values().any(|tree| !tree.populated.is_empty());
    let incoming = plan.descendants.values().flat_map(|tree| tree.incoming.values());
    initial.check_references(ctx, &plan.opts, incoming.flat_map(|group| &group.clones))?;
    let groups = batch::prepare(ctx, plan.changes, &mut plan.descendants, &plan.opts)?;
    // An unchanged ancestor can own several moves, but not later siblings.
    let mut scopes = vec![Vec::new(); groups.len()];
    for scope in &plan.parents {
        for i in scope.range.clone() {
            scopes[i].push(scope);
        }
    }
    for incoming in plan.descendants.values_mut().flat_map(|tree| tree.incoming.values_mut()) {
        for child in &mut incoming.clones {
            child.stage_clone(
                ctx,
                plan.opts.clone,
                plan.opts.single,
                plan.opts.quiet,
                plan.opts.no_fetch,
                references,
            )?;
        }
    }
    initial.stage(ctx, &plan.opts)?;
    // A later parent's registration must be viable before the first checkout.
    for (&i, tree) in &plan.descendants {
        for (&position, incoming) in &tree.incoming {
            let change = &groups[i][position];
            change.checkout.check(&change.repo, &ctx.overrides, change.head)?;
            incoming.before_checkout(&change.repo, multiple)?;
        }
    }
    parent.check(&ctx.repo)?;
    let guard = super::InitGuard { parent: &mut parent, verify: &|_| Ok(()) };
    if !initial.install(ctx, &plan.opts, paths, guard)? {
        return Ok(ExitStatus::Failure);
    }
    let top = ctx.cwd.clone();
    let mut result = ExitStatus::Success;
    let mut listing = plan.opts.listing();
    for (i, group) in groups.into_iter().enumerate() {
        let recursive::Descendants { mut incoming, mut branches, .. } = plan.descendants.remove(&i).unwrap_or_default();
        let mut active: Vec<recursive::Scope<H>> = Vec::new();
        for (position, change) in group.into_iter().enumerate() {
            while active.last().is_some_and(|scope| position >= scope.range.end) {
                active.pop();
            }
            let branch = branches.remove(&position);
            let registration = incoming.remove(&position);
            let report_parents = || -> Result<()> {
                for scope in active.iter().rev().chain(scopes[i].iter().copied()) {
                    recurse_failure(&scope.display)?;
                }
                Ok(())
            };
            let Move { repo, dir, head, checkout, target, display } = change;
            let mut child = super::children::context(repo, dir, &ctx.overrides, ctx.out);
            child.optional_locks = ctx.optional_locks;
            let verify_parents = || -> Result<()> {
                parent.check(&ctx.repo)?;
                for scope in scopes[i].iter().copied().chain(&active) {
                    scope.ancestor.check(&ctx.overrides)?;
                }
                Ok(())
            };
            let verify = |repo: &Repository| {
                verify_parents()?;
                if let Some(branch) = &branch {
                    recursive::check_manifest(repo, branch.manifest)?;
                }
                if let Some(group) = &registration {
                    group.before_checkout(repo, multiple)?;
                }
                checkout.check(repo, &ctx.overrides, head)
            };
            verify(&child.repo)?;
            let target = match target {
                batch::Prepared::Blocked => {
                    if plan.strategy.is_some() {
                        return Ok(ExitStatus::Failure);
                    }
                    result = ExitStatus::Failure;
                    continue;
                }
                batch::Prepared::Local(id) => id,
                batch::Prepared::Fetch(pending, blocked) => {
                    let id = pending.target();
                    let published = pending.publish(&mut child)?;
                    if blocked {
                        if plan.strategy.is_some() {
                            return Ok(ExitStatus::Failure);
                        }
                        result = ExitStatus::Failure;
                        continue;
                    }
                    // Even a no-op must revalidate the checkout after fetch publication.
                    verify(&child.repo)?;
                    match published {
                        PublishedTarget::Prepared if !plan.opts.force && head == Some(id) => continue,
                        PublishedTarget::Prepared => id,
                        PublishedTarget::Mismatch(Some(actual)) if !plan.opts.force && head == Some(actual) => continue,
                        PublishedTarget::Mismatch(_) => {
                            return Err(Error::invalid(
                                "submodule remote HEAD did not resolve to the prepared checkout",
                            ));
                        }
                    }
                }
            };
            if let Some(strategy) = plan.strategy.take() {
                let id = target.to_string();
                let mut args = Vec::new();
                if plan.opts.quiet {
                    args.push(OsString::from("-q"));
                }
                args.push(id.clone().into());
                let (status, message) = match strategy {
                    Strategy::Merge => (crate::merge::run(&mut child, &args)?, format!("merged in '{id}'")),
                    Strategy::Rebase => {
                        (crate::sequence::rebase::run(&mut child, &args)?, format!("rebased into '{id}'"))
                    }
                    Strategy::Command(command) => {
                        let mut cmd = std::process::Command::new("/bin/sh");
                        let mut script = command.clone();
                        script.push(" \"$@\"");
                        cmd.arg("-c").arg(script).arg(&command).arg(&id).current_dir(child.root()?);
                        child.repo.child_env(&mut cmd);
                        let status = fori_core::child::status(&mut cmd, "submodule")
                            .map_err(|e| Error::io("run", &command, e))?;
                        let message = format!("'{} {id}'", command.to_string_lossy());
                        if !status.success() {
                            failure(format!("Execution of {message} failed in").as_bytes(), &display)?;
                            report_parents()?;
                            return Ok(ExitStatus::Fatal);
                        }
                        (ExitStatus::Success, message)
                    }
                    Strategy::Checkout => return Err(Error::invalid("unexpected checkout strategy")),
                };
                if status != ExitStatus::Success {
                    return Ok(status);
                }
                if !plan.opts.quiet {
                    child.line(&[b"Submodule path '".as_slice(), &display, b"': ", message.as_bytes()].concat())?;
                }
                continue;
            }
            // Stationary intermediates still recurse, without detaching or running checkout hooks.
            let moving = plan.opts.force || head != Some(target) || (branch.is_none() && registration.is_none());
            if moving {
                let hex = target.hex();
                let detached = if plan.opts.force {
                    switch::Reconnected::Detached(hex.as_bytes())
                } else {
                    switch::Reconnected::Staged(hex.as_bytes())
                };
                let status = switch::checkout_reconnected(&mut child, detached, &verify)?;
                if status != ExitStatus::Success {
                    checkout_failure(target, &display)?;
                    report_parents()?;
                    return Ok(status);
                }
                parent.check(&ctx.repo)?;
                // A completed subtree no longer depends on its manifest or update policy.
                for scope in scopes[i].iter().copied().chain(&active) {
                    let ancestor = &scope.ancestor;
                    ancestor.checkout.check_identity(&ancestor.repo, Some(ancestor.head))?;
                }
                checkout.location.check_result(&child.repo, target, b"HEAD")?;
                if !plan.opts.quiet {
                    child
                        .out
                        .write_all(b"Submodule path '")
                        .and_then(|()| child.out.write_all(&display))
                        .and_then(|()| writeln!(child.out, "': checked out '{target}'"))
                        .map_err(output_error)?;
                }
            }
            if let Some(recursive::Branch { end, pins, manifest }) = branch {
                let checkout = if moving { checkout.detached(&child, target, &pins)? } else { checkout };
                let ancestor = recursive::Ancestor { repo: child.repo, checkout, head: target, manifest };
                active.push(recursive::Scope { range: position..end, display, ancestor });
            } else if let Some(group) = registration {
                let checkout = if moving { checkout.detached(&child, target, &[])? } else { checkout };
                Fresh::descendants(
                    group.after_checkout(&child.repo, multiple)?,
                    &mut child,
                    &mut listing,
                    &top,
                    (plan.opts.clone, references),
                    (target, plan.opts.init),
                    &|repo| {
                        verify_parents()?;
                        checkout.check_identity(repo, Some(target))
                    },
                )?;
            }
        }
    }
    io::stderr().write_all(&plan.warnings).map_err(output_error)?;
    Ok(result)
}

pub(super) fn same_config(left: &fori_repo::Config, right: &fori_repo::Config) -> bool {
    left.entries().map(|(_, k, v)| (k, v)).eq(right.entries().map(|(_, k, v)| (k, v)))
}

impl<H: HashKind> Nested<H> {
    fn reopen(&self, ctx: &Context<'_>) -> Result<Repository> {
        let dir = mapping::directory(ctx.root()?, &self.path)?;
        super::children::check_refresh(&ctx.repo, &self.repo, &self.path)?;
        self.checkout.check_identity(&self.repo, Some(self.head))?;
        let current = Repository::discover_child(&dir, &ctx.overrides)?;
        if current.layout.git_dir != self.repo.layout.git_dir
            || current.layout.common_dir != current.layout.git_dir
            || current.layout.worktree.as_ref() != Some(&dir)
            || !same_config(&current.config, &self.repo.config)
        {
            return Err(Error::invalid("submodule changed during update"));
        }
        let mut sink = io::sink();
        let child = super::children::context(current, ctx.cwd.clone(), &ctx.overrides, &mut sink);
        self.initial.check_inputs(&child)?;
        Ok(child.repo)
    }
}

impl<H: HashKind> Initial<H> {
    fn check_inputs(&self, ctx: &Context<'_>) -> Result<()> {
        let (image, manifest) = self.inputs.as_ref().ok_or_else(|| Error::invalid("missing nested inputs"))?;
        if !image.unchanged(&ctx.repo.layout.index_file) || !same_config(&mapping::load(ctx, image)?, manifest) {
            return Err(Error::invalid("nested submodule inputs changed during update"));
        }
        Ok(())
    }

    fn needed(&self) -> bool {
        self.register || !self.clones.is_empty()
    }

    fn check_references<'a>(
        &'a self,
        ctx: &Context<'_>,
        opts: &Options,
        fresh: impl IntoIterator<Item = &'a Fresh<H>>,
    ) -> Result<usize> {
        let mut staged = 0;
        let mut cloning = false;
        for child in self.clones.iter().chain(fresh) {
            cloning |= !child.retained();
            staged += child.check_staging(opts.clone, opts.single, &opts.references)?;
        }
        // Each staged admin pins a private directory until publication.
        if staged > 32 {
            return Err(Error::unsupported("too many staged submodules"));
        }
        if !opts.relative_pools() && cloning {
            opts.references.check(ctx, opts.clone)?;
        }
        Ok(staged)
    }

    fn stage(&mut self, ctx: &mut Context<'_>, opts: &Options) -> Result<()> {
        for clone in &mut self.clones {
            clone.stage_clone(ctx, opts.clone, opts.single, opts.quiet, opts.no_fetch, &opts.references)?;
        }
        Ok(())
    }

    fn install(
        self,
        ctx: &mut Context<'_>,
        opts: &Options,
        paths: &[OsString],
        mut guard: super::InitGuard<'_>,
    ) -> Result<bool> {
        let mut listing = opts.listing();
        if self.register {
            if !super::execute::<H>(ctx, super::Operation::Init, &mut listing, paths, 0, Some(&mut guard))? {
                return Ok(false);
            }
            super::reload(ctx)?;
        }
        let top = ctx.cwd.clone();
        Fresh::install_all(self.clones, ctx, &mut listing, &top, opts.clone, &opts.references, &guard)?;
        Ok(true)
    }
}

impl<H: HashKind> Plan<H> {
    fn schedule(&mut self, change: Move<H>) -> Result<()> {
        // Each prepared child can retain a private pack and an open store.
        if self.changes.len() >= 32 {
            return Err(Error::unsupported("large submodule update group"));
        }
        self.changes.push(change);
        Ok(())
    }

    fn missing(&mut self, display: &[u8], explicit: bool) {
        if explicit {
            self.warnings.extend_from_slice(b"Submodule path '");
            self.warnings.extend_from_slice(display);
            self.warnings.extend_from_slice(b"' not initialized\nMaybe you want to use 'update --init'?\n");
        }
    }
    fn visit(&mut self, ctx: &Context<'_>, paths: &[OsString], depth: u8, initial: &mut Initial<H>) -> Result<bool> {
        if depth >= 32 {
            return Err(Error::invalid("submodule recursion too deep"));
        }
        let root = ctx.root()?;
        let (image, _) = sparse_checkout::read_expanded::<H>(ctx)?;
        let cfg = mapping::load(ctx, &image)?;
        let modules = mapping::by_path(&cfg)?;
        let mut selection = Selection::new(ctx, paths)?;
        let mut gitdirs = mapping::Gitdirs::new(&ctx.repo)?;
        let mut pending = Vec::new();
        let mut missing_refs = Vec::new();
        let mut last_conflict = None;
        let Some(slots) = selection.gitlinks(&image.index, paths)? else { return Ok(false) };
        for slot in slots {
            let entry = image.index.entry(slot)?;
            if entry.stage != 0 {
                if last_conflict != Some(entry.path) {
                    let path = root.join(std::ffi::OsStr::from_bytes(entry.path));
                    self.warnings.extend_from_slice(b"Skipping unmerged submodule ");
                    self.warnings.extend_from_slice(&display_path(&self.opts.super_prefix, &ctx.cwd, &path));
                    self.warnings.push(b'\n');
                    last_conflict = Some(entry.path);
                }
                continue;
            }
            let dir = mapping::directory(root, entry.path)?;
            let display = display_path(&self.opts.super_prefix, &ctx.cwd, &dir);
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
            // Plan gitdirs in the order in which init will record them.
            let planned = (self.opts.init && (active || !paths.is_empty() || selection.active_paths.is_none()))
                .then(|| gitdirs.plan(module.name))
                .transpose()?;
            if let Some(gitdir) = &planned
                && config.get("submodule.alternatelocation").is_some()
                && foreach::populated(&ctx.repo, root, entry.path, module.name)?.is_none()
                && !mapping::directory(&mapping::directory(&ctx.repo.layout.git_dir, b"modules")?, &gitdir.storage)?
                    .exists()
                && let Some(reference) = crate::clone::modules::missing_reference(&ctx.repo, module.name)?
            {
                missing_refs.push((name, entry.path.to_vec(), reference));
                continue;
            }
            if let Some(gitdir) = &planned
                && (!active
                    || known.is_none()
                    || (module.update.is_some() && update.is_none())
                    || gitdir.value.is_some())
            {
                if depth > 1 {
                    return Err(Error::unsupported("nested submodule registration"));
                }
                if known.is_none() && module.url.is_none() {
                    return Err(Error::invalid(format!(
                        "No url found for submodule path '{}' in .gitmodules",
                        String::from_utf8_lossy(&display)
                    )));
                }
                initial.register = true;
                active = true;
            }
            let strategy = match (self.opts.strategy.clone(), update.or(module.update)) {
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
                // Never take executable text from the tracked manifest.
                (_, Some([b'!', command @ ..])) if update.is_some() && !command.is_empty() => {
                    Strategy::Command(std::ffi::OsStr::from_bytes(command).to_owned())
                }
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
                if matches!(strategy, Strategy::Command(_)) {
                    if self.opts.recursive || self.strategy.is_some() {
                        return Err(Error::unsupported("recursive or multiple initial custom updates"));
                    }
                    self.strategy = Some(strategy);
                }
                if depth > 1 || self.opts.remote || self.opts.recursive && (!self.opts.init || !self.changes.is_empty())
                {
                    return Err(Error::unsupported("nested or remote initial checkout"));
                }
                if dir.is_dir() && std::fs::read_dir(&dir).map_err(|e| Error::io("inspect", &dir, e))?.next().is_some()
                {
                    eprintln!(
                        "fatal: destination path '{}' already exists and is not an empty directory.",
                        dir.display()
                    );
                    return Ok(false);
                }
                let source = match known {
                    Some(value) if value.starts_with(b"./") || value.starts_with(b"../") => {
                        let config = fori_repo::Config::standalone(&ctx.cwd, &ctx.overrides)?;
                        if crate::transfer::config::fetch_url(&config, None, Some(value))? != value {
                            return Err(Error::unsupported("rewritten relative submodule source"));
                        }
                        std::borrow::Cow::Owned(
                            root.join(std::ffi::OsStr::from_bytes(value)).as_os_str().as_bytes().to_vec(),
                        )
                    }
                    Some(value) => std::borrow::Cow::Borrowed(value),
                    None => {
                        super::url::resolve(ctx, module.url.ok_or_else(|| Error::invalid("missing submodule URL"))?)?
                    }
                };
                let storage = match planned {
                    Some(gitdir) => gitdir.storage,
                    None => gitdirs.existing(module.name)?,
                };
                pending.push((entry.path, module.name, storage, source, entry.id));
                continue;
            }
            let repo = Repository::discover_child(&dir, &ctx.overrides)?;
            if repo.layout.format != H::FORMAT
                || repo.layout.worktree.as_deref() != Some(&dir)
                || repo.layout.common_dir != repo.layout.git_dir
                || Repository::resolve_child_git_dir(&dir)?.as_ref() != Some(&repo.layout.git_dir)
            {
                return Err(Error::invalid("unexpected submodule repository"));
            }
            let resolved = revision::head::<H>(&repo.layout)?;
            let head = resolved.id;
            // An up-to-date child needs no strategy invocation. A fetch can
            // change the target, so reject unsupported transitions before it.
            if !matches!(strategy, Strategy::Checkout)
                && (self.opts.force || self.opts.remote || head != Some(entry.id))
            {
                if self.opts.remote
                    || head.is_none()
                    || !self.changes.is_empty()
                    || self.strategy.is_some()
                    || self.opts.recursive && !matches!(strategy, Strategy::Command(_))
                {
                    return Err(Error::unsupported("remote, unborn or overlapping submodule strategy"));
                }
                self.strategy = Some(strategy);
            }
            if !self.opts.remote && !self.opts.recursive && !self.opts.force && head == Some(entry.id) {
                continue;
            }
            if self.opts.recursive && self.opts.force && self.strategy.is_some() {
                return Err(Error::unsupported("recursive forced strategy checkout"));
            }
            let mut checkout = batch::Checkout::capture(&repo, resolved.name)?;
            let target = if self.opts.remote {
                let branch = super::remote::branch(ctx, &cfg, name, false)?;
                let remote = super::remote::name(ctx, &repo, module.url)?;
                if !self.opts.no_fetch {
                    let request = UpdateTarget::Remote { remote: remote.to_vec(), branch };
                    self.schedule(Move { repo, dir, head, checkout, target: Destination::Fetch(request), display })?;
                    continue;
                }
                checkout.cached_target(&repo, remote, &branch, entry.path)?
            } else {
                entry.id
            };
            if self.opts.force || head != Some(target) {
                if self.opts.recursive && !self.changes.is_empty() && self.strategy.is_some() {
                    return Err(Error::unsupported("multiple populated submodule transitions"));
                }
                let mut sink = io::sink();
                let child = super::children::context(repo, dir.clone(), &ctx.overrides, &mut sink);
                let target = match child.objects::<H>()?.header(&target) {
                    Ok((ObjectKind::Commit, _)) => Destination::Local(target),
                    Ok(_) => return Err(Error::invalid("submodule target is not a commit")),
                    Err(e) if matches!(e.reason(), Reason::Missing(_)) => {
                        if self.opts.no_fetch || self.strategy.is_some() {
                            return Err(Error::unsupported("submodule update requires fetch"));
                        }
                        Destination::Fetch(UpdateTarget::Pinned(target))
                    }
                    Err(e) => return Err(e),
                };
                if self.opts.recursive && self.strategy.is_some() {
                    // Inspect descendants before running a configured command. A
                    // second transition invalidates this plan even if disjoint.
                    let nested = super::children::context(child.repo, ctx.cwd.clone(), &ctx.overrides, &mut sink);
                    let mut pending = Initial::default();
                    if !self.visit(&nested, &[], depth + 1, &mut pending)? {
                        return Ok(false);
                    }
                    if pending.needed() {
                        return Err(Error::unsupported("nested initialization before a custom update"));
                    }
                    self.schedule(Move { repo: nested.repo, dir, head, checkout, target, display })?;
                    continue;
                }
                // Fetched leaves are inspected against the private store in batch preparation.
                if self.opts.recursive
                    && let Destination::Local(to) = &target
                {
                    let before = head.ok_or_else(|| Error::unsupported("recursive update on unborn branch"))?;
                    checkout.inspect_local(&child, *to, &self.opts)?;
                    let Some(nested) = recursive::plan(&child, before, *to, &self.opts, &ctx.cwd, depth, 0)? else {
                        checkout_failure(*to, &display)?;
                        self.last_blocked = Some(self.changes.len());
                        self.schedule(Move {
                            repo: child.repo,
                            dir,
                            head,
                            checkout,
                            target: Destination::Blocked,
                            display,
                        })?;
                        continue;
                    };
                    if nested.populated.iter().any(|leaf| matches!(leaf.target, Destination::Blocked)) {
                        recurse_failure(&display)?;
                        self.last_blocked = Some(self.changes.len());
                    }
                    self.descendants.insert(self.changes.len(), nested);
                }
                self.schedule(Move { repo: child.repo, dir, head, checkout, target, display })?;
            } else if self.opts.recursive {
                let mut sink = io::sink();
                let child = super::children::context(repo, ctx.cwd.clone(), &ctx.overrides, &mut sink);
                let first = self.changes.len();
                let manifest = crate::prune_packed::Stamp::get(&child.root()?.join(".gitmodules"))?;
                let mut pending = Initial::default();
                if !self.visit(&child, &[], depth + 1, &mut pending)? {
                    recurse_failure(&display)?;
                    return Ok(false);
                }
                if pending.needed() {
                    if !self.changes.is_empty() {
                        return Err(Error::unsupported("mixed nested submodule initialization"));
                    }
                    if self.nested.len() >= 32 || super::children::partial(&child.repo) {
                        return Err(Error::unsupported("too many or partial nested submodule parents"));
                    }
                    let admin = &child.repo.layout.git_dir;
                    if self.nested.iter().any(|other| {
                        let sibling = &other.repo.layout.git_dir;
                        admin.starts_with(sibling) || sibling.starts_with(admin)
                    }) {
                        return Err(Error::unsupported("overlapping nested submodule parents"));
                    }
                    self.nested.push(Nested {
                        repo: child.repo,
                        checkout,
                        path: entry.path.to_vec(),
                        head: target,
                        initial: pending,
                    });
                } else if first != self.changes.len() {
                    if self.last_blocked.is_some_and(|i| i >= first) {
                        recurse_failure(&display)?;
                    }
                    let ancestor = recursive::Ancestor { repo: child.repo, checkout, head: target, manifest };
                    self.parents.push(recursive::Scope { range: first..self.changes.len(), display, ancestor });
                }
            }
        }
        if let Some((first, path, _)) = missing_refs.first() {
            let report = |name: &str, reference: &std::path::Path| {
                eprintln!(
                    "fatal: submodule '{name}' cannot add alternate: path '{}/' does not exist",
                    reference.display()
                );
            };
            for (name, path, reference) in &missing_refs {
                report(name, reference);
                eprintln!("Failed to clone '{}'. Retry scheduled", String::from_utf8_lossy(path));
            }
            let retry = crate::clone::modules::missing_reference(&ctx.repo, first.as_bytes())?
                .ok_or_else(|| Error::invalid("submodule reference changed during update"))?;
            report(first, &retry);
            eprintln!("Failed to clone '{}' a second time, aborting", String::from_utf8_lossy(path));
            return Ok(false);
        }
        if depth == 0 || !pending.is_empty() {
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
                .map(|&(path, name, ref storage, ref source, target)| Request {
                    path,
                    name,
                    storage: storage.clone(),
                    source,
                    target,
                })
                .collect();
            if self.opts.clone.depth.is_some() && !self.changes.is_empty() {
                return Err(Error::unsupported("populated shallow submodule update"));
            }
            initial.clones = Fresh::batch(
                ctx,
                requests,
                self.opts.recursive,
                self.opts.no_fetch || self.strategy.is_some(),
                width,
                self.opts.clone.depth,
                (!self.opts.ignore_shallow).then_some(&cfg),
            )?;
            self.opts.bind_pools(ctx, &mut initial.clones)?;
        }
        if depth == 1 && initial.needed() || depth == 0 && !self.nested.is_empty() {
            initial.inputs = Some((image, cfg));
        }
        Ok(true)
    }
}
