pub(super) mod expire;
mod stale;
mod usage;
use crate::{Context, ExitStatus, effects::refs, log::show_reflog as show, revision};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_refs::{LogCut, RefName, RefStore, Reflog};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => dispatch::<Sha1>(ctx, args),
        Format::Sha256 => dispatch::<Sha256>(ctx, args),
    }
}

fn dispatch<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let refs = refs::store::<H>(ctx)?;
    match args {
        [cmd, flag] if cmd == "show" && flag == "-h" => {
            ctx.line(b"usage: git reflog [show] [<log-options>] [<ref>]\n")?;
            Ok(ExitStatus::Success)
        }
        [cmd, tail @ ..] if cmd == "list" => {
            if let Some(extra) = tail.first() {
                eprintln!("error: list does not accept arguments: '{}'", extra.to_string_lossy());
                return Ok(ExitStatus::Negative);
            }
            for name in refs.reflog_names()? {
                ctx.line(&name)?;
            }
            Ok(ExitStatus::Success)
        }
        [cmd, tail @ ..] if cmd == "exists" => {
            let usage = "usage: git reflog exists <ref>\n";
            let mut operands = tail.iter().map(|arg| arg.as_bytes());
            let mut name = None;
            while let Some(arg) = operands.next() {
                match arg {
                    b"--" | b"--end-of-options" => {
                        name = name.or_else(|| operands.next());
                        break;
                    }
                    b"-h" => {
                        ctx.line(usage.as_bytes())?;
                        return Ok(ExitStatus::Success);
                    }
                    [b'-', b'-', option @ ..] => {
                        eprintln!("error: unknown option `{}'", String::from_utf8_lossy(option));
                        eprint!("{usage}");
                        return Ok(ExitStatus::Usage);
                    }
                    [b'-', option, ..] => {
                        eprintln!("error: unknown switch `{}'", char::from(*option));
                        eprint!("{usage}");
                        return Ok(ExitStatus::Usage);
                    }
                    _ => {
                        name.get_or_insert(arg);
                    }
                }
            }
            let Some(name) = name else {
                eprint!("{usage}");
                return Ok(ExitStatus::Usage);
            };
            let name = RefName::new(name)
                .map_err(|_| Error::invalid(format!("invalid ref format: {}", String::from_utf8_lossy(name))))?;
            Ok(if refs.reflog_exists(name)? { ExitStatus::Success } else { ExitStatus::Failure })
        }
        [cmd, tail @ ..] if cmd == "delete" => prune(ctx, &*refs, tail, Prune::Delete),
        [cmd, tail @ ..] if cmd == "expire" => prune(ctx, &*refs, tail, Prune::Expire),
        [cmd, tail @ ..] if cmd == "write" => write::<H>(ctx, tail),
        [cmd, tail @ ..] if cmd == "drop" => prune(ctx, &*refs, tail, Prune::Drop),
        _ => {
            let args = match args {
                [cmd, tail @ ..] if cmd == "show" => tail,
                _ => args,
            };
            show(ctx, &*revision::display_refs::<H>(&ctx.repo.layout)?, args, false)
        }
    }
}

fn write<H: HashKind>(ctx: &Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    ctx.repo.layout.check_ref_writer()?;
    let args = match args.split_first() {
        Some((first, rest)) if first == "--" => rest,
        _ if args.iter().any(|arg| arg.as_bytes().starts_with(b"-")) => return Ok(ExitStatus::Usage),
        _ => args,
    };
    let [name, old, new, message] = args else {
        eprintln!("usage: git reflog write <ref> <old-oid> <new-oid> <message>\n");
        return Ok(ExitStatus::Usage);
    };
    let Ok(key) = RefName::new(name.as_bytes()) else {
        return Err(Error::invalid(format!("invalid reference name: {}", name.to_string_lossy())));
    };
    if !key.is_root() && !name.as_bytes().starts_with(b"refs/") {
        return Err(Error::invalid(format!("invalid reference name: {}", name.to_string_lossy())));
    }
    let objects = ctx.objects::<H>()?;
    let object = |raw: &OsString, label: &str| -> Result<fori_core::Id<H>> {
        let id = raw
            .as_bytes()
            .get(..H::LEN * 2)
            .and_then(fori_core::Id::<H>::from_hex)
            .ok_or_else(|| Error::invalid(format!("invalid {label} object ID: '{}'", raw.to_string_lossy())))?;
        if !id.is_null() && !objects.contains(&id)? {
            return Err(Error::invalid(format!("{label} object '{}' does not exist", raw.to_string_lossy())));
        }
        Ok(id)
    };
    refs::write_log(ctx, key, object(old, "old")?, object(new, "new")?, message.as_bytes())?;
    Ok(ExitStatus::Success)
}

