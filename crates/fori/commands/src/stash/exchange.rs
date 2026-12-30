//! Portable stash chains: a fixed root, then one two-parent commit per
//! reflog entry. The second parent is the original, unmodified stash.
use super::{
    Change, Commit, Context, Error, ExitStatus, Expected, Follow, HashKind, Id, ObjectKind, ObjectStore, OsStrExt,
    OsString, RefName, RefStore, Result, STASH, commit, hash_object, refs, revision, save, select,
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

pub(super) fn export<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    args: &[OsString],
) -> Result<ExitStatus> {
    let mut print = false;
    let mut target = None;
    let mut ids = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--print" => print = true,
            b"--to-ref" => {
                let Some(name) = args.next() else { return Ok(ExitStatus::Usage) };
                target = Some(RefName::new(name.as_bytes())?);
            }
            arg if arg.starts_with(b"--to-ref=") => {
                target = Some(RefName::new(arg.strip_prefix(b"--to-ref=").unwrap_or_default())?)
            }
            arg if arg.starts_with(b"-") => return Err(Error::unsupported("stash export option")),
            arg => {
                let Some((id, _)) = select(ctx, store, Some(arg))? else { return Ok(ExitStatus::Failure) };
                ids.push(id);
            }
        }
    }
    if print == target.is_some() {
        return fail(format_args!("exactly one of --print and --to-ref is required"));
    }
    if target.is_some() {
        refs::log_policy(ctx)?;
        ctx.repo.config.reflog_ident()?;
    }
    if ids.is_empty() {
        let name = RefName::new(STASH)?;
        if store.resolve(name)?.id.is_some() {
            ids.extend(store.reflog(name)?.entries().rev().map(|entry| entry.new));
        }
    }
    let objects = ctx.objects::<H>()?;
    let mut buf = Vec::new();
    let mut entries = Vec::new();
    for id in ids.into_iter().rev() {
        let entry = read(&objects, id, &mut buf)?;
        if !topology(&objects, &entry)? {
            return fail(format_args!("{} does not look like a stash commit", id.hex().as_str()));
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
    }
    let empty = hash_object::<H>(ObjectKind::Tree, b"")?;
    let mut chain = commit(&objects, empty, &[], &identity(ROOT, ROOT), b"")?;
    for (id, ident, message) in entries {
        chain = commit(&objects, empty, &[chain, id], &ident, &message)?;
    }
    if let Some(name) = target {
        let edit = fori_refs::Edit {
            name,
            change: Change::Set(chain),
            expected: Expected::Any,
            follow: Follow::Dereference,
            message: b"",
        };
        refs::publish(ctx, store, &[edit], false)?;
    } else {
        ctx.line(chain.hex().as_bytes())?;
    }
    Ok(ExitStatus::Success)
}

pub(super) fn import<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, args: &[OsString]) -> Result<ExitStatus> {
    let [name] = args else { return Ok(ExitStatus::Usage) };
    let objects = ctx.objects::<H>()?;
    let rev = revision::resolve::<H>(ctx, name.as_bytes())?;
    let mut buf = Vec::new();
    let mut id = fori_history::peel(&objects, rev.id, fori_history::Peel::To(ObjectKind::Commit), &mut buf)?.0;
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
    for (id, message) in entries.into_iter().rev() {
        save(ctx, store, id, &message).map_err(|e| Error::invalid(e.to_string()))?;
    }
    Ok(ExitStatus::Success)
}
