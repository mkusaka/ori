use crate::Context;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::TreeIter;
use fori_history::Overrides;
use fori_odb::{ObjectStore, Prefix};
use fori_refs::{Files, RefName, RefStore, Resolved};
use fori_repo::{Layout, RefStorage};

pub(super) mod ambiguity;
use ambiguity::Hint;
pub(super) mod push;
pub(crate) mod reflog;

pub(super) fn refs<H: HashKind>(layout: &Layout) -> Result<Box<dyn RefStore<H>>> {
    refs_with_sync(layout, false)
}

/// Use only when the result will not drive an update or verification.
pub(super) fn display_refs<H: HashKind>(layout: &Layout) -> Result<Box<dyn RefStore<H>>> {
    match layout.ref_storage {
        RefStorage::Files => Ok(Box::new(Files::new(layout.ref_dirs().0, layout.ref_dirs().1).for_display())),
        RefStorage::Reftable => {
            Ok(Box::new(fori_refs::Reftable::with_common_dir(layout.ref_dirs().0, layout.ref_dirs().1).for_display()?))
        }
    }
}

pub(super) fn refs_with_sync<H: HashKind>(layout: &Layout, sync: bool) -> Result<Box<dyn RefStore<H>>> {
    match layout.ref_storage {
        RefStorage::Files => Ok(Box::new(Files::new(layout.ref_dirs().0, layout.ref_dirs().1).with_fsync(sync))),
        RefStorage::Reftable => Ok(Box::new(
            fori_refs::Reftable::with_common_dir(layout.ref_dirs().0, layout.ref_dirs().1).with_fsync(sync),
        )),
    }
}

pub(super) fn head<H: HashKind>(layout: &Layout) -> Result<Resolved<H>> {
    refs(layout)?.resolve(RefName::new(b"HEAD")?)
}

/// Read-only commands can reuse discovery's complete HEAD. Writers must
/// continue to resolve from the live store and validate under lock.
pub(super) fn initial_head<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>) -> Result<Resolved<H>> {
    let head = RefName::new(b"HEAD")?;
    if let Some(raw) = ctx.repo.discovered_head()
        && let Ok(first) = fori_refs::Target::from_discovery(head, raw)
    {
        return Resolved::follow(head, first, |name| store.read(name));
    }
    store.resolve_for_display(head)
}

pub(super) struct Revision<H: HashKind> {
    pub id: Id<H>,
    pub name: Option<Vec<u8>>,
    pub mode: Option<u32>,
}

pub(super) fn auto_minimum<H: HashKind>(store: &ObjectStore<H>) -> Result<usize> {
    // Git odb.c:odb_find_abbrev_len uses half the packed object count's bit length.
    let count = store.approximate_count()?;
    Ok((usize::BITS.saturating_sub(count.leading_zeros()) as usize).div_ceil(2).max(7))
}

pub(super) fn minimum<H: HashKind>(config: &fori_repo::Config, store: &ObjectStore<H>) -> Result<usize> {
    configured_minimum::<H>(config)?.map_or_else(|| auto_minimum(store), Ok)
}

pub(super) fn configured_minimum<H: HashKind>(config: &fori_repo::Config) -> Result<Option<usize>> {
    match config.get("core.abbrev") {
        None | Some(b"auto") => Ok(None),
        Some(b"no") => Ok(Some(usize::MAX)),
        Some(value) => {
            let n = number(value)?;
            if n < 4 || n > Id::<H>::null().hex().as_bytes().len() {
                return Err(Error::invalid("invalid core.abbrev"));
            }
            Ok(Some(n))
        }
    }
}

pub(super) fn abbreviated<'a, H: HashKind>(
    store: &ObjectStore<H>,
    id: Id<H>,
    hex: &'a fori_core::Hex,
    n: usize,
) -> Result<&'a [u8]> {
    let mut width = 0;
    store.abbreviations(&[id], n, std::slice::from_mut(&mut width))?;
    hex.as_bytes().get(..width).ok_or_else(|| Error::invalid("invalid abbreviation length"))
}

pub(super) fn unknown_argument(arg: &[u8]) -> Error {
    ambiguous_argument(arg, "unknown revision or path not in the working tree.")
}

pub(super) fn ambiguous_argument(arg: &[u8], reason: &str) -> Error {
    Error::invalid(format!(
        "ambiguous argument '{}': {reason}\nUse '--' to separate paths from revisions, like this:\n'git <command> [<revision>...] -- [<file>...]'",
        String::from_utf8_lossy(arg)
    ))
}

pub(super) fn message_search(spec: &[u8]) -> bool {
    spec.starts_with(b":/")
        || memchr::memmem::find(spec, b"^{/").is_some()
        || memchr::memmem::find(spec, b"..:/").is_some()
}

pub(super) fn top_path_exists(ctx: &Context<'_>, arg: &[u8]) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let (Some(path), Some(root)) = (arg.strip_prefix(b":/"), &ctx.repo.layout.worktree) else { return false };
    let path = std::path::Path::new(std::ffi::OsStr::from_bytes(path));
    root.join(path.strip_prefix("/").unwrap_or(path)).symlink_metadata().is_ok()
}

pub(super) fn is_missing(error: &Error) -> bool {
    matches!(error.reason(), fori_core::Reason::Invalid(msg) if msg == "Needed a single revision")
}