// Unlike display and --all enumeration, an explicit edit requires both a live ref and a log.
fn edit_log<H: HashKind>(ctx: &Context<'_>, refs: &dyn RefStore<H>, input: &[u8]) -> Result<Option<Vec<u8>>> {
    if input.is_empty() {
        return Ok(None);
    }
    // A FIFO or symlink is not a missing operand: continuing could publish
    // another edit before the writer discovers the invalid path.
    let exists = |name: RefName<'_>| {
        if ctx.repo.layout.ref_storage != fori_repo::RefStorage::Files {
            return refs.reflog_exists(name);
        }
        match refs.reflog_for_edit(name) {
            Ok(_) => Ok(true),
            Err(e) if e.is_not_found() => Ok(false),
            Err(e) => Err(e),
        }
    };
    let previous;
    let input = if input == b"@" {
        b"HEAD".as_slice()
    } else if let Some(count) = input.strip_prefix(b"@{-").and_then(|s| s.strip_suffix(b"}")) {
        let Some(index) = revision::number(count).ok().and_then(|n| n.checked_sub(1)) else { return Ok(None) };
        if !exists(RefName::new(b"HEAD")?)? {
            return Ok(None);
        }
        // Substitute the checkout name, not its object ID: an earlier DWIM rule may own the log.
        let Some(branch) = crate::refs::previous::<H>(ctx, index)? else { return Ok(None) };
        previous = branch;
        previous.as_slice()
    } else {
        input
    };
    for &(prefix, suffix) in revision::REF_RULES {
        let full = [prefix, input, suffix].concat();
        let Ok(name) = RefName::new(&full) else { continue };
        if matches!(name.split_scope().0, fori_refs::Scope::Linked(_) | fori_refs::Scope::Main) {
            return Err(Error::unsupported("explicit cross-worktree log selector"));
        }
        // Never open repository metadata as a ref or silently edit a lower-priority log instead.
        if !name.is_root() && !full.starts_with(b"refs/") {
            if !name.is_branch_slot() {
                if refs.reflog_exists(name)? {
                    return Err(Error::unsupported("ambiguous literal reflog"));
                }
                continue;
            }
            if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files {
                let (private, shared) = ctx.repo.layout.ref_dirs();
                let dir = if name.split_scope().0 == fori_refs::Scope::Current { private } else { shared };
                let slot = std::ffi::OsStr::from_bytes(&full);
                crate::prune_packed::Stamp::get(&dir.join(slot))?;
                crate::prune_packed::Stamp::get(&dir.join("logs").join(slot))?;
            }
        }
        let target = refs.resolve(name)?;
        if target.id.is_none() {
            continue;
        }
        if exists(name)? {
            return Ok(Some(full));
        }
        if target.name != full && exists(RefName::new(&target.name)?)? {
            return Ok(Some(target.name));
        }
    }
    Ok(None)
}

pub(crate) fn find<H: HashKind>(refs: &dyn RefStore<H>, input: &[u8]) -> Result<Option<Vec<u8>>> {
    for &(prefix, suffix) in revision::REF_RULES {
        let full = [prefix, input, suffix].concat();
        let Ok(name) = RefName::new(&full) else { continue };
        if !name.is_root()
            && !full.starts_with(b"refs/")
            && !matches!(name.split_scope().0, fori_refs::Scope::Linked(_) | fori_refs::Scope::Main)
        {
            continue;
        }
        if refs.reflog_exists(name)? || refs.read(name)?.is_some() {
            return Ok(Some(full));
        }
    }
    Ok(None)
}

