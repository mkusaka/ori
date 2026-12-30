mod deletion;
mod merged;
mod protected;
pub(crate) use protected::{in_use_batch, in_use_rebase_batch};
mod recursive;
mod relocate;
pub(crate) mod tracking;
use crate::{Context, ExitStatus, config, effects::refs, for_each_ref::tracking as upstream, ranges, revision};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_refs::{Follow, RefName, RefStore, Target};
use std::{ffi::OsString, os::unix::ffi::OsStrExt, path::PathBuf};
use tracking::Mode;

fn branch_name(ctx: &Context<'_>, input: &[u8]) -> Result<Vec<u8>> {
    match crate::refs::branch_name(ctx, input) {
        Err(e)
            if matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg.ends_with("is not a valid branch name"))
                && ctx.repo.config.boolean("advice.refsyntax", true)? =>
        {
            let disable = if ctx.repo.config.raw("advice.refsyntax").is_none() {
                "\nhint: Disable this message with \"git config set --global advice.refSyntax false\""
            } else {
                ""
            };
            Err(Error::invalid(format!("{e}\nhint: See 'git help check-ref-format'{disable}")))
        }
        result => result,
    }
}

pub(super) fn handles(args: &[OsString]) -> bool {
    let mut positional = false;
    let mut list = false;
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" | b"--end-of-options" => {
                positional |= args.next().is_some();
                break;
            }
            // A listing argument can itself spell a mutation switch.
            b"--format" | b"--sort" | b"--forked" | b"--points-at" | b"--contains" | b"--no-contains" | b"--merged"
            | b"--no-merged" | b"--with" | b"--without" => {
                args.next();
                list = true;
            }
            b"--quiet" | b"--track" | b"--no-track" | b"--track=direct" | b"--track=inherit" | b"--force"
            | b"--create-reflog" | b"--set-upstream" => (),
            b"--recurse-submodules"
            | b"--no-recurse-submodules"
            | b"--delete"
            | b"--dry-run"
            | b"--delete-merged"
            | b"--move"
            | b"--copy"
            | b"--edit-description"
            | b"--unset-upstream" => return true,
            opt if opt.starts_with(b"--set-upstream-to")
                || opt.starts_with(b"--track=")
                || opt.starts_with(b"--delete-merged=") =>
            {
                return true;
            }
            opt if super::column_option(opt).is_some() => (),
            opt if opt.starts_with(b"--") => list = true,
            [b'-', flags @ ..] => {
                let flags = flags.split(|&c| c == b't').next().unwrap_or_default();
                if flags.iter().any(|c| b"dDmMcCu".contains(c)) {
                    return true;
                }
                list |= flags.iter().any(|c| b"lar".contains(c));
            }
            _ => positional = true,
        }
    }
    positional && !list
}

// -t consumes the rest of its cluster, never the following word.
pub(super) fn short_track(value: &[u8]) -> Option<Mode> {
    match value {
        b"" | b"direct" => Some(Mode::Direct),
        b"inherit" => Some(Mode::Inherit),
        _ => None,
    }
}

pub(super) fn invalid_track() -> Result<ExitStatus> {
    eprintln!("error: option `--track' expects \"direct\" or \"inherit\"");
    Ok(ExitStatus::Usage)
}

