//! Ref edits are validated here; expected values are checked by the backend under lock.
use crate::{Context, ExitStatus, refs::Destination, revision};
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

// Git's builtin/{symbolic-ref,update-ref}.c list options in diagnostic order.
const SYMBOLIC: &[&[u8]] = &[b"quiet", b"delete", b"short", b"recurse"];
const DIRECT: &[&[u8]] = &[b"deref", b"stdin", b"create-reflog", b"batch-updates"];

pub(super) fn usage(out: &mut dyn std::io::Write, sym: bool) -> Result<ExitStatus> {
    let (name, options) = if sym {
        (
            b"symbolic-ref".as_slice(),
            "    -q, --[no-]quiet      suppress error message for non-symbolic (detached) refs
    -d, --[no-]delete     delete symbolic ref
    --[no-]short          shorten ref output
    --[no-]recurse        recursively dereference (default)
    -m <reason>           reason of the update",
        )
    } else {
        (
            b"update-ref".as_slice(),
            "    -m <reason>           reason of the update
    -d                    delete the reference
    --no-deref            update <refname> not the one it points to
    --deref               opposite of --no-deref
    -z                    stdin has NUL-terminated arguments
    --[no-]stdin          read updates from stdin
    --[no-]create-reflog  create a reflog
    -0, --[no-]batch-updates
                          batch reference updates",
        )
    };
    let synopsis = crate::help::reserved_usage(name).ok_or_else(|| Error::invalid("missing reference usage"))?;
    writeln!(out, "{synopsis}\n\n{options}\n").map_err(crate::output_error)?;
    Ok(ExitStatus::Success)
}

fn usage_error(sym: bool) -> Result<ExitStatus> {
    usage(&mut std::io::stderr().lock(), sym)?;
    Ok(ExitStatus::Usage)
}

fn parse(ctx: &mut Context<'_>, args: &[OsString], sym: bool) -> Result<ExitStatus> {
    crate::refs::default_config(ctx)?;
    let mut opts = Options::default();
    let mut message = None;
    let mut args = args.iter().map(|arg| arg.as_bytes());
    while let Some(arg) = args.next() {
        if matches!(arg, b"--" | b"--end-of-options") {
            opts.args.extend(args);
            break;
        }
        if matches!(arg, b"--help" | b"--help-all") {
            return usage(ctx.out, sym);
        }
        if let Some(long) = arg.strip_prefix(b"--") {
            // Git declares no-deref as the positive option, with two inverse spellings.
            let names = if sym {
                SYMBOLIC
            } else if long.starts_with(b"no-no-") {
                &[b"no-deref".as_slice()]
            } else {
                DIRECT
            };
            let Some((key, enabled)) = crate::options::long_option(long, names)? else {
                return usage_error(sym);
            };
            if long.contains(&b'=') {
                let label = match key {
                    b"deref" if enabled => "no-no-deref".into(),
                    b"deref" => "no-deref".into(),
                    _ if enabled => String::from_utf8_lossy(key),
                    _ => format!("no-{}", String::from_utf8_lossy(key)).into(),
                };
                eprintln!("error: option `{label}' takes no value");
                return Ok(ExitStatus::Usage);
            }
            match key {
                b"quiet" => opts.quiet = enabled,
                b"delete" => opts.delete = enabled,
                b"short" => opts.short = enabled,
                b"recurse" | b"deref" => opts.immediate = !enabled,
                b"no-deref" => opts.immediate = enabled,
                b"stdin" => opts.stdin = enabled,
                b"create-reflog" => opts.create_log = enabled,
                b"batch-updates" => opts.batch = enabled,
                _ => return Err(Error::unsupported("reference option")),
            }
        } else if let [b'-', flags @ ..] = arg
            && !flags.is_empty()
        {
            // The declared long option is no-deref; -der is a short cluster.
            if (sym || !flags.starts_with(b"d")) && crate::options::short_typo(arg, if sym { SYMBOLIC } else { DIRECT })
            {
                return Ok(ExitStatus::Usage);
            }
            let mut flags = flags.iter();
            while let Some(&flag) = flags.next() {
                match flag {
                    b'h' => return usage(ctx.out, sym),
                    b'd' => opts.delete = true,
                    b'q' if sym => opts.quiet = true,
                    b'z' if !sym => opts.nul = true,
                    b'0' if !sym => opts.batch = true,
                    b'm' => {
                        message = if flags.as_slice().is_empty() { args.next() } else { Some(flags.as_slice()) };
                        if message.is_none() {
                            eprintln!("error: switch `m' requires a value");
                            return Ok(ExitStatus::Usage);
                        }
                        break;
                    }
                    _ => {
                        if flag.is_ascii() {
                            eprintln!("error: unknown switch `{}'", char::from(flag));
                        } else {
                            eprintln!("error: unknown non-ascii option in string: `{}'", String::from_utf8_lossy(arg));
                        }
                        return usage_error(sym);
                    }
                }
            }
        } else {
            opts.args.push(arg);
        }
    }
    if let Some(reason) = message {
        if reason.is_empty() {
            return Err(Error::invalid(if sym {
                "Refusing to perform update with empty message"
            } else {
                "Refusing to perform update with empty message."
            }));
        }
        opts.message = reason;
    }
    if opts.batch && !opts.stdin {
        return Err(Error::invalid("--batch-updates can only be used with --stdin"));
    }
    if opts.nul && !opts.stdin {
        return usage_error(false);
    }
    match (ctx.repo.layout.format, sym) {
        (Format::Sha1, true) => symref::<Sha1>(ctx, opts),
        (Format::Sha256, true) => symref::<Sha256>(ctx, opts),
        (Format::Sha1, false) => direct::<Sha1>(ctx, opts),
        (Format::Sha256, false) => direct::<Sha256>(ctx, opts),
    }
}