pub(crate) fn selector(
    input: &[u8],
    date: impl FnOnce(&[u8]) -> Result<u64>,
) -> Result<(&[u8], Option<usize>, Option<u64>)> {
    let name = revision::reflog::spelling(input);
    if name.len() != input.len() && !(name.is_empty() && input.starts_with(b"@{-")) && !revision::branch_mark(input) {
        let tail = &input[name.len()..];
        let index = tail
            .strip_prefix(b"@{")
            .and_then(|v| v.strip_suffix(b"}"))
            .ok_or_else(|| Error::invalid("invalid reflog selector"))?;
        if index.iter().all(u8::is_ascii_digit) {
            return Ok((name, Some(revision::number(index)?), None));
        }
        return Ok((name, None, Some(date(index)?)));
    }
    Ok((input, None, None))
}

pub(crate) fn absolute_date(date: &[u8]) -> Result<u64> {
    let invalid = || Error::unsupported("reflog date format");
    let date = std::str::from_utf8(date).map_err(|_| invalid())?;
    let parsed = fori_repo::parse_date(date).map_err(|_| invalid())?;
    parsed.split_ascii_whitespace().next().and_then(|s| s.parse().ok()).ok_or_else(invalid)
}

#[derive(Clone, Copy, PartialEq)]
enum Prune {
    Expire,
    CheckExpiry,
    Delete,
    Drop,
}

enum Plan<H: HashKind> {
    Expire,
    Ready(LogCut<H>),
    Delete(Selection),
}

enum Selection {
    Index(usize),
    Date(u64),
}

// Unlike display, delete tests for a decimal ordinal ending at the first
// closing brace. A suffix must not turn that ordinal into a date.
fn delete_selector(input: &[u8]) -> Result<Option<(&[u8], Selection)>> {
    let Some(pos) = input.windows(2).position(|part| part == b"@{") else { return Ok(None) };
    let name = &input[..pos];
    let tail = &input[pos + 2..];
    let end = tail.iter().position(|&c| c == b'}').ok_or_else(|| Error::invalid("invalid reflog selector"))?;
    let value = &tail[..end];
    let ordinal = value.trim_ascii_start();
    let digits = ordinal.strip_prefix(b"+").unwrap_or(ordinal);
    let selection = if !digits.is_empty() && digits.iter().all(u8::is_ascii_digit) {
        let index = revision::number(digits)?;
        if i32::try_from(index).is_err() {
            return Err(Error::unsupported("reflog deletion ordinal"));
        }
        Selection::Index(index)
    } else {
        if end + 1 != tail.len() || value.is_empty() || value.contains(&b'{') {
            return Err(Error::unsupported("compound reflog deletion date"));
        }
        Selection::Date(delete_date(value)?)
    };
    Ok(Some((name, selection)))
}

fn delete_date(value: &[u8]) -> Result<u64> {
    // Git passes the closing brace to approxidate. This is not the exact
    // object-header syntax accepted by expire, and now is not the all sentinel.
    match value {
        b"now" | b"@0" | b"@00" | b"@0 +0000" | b"@0 -0000" => return crate::prune::relative_now(),
        b"never" => return Ok(0),
        _ => (),
    }
    let unsupported = || Error::unsupported("reflog deletion date");
    if let Some(raw) = value.strip_prefix(b"@") {
        if !raw.first().is_some_and(u8::is_ascii_digit) {
            return Err(unsupported());
        }
        return crate::prune::expiry_timestamp(raw)?.ok_or_else(unsupported);
    }
    if let Some(stamp) = crate::prune::relative_cutoff(value, crate::prune::relative_now, None)? {
        return Ok(stamp);
    }
    absolute_date(value)
}

impl Selection {
    fn index<H: HashKind>(&self, log: &Reflog<H>) -> Result<usize> {
        match *self {
            Self::Index(index) => Ok(index),
            Self::Date(time) => {
                // Git counts older entries even with non-monotonic timestamps.
                let mut newer = 0;
                for entry in log.checked_entries() {
                    if entry?.timestamp >= time && time != 0 {
                        newer += 1;
                    }
                }
                Ok(newer)
            }
        }
    }
}