#[derive(Default)]
struct Options<'a> {
    recurse: Option<bool>,
    delete: bool,
    remote: bool,
    merged: Vec<&'a [u8]>,
    dry: bool,
    rename: bool,
    copy: bool,
    force: bool,
    log: bool,
    quiet: bool,
    track: Mode,
    upstream: Option<&'a [u8]>,
    unset: bool,
    describe: bool,
    names: Vec<&'a [u8]>,
}

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString], mut columns: crate::refs::Columns) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut verbose = false;
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" | b"--end-of-options" => {
                opts.names.extend(args);
                break;
            }
            b"--recurse-submodules" | b"--no-recurse-submodules" => opts.recurse = Some(arg == b"--recurse-submodules"),
            b"--delete" => opts.delete = true,
            b"--set-upstream" => {
                return Err(Error::invalid(
                    "the '--set-upstream' option is no longer supported. Please use '--track' or '--set-upstream-to' instead",
                ));
            }
            b"--remotes" => opts.remote = true,
            _ if matches!(
                arg.split(|&b| b == b'=').next(),
                Some(
                    b"--list"
                        | b"--with"
                        | b"--without"
                        | b"--show-current"
                        | b"--contains"
                        | b"--no-contains"
                        | b"--merged"
                        | b"--no-merged"
                        | b"--points-at"
                        | b"--forked"
                )
            ) =>
            {
                return super::usage_error();
            }
            b"--dry-run" => opts.dry = true,
            b"--delete-merged" => {
                let Some(pattern) = args.next() else {
                    eprintln!("error: option `delete-merged' requires a value");
                    return Ok(ExitStatus::Usage);
                };
                opts.merged.push(pattern);
            }
            _ if let Some(pattern) = arg.strip_prefix(b"--delete-merged=") => opts.merged.push(pattern),
            b"--copy" => opts.copy = true,
            b"--move" => opts.rename = true,
            b"--force" => opts.force = true,
            b"--create-reflog" => opts.log = true,
            b"--no-track" => opts.track = Mode::None,
            b"--track" | b"--track=direct" => opts.track = Mode::Direct,
            b"--track=inherit" => opts.track = Mode::Inherit,
            _ if arg.starts_with(b"--track=") => return invalid_track(),
            b"--unset-upstream" => opts.unset = true,
            b"--edit-description" => opts.describe = true,
            b"--set-upstream-to" | b"-u" => {
                let Some(target) = args.next() else {
                    let option = if arg == b"-u" { "switch `u'" } else { "option `set-upstream-to'" };
                    eprintln!("error: {option} requires a value");
                    return Ok(ExitStatus::Usage);
                };
                opts.upstream = Some(target);
            }
            [b'-', b'u', target @ ..] => opts.upstream = Some(target),
            arg if arg.starts_with(b"--set-upstream-to=") => opts.upstream = arg.strip_prefix(b"--set-upstream-to="),
            b"--quiet" => opts.quiet = true,
            b"--verbose" | b"--no-verbose" => verbose = arg == b"--verbose",
            _ if let Some(long) = super::column_option(arg) => {
                if !super::set_column(&mut columns, long)? {
                    return Ok(ExitStatus::Usage);
                }
            }
            [b'-', flags @ ..] if !flags.is_empty() => {
                let mut flags = flags.iter();
                while let Some(&flag) = flags.next() {
                    match flag {
                        b'l' => return super::usage_error(),
                        b'd' => opts.delete = true,
                        b'r' => opts.remote = true,
                        b'm' | b'M' => {
                            opts.rename = true;
                            opts.force |= flag == b'M';
                        }
                        b'c' | b'C' => {
                            opts.copy = true;
                            opts.force |= flag == b'C';
                        }
                        b'D' => {
                            opts.force = true;
                            opts.delete = true;
                        }
                        b'f' => opts.force = true,
                        b't' => {
                            let Some(mode) = short_track(flags.as_slice()) else { return invalid_track() };
                            opts.track = mode;
                            break;
                        }
                        b'q' => opts.quiet = true,
                        b'v' => verbose = true,
                        _ => return Err(Error::unsupported("branch option")),
                    }
                }
            }
            _ => opts.names.push(arg),
        }
    }
    // Repeated switches for one action are allowed, but distinct actions conflict.
    let actions = [
        opts.delete,
        opts.rename,
        opts.copy,
        opts.describe,
        opts.upstream.is_some(),
        opts.unset,
        !opts.merged.is_empty(),
    ];
    let action_count = actions.into_iter().filter(|active| *active).count();
    if action_count > 1 {
        return super::usage_error();
    }
    if opts.dry && opts.merged.is_empty() {
        return Err(Error::invalid("--dry-run requires --delete-merged"));
    }
    columns.finish(verbose.then_some("--verbose"))?;
    if !opts.dry {
        ctx.repo.layout.check_ref_writer()?;
    }
    if opts.recurse == Some(true) {
        if !ctx.repo.config.boolean("submodule.propagatebranches", false)? {
            return Err(Error::invalid(
                "branch with --recurse-submodules can only be used if submodule.propagateBranches is enabled",
            ));
        }
        if action_count != 0 || opts.names.is_empty() {
            return Err(Error::invalid("--recurse-submodules can only be used to create branches"));
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => change::<Sha1>(ctx, &opts),
        Format::Sha256 => change::<Sha256>(ctx, &opts),
    }
}