/// An operand did not name an object, as opposed to a failure reading it.
pub(super) fn unresolved_operand(error: &Error) -> bool {
    is_missing(error) || matches!(error.reason(), fori_core::Reason::Unsupported(reason) if reason == "revision suffix")
}

pub(super) fn invalid_object(spec: &[u8], error: Error) -> Error {
    if is_missing(&error) {
        return Error::invalid(format!("Not a valid object name {}", String::from_utf8_lossy(spec)));
    }
    error
}

fn missing() -> Error {
    Error::invalid("Needed a single revision")
}

// Git reads a decimal strtoul prefix into an unsigned int for --abbrev,
// but into a signed int for rev-parse --short. Clamp after narrowing.
pub(super) fn abbreviation_value(raw: &[u8]) -> u32 {
    let raw = raw.trim_ascii_start();
    let digits = raw.strip_prefix(b"+").or_else(|| raw.strip_prefix(b"-")).unwrap_or(raw);
    digits
        .iter()
        .take_while(|c| c.is_ascii_digit())
        .try_fold(0u64, |n, c| n.checked_mul(10)?.checked_add(u64::from(c - b'0')))
        .map(|n| if raw.starts_with(b"-") { n.wrapping_neg() } else { n })
        .unwrap_or(u64::MAX) as u32
}

pub(super) fn number(digits: &[u8]) -> Result<usize> {
    if !digits.iter().all(u8::is_ascii_digit) {
        return Err(missing());
    }
    std::str::from_utf8(digits).ok().and_then(|s| s.parse().ok()).ok_or_else(missing)
}

fn mark(name: &[u8], short: &[u8], long: &[u8]) -> bool {
    name.iter().rposition(|&c| c == b'@').is_some_and(|at| {
        let suffix = &name[at..];
        suffix.eq_ignore_ascii_case(short) || suffix.eq_ignore_ascii_case(long)
    })
}

fn push_selector(name: &[u8]) -> bool {
    mark(name, b"@{p}", b"@{push}")
}

pub(crate) fn upstream_selector(name: &[u8]) -> bool {
    mark(name, b"@{u}", b"@{upstream}")
}

pub(crate) fn branch_mark(name: &[u8]) -> bool {
    upstream_selector(name) || push_selector(name)
}

// The first DWIM rule tries the literal name. Do not read repository
// metadata as loose refs, including through a worktree qualifier.
pub(crate) fn ref_candidate(bytes: &[u8]) -> Option<RefName<'_>> {
    let name = RefName::new(bytes).ok()?;
    let (_, local) = name.split_scope();
    // Fast-import also publishes literal one-level names. Use the same
    // reserved-name check as the writer, without stripping a scope first.
    (local.is_root() || local.is_pseudo() || local.as_bytes().starts_with(b"refs/") || name.is_branch_slot())
        .then_some(name)
}

// Git refs.c:ref_rev_parse_rules, in lookup order.
pub(super) const REF_RULES: &[(&[u8], &[u8])] = &[
    (b"", b""),
    (b"refs/", b""),
    (b"refs/tags/", b""),
    (b"refs/heads/", b""),
    (b"refs/remotes/", b""),
    (b"refs/remotes/", b"/HEAD"),
];