// A later selector sees the preceding deletion, not an append or replacement
// by a different writer. Compare parsed rows because files can add a tab.
struct Deleted<H: HashKind> {
    log: Reflog<H>,
    ordinal: Option<usize>,
    rewrite: bool,
}

impl<H: HashKind> Deleted<H> {
    fn new(log: Reflog<H>, index: usize, rewrite: bool) -> Self {
        let ordinal = log.checked_entries().count().checked_sub(index).and_then(|n| n.checked_sub(1));
        Self { log, ordinal, rewrite }
    }

    fn check(&self, current: &Reflog<H>, files: bool) -> Result<()> {
        let changed = || Error::invalid("reflog changed between deletions");
        let mut actual = current.checked_entries();
        let mut previous = files.then(fori_core::Id::null);
        for (pos, row) in self.log.checked_entries().enumerate() {
            let mut row = row?;
            if self.ordinal == Some(pos) {
                continue;
            }
            if self.rewrite
                && let Some(id) = previous
            {
                row.old = id;
            }
            if actual.next().transpose()?.ok_or_else(changed)? != row {
                return Err(changed());
            }
            previous = Some(row.new);
        }
        if actual.next().transpose()?.is_some() {
            return Err(changed());
        }
        Ok(())
    }
}

pub(super) fn check_expiry<H: HashKind>(ctx: &mut Context<'_>) -> Result<ExitStatus> {
    let refs = refs::store::<H>(ctx)?;
    prune(ctx, &*refs, &["--all".into(), "--dry-run".into()], Prune::CheckExpiry)
}

// Recoverable errors normally allow other edits to proceed. If the
// diagnostic cannot be written, stop before publishing further edits.
fn edit_error(message: std::fmt::Arguments<'_>) -> Result<()> {
    use std::io::Write;
    writeln!(std::io::stderr().lock(), "error: {message}").map_err(|e| Error::io("write", "stderr", e))
}

fn warn_edit(step: usize, edits: usize, name: RefName<'_>, outcome: &str) {
    use std::io::Write;
    let _ = writeln!(
        std::io::stderr().lock(),
        "warning: reflog edit {step} of {edits} for '{}' {outcome}; inspect the logs before retrying",
        name.as_bytes().escape_ascii()
    );
}