fn upstream_mark(input: &[u8]) -> Option<&[u8]> {
    let (branch, selector) = input.split_at(input.iter().rposition(|&b| b == b'@')?);
    (selector.eq_ignore_ascii_case(b"@{u}") || selector.eq_ignore_ascii_case(b"@{upstream}")).then_some(branch)
}

fn selected_name<H: HashKind>(
    records: &[upstream::Tracking<'_>],
    store: &dyn RefStore<H>,
    branch: &[u8],
    prefix: &[u8],
) -> Result<Option<Vec<u8>>> {
    let head;
    let short = if matches!(branch, b"" | b"HEAD") {
        head = store.resolve(RefName::new(b"HEAD")?)?;
        head.name.strip_prefix(b"refs/heads/").ok_or_else(|| Error::invalid("HEAD does not point to a branch"))?
    } else {
        branch
    };
    let record = upstream::find(records, short).ok_or_else(|| {
        Error::invalid(format!("no upstream configured for branch '{}'", String::from_utf8_lossy(short)))
    })?;
    let target = record.target.as_slice();
    if target.is_empty() {
        return Err(Error::invalid(format!(
            "upstream branch '{}' not stored as a remote-tracking branch",
            String::from_utf8_lossy(record.merge)
        )));
    }
    if !target.starts_with(prefix) {
        return Ok(None);
    }
    // Branch marks expand to a short spelling, then the command adds its namespace.
    let name = upstream::short_name(store, target)?;
    let full = [prefix, name].concat();
    RefName::new(&full)?;
    Ok(Some(full))
}

fn local_name<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, input: &[u8]) -> Result<Vec<u8>> {
    if let Some(branch) = upstream_mark(input)
        && let Some(full) =
            selected_name(&upstream::read_with(&ctx.repo.config, store)?, store, branch, b"refs/heads/")?
    {
        return Ok(full);
    }
    branch_name(ctx, input)
}

