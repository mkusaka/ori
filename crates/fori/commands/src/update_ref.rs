//! Ref edits are validated here; expected values are checked by the backend under lock.
use crate::{Context, ExitStatus, effects::refs::publish, revision};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore, Target};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

mod input;

#[derive(Default)]
struct Options<'a> {
    stdin: bool,
    batch: bool,
    nul: bool,
    delete: bool,
    immediate: bool,
    create_log: bool,
    quiet: bool,
    short: bool,
    message: &'a [u8],
    args: Vec<&'a [u8]>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    parse(ctx, args, false)
}

pub(crate) fn symbolic(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    parse(ctx, args, true)
}

fn parse(ctx: &mut Context<'_>, args: &[OsString], sym: bool) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut args = args.iter().map(|arg| arg.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" => {
                opts.args.extend(args);
                break;
            }
            b"-d" => opts.delete = true,
            b"--delete" if sym => opts.delete = true,
            b"--short" if sym => opts.short = true,
            b"--no-recurse" if sym => opts.immediate = true,
            b"--recurse" if sym => opts.immediate = false,
            b"-q" | b"--quiet" if sym => opts.quiet = true,
            b"--no-deref" if !sym => opts.immediate = true,
            b"--create-reflog" if !sym => opts.create_log = true,
            b"--no-create-reflog" if !sym => opts.create_log = false,
            b"--no-no-deref" if !sym => opts.immediate = false,
            b"--stdin" if !sym => opts.stdin = true,
            b"-z" if !sym => opts.nul = true,
            b"--batch-updates" if !sym => opts.batch = true,
            b"--no-batch-updates" if !sym => opts.batch = false,
            b"-m" => {
                let Some(reason) = args.next() else { return Ok(ExitStatus::Usage) };
                if reason.is_empty() {
                    return Err(Error::invalid("Refusing to perform update with empty message"));
                }
                opts.message = reason;
            }
            _ if arg.starts_with(b"-") => return Err(Error::unsupported("reference option")),
            _ => opts.args.push(arg),
        }
    }
    if opts.batch && !opts.stdin {
        return Err(Error::invalid("--batch-updates can only be used with --stdin"));
    }
    if opts.nul && !opts.stdin {
        eprintln!("usage: git update-ref [<options>] -d <refname> [<old-oid>]");
        return Ok(ExitStatus::Usage);
    }
    match (ctx.repo.layout.format, sym) {
        (Format::Sha1, true) => symref::<Sha1>(ctx, opts),
        (Format::Sha256, true) => symref::<Sha256>(ctx, opts),
        (Format::Sha1, false) => direct::<Sha1>(ctx, opts),
        (Format::Sha256, false) => direct::<Sha256>(ctx, opts),
    }
}

// A linked worktree store already locks the private and shared stacks
// together. Select it for the entire transaction, not one edit at a time.
fn linked_store<H: HashKind>(ctx: &Context<'_>, edits: &mut [Edit<'_, H>]) -> Result<Option<Box<dyn RefStore<H>>>> {
    use fori_refs::Scope;
    // A deletion must not interpret arbitrary repository metadata as a loose ref.
    if let Some(edit) = edits.iter().find(|edit| {
        let name = edit.name.as_bytes();
        matches!(edit.change, Change::Delete)
            && !name.starts_with(b"refs/")
            && !name.iter().all(|b| b.is_ascii_uppercase() || *b == b'_')
    }) {
        return Err(Error::invalid(format!(
            "refusing to update ref with bad name '{}'",
            String::from_utf8_lossy(edit.name.as_bytes())
        )));
    }
    let Some(id) = edits.iter().find_map(|edit| match edit.name.split_scope().0 {
        Scope::Linked(id) => Some(id),
        _ => None,
    }) else {
        return Ok(None);
    };
    if ctx.repo.layout.ref_payload.is_some() {
        return Err(Error::unsupported("cross-worktree alternate reference transaction"));
    }
    if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable {
        return Err(Error::unsupported("cross-worktree reftable transaction"));
    }
    let hooks = fori_repo::Hooks::new(&ctx.repo)?;
    if hooks.find("reference-transaction").is_some() || hooks.configured("reference-transaction")?.next().is_some() {
        // Hook input must retain the fully qualified names.
        return Err(Error::unsupported("cross-worktree reference hooks"));
    }
    for edit in edits.iter_mut() {
        RefName::new(edit.name.as_bytes())?;
        let (scope, name) = edit.name.split_scope();
        match scope {
            Scope::Linked(other) if id == other && name.as_bytes().starts_with(b"refs/") => edit.name = name,
            Scope::Shared if matches!(edit.expected, Expected::Missing) => (),
            _ => return Err(Error::unsupported("multiple worktree reference contexts")),
        }
        if matches!(edit.change, Change::Symbolic(_)) {
            return Err(Error::unsupported("cross-worktree symbolic update"));
        }
    }
    let dir = ctx.repo.layout.common_dir.join("worktrees").join(std::ffi::OsStr::from_bytes(id));
    if !dir.canonicalize().is_ok_and(|path| path == dir)
        || !dir.join("commondir").is_file()
        || !dir.join("gitdir").is_file()
    {
        return Err(Error::invalid("unknown worktree for reference update"));
    }
    crate::effects::refs::worktree_store(ctx, &dir).map(Some)
}

