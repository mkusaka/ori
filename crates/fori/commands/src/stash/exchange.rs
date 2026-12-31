//! Portable stash chains: a fixed root, then one two-parent commit per
//! reflog entry. The second parent is the original, unmodified stash.
use super::{
    Change, Commit, Context, Error, ExitStatus, Expected, Follow, HashKind, Id, ObjectKind, ObjectStore, OsStrExt,
    OsString, RefName, RefStore, Result, STASH, commit, hash_object, refs, revision, store,
};

const ROOT: &[u8] = b"git stash <git@stash> 1000684800 +0000";
const PREFIX: &[u8] = b"git stash: ";

pub(super) fn read<'a, H: HashKind>(store: &ObjectStore<H>, id: Id<H>, buf: &'a mut Vec<u8>) -> Result<Commit<'a, H>> {
    if store.read(&id, buf)? != ObjectKind::Commit {
        return Err(Error::invalid("expected stash commit"));
    }
    Commit::parse(buf)
}

fn topology<H: HashKind>(objects: &ObjectStore<H>, entry: &Commit<'_, H>) -> Result<bool> {
    let mut parents = entry.parents();
    let (Some(base), Some(index)) = (parents.next(), parents.next()) else { return Ok(false) };
    let mut buf = Vec::new();
    read(objects, base, &mut buf)?;
    if !read(objects, index, &mut buf)?.parents().eq([base]) {
        return Ok(false);
    }
    if let Some(extra) = parents.next()
        && read(objects, extra, &mut buf)?.parents().next().is_some()
    {
        return Ok(false);
    }
    Ok(parents.next().is_none())
}

fn identity(author: &[u8], committer: &[u8]) -> Vec<u8> {
    [b"author ".as_slice(), author, b"\ncommitter ", committer, b"\n\n"].concat()
}

fn fail(message: std::fmt::Arguments<'_>) -> Result<ExitStatus> {
    eprintln!("error: {message}");
    Ok(ExitStatus::Fatal)
}

const EXPORT: &str = "usage: git stash export (--print | --to-ref <ref>) [<stash>...]

    --print               print the object ID instead of writing it to a ref
    --[no-]to-ref <ref>   save the data to the given ref

";
const IMPORT: &str = "usage: git stash import <commit>\n\n";

pub(super) fn run<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    op: &[u8],
    args: &[OsString],
) -> Result<ExitStatus> {
    let export = op == b"export";
    let usage = if export { EXPORT } else { IMPORT };
    let mut print = false;
    let mut target = None;
    let mut revisions = Vec::new();
    let mut args = args.iter().map(|a| a.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" | b"--end-of-options" => {
                if arg == b"--" {
                    revisions.push(arg);
                }
                revisions.extend(args);
                break;
            }
            [b'-', b'h', ..] | b"--help" | b"--help-all" => {
                ctx.out.write_all(usage.as_bytes()).map_err(crate::output_error)?;
                return Ok(ExitStatus::Success);
            }
            [b'-', b'-', key @ ..] if export => {
                let mut parts = key.splitn(2, |&b| b == b'=');
                let name = parts.next().unwrap_or_default();
                let value = parts.next();
                let names: &[&[u8]] = if name.starts_with(b"no-") || matches!(name, b"n" | b"no") {
                    &[b"to-ref"]
                } else {
                    &[b"print", b"to-ref"]
                };
                let Some((flag, positive)) = crate::options::long_option(key, names)? else {
                    eprint!("{usage}");
                    return Ok(ExitStatus::Usage);
                };
                if flag == b"to-ref" && positive {
                    let Some(name) = value.or_else(|| args.next()) else {
                        eprintln!("error: option `to-ref' requires a value");
                        return Ok(ExitStatus::Usage);
                    };
                    target = Some(name);
                } else if value.is_some() {
                    let option = if positive { "print" } else { "no-to-ref" };
                    eprintln!("error: option `{option}' takes no value");
                    return Ok(ExitStatus::Usage);
                } else if positive {
                    print = true;
                } else {
                    target = None;
                }
            }
            [b'-', _, ..] => {
                let (kind, key) =
                    if let Some(key) = arg.strip_prefix(b"--") { ("option", key) } else { ("switch", &arg[1..2]) };
                eprint!("error: unknown {kind} `{}'\n{usage}", String::from_utf8_lossy(key));
                return Ok(ExitStatus::Usage);
            }
            _ => revisions.push(arg),
        }
    }
    if !export {
        let [name] = revisions.as_slice() else {
            eprint!("fatal: a revision is required\n\n{usage}");
            return Ok(ExitStatus::Usage);
        };
        return import(ctx, store, name);
    }
    if print == target.is_some() {
        return fail(format_args!("exactly one of --print and --to-ref is required"));
    }
    let target = if let Some(raw) = target {
        let name = RefName::new(raw).map_err(|_| {
            let name = String::from_utf8_lossy(raw);
            Error::invalid(format!("update_ref failed for ref '{name}': refusing to update ref with bad name '{name}'"))
        })?;
        if !name.is_root() && !name.is_branch_slot() && !raw.starts_with(b"refs/") {
            return Err(Error::invalid("invalid stash export destination"));
        }
        refs::log_policy(ctx)?;
        ctx.repo.config.reflog_ident()?;
        Some((name, store::direct(store, name)?))
    } else {
        None
    };
    export_chain(ctx, store, target, revisions)
}