fn base<H: HashKind>(
    ctx: &Context<'_>,
    name: &[u8],
    hint: Hint,
    report: bool,
    source: &mut Source<'_, H>,
) -> Result<Revision<H>> {
    let display = matches!(source, Source::Display(..));
    let listing = matches!(source, Source::Parse(_, _, Logs::Listing) | Source::Display(_, Logs::Listing));
    let warn_reflog = !matches!(source, Source::Parse(..)) || report;
    if let Some(id) = Id::from_hex(name) {
        return Ok(Revision { id, name: None, mode: None });
    }
    let original = name;
    let previous;
    let name = if let Some(rest) = name.strip_prefix(b"@{-") {
        let end = rest.iter().position(|&b| b == b'}').ok_or_else(missing)?;
        let (count, tail) = rest.split_at(end);
        let tail = tail.strip_prefix(b"}").ok_or_else(missing)?;
        if !tail.is_empty() && !tail.starts_with(b"@{") {
            return Err(missing());
        }
        let n = number(count)?.checked_sub(1).ok_or_else(missing)?;
        let mut branch = if listing {
            reflog::previous(&*refs::<H>(&ctx.repo.layout)?, n)?
        } else {
            crate::refs::previous::<H>(ctx, n)?.ok_or_else(missing)?
        };
        if let Some(id) = Id::from_hex(&branch) {
            if listing && (branch_mark(tail) || branch_mark(reflog::spelling(tail))) {
                return Err(Error::invalid(format!("no such branch: '{id}'")));
            }
            return if tail.is_empty() { Ok(Revision { id, name: None, mode: None }) } else { Err(missing()) };
        }
        branch.extend_from_slice(tail);
        previous = branch;
        previous.as_slice()
    } else {
        name
    };
    let store = if display || listing { display_refs::<H>(&ctx.repo.layout)? } else { refs::<H>(&ctx.repo.layout)? };
    let mut shorthand = None;
    let (name, log) = if let Some((branch, suffix)) = name.strip_suffix(b"}").and_then(|s| {
        let mut parts = s.rsplitn(2, |c| *c == b'{');
        let suffix = parts.next()?;
        Some((parts.next()?, suffix))
    }) {
        let branch = branch.strip_suffix(b"@").ok_or_else(missing)?;
        let push = push_selector(name);
        if push || upstream_selector(name) {
            let current;
            let branch = if matches!(branch, b"" | b"@" | b"HEAD") {
                current = store.resolve(RefName::new(b"HEAD")?)?;
                current
                    .name
                    .strip_prefix(b"refs/heads/")
                    .ok_or_else(|| Error::invalid("HEAD does not point to a branch"))?
            } else {
                // The selector takes a branch name, not a fully qualified ref.
                branch
            };
            let target = if push && listing {
                // Listing follows branch_get_push, not the destination of a prospective write.
                let mut mappings = crate::for_each_ref::Selectors::read(&ctx.repo)?;
                let records = crate::for_each_ref::tracking::read_for(&ctx.repo.config, &*store, branch, true)?;
                crate::branch::mark_target(&mut mappings, &records, &*store, branch, true)?.to_vec()
            } else if push {
                push::target(&ctx.repo.config, branch)?
            } else {
                let tracking = crate::for_each_ref::tracking::read(&ctx.repo.config)?;
                let Some(record) = tracking.into_iter().find(|t| t.branch == branch) else {
                    let local = [b"refs/heads/".as_slice(), branch].concat();
                    let label = String::from_utf8_lossy(branch);
                    let message = if store.resolve(RefName::new(&local)?)?.id.is_none() {
                        format!("no such branch: '{label}'")
                    } else {
                        format!("no upstream configured for branch '{label}'")
                    };
                    return Err(Error::invalid(message));
                };
                if record.target.is_empty() {
                    return Err(Error::invalid(format!(
                        "upstream branch '{}' not stored as a remote-tracking branch",
                        String::from_utf8_lossy(record.merge)
                    )));
                }
                // A local merge shorthand is a ref lookup, not necessarily a head.
                // Keep the original selector for ambiguity diagnostics.
                if record.shorthand() {
                    shorthand = Some(record.merge);
                }
                record.target
            };
            if shorthand.is_none() {
                let target = store.resolve(RefName::new(&target)?)?;
                return Ok(Revision { id: target.id.ok_or_else(missing)?, name: Some(target.name), mode: None });
            }
            (name, None)
        } else {
            let selector = reflog::Selector::parse(suffix, listing)?;
            if branch.ends_with(b"}") {
                // Resolve one branch shorthand before consulting its reflog. Do
                // not recurse through an unbounded chain of user selectors.
                if branch.iter().filter(|&&c| c == b'{').count() != 1 {
                    return Err(missing());
                }
                let prior = base::<H>(ctx, branch, Hint::Any, false, source)?;
                let full = prior.name.ok_or_else(missing)?;
                let label = if listing { reflog::spelling(original) } else { branch };
                let id = selector.select(&*store, prior.id, label, RefName::new(&full)?, warn_reflog)?;
                return Ok(Revision { id, name: None, mode: None });
            }
            (branch, Some(selector))
        }
    } else {
        (name, None)
    };
    let key = match shorthand.unwrap_or(name) {
        b"" | b"@" => b"HEAD".as_slice(),
        other => other,
    };
    if let Some(selector) = log
        && listing
    {
        let label = reflog::spelling(original);
        let found = reflog::lookup(ctx, &*store, name, label, true, warn_reflog)?.ok_or_else(missing)?;
        let id = if let Some(full) = found.log_name() {
            let entries = store.reflog(RefName::new(full)?)?;
            selector.select_log(&entries, found.id, label, full, warn_reflog)?
        } else {
            selector.empty(found.id, &found.name)?
        };
        return Ok(Revision { id, name: None, mode: None });
    }
    // Git refs.c:ref_rev_parse_rules. The remote's default branch comes
    // after a literal remote-tracking name, not before it.
    let mut rules = REF_RULES.iter();
    while let Some(&(prefix, suffix)) = rules.next() {
        let qualified;
        let candidate = if prefix.is_empty() {
            key
        } else {
            qualified = [prefix, key, suffix].concat();
            &qualified
        };
        let Some(reference) = ref_candidate(candidate) else { continue };
        let resolved = match if listing && candidate == b"HEAD" && log.is_none() {
            initial_head(ctx, &*store)
        } else {
            store.resolve(reference)
        } {
            Ok(resolved) => resolved,
            Err(error) => {
                // Like Git refs.c:expand_ref, ignore a dangling symbolic
                // candidate, but never hide an I/O error reading its target.
                if candidate != b"HEAD"
                    && let Some(fori_refs::Target::Symbolic(target)) = store.read(reference)?
                    && RefName::new(&target).is_err()
                {
                    eprintln!("warning: ignoring dangling symref {}", String::from_utf8_lossy(candidate));
                    continue;
                }
                return Err(error);
            }
        };
        let Some(mut id) = resolved.id else {
            if candidate != b"HEAD" && resolved.name != candidate {
                eprintln!("warning: ignoring dangling symref {}", String::from_utf8_lossy(candidate));
            }
            continue;
        };
        if let Some(selector) = log {
            let log_ref = if name.is_empty() { RefName::new(&resolved.name)? } else { reference };
            id = if name.is_empty() && !store.reflog_exists(log_ref)? {
                selector.empty(id, log_ref.as_bytes())?
            } else {
                selector.select(&*store, id, name, log_ref, warn_reflog)?
            };
        }
        let warn = shorthand.is_some() || display && matches!(hint, Hint::Committish);
        if (matches!(source, Source::Parse(_, Some(_), _)) || warn)
            && log.is_none()
            && ctx.repo.config.boolean("core.warnambiguousrefs", true)?
        {
            // Keep the winning resolution. Only later rules can make it ambiguous.
            for &(prefix, suffix) in rules {
                let other = [prefix, key, suffix].concat();
                if let Some(reference) = ref_candidate(&other)
                    && store.resolve(reference)?.id.is_some()
                {
                    if let Source::Parse(_, Some(ambiguous), _) = source {
                        **ambiguous = true;
                    }
                    if report || warn && !matches!(source, Source::Parse(..)) {
                        let label = if listing { original } else { name };
                        eprintln!("warning: refname '{}' is ambiguous.", String::from_utf8_lossy(label));
                    }
                    break;
                }
            }
        }
        return Ok(Revision { id, name: log.is_none().then_some(resolved.name), mode: None });
    }
    if log.is_none() && shorthand.is_none() {
        let (digits, kind) = if key.iter().all(u8::is_ascii_hexdigit) {
            (key, hint)
        } else if let Some((before, hash)) = key.windows(2).rposition(|p| p == b"-g").map(|i| key.split_at(i))
            && before.rsplit(|&b| b == b'-').next().is_some_and(|n| !n.is_empty() && n.iter().all(u8::is_ascii_digit))
        {
            (hash.strip_prefix(b"-g").ok_or_else(missing)?, Hint::Commit)
        } else {
            return Err(missing());
        };
        let id = ambiguity::lookup(ctx, digits, kind, report)?.ok_or_else(missing)?;
        return Ok(Revision { id, name: None, mode: None });
    }
    Err(missing())
}