fn bad_name(name: &[u8]) -> Error {
    Error::invalid(format!("refusing to update ref with bad name '{}'", String::from_utf8_lossy(name)))
}

// Git's transaction_refname_valid uses the safe-name rule for every row
// without a nonzero new OID, including verifies and symbolic writes.
fn destination(name: RefName<'_>, writes_oid: bool) -> Result<RefName<'_>> {
    let bytes = name.as_bytes();
    if name.is_pseudo() {
        return Err(Error::invalid(format!("refusing to update pseudoref '{}'", String::from_utf8_lossy(bytes))));
    }
    if !writes_oid && !bytes.starts_with(b"refs/") && !bytes.iter().all(|b| b.is_ascii_uppercase() || *b == b'_') {
        return Err(bad_name(bytes));
    }
    Ok(name)
}

// A linked worktree store already locks the private and shared stacks
// together. Select it for the entire transaction, not one edit at a time.
fn linked_store<H: HashKind>(ctx: &Context<'_>, edits: &mut [Edit<'_, H>]) -> Result<Option<Box<dyn RefStore<H>>>> {
    use fori_refs::Scope;
    let Some(id) = edits.iter().find_map(|edit| match edit.name.split_scope().0 {
        Scope::Linked(id) => Some(id),
        _ => None,
    }) else {
        return Ok(None);
    };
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
        _ => return usage_error(false),
    };
    let follow = if opts.immediate { Follow::NoDeref } else { Follow::Dereference };
    // Resolving an operand can itself walk history while another client checks out.
    // Defer errors to keep operand and destination diagnostics in Git's order.
    let refs = crate::effects::refs::store::<H>(ctx)?;
    let before = RefName::for_deletion(name)
        .ok()
        .filter(|name| !name.is_pseudo() && !matches!(name.split_scope().0, fori_refs::Scope::Linked(_)))
        .map(|name| Destination::read(&*refs, name, follow));
    let resolve = |value: &[u8], kind: &str| {
        revision::resolve::<H>(ctx, value).map(|r| r.id).map_err(|e| {
            if revision::is_missing(&e) {
                Error::invalid(format!("{}: not a valid {kind}SHA1", String::from_utf8_lossy(value)))
            } else {
                e
            }
        })
    };
    let change = match value {
        None => Change::Delete,
        Some(value) => {
            let id = resolve(value, "")?;
            if id.is_null() { Change::Delete } else { Change::Set(id) }
        }
    };
    let expected = match old {
        None => Expected::Any,
        Some(value) => {
            let id = if value.is_empty() { fori_core::Id::null() } else { resolve(value, "old ")? };
            if !id.is_null() {
                Expected::Id(id)
            } else if opts.delete {
                Expected::Any
            } else {
                Expected::Missing
            }
        }
    };
    let failed =
        |error| Error::invalid(format!("update_ref failed for ref '{}': {error}", String::from_utf8_lossy(name)));
    let writes_oid = matches!(change, Change::Set(_));
    let checked = if writes_oid { RefName::new(name) } else { RefName::for_deletion(name) };
    let name = match checked.map_err(|_| bad_name(name)).and_then(|n| destination(n, writes_oid)) {
        Ok(name) => name,
        Err(error) if opts.delete => return Ok(refusal(error)),
        Err(error) => return Err(failed(error)),
    };
    let mut edit = Edit { name, expected, change, follow, message: opts.message };
    let refs = linked_store(ctx, std::slice::from_mut(&mut edit))?.unwrap_or(refs);
    let before = before.unwrap_or_else(|| Destination::read(&*refs, edit.name, follow));
    match crate::refs::publish_single(ctx, &*refs, edit, opts.create_log, before) {
        Err(e)
            if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable
                && matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg == "entry too large") =>
        {
            let name = String::from_utf8_lossy(name.as_bytes());
            Err(Error::invalid(format!("update_ref failed for ref '{name}': reftable: transaction failure: {e}")))
        }
        Err(e) if opts.delete => Ok(refusal(e)),
        Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => Err(failed(object_error(e, &[edit]))),
        Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg == "cannot update branch with non-commit object") =>
        {
            let Change::Set(id) = change else { return Err(e) };
            Err(failed(non_commit(name.as_bytes(), id)))
        }
        Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg == "ref updates forbidden inside quarantine environment" || msg == "cannot lock references" || msg.starts_with("cannot lock ref '") || msg.contains("' exists; cannot create '")) => {
            Err(failed(e))
        }
        result => result.map(|()| ExitStatus::Success),
    }
}