fn change<H: HashKind>(ctx: &mut Context<'_>, opts: &Options<'_>) -> Result<ExitStatus> {
    if opts.remote && !opts.delete {
        return Ok(ExitStatus::Usage);
    }
    if opts.names.is_empty() && (opts.rename || opts.copy || opts.delete) {
        return Err(Error::invalid("branch name required"));
    }
    let store = refs::store::<H>(ctx)?;
    if !opts.merged.is_empty() {
        return merged::run(ctx, &*store, opts);
    }
    if opts.rename || opts.copy {
        if opts.names.len() > 2 {
            return Err(Error::invalid(if opts.copy {
                "too many branches for a copy operation"
            } else {
                "too many arguments for a rename operation"
            }));
        }
        if opts.track != Mode::Auto || opts.log {
            return Ok(ExitStatus::Usage);
        }
        return relocate::run(ctx, &*store, opts);
    }
    if opts.describe {
        return description(ctx, &*store, opts);
    }
    if opts.upstream.is_some() || opts.unset {
        return tracking::update(ctx, &*store, opts);
    }
    if opts.delete {
        return delete(ctx, &*store, opts);
    }
    let recurse = opts.recurse.unwrap_or(
        ctx.repo.config.boolean("submodule.recurse", false)?
            && ctx.repo.config.boolean("submodule.propagatebranches", false)?,
    );
    let [short, rest @ ..] = opts.names.as_slice() else { return Ok(ExitStatus::Usage) };
    if rest.len() > 1 {
        return super::usage_error();
    }
    let full = local_name(ctx, &*store, short)?;
    let name = RefName::new(&full)?;
    let before = match store.read(name)? {
        Some(_) if !opts.force => return Err(Error::invalid("a branch with that name already exists")),
        Some(first) => Some(protected::Reset::read(ctx, &*store, name, first)?),
        None => None,
    };
    let existing = before.is_some();
    let input = *short;
    let head = store.resolve(RefName::new(b"HEAD")?)?;
    let start = rest.first().copied().unwrap_or_else(|| head.name.strip_prefix(b"refs/heads/").unwrap_or(b"HEAD"));
    let short = full.strip_prefix(b"refs/heads/").ok_or_else(|| Error::invalid("invalid branch"))?;
    let objects = ctx.objects::<H>()?;
    let (id, tracking) = if let Some(pos) = start.windows(3).position(|part| part == b"...") {
        if matches!(opts.track, Mode::Direct | Mode::Inherit) {
            return Err(Error::invalid("cannot track a merge base"));
        }
        let (left, suffix) = start.split_at(pos);
        let right = suffix.strip_prefix(b"...").ok_or_else(|| Error::invalid("invalid merge base"))?;
        let first = ranges::commit(ctx, &objects, left)?;
        let second = ranges::commit(ctx, &objects, right)?;
        let bases = ranges::history(ctx, &objects)?.merge_bases(first, &[second])?;
        let [base] = bases.as_slice() else {
            return Err(Error::invalid("no unique merge base"));
        };
        (*base, None)
    } else {
        let tracking = tracking::plan::<H>(ctx, short, start, opts.track)?;
        (ranges::commit(ctx, &objects, start)?, tracking)
    };
    let prefix = if existing { b"branch: Reset to ".as_slice() } else { b"branch: Created from " };
    let update = if existing {
        refs::Update::Unconditional { reason: refs::Replace::ForceBranch(id) }
    } else {
        refs::Update::Observed { target: id, expected: None }
    };
    let message = [prefix, start].concat();
    let edit = update.edit(name, if existing { Follow::Dereference } else { Follow::NoDeref }, &message);
    let check = || {
        if input.windows(2).any(|s| s == b"@{") && local_name(ctx, &*store, input)? != full {
            return Err(Error::invalid("branch selector changed during creation"));
        }
        if let Some(expected) = before {
            let changed = || Error::invalid("branch changed during force update");
            let first = store.read(name)?.ok_or_else(changed)?;
            if protected::Reset::read(ctx, &*store, name, first)? != expected {
                return Err(changed());
            }
        }
        Ok(())
    };
    if recurse {
        let mut children = Vec::new();
        let upstream = if opts.track == Mode::None || start.windows(3).any(|part| part == b"...") {
            None
        } else {
            revision::resolve::<H>(ctx, start)?.name
        };
        recursive::plan(ctx, id, opts, short, upstream.as_deref(), &mut children, 0)?;
        refs::publish_with(ctx, &*store, &[edit], opts.log, || {
            check()?;
            recursive::publish(&mut children, name, opts.log)
        })?;
        if let Some(plan) = tracking {
            let status = plan.install_branch(ctx, short, opts.quiet)?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
        }
        return recursive::finish(ctx, children, short, opts.quiet);
    }
    refs::publish_named_with(ctx, &*store, edit, opts.log, check)?;
    if let Some(plan) = tracking {
        return plan.install_branch(ctx, short, opts.quiet);
    }
    Ok(ExitStatus::Success)
}