pub(super) fn tree<H: HashKind>(objects: &ObjectStore<H>, id: Id<H>, buf: &mut Vec<u8>) -> Result<Id<H>> {
    tree_id(objects.read(&id, buf)?, id, buf)
}

pub(super) fn tree_id<H: HashKind>(kind: ObjectKind, id: Id<H>, buf: &[u8]) -> Result<Id<H>> {
    match kind {
        ObjectKind::Tree => Ok(id),
        ObjectKind::Commit => Id::parse(
            buf.split(|b| *b == b'\n')
                .next()
                .and_then(|s| s.strip_prefix(b"tree "))
                .ok_or_else(|| Error::corrupt("commit without tree"))?,
        ),
        _ => Err(Error::invalid("expected a tree or commit")),
    }
}

fn peel<H: HashKind>(
    read: &mut impl FnMut(&Id<H>, &mut Vec<u8>) -> Result<ObjectKind>,
    replacements: &Overrides<H>,
    mut id: Id<H>,
    expression: Option<&[u8]>,
    want: &[u8],
    buf: &mut Vec<u8>,
    on_commit: &mut impl FnMut(Id<H>) -> Result<()>,
) -> Result<Id<H>> {
    for _ in 0..64 {
        // The replacement supplies bytes, not the name printed for ^0.
        let physical = replacements.resolve(id)?;
        let kind = read(&physical, buf)?;
        if kind == ObjectKind::Commit {
            on_commit(id)?;
        }
        if want == b"object" || kind.name().as_bytes() == want {
            return Ok(id);
        }
        if kind == ObjectKind::Tag {
            let first = buf
                .split(|b| *b == b'\n')
                .next()
                .and_then(|l| l.strip_prefix(b"object "))
                .ok_or_else(|| Error::corrupt("tag target"))?;
            id = Id::parse(first)?;
        } else if want.is_empty() {
            return Ok(id);
        } else if kind == ObjectKind::Commit && (want == b"tree" || expression.is_some()) {
            id = tree_id(kind, physical, buf)?;
            if want == b"tree" {
                return Ok(id);
            }
        } else {
            if let Some(name) = expression
                && let Some(expected) = ObjectKind::from_name(want)
            {
                eprintln!(
                    "error: {}: expected {} type, but the object dereferences to {} type",
                    String::from_utf8_lossy(name),
                    expected.name(),
                    kind.name()
                );
            }
            return Err(missing());
        }
    }
    Err(Error::corrupt("too many nested tags"))
}

fn parent<H: HashKind>(
    read: &mut impl FnMut(&Id<H>, &mut Vec<u8>) -> Result<ObjectKind>,
    replacements: &Overrides<H>,
    id: Id<H>,
    n: usize,
    buf: &mut Vec<u8>,
    on_commit: &mut impl FnMut(Id<H>) -> Result<()>,
) -> Result<Id<H>> {
    let id = peel(read, replacements, id, None, b"commit", buf, on_commit)?;
    let Some(index) = n.checked_sub(1) else { return Ok(id) };
    if let Some(parents) = replacements.parents(id) {
        return parents.get(index).copied().ok_or_else(missing);
    }
    let mut lines = buf.split(|c| *c == b'\n');
    lines.next();
    let parent = lines.map_while(|l| l.strip_prefix(b"parent ")).nth(index).ok_or_else(missing)?;
    Id::parse(parent)
}