pub(super) fn resolve<H: HashKind>(ctx: &Context<'_>, name: &[u8]) -> Result<Option<Id<H>>> {
    match revision::resolve::<H>(ctx, name) {
        Ok(rev) => Ok(Some(rev.id)),
        Err(err) if matches!(err.reason(), fori_core::Reason::Invalid(_)) => Ok(None),
        Err(err) => Err(err),
    }
}

pub(super) fn peel<H: HashKind>(objects: &ObjectStore<H>, id: Id<H>, buf: &mut Vec<u8>) -> Result<Option<Id<H>>> {
    let (id, kind) = fori_history::peel(objects, id, fori_history::Peel::Tags, buf)?;
    if kind != ObjectKind::Commit {
        eprintln!("error: object {id} is a {}, not a commit", kind.name());
        return Ok(None);
    }
    Ok(Some(id))
}

fn export_chain<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    target: Option<(RefName<'_>, Option<Id<H>>)>,
    revisions: Vec<&[u8]>,
) -> Result<ExitStatus> {
    let objects = ctx.objects::<H>()?;
    let mut buf = Vec::new();
    let mut entries = Vec::new();
    // Validate in argument order, before writing any chain objects.
    let mut collect = |id| -> Result<bool> {
        let Some(id) = peel(&objects, id, &mut buf)? else { return Ok(false) };
        let entry = read(&objects, id, &mut buf)?;
        if !topology(&objects, &entry)? {
            return Ok(false);
        }
        let field = |name: &[u8]| {
            entry
                .headers()
                .find_map(|h| h.value(name))
                .filter(|v| !v.contains(&b'\n') && !v.contains(&0))
                .ok_or_else(|| Error::invalid("invalid stash identity"))
        };
        let ident = identity(field(b"author")?, field(b"committer")?);
        let mut message = [PREFIX, entry.message()].concat();
        if !message.ends_with(b"\n") {
            message.push(b'\n');
        }
        entries.push((id, ident, message));
        Ok(true)
    };
    if revisions.is_empty() {
        let name = RefName::new(STASH)?;
        if store.resolve(name)?.id.is_some() {
            for entry in store.reflog(name)?.checked_entries().rev() {
                let id = entry?.new;
                if !collect(id)? {
                    return fail(format_args!("{id} does not look like a stash commit"));
                }
            }
        }
    } else {
        for arg in revisions {
            let expanded;
            let name = if arg.iter().all(u8::is_ascii_digit) {
                expanded = [b"refs/stash@{".as_slice(), arg, b"}"].concat();
                &expanded
            } else {
                arg
            };
            let Some(id) = resolve(ctx, name)? else {
                return fail(format_args!("unable to find stash entry {}", String::from_utf8_lossy(arg)));
            };
            if !collect(id)? {
                return fail(format_args!("{} does not look like a stash commit", String::from_utf8_lossy(name)));
            }
        }
    }
    let empty = hash_object::<H>(ObjectKind::Tree, b"")?;
    let mut chain = commit(&objects, empty, &[], &identity(ROOT, ROOT), b"")?;
    for (id, ident, message) in entries.into_iter().rev() {
        chain = commit(&objects, empty, &[chain, id], &ident, &message)?;
    }
    if let Some((name, previous)) = target {
        let edit = fori_refs::Edit {
            name,
            change: Change::Set(chain),
            expected: previous.map_or(Expected::Missing, Expected::ObservedDirect),
            follow: Follow::NoDeref,
            message: b"",
        };
        refs::publish(ctx, store, &[edit], false)?;
    } else {
        ctx.line(chain.hex().as_bytes())?;
    }
    Ok(ExitStatus::Success)
}