fn object_error<H: HashKind>(err: Error, edits: &[Edit<'_, H>]) -> Error {
    if let fori_core::Reason::Missing(hex) = err.reason()
        && let Some(edit) = edits.iter().find(|e| matches!(e.change, Change::Set(id) if id.hex().as_str() == hex))
    {
        return nonexistent(edit.name.as_bytes(), hex);
    }
    err
}

fn nonexistent(name: &[u8], id: impl std::fmt::Display) -> Error {
    Error::invalid(format!("trying to write ref '{}' with nonexistent object {id}", String::from_utf8_lossy(name)))
}

fn non_commit<H: HashKind>(name: &[u8], id: fori_core::Id<H>) -> Error {
    Error::invalid(format!("trying to write non-commit object {id} to branch '{}'", String::from_utf8_lossy(name)))
}

fn refusal(error: Error) -> ExitStatus {
    eprintln!("error: {error}");
    ExitStatus::Failure
}

fn symref<H: HashKind>(ctx: &mut Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    let (name, target) = match opts.args.as_slice() {
        [name] => (*name, None),
        [name, target] if !opts.delete => (*name, Some(*target)),
        _ => return usage_error(true),
    };
    if target.is_some() || opts.delete {
        ctx.repo.layout.check_ref_writer()?;
    }
    let refs = crate::effects::refs::store::<H>(ctx)?;
    let lookup_error = |error: Error| {
        if target.is_none() && crate::refs::unresolved(&error) {
            Error::invalid(format!("No such ref: {}", String::from_utf8_lossy(name)))
        } else {
            error
        }
    };
    let (reference, change, observed) = if let Some(target) = target {
        if name == b"HEAD" && !target.starts_with(b"refs/") {
            return Err(Error::invalid("Refusing to point HEAD outside of refs/"));
        }
        let target = RefName::new(target).map_err(|_| {
            Error::invalid(format!(
                "Refusing to set '{}' to invalid ref '{}'",
                String::from_utf8_lossy(name),
                String::from_utf8_lossy(target)
            ))
        })?;
        let Ok(reference) = RefName::new(name) else { return Ok(refusal(bad_name(name))) };
        (reference, Change::Symbolic(target), None)
    } else {
        let reference = RefName::new(name).map_err(lookup_error)?;
        let dest = if opts.delete || opts.immediate {
            match refs.read(reference).map_err(lookup_error)? {
                Some(Target::Symbolic(first)) => Some(first),
                _ => None,
            }
        } else {
            let resolved = if name == b"HEAD" {
                crate::revision::initial_head(ctx, &*refs)
            } else {
                refs.resolve_for_display(reference)
            }
            .map_err(lookup_error)?;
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
        (reference, Change::Delete, Some(Target::Symbolic(dest)))
    };
    if let Err(error) = destination(reference, false) {
        return Ok(refusal(error));
    }
    let edit =
        Edit { name: reference, expected: Expected::Any, change, follow: Follow::NoDeref, message: opts.message };
    // Keep the hook's null old ID, but never replace a peer's new record.
    let result = match observed {
        Some(before) => {
            crate::effects::refs::publish_observed(ctx, &*refs, edit, &ctx.repo.config.reflog_ident()?, Some(&before))
        }
        None => {
            let before = Destination::read(&*refs, reference, Follow::NoDeref);
            crate::refs::publish_single(ctx, &*refs, edit, false, before)
        }
    };
    match result {
        Ok(()) => Ok(ExitStatus::Success),
        Err(e) => Ok(refusal(e)),
    }
}

pub(crate) use crate::for_each_ref::tracking::short_name as shorten;