pub(super) fn prefix_path(prefix: &[u8], path: &[u8]) -> Result<Vec<u8>> {
    let mut name = prefix.strip_suffix(b"/").unwrap_or(prefix).to_vec();
    for part in path.split(|b| *b == b'/') {
        match part {
            b"" | b"." => continue,
            b".." if name.is_empty() => return Err(Error::invalid("path is outside repository")),
            b".." => name.truncate(name.iter().rposition(|b| *b == b'/').unwrap_or_default()),
            _ => {
                if !name.is_empty() {
                    name.push(b'/');
                }
                name.extend_from_slice(part);
            }
        }
    }
    Ok(name)
}

pub(super) fn revision_path<'a>(ctx: &Context<'_>, path: &'a [u8]) -> Result<std::borrow::Cow<'a, [u8]>> {
    if !path.starts_with(b"./") && !path.starts_with(b"../") {
        return Ok(path.into());
    }
    if !ctx.repo.layout.worktree.as_deref().is_some_and(|root| ctx.cwd.starts_with(root)) {
        return Err(Error::invalid("relative path syntax can't be used outside working tree"));
    }
    let mut name = prefix_path(&ctx.repo.layout.prefix, path)?;
    if !name.is_empty() && path.ends_with(b"/") {
        name.push(b'/');
    }
    Ok(name.into())
}

/// Diagnose against the same image used for lookup, not the (possibly
/// still sparse) on-disk index. Never expand a second time for a hint.
pub(super) fn diagnose_index<H: HashKind>(
    ctx: &Context<'_>,
    raw: &[u8],
    index: Option<&crate::stage::Snapshot<H>>,
) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let (stage, raw) = match raw {
        [n @ b'0'..=b'3', b':', tail @ ..] => (n - b'0', tail),
        _ => (0, raw),
    };
    let path = revision_path(ctx, raw)?;
    let path = path.as_ref();
    let text = String::from_utf8_lossy(path);
    let relative = prefix_path(&ctx.repo.layout.prefix, path)?;
    let qualified = String::from_utf8_lossy(&relative);
    let Some(snapshot) = index else { return Err(missing()) };
    for candidate in [path, relative.as_slice()] {
        for n in 0..=3 {
            if snapshot.index.cursor().get(candidate, n)?.is_none_or(|e| e.mode == fori_diff::DIRECTORY) {
                continue;
            }
            if candidate == path {
                return Err(Error::invalid(format!(
                    "path '{text}' is in the index, but not at stage {stage}\nhint: Did you mean ':{n}:{text}'?"
                )));
            }
            return Err(Error::invalid(format!(
                "path '{qualified}' is in the index, but not '{text}'\nhint: Did you mean ':{n}:{qualified}' aka ':{n}:./{text}'?"
            )));
        }
    }
    if ctx
        .repo
        .layout
        .worktree
        .as_ref()
        .is_some_and(|root| root.join(std::ffi::OsStr::from_bytes(path)).symlink_metadata().is_ok())
    {
        return Err(Error::invalid(format!("path '{text}' exists on disk, but not in the index")));
    }
    Err(Error::invalid(format!("path '{text}' does not exist (neither on disk nor in the index)")))
}

/// A batch keeps the same in-memory index, including any expansion, for
/// successive :path requests. Never publish the expanded snapshot.
pub(super) fn index_path<H: HashKind>(
    ctx: &Context<'_>,
    path: &[u8],
    cache: &mut Option<crate::stage::Snapshot<H>>,
) -> Result<Revision<H>> {
    let (stage, path) = match path {
        [digit @ b'0'..=b'3', b':', rest @ ..] => (digit - b'0', rest),
        [b'/', pattern @ ..] => {
            let objects = ctx.objects::<H>()?;
            let id = search(ctx, &objects, None, pattern)?;
            return Ok(Revision { id, name: None, mode: None });
        }
        _ => (0, path),
    };
    let path = revision_path(ctx, path)?;
    if cache.is_none() {
        *cache = Some(crate::stage::Snapshot::read_for_lookup(&ctx.repo.layout.index_file)?);
    }
    let image = cache.as_ref().ok_or_else(missing)?;
    let mut cursor = image.index.cursor();
    if let Some(entry) = cursor.get(&path, stage)? {
        if entry.mode == fori_diff::DIRECTORY {
            return Err(missing());
        }
        return Ok(Revision { id: entry.id, mode: Some(entry.mode), name: None });
    }
    // As in index_name_pos, only a lookup beneath a physical sparse
    // directory requires expanding the index, even for a missing stage.
    if image.index.has_sparse_directories() {
        for (i, _) in path.iter().enumerate().filter(|(_, c)| **c == b'/') {
            let (dir, _) = path.split_at(i.saturating_add(1));
            if cursor.get(dir, 0)?.is_some_and(|e| e.mode == fori_diff::DIRECTORY) {
                let physical = cache.take().ok_or_else(missing)?;
                let (expanded, _) = crate::sparse_checkout::expand_snapshot(ctx, physical)?;
                if ctx.repo.config.boolean("advice.sparseindexexpanded", true)? {
                    crate::sparse_checkout::expansion_advice(ctx);
                }
                let entry = cache.insert(expanded).index.cursor().get(&path, stage)?.ok_or_else(missing)?;
                return Ok(Revision { id: entry.id, mode: Some(entry.mode), name: None });
            }
        }
    }
    Err(missing())
}