fn delete<H: HashKind>(ctx: &mut Context<'_>, store: &dyn RefStore<H>, opts: &Options<'_>) -> Result<ExitStatus> {
    let objects = ctx.objects::<H>()?;
    let minimum = revision::minimum(&ctx.repo.config, &objects)?;
    let head = store.resolve(RefName::new(b"HEAD")?)?;
    let mut result = ExitStatus::Success;
    let mut names = Vec::new();
    let mut observed = Vec::new();
    let mut selectors = Vec::new();
    let mut messages = Vec::new();
    let protected = protected::Protected::read(ctx, store, None)?;
    let marks = opts.names.iter().any(|name| upstream_mark(name).is_some());
    let upstreams =
        if marks || !opts.force && !opts.remote { upstream::read_with(&ctx.repo.config, store)? } else { Vec::new() };
    let mut bases = std::collections::BTreeMap::new();
    let mut local = std::collections::BTreeMap::new();
    let mut check_checkout = false;
    let mut scratch = Vec::new();
    let mut history = None;
    let prefix = if opts.remote { b"refs/remotes/".as_slice() } else { b"refs/heads/" };
    let kind = if opts.remote { "remote-tracking branch" } else { "branch" };
    for &short in &opts.names {
        let full = if short.windows(2).any(|s| s == b"@{") {
            let expanded = if let Some(branch) = upstream_mark(short) {
                selected_name(&upstreams, store, branch, prefix)?
            } else if !opts.remote {
                Some(branch_name(ctx, short)?)
            } else if short.starts_with(b"@{-") && short.ends_with(b"}") {
                None
            } else {
                return Err(Error::unsupported("remote branch selector"));
            };
            let Some(full) = expanded else {
                eprintln!("error: {kind} '{}' not found", String::from_utf8_lossy(short));
                result = ExitStatus::Failure;
                continue;
            };
            full
        } else {
            [prefix, short].concat()
        };
        let input = short;
        let short = full.strip_prefix(prefix).ok_or_else(|| Error::invalid("invalid branch"))?;
        let name = RefName::for_deletion(&full)?;
        if let Some((path, bisect)) = protected.get(&full)? {
            let reason = if bisect { " for bisect" } else { "" };
            eprintln!(
                "error: cannot delete branch '{}' used by worktree at '{}'{reason}",
                String::from_utf8_lossy(short),
                path.display()
            );
            result = ExitStatus::Failure;
            continue;
        }
        let target = match store.read(name)? {
            Some(target) => target,
            None => {
                eprintln!("error: {kind} '{}' not found", String::from_utf8_lossy(short));
                result = ExitStatus::Failure;
                continue;
            }
        };
        let broken = RefName::new(&full).is_err();
        if let Target::Direct(id, _) = target
            && !broken
            && !opts.force
            && !opts.remote
        {
            // branch_get("HEAD") selects the checkout for tracking, not for deletion.
            let owner = if short == b"HEAD" {
                check_checkout = true;
                head.name.strip_prefix(b"refs/heads/")
            } else {
                Some(short)
            };
            let tracked = owner.and_then(|b| upstream::find(&upstreams, b)).filter(|r| !r.target.is_empty());
            let upstream = tracked
                .map(|r| {
                    let name =
                        upstream::candidate(&r.target).ok_or_else(|| Error::unsupported("special upstream name"))?;
                    store.resolve(name)
                })
                .transpose()?;
            let raw = upstream.as_ref().and_then(|r| r.id);
            let tip = raw
                .map(|id| {
                    ranges::peel(&objects, id, &mut scratch)?
                        .ok_or_else(|| Error::invalid(format!("object {id} is not a commit")))
                })
                .transpose()?;
            let walk = match &mut history {
                Some(walk) => walk,
                None => history.insert(ranges::history(ctx, &objects)?),
            };
            let merged = tip.or(head.id).map(|base| walk.is_ancestor(id, base)).transpose()?.unwrap_or(false);
            let label = String::from_utf8_lossy(short);
            if let (Some(base), Some(current), Some(reference)) = (tip, head.id, &upstream)
                && base != current
                && walk.is_ancestor(id, current)? != merged
            {
                let name = String::from_utf8_lossy(&reference.name);
                if merged {
                    eprintln!(
                        "warning: deleting branch '{label}' that has been merged to\n         '{name}', but not yet merged to HEAD"
                    );
                } else {
                    eprintln!(
                        "warning: not deleting branch '{label}' that is not yet merged to\n         '{name}', even though it is merged to HEAD"
                    );
                }
            }
            if merged {
                if let Some(record) = tracked {
                    if record.shorthand() {
                        local.insert(record.merge, record.target.as_slice());
                    }
                    if bases.insert(record.target.as_slice(), raw).is_some_and(|prior| prior != raw) {
                        return Err(Error::invalid("merge target changed during branch deletion"));
                    }
                }
                if tip.is_none() {
                    bases.insert(b"HEAD".as_slice(), head.id);
                }
            } else {
                eprintln!("error: the branch '{label}' is not fully merged");
                if ctx.repo.config.boolean("advice.forcedeletebranch", true)? {
                    eprintln!("hint: If you are sure you want to delete it, run 'git branch -D {label}'");
                    if ctx.repo.config.raw("advice.forcedeletebranch").is_none() {
                        eprintln!(
                            "hint: Disable this message with \"git config set --global advice.forceDeleteBranch false\""
                        );
                    }
                }
                result = ExitStatus::Failure;
                continue;
            }
        }
        if !opts.quiet {
            let hex;
            let previous = match &target {
                Target::Symbolic(s) => s.as_slice(),
                Target::Direct(..) if broken => b"broken",
                Target::Direct(id, _) => {
                    hex = id.hex();
                    revision::abbreviated(&objects, *id, &hex, minimum)?
                }
            };
            messages.push([b"Deleted ".as_slice(), kind.as_bytes(), b" ", short, b" (was ", previous, b")."].concat());
        }
        if input.windows(2).any(|s| s == b"@{") {
            selectors.push((input, full.clone()));
        }
        names.push(refs::UnconditionalDelete(full));
        observed.push(target);
    }
    // Keep the hook's null old ID, but recheck tips, checkouts and merge evidence under the branch locks.
    if !deletion::publish(ctx, store, &names, opts, || {
        let keys: Vec<_> = names.iter().map(|n| n.0.as_slice()).collect();
        let occupied = in_use_batch(ctx, store, &keys)?;
        let fresh = if marks { upstream::read_with(&ctx.repo.config, store)? } else { Vec::new() };
        for (input, expected) in selectors {
            let current = match upstream_mark(input) {
                Some(branch) => selected_name(&fresh, store, branch, prefix)?,
                None => Some(branch_name(ctx, input)?),
            };
            if current != Some(expected) {
                return Err(Error::invalid("branch selector changed during deletion"));
            }
        }
        for (&merge, expected) in &local {
            if upstream::local_target(&ctx.repo.config, store, merge)? != *expected {
                return Err(Error::invalid("local upstream changed during branch deletion"));
            }
        }
        if check_checkout && store.resolve(RefName::new(b"HEAD")?)?.name != head.name {
            return Err(Error::invalid("checkout changed during branch deletion"));
        }
        for (&base, &expected) in &bases {
            if upstream::target_id(store, base)? != expected {
                return Err(Error::invalid("merge target changed during branch deletion"));
            }
        }
        for ((refs::UnconditionalDelete(name), target), owner) in names.iter().zip(&observed).zip(occupied) {
            if store.read(RefName::for_deletion(name)?)?.as_ref() != Some(target) || owner.is_some() {
                return Err(Error::invalid("branch changed or checked out during deletion"));
            }
        }
        Ok(())
    })? {
        return Ok(ExitStatus::Failure);
    }
    for message in messages {
        ctx.line(&message)?;
    }
    Ok(result)
}