fn prune<H: HashKind>(
    ctx: &mut Context<'_>,
    refs: &dyn RefStore<H>,
    args: &[OsString],
    mode: Prune,
) -> Result<ExitStatus> {
    let delete = mode == Prune::Delete;
    let drop_log = mode == Prune::Drop;
    let mut status = ExitStatus::Success;
    let (mut all, mut rewrite, mut dry_run) = (false, false, false);
    let mut update = false;
    let mut expiry = None;
    let mut unreachable = None;
    let mut verbose = false;
    let mut stale_fix = false;
    let mut single = false;
    let mut names = Vec::new();
    use crate::options::{Argument, Flags};
    let mut args = Flags::with_dash_operand(args);
    while let Some(arg) = args.next_with_end_of_options() {
        let flag = match arg {
            Argument::Operand(value) => {
                names.push(value.as_bytes());
                continue;
            }
            Argument::Flag(flag) => flag,
        };
        if flag == b"n" && !drop_log {
            dry_run = true;
            continue;
        }
        let Some(option) = flag.strip_prefix(b"--") else { return mode.unparsed(ctx, flag) };
        let mut parts = option.splitn(2, |&b| b == b'=');
        let name = parts.next().unwrap_or_default();
        if !delete && !drop_log && matches!(name, b"expire" | b"expire-unreachable") {
            let (name, target) =
                if name == b"expire" { ("expire", &mut expiry) } else { ("expire-unreachable", &mut unreachable) };
            let Some(raw) = parts.next().or_else(|| args.value()) else {
                let _ = edit_error(format_args!("option `{name}' requires a value"));
                return Ok(ExitStatus::Usage);
            };
            // A later override must not hide an invalid earlier cutoff.
            *target = Some(expire::cutoff(raw, name)?);
            continue;
        }
        let positive = name.strip_prefix(b"no-").unwrap_or(name);
        let target = match positive {
            b"all" if !delete => &mut all,
            b"single-worktree" if !delete => &mut single,
            b"rewrite" if !drop_log => &mut rewrite,
            b"updateref" if !drop_log => &mut update,
            b"dry-run" if !drop_log => &mut dry_run,
            b"verbose" if !drop_log => &mut verbose,
            b"stale-fix" if !delete && !drop_log => &mut stale_fix,
            _ => return mode.unparsed(ctx, flag),
        };
        if parts.next().is_some() {
            let _ = edit_error(format_args!("option `{}' takes no value", String::from_utf8_lossy(name)));
            return Ok(ExitStatus::Usage);
        }
        *target = name == positive;
    }
    if !dry_run {
        ctx.repo.layout.check_ref_writer()?;
    }
    if drop_log && all && !names.is_empty() {
        use std::io::Write;
        let _ = writeln!(std::io::stderr().lock(), "usage: references specified along with --all");
        return Ok(ExitStatus::Usage);
    }
    let policy = (!delete && !drop_log)
        .then(|| expire::Policy::from_config(&ctx.repo.config, [expiry, unreachable]))
        .transpose()?;
    let locked_expiry = policy.is_some()
        && !dry_run
        && !verbose
        && !rewrite
        && !update
        && !stale_fix
        && expiry.is_none()
        && unreachable.is_none();
    let mut settings_checked = false;
    let mut history = None;
    let mut stores = Vec::new();
    let mut work = Vec::new();
    if all {
        let registrations =
            if dry_run { crate::worktree::registrations(ctx)? } else { crate::worktree::stable_registrations(ctx)? };
        for wt in registrations {
            let current = wt.dir == ctx.repo.layout.git_dir;
            if !single || current {
                let store = refs::worktree_store::<H>(ctx, &wt.dir)?;
                stores.push((wt, current, store));
            }
        }
        for (wt, current, store) in &stores {
            let changed = || Error::invalid("worktree changed during reflog collection");
            let generation = crate::fsck::worktree_id(&wt.dir)?;
            let names = if dry_run || locked_expiry {
                if generation.is_none() && !*current && !wt.is_main() {
                    continue;
                }
                let Some(names) = wt.observe_refs(|| store.reflog_names())? else { continue };
                names
            } else {
                generation.ok_or_else(changed)?;
                store.reflog_names()?
            };
            for name in names {
                let key = RefName::new(&name)?;
                if !*current && key.split_scope().0 == fori_refs::Scope::Shared {
                    continue;
                }
                // A logs/ tree may contain placeholders left by other tools.
                // Preserve opaque files rather than treating them as empty logs.
                // A partly damaged log still fails closed during validation.
                let replan = locked_expiry && policy.as_ref().is_some_and(|policy| policy.replan(key));
                if !replan && ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files {
                    let log = if dry_run {
                        let Some(log) = wt.observe_refs(|| store.reflog_for_edit(key))? else { break };
                        log
                    } else {
                        store.reflog_for_edit(key)?
                    };
                    if log.checked_entries().next().is_some_and(|entry| entry.is_err())
                        && log.entries().next().is_none()
                    {
                        continue;
                    }
                }
                let cut = match &policy {
                    Some(policy) => {
                        if !settings_checked && policy.needs_settings(key) {
                            if let Err(err) = crate::gc::check_settings(ctx) {
                                if mode != Prune::CheckExpiry {
                                    return Err(err);
                                }
                                let _ = edit_error(format_args!("task 'reflog-expire' failed: {err}"));
                                return Ok(ExitStatus::Failure);
                            }
                            settings_checked = true;
                        }
                        if replan {
                            Plan::Expire
                        } else if dry_run {
                            let Some(cut) =
                                wt.observe_refs(|| policy.cut_with_history(ctx, &**store, key, &mut history))?
                            else {
                                break;
                            };
                            Plan::Ready(cut)
                        } else {
                            Plan::Ready(policy.cut_with_history(ctx, &**store, key, &mut history)?)
                        }
                    }
                    None => Plan::Ready(fori_refs::LogCut::Drop),
                };
                let registration = generation.filter(|_| !*current && !wt.is_main()).map(|stamp| (wt, stamp));
                work.push((&**store, name, cut, None, registration));
            }
            if !dry_run && !locked_expiry && crate::fsck::worktree_id(&wt.dir)? != generation {
                return Err(changed());
            }
        }
    }
    if delete && names.is_empty() {
        let _ = edit_error(format_args!("no reflog specified to delete"));
        return Ok(ExitStatus::Negative);
    }
    let mut last_delete = std::collections::HashMap::new();
    for input in names {
        // A failed branch expansion is fatal, not a missing log that permits later deletions.
        for mark in [b"@{u}".as_slice(), b"@{upstream}", b"@{p}", b"@{push}"] {
            if input.windows(mark.len()).any(|part| part.eq_ignore_ascii_case(mark)) {
                return Err(Error::unsupported("reflog tracking selector"));
            }
        }
        // Delete splits at the first @{. A previous checkout by itself supplies no log name.
        if delete && input.starts_with(b"@{-") {
            edit_error(format_args!("no reflog for '{}'", String::from_utf8_lossy(input)))?;
            status = ExitStatus::Negative;
            continue;
        }
        let (name, selection) = if delete {
            let Some((name, selection)) = delete_selector(input)? else {
                edit_error(format_args!("not a reflog: {}", String::from_utf8_lossy(input)))?;
                status = ExitStatus::Negative;
                continue;
            };
            (name, Some(selection))
        } else {
            (input, None)
        };
        let Some(full) = edit_log(ctx, refs, name)? else {
            if delete {
                edit_error(format_args!("no reflog for '{}'", String::from_utf8_lossy(input)))?;
            } else {
                edit_error(format_args!("reflog could not be found: '{}'", String::from_utf8_lossy(input)))?;
                if !drop_log {
                    return Ok(ExitStatus::Negative);
                }
            }
            status = ExitStatus::Negative;
            continue;
        };
        if !settings_checked {
            crate::gc::check_settings(ctx)?;
            settings_checked = true;
        }
        let key = RefName::new(&full)?;
        if delete {
            last_delete.insert(full.clone(), work.len());
        }
        let cut = match (selection, &policy) {
            (Some(selection), None) => Plan::Delete(selection),
            (None, Some(policy)) if locked_expiry && policy.replan(key) => Plan::Expire,
            (None, Some(policy)) => Plan::Ready(policy.cut_with_history(ctx, refs, key, &mut history)?),
            (None, None) if drop_log => {
                if work.iter().any(|(_, name, ..)| *name == full) {
                    edit_error(format_args!("reflog could not be found: '{}'", String::from_utf8_lossy(input)))?;
                    status = ExitStatus::Negative;
                    continue;
                }
                Plan::Ready(LogCut::Drop)
            }
            _ => return Err(Error::invalid("invalid reflog selector")),
        };
        if matches!(key.split_scope().0, fori_refs::Scope::Linked(_) | fori_refs::Scope::Main) {
            return Err(Error::unsupported("explicit cross-worktree log selector"));
        }
        work.push((refs, full, cut, Some(name), None));
    }
    drop(history);
    let mut locked_history = None;
    if stale_fix && !settings_checked {
        crate::gc::check_settings(ctx)?;
    }
    let mut stale = stale_fix.then(|| stale::Check::new(ctx, refs)).transpose()?;
    if stale_fix && verbose {
        ctx.out.write_all(b"Marking reachable objects...\n").map_err(crate::output_error)?;
    }
    let files = ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files;
    let select =
        |refs: &dyn RefStore<H>, name: RefName<'_>, selection: &Selection, last: Option<&Deleted<H>>| -> Result<_> {
            let target = (!dry_run && update && !verbose).then(|| refs.read(name)).transpose()?;
            let log = refs.reflog_for_edit(name)?;
            if let Some(last) = last {
                last.check(&log, files)?;
            }
            let index = selection.index(&log)?;
            let mut cut = log.delete_cut(index)?;
            if let Some(target) = target {
                // A clean append may survive ordinal deletion, but it must
                // explain the locked tip before --updateref can write it.
                cut = cut.with_append_witness(&log, target);
            }
            Ok((cut, log, index))
        };
    // Preflight every distinct log before writing any of them.
    let mut prior = std::collections::HashMap::<Vec<u8>, Deleted<H>>::new();
    for (step, (refs, name, plan, _, _)) in work.iter_mut().enumerate() {
        // Check the files writer's namespace before an earlier edit can be published.
        if !dry_run && files && !name.starts_with(b"refs/") {
            let key = RefName::new(name)?;
            if !key.is_root() && !key.is_branch_slot() {
                return Err(Error::unsupported("special reflog"));
            }
        }
        let Plan::Delete(selection) = plan else { continue };
        if prior.contains_key(name) {
            continue;
        }
        let (cut, log, index) = select(*refs, RefName::new(name)?, selection, None)?;
        *plan = Plan::Ready(cut);
        if !dry_run && last_delete.get(name) != Some(&step) {
            prior.insert(name.clone(), Deleted::new(log, index, rewrite));
        }
    }
    let edits = work.len();
    let mut completed = 0usize;
    for (step, (refs, name, plan, selector, registration)) in work.into_iter().enumerate() {
        let name = RefName::new(&name)?;
        let same_worktree = || -> Result<bool> {
            let Some((wt, stamp)) = registration else { return Ok(true) };
            Ok(crate::fsck::worktree_id(&wt.dir)? == Some(stamp))
        };
        if dry_run && !same_worktree()? {
            continue;
        }
        let vanished = || -> Result<bool> {
            let Some((wt, _)) = registration else { return Ok(false) };
            Ok(crate::fsck::worktree_id(&wt.dir)?.is_none() || crate::worktree::read(&wt.dir.join("gitdir"))?.is_none())
        };
        let result = if matches!(plan, Plan::Expire) {
            if vanished()? || !same_worktree()? {
                continue;
            }
            let policy = policy.as_ref().ok_or_else(|| Error::invalid("missing reflog expiry policy"))?;
            if files && refs.reflog_for_edit(name).is_ok_and(|log| !policy.might_expire(name, &log)) {
                continue;
            }
            let result = refs.expire_log(name, &mut |log| {
                if vanished()? || !same_worktree()? {
                    return Ok(None);
                }
                // An opaque placeholder is not a log. A damaged log with real rows still fails closed.
                if files
                    && log.checked_entries().next().is_some_and(|entry| entry.is_err())
                    && log.entries().next().is_none()
                {
                    return Ok(None);
                }
                let cut = policy.cut_for_image(ctx, refs, name, log, &mut locked_history)?;
                // Git adds a table for every expired log, whether or not a row goes.
                if !files {
                    return Ok(Some(cut));
                }
                for (pos, entry) in log.checked_entries().enumerate() {
                    if cut.removes(pos, &entry?) {
                        return Ok(Some(cut));
                    }
                }
                Ok(None)
            });
            if result.as_ref().is_err_and(|e| e.is_not_found() && !e.is_ref_published()) && vanished()? {
                continue;
            }
            // Nothing is due: Git's added table is not worth failing on a peer's lock.
            if !files
                && result.as_ref().is_err_and(|e| matches!(e.reason(), fori_core::Reason::Locked(_)))
                && refs.reflog_for_edit(name).is_ok_and(|log| !policy.might_expire(name, &log))
            {
                continue;
            }
            result
        } else {
            // Reselecting a repeated ordinal or resolving a shorthand can fail
            // after an earlier edit, even before the next writer is called.
            let cut = (|| -> Result<_> {
                let mut cut = match plan {
                    Plan::Expire => return Err(Error::invalid("unexpected expiry plan")),
                    Plan::Ready(cut) => cut,
                    Plan::Delete(selection) => {
                        let last =
                            prior.remove(name.as_bytes()).ok_or_else(|| Error::invalid("missing prior reflog"))?;
                        let (cut, log, index) = select(refs, name, &selection, Some(&last))?;
                        if last_delete.get(name.as_bytes()) != Some(&step) {
                            prior.insert(name.as_bytes().to_vec(), Deleted::new(log, index, rewrite));
                        }
                        cut
                    }
                };
                // A peer can advance a branch and restore the same rows. Capture
                // the target and log before stale-fix walks or output can block.
                let destructive = update || rewrite || stale_fix || !matches!(cut, LogCut::Before(0));
                let witness = !dry_run && (verbose || (!delete && destructive));
                if witness || verbose || stale.is_some() {
                    // Plain --all must not scan packed-refs once per log.
                    let target = (witness && (verbose || update)).then(|| refs.read(name)).transpose()?;
                    let log = refs.reflog_for_edit(name)?;
                    if let Some(check) = &mut stale {
                        cut = check.cut(&log, cut)?;
                    }
                    if verbose {
                        let mut previous = fori_core::Id::null();
                        for (pos, entry) in log.checked_entries().enumerate() {
                            let mut entry = entry?;
                            if rewrite && files {
                                entry.old = previous;
                            }
                            let status: &[u8] = if !cut.removes(pos, &entry) {
                                if !dry_run {
                                    previous = entry.new;
                                }
                                b"keep "
                            } else if dry_run {
                                b"would prune "
                            } else {
                                b"prune "
                            };
                            ctx.out
                                .write_all(&[status, entry.message].concat())
                                .and_then(|()| ctx.out.write_all(b"\n"))
                                .map_err(crate::output_error)?;
                        }
                        if !dry_run {
                            ctx.out.flush().map_err(crate::output_error)?;
                        }
                    }
                    if let Some(target) = target {
                        cut = cut.with_witness(log, target);
                    } else if witness {
                        cut = cut.with_log_witness(log);
                    }
                }
                Ok(cut)
            })()
            .and_then(|cut| {
                if !dry_run {
                    if let Some(input) = selector
                        && edit_log(ctx, refs, input)?.as_deref() != Some(name.as_bytes())
                    {
                        return Err(Error::invalid("reflog target changed before update"));
                    }
                    if !same_worktree()? {
                        return Err(Error::invalid("worktree changed before reflog update"));
                    }
                }
                Ok(cut)
            })
            .inspect_err(|_| {
                if completed != 0 {
                    warn_edit(step + 1, edits, name, "failed");
                }
            })?;
            if dry_run {
                continue;
            }
            if update { refs.prune_log_update(name, cut, rewrite) } else { refs.prune_log(name, cut, rewrite) }
        };
        if let Err(e) = result {
            let fori_core::Reason::Locked(path) = e.reason() else {
                // Retrying a published ordinal can delete a different entry.
                if e.is_ref_published() || step != 0 {
                    let outcome = if e.is_ref_published() { "was published" } else { "failed" };
                    warn_edit(step + 1, edits, name, outcome);
                }
                return Err(e);
            };
            if let Some(last) = prior.get_mut(name.as_bytes()) {
                last.ordinal = None;
                last.rewrite = false;
            }
            if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable {
                // Git propagates REFTABLE_LOCK_ERROR (-5) as the process status.
                status = ExitStatus::Code(status.code() | 251);
                if drop_log {
                    let _ = edit_error(format_args!("{e}"));
                }
                if !delete {
                    break;
                }
                continue;
            }
            if drop_log {
                if completed != 0 {
                    warn_edit(step + 1, edits, name, "failed");
                }
                return Err(e);
            }
            let (private, shared) = ctx.repo.layout.ref_dirs();
            let prefix = if path.starts_with(shared.join("logs")) || path.starts_with(private.join("logs")) {
                String::new()
            } else {
                format!("cannot lock ref '{}': ", String::from_utf8_lossy(name.as_bytes()))
            };
            status = ExitStatus::Negative;
            if edit_error(format_args!(
                "{prefix}Unable to create '{}': File exists.\n\n{}",
                path.display(),
                crate::lock_holder(path).as_deref().unwrap_or(
                    "Another git process seems to be running in this repository, or the lock file may be stale"
                )
            ))
            .is_err()
            {
                break;
            }
        } else {
            completed += 1;
        }
    }
    // Missing operands and lock conflicts can also precede a successful
    // edit. A completed call need not have removed a row.
    if completed != 0 && status.code() != 0 {
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr().lock(),
            "warning: reflog command failed (completed edits: {completed}); inspect the logs before retrying"
        );
    }
    Ok(status)
}