pub(super) fn search<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    start: Option<Id<H>>,
    pattern: &[u8],
) -> Result<Id<H>> {
    if pattern.is_empty() {
        // Only a peeled commit accepts an empty search. Bare :/ is path magic.
        return start.ok_or_else(missing);
    }
    let (pattern, invert) = match pattern {
        [b'!', b'-', rest @ ..] => (rest, true),
        [b'!', b'!', ..] => (pattern.strip_prefix(b"!").ok_or_else(missing)?, false),
        [b'!', ..] => return Err(missing()),
        _ => (pattern, false),
    };
    let pattern = std::str::from_utf8(pattern).map_err(|_| Error::unsupported("non-UTF8 message pattern"))?;
    let pattern = crate::grep::pattern::message_expression(pattern)
        .map_err(|error| if matches!(error.reason(), fori_core::Reason::Invalid(_)) { missing() } else { error })?;
    let regex = regex::bytes::RegexBuilder::new(&pattern).unicode(false).dot_matches_new_line(true).build().map_err(
        |error| match error {
            regex::Error::Syntax(_) => missing(),
            _ => Error::unsupported("commit message pattern size"),
        },
    )?;
    let mut history = crate::ranges::history(ctx, objects)?;
    let mut range = crate::ranges::Range::default();
    if let Some(id) = start {
        range.tips.push(id);
    } else {
        range.add(ctx, objects, &mut history, b"--all")?;
        // Git prepends each ref and finally this worktree's HEAD. The date
        // queue is stable, so the insertion order breaks equal-time ties.
        range.tips.reverse();
    }
    let mut walk = history.walk(&range.tips, Default::default())?;
    let mut page = fori_history::Page::default();
    let mut limit = 1;
    while walk.read_page(fori_history::Need::Bodies, limit, &mut page)? {
        for (id, body) in page.bodies() {
            let message = fori_history::Commit::<H>::parse(body)?.message();
            let text = message.split(|&b| b == 0).next().unwrap_or_default();
            if regex.is_match(text) != invert {
                return Ok(id);
            }
        }
        limit = 32;
    }
    Err(missing())
}

pub(super) fn resolve<H: HashKind>(ctx: &Context<'_>, arg: &[u8]) -> Result<Revision<H>> {
    resolve_as(ctx, arg, Hint::Any, false)
}
pub(super) fn resolve_as<H: HashKind>(ctx: &Context<'_>, arg: &[u8], hint: Hint, report: bool) -> Result<Revision<H>> {
    resolve_using(ctx, arg, hint, report, Source::Logical(None))
}

pub(super) fn parse_arg<H: HashKind>(
    ctx: &Context<'_>,
    arg: &[u8],
    hint: Hint,
    report: bool,
    loaded: &mut bool,
) -> Result<Revision<H>> {
    resolve_using(ctx, arg, hint, report, Source::Parse(loaded, None, Logs::Strict))
}

pub(super) fn parse_named<H: HashKind>(
    ctx: &Context<'_>,
    arg: &[u8],
    hint: Hint,
    report: bool,
    loaded: &mut bool,
) -> Result<(Revision<H>, bool)> {
    parse_with_logs(ctx, arg, hint, report, loaded, Logs::Strict)
}

pub(super) struct Origin<H: HashKind> {
    pub arg: Vec<u8>,
    pub hint: Hint,
    pub id: Id<H>,
    pub name: Option<Vec<u8>>,
    pub ambiguous: bool,
}

// Keep the selected base only if the complete expression resolved successfully.
pub(super) fn parse_watched<H: HashKind>(
    ctx: &Context<'_>,
    arg: &[u8],
    hint: Hint,
    origins: &mut Vec<Origin<H>>,
) -> Result<(Revision<H>, bool)> {
    let mut ambiguous = false;
    let mut origin = None;
    let mut loaded = false;
    let source = Source::Parse(&mut loaded, Some(&mut ambiguous), Logs::Strict);
    let rev = resolve_tracking(ctx, arg, hint, true, source, None, Some(&mut origin))?;
    if let Some(mut base) = origin {
        base.ambiguous = ambiguous;
        origins.push(base);
    }
    Ok((rev, ambiguous))
}

// Writers using parse_named must not silently switch to a later ref with a log.
#[derive(Clone, Copy)]
pub(super) enum Logs {
    Strict,
    Listing,
}

pub(super) fn parse_with_logs<H: HashKind>(
    ctx: &Context<'_>,
    arg: &[u8],
    hint: Hint,
    report: bool,
    loaded: &mut bool,
    logs: Logs,
) -> Result<(Revision<H>, bool)> {
    let mut ambiguous = false;
    let rev = resolve_using(ctx, arg, hint, report, Source::Parse(loaded, Some(&mut ambiguous), logs))?;
    Ok((rev, ambiguous))
}

pub(super) fn original<H: HashKind>(ctx: &Context<'_>, arg: &[u8]) -> Result<Revision<H>> {
    resolve_using(ctx, arg, Hint::Any, false, Source::Original)
}