fn description<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, opts: &Options<'_>) -> Result<ExitStatus> {
    use config::editor;
    if opts.names.len() > 1 {
        return Err(Error::invalid("cannot edit description of more than one branch"));
    }
    let full = match opts.names.first() {
        Some(name) => local_name(ctx, store, name)?,
        None => store.resolve(RefName::new(b"HEAD")?)?.name,
    };
    let short =
        full.strip_prefix(b"refs/heads/").ok_or_else(|| Error::invalid("cannot give description to detached HEAD"))?;
    if store.resolve(RefName::new(&full)?)?.id.is_none() {
        if opts.names.is_empty() || in_use(ctx, store, &full)?.is_some() {
            eprintln!("error: no commit on branch '{}' yet", String::from_utf8_lossy(short));
        } else {
            eprintln!("error: no branch named '{}'", String::from_utf8_lossy(short));
        }
        return Ok(ExitStatus::Failure);
    }
    let key = [b"branch.".as_slice(), short, b".description"].concat();
    let old = ctx.repo.config.entries().rev().find(|(_, k, _)| *k == key).and_then(|(_, _, v)| v);
    let mut template = old.unwrap_or_default().to_vec();
    if !template.ends_with(b"\n") {
        template.push(b'\n');
    }
    let c = editor::comment(ctx)?;
    // Git builtin/branch.c:edit_branch_description.
    template.extend_from_slice(
        &[
            c,
            b" Please edit the description for the branch\n",
            c,
            b"   ",
            short,
            b"\n",
            c,
            b" Lines starting with '",
            c,
            b"' will be stripped.\n",
        ]
        .concat(),
    );
    let raw = match editor::edit(ctx, "EDIT_DESCRIPTION", &template) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("error: {e}");
            return Ok(ExitStatus::Failure);
        }
    };
    let mut value = Vec::new();
    editor::strip(&raw, Some(c), &mut value);
    if !value.is_empty() || old.is_some() {
        let edit = config::LocalPair::ReplaceAll(&key, (!value.is_empty()).then_some(value.as_slice()));
        config::set_local_checked(ctx, &[edit])?;
    }
    Ok(ExitStatus::Success)
}

pub(crate) fn in_use<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    branch: &[u8],
) -> Result<Option<(PathBuf, bool)>> {
    protected::Protected::read(ctx, store, None)?.get(branch)
}
