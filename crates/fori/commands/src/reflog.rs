pub(super) mod expire;
mod stale;
use crate::{Context, ExitStatus, effects::refs, log::show_reflog as show, revision};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_refs::{RefName, RefStore};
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
        [cmd, flag] if cmd == "expire" && flag == "-h" => {
            ctx.line(b"usage: git reflog expire [--expire=<time>] [--expire-unreachable=<time>]\n                         [--rewrite] [--updateref] [--stale-fix]\n                         [--dry-run | -n] [--verbose] [--all [--single-worktree] | <refs>...]\n")?;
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
            if matches!(tail, [flag] if flag == "-h") {
                ctx.line(usage.as_bytes())?;
                return Ok(ExitStatus::Success);
            }
            let name = match tail {
                [flag, name] if flag == "--" || flag == "--end-of-options" => name,
                [name] if !name.as_bytes().starts_with(b"-") => name,
                _ => {
                    if let Some(option) = tail.first().and_then(|s| s.as_bytes().strip_prefix(b"--"))
                        && !option.is_empty()
                    {
                        eprintln!("error: unknown option `{}'", String::from_utf8_lossy(option));
                    }
                    eprintln!("{usage}");
                    return Ok(ExitStatus::Usage);
                }
            };
            let Ok(name) = RefName::new(name.as_bytes()) else { return Ok(ExitStatus::Failure) };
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

pub(crate) fn resolve<H: HashKind>(refs: &dyn RefStore<H>, input: &[u8]) -> Result<Vec<u8>> {
    let input = if matches!(input, b"" | b"@") { b"HEAD".as_slice() } else { input };
    for prefix in [b"".as_slice(), b"refs/", b"refs/tags/", b"refs/heads/", b"refs/remotes/"] {
        let full = [prefix, input].concat();
        let Ok(name) = RefName::new(&full) else { continue };
        if !name.is_root()
            && !full.starts_with(b"refs/")
            && !matches!(name.split_scope().0, fori_refs::Scope::Linked(_) | fori_refs::Scope::Main)
        {
            continue;
        }
        if refs.reflog_exists(name)? || refs.read(name)?.is_some() {
            return Ok(full);
        }
    }
    Err(Error::invalid(format!("no reflog for '{}'", String::from_utf8_lossy(input))))
}

pub(crate) fn selector(
    input: &[u8],
    date: impl FnOnce(&[u8]) -> Result<u64>,
) -> Result<(&[u8], Option<usize>, Option<u64>)> {
    if let Some(pos) = input.windows(2).position(|part| part == b"@{") {
        let (name, tail) = input.split_at(pos);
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
    Delete,
    Drop,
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
    for arg in args {
        match arg.as_bytes() {
            b"--all" if !delete => all = true,
            b"--single-worktree" if !delete => single = true,
            b"--no-all" if !delete => all = false,
            b"--no-single-worktree" if !delete => single = false,
            opt if drop_log && opt.starts_with(b"-") => return Ok(ExitStatus::Usage),
            b"--rewrite" => rewrite = true,
            b"--updateref" => update = true,
            b"--dry-run" | b"-n" => dry_run = true,
            b"--verbose" => verbose = true,
            b"--stale-fix" if !delete => stale_fix = true,
            b"--no-stale-fix" if !delete => stale_fix = false,
            value if value.starts_with(b"--expire=") && !delete => expiry = value.strip_prefix(b"--expire="),
            value if value.starts_with(b"--expire-unreachable=") && !delete => {
                unreachable = value.strip_prefix(b"--expire-unreachable=")
            }
            opt if opt.starts_with(b"-") => return Err(Error::unsupported("reflog expiry option")),
            value => names.push(value),
        }
    }
    if !dry_run {
        ctx.repo.layout.check_ref_writer()?;
    }
    if drop_log && all && !names.is_empty() {
        eprintln!("usage: references specified along with --all");
        return Ok(ExitStatus::Usage);
    }
    let policy = (mode == Prune::Expire).then(|| expire::Policy::new(ctx, [expiry, unreachable])).transpose()?;
    let mut history = None;
    let mut stores = Vec::new();
    let mut work = Vec::new();
    if all {
        for wt in crate::worktree::registrations(ctx)? {
            let current = wt.dir == ctx.repo.layout.git_dir;
            if !single || current {
                stores.push((current, refs::worktree_store::<H>(ctx, &wt.dir)?));
            }
        }
        for (current, store) in &stores {
            for name in store.reflog_names()? {
                let key = RefName::new(&name)?;
                if !*current && key.split_scope().0 == fori_refs::Scope::Shared {
                    continue;
                }
                // A logs/ tree may contain placeholders left by other tools.
                // Preserve opaque files rather than treating them as empty logs.
                // A partly damaged log still fails closed during validation.
                if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files {
                    let log = store.reflog(key)?;
                    if log.checked_entries().next().is_some_and(|entry| entry.is_err())
                        && log.entries().next().is_none()
                    {
                        continue;
                    }
                }
                let cut = match &policy {
                    Some(policy) => policy.cut_with_history(ctx, &**store, key, &mut history)?,
                    None => fori_refs::LogCut::Drop,
                };
                work.push((&**store, name, cut));
            }
        }
    }
    if delete && names.is_empty() {
        return Ok(ExitStatus::Usage);
    }
    for input in names {
        let (name, pos, before) = if delete { selector(input, absolute_date)? } else { (input, None, None) };
        let full = match resolve(refs, name) {
            Ok(full) => full,
            Err(e)
                if !delete && matches!(e.reason(), fori_core::Reason::Invalid(s) if s.starts_with("no reflog for")) =>
            {
                eprintln!("error: reflog could not be found: '{}'", String::from_utf8_lossy(input));
                if drop_log {
                    status = ExitStatus::Negative;
                    continue;
                }
                return Ok(ExitStatus::Negative);
            }
            Err(e) => return Err(e),
        };
        let cut = match (pos, before, &policy) {
            (Some(index), None, None) => {
                let key = RefName::new(&full)?;
                if !refs.reflog_exists(key)? {
                    eprintln!("error: no reflog for '{}'", String::from_utf8_lossy(input));
                    status = ExitStatus::Negative;
                    continue;
                }
                refs.reflog(key)?.delete_cut(index)?
            }
            (None, Some(time), None) => {
                let log = refs.reflog(RefName::new(&full)?)?;
                // Git counts older entries, even for non-monotonic timestamps.
                // Capture the selected line from the same snapshot for locked revalidation.
                let mut newer = 0;
                let mut matched = false;
                for entry in log.checked_entries() {
                    if entry?.timestamp < time || time == 0 {
                        matched = true;
                    } else {
                        newer += 1;
                    }
                }
                if !matched {
                    continue;
                }
                log.delete_cut(newer)?
            }
            (None, None, Some(policy)) => policy.cut_with_history(ctx, refs, RefName::new(&full)?, &mut history)?,
            (None, None, None) if drop_log => {
                if !refs.reflog_exists(RefName::new(&full)?)? || work.iter().any(|(_, name, _)| *name == full) {
                    eprintln!("error: reflog could not be found: '{}'", String::from_utf8_lossy(input));
                    status = ExitStatus::Negative;
                    continue;
                }
                fori_refs::LogCut::Drop
            }
            _ => return Err(Error::invalid("invalid reflog selector")),
        };
        if matches!(RefName::new(&full)?.split_scope().0, fori_refs::Scope::Linked(_) | fori_refs::Scope::Main) {
            return Err(Error::unsupported("explicit cross-worktree log selector"));
        }
        work.push((refs, full, cut));
    }
    drop(history);
    drop(policy);
    let mut stale = stale_fix.then(|| stale::Check::new(ctx, refs)).transpose()?;
    if stale_fix && verbose {
        ctx.line(b"Marking reachable objects...")?;
    }
    for (refs, name, cut) in work {
        let name = RefName::new(&name)?;
        let cut = match &mut stale {
            Some(check) => check.cut(refs, name, cut)?,
            None => cut,
        };
        if verbose && refs.reflog_exists(name)? {
            let log = refs.reflog(name)?;
            let mut previous = fori_core::Id::null();
            for (pos, entry) in log.checked_entries().enumerate() {
                let mut entry = entry?;
                if rewrite && ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files {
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
                ctx.line(&[status, entry.message].concat())?;
            }
        }
        if !dry_run {
            let result =
                if update { refs.prune_log_update(name, cut, rewrite) } else { refs.prune_log(name, cut, rewrite) };
            if let Err(e) = result {
                let fori_core::Reason::Locked(path) = e.reason() else { return Err(e) };
                if mode != Prune::Expire {
                    return Err(e);
                }
                if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable {
                    // Git propagates REFTABLE_LOCK_ERROR (-5) as the process status.
                    return Ok(ExitStatus::Code(251));
                }
                let (private, shared) = ctx.repo.layout.ref_dirs();
                let prefix = if path.starts_with(shared.join("logs")) || path.starts_with(private.join("logs")) {
                    String::new()
                } else {
                    format!("cannot lock ref '{}': ", String::from_utf8_lossy(name.as_bytes()))
                };
                eprintln!(
                    "error: {prefix}Unable to create '{}': File exists.\n\n{}",
                    path.display(),
                    crate::lock_holder(path).as_deref().unwrap_or(
                        "Another git process seems to be running in this repository, or the lock file may be stale"
                    )
                );
                status = ExitStatus::Negative;
            }
        }
    }
    Ok(status)
}