fn direct<H: HashKind>(ctx: &Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    if opts.stdin {
        return input::run::<H>(ctx, opts);
    }
    let (name, value, old) = match (opts.delete, opts.args.as_slice()) {
        (true, [name, rest @ ..]) if rest.len() <= 1 => (*name, None, rest.first()),
        (false, [name, value, rest @ ..]) if rest.len() <= 1 => (*name, Some(*value), rest.first()),
        _ => return Ok(ExitStatus::Usage),
    };
    let name = if opts.delete { RefName::for_deletion(name)? } else { RefName::new(name)? };
    let refs = crate::effects::refs::store::<H>(ctx)?;
    let follow = if opts.immediate { Follow::NoDeref } else { Follow::Dereference };
    let change = match value {
        None => Change::Delete,
        Some(b"") => return Err(Error::invalid("not a valid SHA1")),
        Some(value) => {
            let id = revision::resolve::<H>(ctx, value)?.id;
            if id.is_null() { Change::Delete } else { Change::Set(id) }
        }
    };
    let expected = match old {
        None => Expected::Any,
        Some(value) => {
            let id = if value.is_empty() { fori_core::Id::null() } else { revision::resolve::<H>(ctx, value)?.id };
            if !id.is_null() {
                Expected::Id(id)
            } else if opts.delete {
                Expected::Any
            } else {
                Expected::Missing
            }
        }
    };
    let mut edit = Edit { name, expected, change, follow, message: opts.message };
    let refs = match linked_store(ctx, std::slice::from_mut(&mut edit)) {
        Ok(other) => other.unwrap_or(refs),
        Err(error) if opts.delete && matches!(error.reason(), fori_core::Reason::Invalid(_)) => {
            eprintln!("error: {error}");
            return Ok(ExitStatus::Failure);
        }
        Err(error) => return Err(error),
    };
    match crate::effects::refs::publish_named(ctx, &*refs, edit, opts.create_log) {
        Err(e)
            if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable
                && matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg == "entry too large") =>
        {
            let name = String::from_utf8_lossy(name.as_bytes());
            Err(Error::invalid(format!("update_ref failed for ref '{name}': reftable: transaction failure: {e}")))
        }
        Err(e) if opts.delete => {
            eprintln!("error: {e}");
            Ok(ExitStatus::Failure)
        }
        Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg == "ref updates forbidden inside quarantine environment" || msg == "cannot lock references" || msg.starts_with("cannot lock ref '") || msg.contains("' exists; cannot create '")) =>
        {
            let name = String::from_utf8_lossy(name.as_bytes());
            Err(Error::invalid(format!("update_ref failed for ref '{name}': {e}")))
        }
        result => result.map(|()| ExitStatus::Success),
    }
}

fn symref<H: HashKind>(ctx: &mut Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    let (name, target) = match opts.args.as_slice() {
        [name] => (*name, None),
        [name, target] if !opts.delete => (*name, Some(*target)),
        _ => return Ok(ExitStatus::Usage),
    };
    if target.is_some() || opts.delete {
        ctx.repo.layout.check_ref_writer()?;
    }
    let refs = crate::effects::refs::store::<H>(ctx)?;
    let reference = RefName::new(name)?;
    let change = if let Some(target) = target {
        if name == b"HEAD" && !target.starts_with(b"refs/") {
            return Err(Error::invalid("Refusing to point HEAD outside of refs/"));
        }
        Change::Symbolic(RefName::new(target)?)
    } else {
        let dest = if opts.delete || opts.immediate {
            match refs.read(reference)? {
                Some(Target::Symbolic(first)) => Some(first),
                _ => None,
            }
        } else {
            let resolved = if name == b"HEAD" {
                crate::revision::initial_head(ctx, &*refs)?
            } else {
                refs.resolve_for_display(reference)?
            };
            (resolved.name != name).then_some(resolved.name)
        };
        let Some(dest) = dest else {
            let label = String::from_utf8_lossy(name);
            if opts.delete {
                return Err(Error::invalid(format!("Cannot delete {label}, not a symbolic ref")));
            }
            if opts.quiet {
                return Ok(ExitStatus::Failure);
            }
            return Err(Error::invalid(format!("ref {label} is not a symbolic ref")));
        };
        if !opts.delete {
            ctx.line(if opts.short { shorten(&*refs, &dest)? } else { &dest })?;
            return Ok(ExitStatus::Success);
        }
        if name == b"HEAD" {
            return Err(Error::invalid("deleting 'HEAD' is not allowed"));
        }
        Change::Delete
    };
    let edit =
        Edit { name: reference, expected: Expected::Any, change, follow: Follow::NoDeref, message: opts.message };
    match publish(ctx, &*refs, &[edit], false) {
        Ok(()) => Ok(ExitStatus::Success),
        Err(e) => {
            eprintln!("error: {e}");
            Ok(ExitStatus::Failure)
        }
    }
}

// Non-strict shortening checks only names that would win DWIM resolution.
pub(crate) fn shorten<'a, H: HashKind>(refs: &dyn RefStore<H>, target: &'a [u8]) -> Result<&'a [u8]> {
    let rules: [(&[u8], &[u8]); 6] = [
        (b"", b""),
        (b"refs/", b""),
        (b"refs/tags/", b""),
        (b"refs/heads/", b""),
        (b"refs/remotes/", b""),
        (b"refs/remotes/", b"/HEAD"),
    ];
    for (i, &(prefix, suffix)) in rules.iter().enumerate().rev() {
        let Some(short) = target.strip_prefix(prefix).and_then(|s| s.strip_suffix(suffix)) else { continue };
        let mut ambiguous = false;
        for &(earlier, end) in rules.iter().take(i) {
            let candidate = [earlier, short, end].concat();
            if let Ok(name) = RefName::new(&candidate)
                && refs.resolve(name)?.id.is_some()
            {
                ambiguous = true;
                break;
            }
        }
        if !ambiguous {
            return Ok(short);
        }
    }
    Ok(target)
}