fn import<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, name: &[u8]) -> Result<ExitStatus> {
    let objects = ctx.objects::<H>()?;
    let Some(rev) = resolve(ctx, name)? else {
        return fail(format_args!("not a valid revision: {}", String::from_utf8_lossy(name)));
    };
    let mut buf = Vec::new();
    let Some(mut id) = peel(&objects, rev, &mut buf)? else {
        return fail(format_args!("not a commit: {}", String::from_utf8_lossy(name)));
    };
    let mut previous_tip = store::tip(store)?;
    let empty = hash_object::<H>(ObjectKind::Tree, b"")?;
    let mut entries = Vec::new();
    let mut seen = std::collections::HashSet::new();
    // Never append part of a malformed chain, even if the invalid object
    // is the root. Preserve duplicate stash ids in distinct chain entries.
    loop {
        if !seen.insert(id) {
            return Err(Error::invalid("cyclic stash export"));
        }
        let node = read(&objects, id, &mut buf)?;
        let hex = id.hex();
        if node.tree != empty || !matches!(node.parents().count(), 0 | 2) {
            return fail(format_args!("{} is not a valid exported stash commit", hex.as_str()));
        }
        let mut parents = node.parents();
        let Some(previous) = parents.next() else {
            for key in [b"author".as_slice(), b"committer"] {
                if node.headers().find_map(|h| h.value(key)) != Some(ROOT) {
                    return fail(format_args!("found root commit {} with invalid data", hex.as_str()));
                }
            }
            break;
        };
        if !node.message().starts_with(PREFIX) {
            return fail(format_args!("found stash commit {} without expected prefix", hex.as_str()));
        }
        let item = parents.next().ok_or_else(|| Error::invalid("missing exported stash"))?;
        let mut data = Vec::new();
        let entry = read(&objects, item, &mut data)?;
        if !topology(&objects, &entry)? {
            return fail(format_args!("{} does not look like a stash commit", item.hex().as_str()));
        }
        entries.push((item, entry.message().to_vec()));
        id = previous;
    }
    // Each committed hook can change the slot. Only our own last write can
    // authorize the next append, never a fresh observation of a peer's tip.
    // Check each direct tip, but read the growing log only once. Consecutive
    // identical IDs are no-op updates, not additional reflog entries.
    let total = entries.len();
    let mut expected = Vec::new();
    for (count, (id, message)) in entries.into_iter().rev().enumerate() {
        if expected.last() != Some(&id) {
            expected.push(id);
        }
        let suffix = if count + 1 == total { expected.as_slice() } else { &[] };
        if let Err(err) = store::append(ctx, store, previous_tip, id, &message, suffix) {
            if count != 0
                && let Some(last) = previous_tip
            {
                eprintln!("Last completed stash import: {last}. Inspect 'git stash list' before retrying.");
            }
            return Err(Error::invalid(err.to_string()));
        }
        previous_tip = Some(id);
    }
    Ok(ExitStatus::Success)
}