enum Source<'a, H: HashKind> {
    Original,
    Parse(&'a mut bool, Option<&'a mut bool>, Logs),
    Logical(Option<&'a ObjectStore<H>>),
    Display(&'a ObjectStore<H>, Logs),
}

pub(super) fn strict_in<H: HashKind>(ctx: &Context<'_>, arg: &[u8], objects: &ObjectStore<H>) -> Result<Revision<H>> {
    resolve_using(ctx, arg, Hint::Any, false, Source::Logical(Some(objects)))
}

/// Keep suffix traversal on the display command's existing object store.
pub(super) fn resolve_in<H: HashKind>(ctx: &Context<'_>, arg: &[u8], objects: &ObjectStore<H>) -> Result<Revision<H>> {
    resolve_using(ctx, arg, Hint::Any, false, Source::Display(objects, Logs::Strict))
}

pub(super) fn show_object<H: HashKind>(ctx: &Context<'_>, arg: &[u8], objects: &ObjectStore<H>) -> Result<Revision<H>> {
    resolve_using(ctx, arg, Hint::Any, false, Source::Display(objects, Logs::Listing))
}

pub(super) fn display_commit<H: HashKind>(
    ctx: &Context<'_>,
    arg: &[u8],
    objects: &ObjectStore<H>,
) -> Result<Revision<H>> {
    resolve_using(ctx, arg, Hint::Committish, false, Source::Display(objects, Logs::Listing))
}

// A search expression can itself contain a closing brace, e.g. a{2}.
fn peel_parts(types: &[u8]) -> Option<(&[u8], &[u8])> {
    let end = memchr::memchr_iter(b'}', types)
        .find(|&i| !types.starts_with(b"/") || matches!(types.get(i + 1), None | Some(b'^' | b'~')))?;
    Some((types.get(..end)?, types.get(end + 1..)?))
}

pub(super) fn object_path(ctx: &Context<'_>, name: &[u8]) -> Result<Vec<u8>> {
    let (base, path) = split_path(name);
    let path = match (base, path) {
        (b"", Some([b'0'..=b'3', b':', path @ ..])) => path,
        (_, Some(path)) => path,
        _ => return Ok(Vec::new()),
    };
    Ok(revision_path(ctx, path)?.into_owned())
}

pub(super) fn split_path(arg: &[u8]) -> (&[u8], Option<&[u8]>) {
    // Colons within a reflog clock or a subject search are not tree paths.
    let mut depth = 0usize;
    let mut prev = 0;
    for (i, &b) in arg.iter().enumerate() {
        match b {
            b'{' if matches!(prev, b'^' | b'@') => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            b':' if depth == 0 => {
                let (name, tail) = arg.split_at(i);
                // Git tries a complete search before looking for a path. An
                // interval's closing brace can precede a colon in that search.
                if arg.ends_with(b"}") && memchr::memmem::find(name, b"^{/").is_some() {
                    break;
                }
                return (name, tail.strip_prefix(b":"));
            }
            _ => (),
        }
        prev = b;
    }
    (arg, None)
}

fn resolve_using<H: HashKind>(
    ctx: &Context<'_>,
    arg: &[u8],
    hint: Hint,
    report: bool,
    source: Source<'_, H>,
) -> Result<Revision<H>> {
    resolve_tracking(ctx, arg, hint, report, source, None, None)
}

// An excluded annotated tag marks parents through commits already parsed by
// other arguments, including intermediate steps in a first-parent expression.
pub(super) fn reflog_object<H: HashKind>(
    ctx: &Context<'_>,
    arg: &[u8],
    objects: &ObjectStore<H>,
    parsed: Option<&mut std::collections::HashSet<Id<H>>>,
) -> Result<Revision<H>> {
    resolve_tracking(ctx, arg, Hint::Any, false, Source::Display(objects, Logs::Listing), parsed, None)
}

fn resolve_tracking<H: HashKind>(
    ctx: &Context<'_>,
    arg: &[u8],
    hint: Hint,
    report: bool,
    mut source: Source<'_, H>,
    mut parsed: Option<&mut std::collections::HashSet<Id<H>>>,
    origin: Option<&mut Option<Origin<H>>>,
) -> Result<Revision<H>> {
    let (spec, path) = split_path(arg);
    if spec.is_empty() {
        return index_path(ctx, path.ok_or_else(missing)?, &mut None);
    }
    let boundary = spec.iter().position(|b| matches!(b, b'^' | b'~')).unwrap_or(spec.len());
    let (name, mut suffix) = spec.split_at(boundary);
    // Parent and ancestor lookups restart with commit-ish flags, without quiet.
    let mut outer = suffix;
    while let Some(peel) = outer.strip_prefix(b"^{") {
        let Some((_, rest)) = peel_parts(peel) else { break };
        outer = rest;
    }
    let report_base = report || matches!(source, Source::Parse(..)) && matches!(outer, [b'^' | b'~', ..]);
    let base_hint = hint.context(suffix, path.is_some());
    let mut rev = base(ctx, name, base_hint, report_base, &mut source)?;
    if let Some(origin) = origin
        && Id::<H>::from_hex(name).is_none()
    {
        *origin =
            Some(Origin { arg: name.to_vec(), hint: base_hint, id: rev.id, name: rev.name.clone(), ambiguous: false });
    }
    if suffix.is_empty() && path.is_none() {
        return Ok(rev);
    }
    rev.name = None;
    let owned;
    let mut replacements = match source {
        Source::Original => Overrides::default(),
        Source::Logical(_) | Source::Parse(..) => crate::ranges::replacements(ctx)?,
        Source::Display(..) => crate::ranges::display_overrides(ctx)?,
    };
    if !suffix.is_empty() && !matches!(source, Source::Original) {
        crate::ranges::read_ancestry(ctx, &mut replacements)?;
    }
    let objects = if let Source::Display(objects, _) | Source::Logical(Some(objects)) = source {
        objects
    } else {
        owned = ctx.objects()?;
        &owned
    };
    // Only rev-parse can use graph positions for a long first-parent peel.
    // The endpoint still goes through the ordinary peel.
    if let Source::Parse(loaded, _, Logs::Listing) = &mut source
        && path.is_none()
        && ctx.repo.local_env("GIT_COMMIT_GRAPH_PARANOIA").is_none()
        && let Some(digits) = suffix.strip_prefix(b"~").and_then(|tail| tail.strip_suffix(b"^{tree}"))
        && !digits.is_empty()
        && digits.iter().all(u8::is_ascii_digit)
        && let depth = number(digits)?
        && depth > 1
    {
        let graph = crate::ranges::commit_graph(ctx, &replacements)?;
        **loaded = true;
        if let Some(id) = graph.and_then(|graph| graph.nth_first_parent(rev.id, depth)) {
            rev.id = id;
            suffix = b"^{tree}";
        }
    }
    // Pin only read-only rev-parse's pack snapshot. Writers keep the
    // shared resolver's fresh-descriptor checks and verified object reads.
    let mut reader = matches!(source, Source::Parse(_, _, Logs::Listing)).then(|| objects.reader());
    let mut read = |id: &Id<H>, buf: &mut Vec<u8>| match reader.as_mut() {
        Some(reader) => reader.read(id, buf),
        None => objects.read(id, buf),
    };
    let mut buf = Vec::new();
    let report_peel = report || matches!(source, Source::Parse(..));
    let mut on_commit = |id| {
        if let Some(set) = &mut parsed {
            set.insert(id);
        }
        if let Source::Parse(loaded, _, _) = &mut source
            && !**loaded
        {
            crate::ranges::commit_graph(ctx, &replacements)?;
            **loaded = true;
        }
        Ok(())
    };
    while let Some((&op, tail)) = suffix.split_first() {
        if op == b'^'
            && let Some(types) = tail.strip_prefix(b"{")
        {
            let (want, rest) = peel_parts(types).ok_or_else(missing)?;
            suffix = rest;
            let expression = if report_peel { spec.strip_suffix(suffix) } else { None };
            rev.id = if let Some(pattern) = want.strip_prefix(b"/") {
                let tip = peel(&mut read, &replacements, rev.id, expression, b"commit", &mut buf, &mut |_| Ok(()))?;
                search(ctx, objects, Some(tip), pattern)?
            } else {
                peel(&mut read, &replacements, rev.id, expression, want, &mut buf, &mut on_commit)?
            };
            continue;
        }
        let digits = tail.iter().take_while(|b| b.is_ascii_digit()).count();
        let (count, rest) = tail.split_at(digits);
        let n = if count.is_empty() { 1 } else { number(count)? };
        match op {
            b'^' => rev.id = parent(&mut read, &replacements, rev.id, n, &mut buf, &mut on_commit)?,
            b'~' if n == 0 => {
                rev.id = peel(&mut read, &replacements, rev.id, None, b"commit", &mut buf, &mut on_commit)?;
            }
            b'~' => {
                // A replacement may point back into its own ancestry.
                let mut seen = std::collections::HashMap::new();
                let mut remaining = n;
                while remaining != 0 {
                    if (replacements.parents(rev.id).is_some() || replacements.resolve(rev.id)? != rev.id)
                        && let Some(previous) = seen.insert(rev.id, remaining)
                    {
                        let period = previous.checked_sub(remaining).ok_or_else(missing)?;
                        remaining = remaining.checked_rem(period).ok_or_else(missing)?;
                        if remaining == 0 {
                            break;
                        }
                    }
                    rev.id = parent(&mut read, &replacements, rev.id, 1, &mut buf, &mut on_commit)?;
                    remaining -= 1;
                }
            }
            // After a parent or peel, only another ^ or ~ can continue the revision.
            _ if matches!(source, Source::Parse(_, _, Logs::Listing) | Source::Display(_, Logs::Listing)) => {
                return Err(missing());
            }
            _ => return Err(Error::unsupported("revision suffix")),
        }
        suffix = rest;
    }
    if let Some(path) = path {
        let path = revision_path(ctx, path)?;
        rev.id = peel(&mut read, &replacements, rev.id, None, b"tree", &mut buf, &mut |_| Ok(()))?;
        let mut parts = path.split(|b| *b == b'/').peekable();
        while let Some(part) = parts.next() {
            if part.is_empty() {
                if parts.peek().is_none() {
                    break;
                }
                return Err(missing());
            }
            if objects.read(&replacements.resolve(rev.id)?, &mut buf)? != ObjectKind::Tree {
                return Err(missing());
            }
            let mut found = None;
            for entry in TreeIter::<H>::new(&buf) {
                let entry = entry?;
                if entry.name == part {
                    rev.mode = Some(entry.item.mode);
                    if parts.peek().is_some() && rev.mode != Some(fori_diff::DIRECTORY) {
                        return Err(missing());
                    }
                    found = Some(entry.item.id);
                    break;
                }
            }
            rev.id = found.ok_or_else(missing)?;
        }
    }
    Ok(rev)
}
