//! Stash objects are ordinary commits. The second parent saves the candidate
//! index; the first is the original HEAD. Publish refs/stash before cleanup.
use crate::{
    Context, ExitStatus,
    effects::{index, refs},
    reset, revision,
    stage::{Snapshot, Store},
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_history::Commit;
use fori_index::{Edit, Entry, StatData};
use fori_odb::ObjectStore;
use fori_refs::{Change, Expected, Follow, RefName, RefStore};
use std::{ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

pub(crate) mod apply;
mod autosave;
pub(super) mod cleanup;
pub(super) use autosave::switch_with_local;

pub(crate) fn autostash_conflict() {
    eprintln!(
        "Your local changes are stashed, however applying them\nresulted in conflicts.  You can either resolve the conflicts\nand then discard the stash with \"git stash drop\", or, if you\ndo not want to resolve them now, run \"git reset --hard\" and\napply the local changes later by running \"git stash pop\"."
    );
}
mod exchange;
mod show;
mod staged;
mod store;
mod untracked;

// Keep the original error, but also identify the saved commit on every early exit.
pub(crate) struct Recovery(Option<String>);

impl Recovery {
    pub(crate) fn new<H: HashKind>(location: &str, id: Id<H>) -> Self {
        Self(Some(Self::message(location, id)))
    }

    // A late publication error can follow the reference update.
    pub(crate) fn published<H: HashKind>(store: &dyn RefStore<H>, name: RefName<'_>, id: Id<H>, location: &str) {
        if store.resolve(name).is_ok_and(|tip| tip.id == Some(id)) {
            drop(Self::new(location, id));
        }
    }

    pub(crate) fn pending<H: HashKind>(location: &str, id: Id<H>) -> Error {
        Error::invalid(format!("Autostash already exists. {}", Self::message(location, id)))
    }

    fn message<H: HashKind>(location: &str, id: Id<H>) -> String {
        let hex = id.hex();
        let oid = hex.as_str();
        format!(
            "Changes saved in {location} ({oid}). Inspect with 'git stash show -p -u {oid}'; recover in a clean worktree with 'git stash apply {oid}'."
        )
    }

    pub(crate) fn done(mut self) {
        self.0 = None;
    }
}

impl Drop for Recovery {
    fn drop(&mut self) {
        if let Some(message) = &self.0 {
            let _ = writeln!(std::io::stderr().lock(), "{message}");
        }
    }
}

const STASH: &[u8] = b"refs/stash";

// Only a literal slot precedes refs/stash in the non-strict shortening rules.
pub(crate) fn list_name<H: HashKind>(refs: &dyn RefStore<H>) -> Result<&'static [u8]> {
    Ok(if refs.resolve(RefName::new(b"stash")?)?.id.is_some() { STASH } else { b"stash" })
}

fn push_usage(op: &[u8]) -> String {
    let (verb, operands, files) = if op == b"save" {
        ("save", "[<message>]", "")
    } else {
        (
            "[push]",
            "[(-m | --message) <message>]\n                 [--pathspec-from-file=<file> [--pathspec-file-nul]]\n                 [--] [<pathspec>...]",
            "    --[no-]pathspec-from-file <file>\n                          read pathspec from file\n    --[no-]pathspec-file-nul\n                          with --pathspec-from-file, pathspec elements are separated with NUL character\n",
        )
    };
    let synopsis = if op.is_empty() {
        crate::help::reserved_usage(b"stash").unwrap_or_default().to_owned()
    } else {
        format!(
            "usage: git stash {verb} [-p | --patch] [-S | --staged] [-k | --[no-]keep-index] [-q | --quiet]
                 [-u | --include-untracked] [-a | --all] {operands}"
        )
    };
    format!(
        "{synopsis}

    -k, --[no-]keep-index keep index
    -S, --[no-]staged     stash staged changes only
    -p, --[no-]patch      stash in patch mode
    --[no-]auto-advance   auto advance to the next file when selecting hunks interactively
    -U, --unified <n>     generate diffs with <n> lines context
    --inter-hunk-context <n>
                          show context between diff hunks up to the specified number of lines
    -q, --[no-]quiet      quiet mode
    -u, --[no-]include-untracked
                          include untracked files in stash
    -a, --[no-]all        include ignore files
    -m, --[no-]message <message>
                          stash message
{files}"
    )
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    // Git validates every occurrence, even before help or an unrelated subcommand.
    for (_, key, value) in ctx.repo.config.entries() {
        if matches!(key, b"stash.showstat" | b"stash.showpatch" | b"stash.showincludeuntracked" | b"stash.index") {
            crate::transfer::config::boolean(key, value)?;
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => command::<Sha1>(ctx, args),
        Format::Sha256 => command::<Sha256>(ctx, args),
    }
}

fn command<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let (op, args) = match args.split_first() {
        Some((verb, rest)) if !verb.as_bytes().starts_with(b"-") => (verb.as_bytes(), rest),
        _ => (b"".as_slice(), args),
    };
    if matches!(op, b"push" | b"save") && matches!(args, [flag] if flag == "-h") {
        ctx.line(push_usage(op).as_bytes())?;
        return Ok(ExitStatus::Success);
    }
    if matches!(op, b"" | b"push" | b"save" | b"create" | b"export") {
        // Stash commits can be made before the user has configured an
        // identity. Role-specific config and environment still take priority.
        // Only augment this top-level command, never an enclosing rebase.
        for (key, fallback) in
            [("user.name", b"[user]\nname = git stash\n".as_slice()), ("user.email", b"[user]\nemail = git@stash\n")]
        {
            if ctx.repo.config.raw(key).is_none() {
                ctx.repo.config.parse(fori_repo::Source { scope: fori_repo::Scope::Command, file: None }, fallback)?;
            }
        }
    }
    let store =
        if op == b"list" { crate::revision::display_refs::<H>(&ctx.repo.layout)? } else { refs::store::<H>(ctx)? };
    let name = RefName::new(STASH)?;
    if matches!(op, b"apply" | b"pop" | b"drop") && too_many_revisions(args) {
        return Ok(ExitStatus::Fatal);
    }
    match op {
        b"export" | b"import" => return exchange::run(ctx, &*store, op, args),
        b"branch" if args.is_empty() => {
            eprintln!("No branch name specified");
            return Ok(ExitStatus::Fatal);
        }
        b"apply" | b"pop" | b"drop" | b"branch" => {
            let result = apply::run(ctx, &*store, op, args);
            if let Err(error) = &result
                && let fori_core::Reason::Locked(path) = error.reason()
                && path.as_os_str().as_bytes().strip_suffix(b".lock")
                    == Some(ctx.repo.layout.index_file.as_os_str().as_bytes())
            {
                eprintln!("error: {}\nerror: could not write index", reset::lock_message(path));
                return Ok(ExitStatus::Fatal);
            }
            return result;
        }
        b"list"
            if args
                .iter()
                .take_while(|s| *s != "--" && *s != "--end-of-options")
                .any(|s| matches!(s.as_bytes(), [b'-', b'h', ..] | b"--help" | b"--help-all")) =>
        {
            ctx.line(b"usage: git stash list [<log-options>]\n")?;
        }
        b"list" => {
            let Some(tip) = store.resolve(name)?.id else { return Ok(ExitStatus::Success) };
            let objects = ctx.display_objects::<H>()?;
            let mut buf = Vec::new();
            // Validate the tip even when --max-count=0 skips every record.
            let mut target = tip;
            let valid = match objects.reader().read_display(&tip, &mut buf) {
                Ok(ObjectKind::Tag) => {
                    let (id, kind) = fori_history::peel(&objects, tip, fori_history::Peel::Tags, &mut buf)?;
                    target = id;
                    kind == ObjectKind::Commit && objects.reader().read_display(&id, &mut buf)? == ObjectKind::Commit
                }
                Ok(kind) => kind == ObjectKind::Commit,
                Err(err) if matches!(err.reason(), fori_core::Reason::Missing(_)) => false,
                Err(err) => return Err(err),
            };
            if !valid {
                return Err(Error::invalid("bad object refs/stash"));
            }
            Commit::<H>::parse(&buf)?;
            // Stash consumes the first separator. Log sees the remaining arguments
            // before refs/stash, which breaks timestamp ties in target order.
            let mut options = vec![OsString::from("--format=%gd: %gs")];
            if !ctx.repo.config.boolean("log.abbrevcommit", false)? {
                options.push("--no-abbrev-commit".into());
            }
            let mut separated = false;
            let mut literal = false;
            let mut iter = args.iter();
            while let Some(arg) = iter.next() {
                match arg.as_bytes() {
                    b"--" if !separated && !literal => separated = true,
                    b"--" => {
                        options.push(arg.clone());
                        options.extend(iter.cloned());
                        break;
                    }
                    word if literal && word.starts_with(b"-") => {
                        return Err(Error::invalid(format!("bad revision '{}'", arg.to_string_lossy())));
                    }
                    b"--end-of-options" => literal = true,
                    _ => options.push(arg.clone()),
                }
            }
            options.push("refs/stash".into());
            options.push("--".into());
            return crate::log::show_stash(ctx, &*store, &options, target != tip);
        }
        b"clear" => return store::clear(ctx, &*store, args),
        b"store" => return store::run(ctx, &*store, args),
        b"show" => return show::run(ctx, &*store, args),
        b"" | b"save" | b"create" | b"push" => return create_with(ctx, &*store, op, args, None),
        _ => return Err(unexpected(op)),
    }
    Ok(ExitStatus::Success)
}
fn too_many_revisions(args: &[OsString]) -> bool {
    let revisions = args.iter().filter(|arg| !arg.as_bytes().starts_with(b"-"));
    if revisions.clone().nth(1).is_none() {
        return false;
    }
    eprint!("Too many revisions specified:");
    for arg in revisions {
        eprint!(" '{}'", arg.to_string_lossy());
    }
    eprintln!();
    true
}

// Keep the original entry across the merge and its hooks. A concurrent
// push changes reverse positions; the backend verifies the cut under lock.
struct Selection<H: HashKind> {
    id: Id<H>,
    position: Option<(usize, fori_refs::LogCut<H>)>,
    bare: bool,
}

// A name can be ambiguous even if only one candidate has a reflog. Git
// warns about log lookups only for competing logs, but rejects both cases.
fn ambiguous<H: HashKind>(
    store: &dyn RefStore<H>,
    label: &[u8],
    log: bool,
    verb: &[u8],
    selector: &[u8],
) -> Result<bool> {
    let mut conflict = false;
    for &(prefix, suffix) in revision::REF_RULES {
        let candidate = [prefix, label, suffix].concat();
        if candidate == STASH {
            continue;
        }
        if let Some(name) = revision::ref_candidate(&candidate)
            && store.resolve(name)?.id.is_some()
        {
            conflict = true;
            if !log || store.reflog_exists(name)? {
                // get_stash_info resolves the revision, four required fields and ^3:.
                for _ in 0..6 {
                    eprintln!("warning: refname '{}' is ambiguous.", String::from_utf8_lossy(label));
                }
                break;
            }
        }
    }
    if conflict && matches!(verb, b"drop" | b"pop") {
        eprintln!("error: '{}' is not a stash reference", selector_label(selector));
    }
    Ok(conflict)
}

fn select<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    argument: Option<&[u8]>,
    verb: &[u8],
) -> Result<Option<Selection<H>>> {
    let remove = matches!(verb, b"drop" | b"pop" | b"branch");
    let selector = argument.unwrap_or(b"0");
    let expanded;
    let revision = if selector.iter().all(u8::is_ascii_digit) {
        expanded = [b"refs/stash@{".as_slice(), selector, b"}"].concat();
        expanded.as_slice()
    } else {
        selector
    };
    let (label, suffix) = match revision.iter().position(|&b| b == b'@') {
        Some(at) => revision.split_at(at),
        None => (revision, b"".as_slice()),
    };
    let spec = suffix.strip_prefix(b"@{").and_then(|v| v.strip_suffix(b"}"));
    if matches!(label, b"stash" | STASH) && (suffix.is_empty() || spec.is_some()) {
        let name = RefName::new(STASH)?;
        let resolved = store.resolve(name)?;
        let warn = ctx.repo.config.boolean("core.warnambiguousrefs", true)?;
        // With warnings off Git stops at the first matching rule. A literal
        // one-level ref precedes refs/stash and cannot authorize its deletion.
        let shadowed = !warn && label == b"stash" && store.resolve(RefName::new(label)?)?.id.is_some();
        if let Some(id) = resolved.id.filter(|_| !shadowed) {
            if warn && ambiguous(store, label, spec.is_some(), verb, selector)? {
                return Ok(None);
            }
            if remove && resolved.name != STASH {
                return Err(Error::invalid("refusing to remove a symbolic stash"));
            }
            let Some(spec) = spec else {
                return Ok(Some(Selection { id, position: None, bare: true }));
            };
            let number = (!spec.is_empty() && spec.iter().all(u8::is_ascii_digit))
                .then(|| revision::number(spec))
                .transpose()?;
            // Large decimal selectors name a time for lookup but an ordinal
            // for deletion. Do not replay and then remove a different entry.
            if number.is_some_and(|n| n >= 100_000_000) && remove {
                return Err(Error::unsupported("removing an epoch-numbered stash"));
            }
            let now = remove && spec.eq_ignore_ascii_case(b"now");
            if let Some(n) = number.filter(|&n| n < 100_000_000).or(now.then_some(0))
                && store.reflog_exists(name)?
            {
                let log = store.reflog(name)?;
                if now {
                    let cutoff = crate::for_each_ref::object::date_now();
                    if log.entries().any(|entry| i128::from(entry.timestamp) >= i128::from(cutoff)) {
                        return Err(Error::unsupported("stash removal at a reflog timestamp boundary"));
                    }
                }
                let Some(entry) = log.entries().rev().nth(n) else {
                    let label = String::from_utf8_lossy(label);
                    return Err(Error::invalid(format!(
                        "log for '{label}' only has {} entries",
                        log.entries().count()
                    )));
                };
                if remove && log.entries().next_back().is_none_or(|tip| tip.new != id) {
                    return Err(Error::invalid("stash tip changed before selection"));
                }
                let mut cut = log.stash_cut(n)?;
                if remove
                    && ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable
                    && let fori_refs::LogCut::Entry(selected) = &mut cut
                    && let Some((_, next)) = log.entries().rev().enumerate().find(|(position, _)| *position != n)
                    && let Some(target) = refs::cached_peel(&ctx.objects::<H>()?, next.new, &mut Vec::new())?
                {
                    selected.cache_peel(next.new, target);
                }
                return Ok(Some(Selection { id: entry.new, position: Some((n, cut)), bare: false }));
            }
        } else if argument.is_none() {
            eprintln!("No stash entries found.");
            return Ok(None);
        }
    }
    if !selector.is_empty()
        && let Some(id) = exchange::resolve::<H>(ctx, revision)?
    {
        return Ok(Some(Selection { id, position: None, bare: false }));
    }
    eprintln!("error: {} is not a valid reference", selector_label(selector));
    Ok(None)
}

fn selector_label(selector: &[u8]) -> std::borrow::Cow<'_, str> {
    let label = String::from_utf8_lossy(selector);
    if selector.iter().all(u8::is_ascii_digit) { format!("refs/stash@{{{label}}}").into() } else { label }
}

struct Validated<H: HashKind> {
    tree: Id<H>,
    parent: Id<H>,
    base: Id<H>,
    staged: Id<H>,
    extra: Option<Id<H>>,
}

// Peel only for inspection. The original ID identifies the slot for store and drop.
fn validate<H: HashKind>(objects: &ObjectStore<H>, id: Id<H>, selector: Option<&[u8]>) -> Result<Validated<H>> {
    let invalid = || {
        let label = selector.map_or_else(|| id.to_string().into(), selector_label);
        Error::invalid(format!("'{label}' is not a stash-like commit"))
    };
    let mut buf = Vec::new();
    let kind = objects.read(&id, &mut buf)?;
    let commit = match kind {
        ObjectKind::Commit => Commit::<H>::parse(&buf)?,
        ObjectKind::Tag => {
            let target = exchange::peel(objects, id, &mut buf)?.ok_or_else(invalid)?;
            exchange::read(objects, target, &mut buf)?
        }
        _ => {
            if !selector.is_some_and(|name| name.contains(&b':')) {
                eprintln!("error: object {id} is a {}, not a commit", kind.name());
            }
            return Err(invalid());
        }
    };
    let mut parents = commit.parents();
    let (Some(parent), Some(index)) = (parents.next(), parents.next()) else { return Err(invalid()) };
    let mut scratch = Vec::new();
    Ok(Validated {
        tree: commit.tree,
        parent,
        base: exchange::read(objects, parent, &mut scratch)?.tree,
        staged: exchange::read(objects, index, &mut scratch)?.tree,
        extra: parents.next(),
    })
}
pub(crate) fn save<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, id: Id<H>, message: &[u8]) -> Result<()> {
    store::publish(ctx, store, store::tip(store)?, id, message)
}
fn commit<H: HashKind>(
    objects: &ObjectStore<H>,
    tree: Id<H>,
    parents: &[Id<H>],
    ident: &[u8],
    message: &[u8],
) -> Result<Id<H>> {
    let mut body = [b"tree ".as_slice(), tree.hex().as_bytes(), b"\n"].concat();
    for id in parents {
        body.extend_from_slice(b"parent ");
        body.extend_from_slice(id.hex().as_bytes());
        body.push(b'\n');
    }
    body.extend_from_slice(ident);
    body.extend_from_slice(message);
    objects.write(ObjectKind::Commit, &body)
}
fn unexpected(word: &[u8]) -> Error {
    Error::invalid(format!(
        "subcommand wasn't specified; 'push' can't be assumed due to unexpected token '{}'",
        String::from_utf8_lossy(word)
    ))
}

pub(super) type VerifyCleanup<'a> = &'a dyn Fn(&Context<'_>) -> Result<()>;

pub(super) fn check_marker<H: HashKind>(ctx: &Context<'_>, name: RefName<'_>, id: Id<H>) -> Result<()> {
    let live = revision::refs::<H>(&ctx.repo.layout)?;
    if store::direct(&*live, name)? != Some(id) {
        return Err(Error::invalid(format!("{} changed after saving", String::from_utf8_lossy(name.as_bytes()))));
    }
    Ok(())
}

pub(crate) struct Capture<H: HashKind> {
    pub id: Id<H>,
    snapshot: Snapshot<H>,
    tracked: Vec<Option<fori_work::FileStat>>,
    outside: Vec<(Vec<u8>, Option<fori_work::FileStat>)>,
}

impl<H: HashKind> Capture<H> {
    pub(crate) fn discard(
        &self,
        ctx: &Context<'_>,
        objects: &ObjectStore<H>,
        tree: Id<H>,
        rooted: VerifyCleanup<'_>,
    ) -> Result<bool> {
        crate::switch::discard_captured(ctx, objects, tree, &|| {
            cleanup::ready(
                exchange::read(objects, self.id, &mut Vec::new()).map(|_| ()),
                rooted(ctx),
                (|| {
                    if !self.snapshot.unchanged(&ctx.repo.layout.index_file) {
                        return Err(Error::invalid("index changed after saving autostash"));
                    }
                    let work = fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)?;
                    let check = |name: &[u8], expected| {
                        let path = fori_core::RepoPath::new(name)?;
                        if work.blocker(path)?.is_some() || work.stat(path)? != expected {
                            return Err(Error::invalid(format!(
                                "path '{}' changed after saving autostash",
                                String::from_utf8_lossy(name)
                            )));
                        }
                        Ok(())
                    };
                    for (slot, &observed) in self.snapshot.index.slots().zip(&self.tracked) {
                        let entry = self.snapshot.index.entry(slot)?;
                        if entry.mode != 0o160000 && !entry.flags.skip_worktree {
                            check(entry.path, observed)?;
                        }
                    }
                    for (name, observed) in &self.outside {
                        check(name, *observed)?;
                    }
                    Ok(())
                })(),
            )
        })
    }
}

pub(crate) fn create<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    push: bool,
    args: &[OsString],
    capture: Option<&mut Option<Capture<H>>>,
) -> Result<ExitStatus> {
    create_with(ctx, store, if push { b"push" } else { b"create" }, args, capture)
}

fn create_with<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    op: &[u8],
    args: &[OsString],
    capture: Option<&mut Option<Capture<H>>>,
) -> Result<ExitStatus> {
    let mut recovery = None;
    let result = create_inner(ctx, store, op, args, capture, &mut recovery);
    if let Some((id, saved)) = recovery {
        // Cleanup can run checkout filters after the committed hook has returned.
        let checked = revision::refs::<H>(&ctx.repo.layout).and_then(|live| store::verify(&*live, id, &[id]));
        let success = matches!(result, Ok(ExitStatus::Success));
        if success && checked.is_ok() {
            saved.done();
        } else {
            if checked.is_err() {
                saved.done();
                drop(Recovery::new("a stash commit", id));
            } else {
                drop(saved);
            }
            let _ = writeln!(
                std::io::stderr().lock(),
                "Worktree cleanup may be incomplete. Check 'git status' before retrying; another stash push may save unintended deletions."
            );
            if success {
                checked.map_err(Error::after_ref_publication)?;
            }
        }
    }
    result
}

fn create_inner<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    op: &[u8],
    args: &[OsString],
    capture: Option<&mut Option<Capture<H>>>,
    recovery: &mut Option<(Id<H>, Recovery)>,
) -> Result<ExitStatus> {
    let push = op != b"create";
    let (mut quiet, mut keep) = (false, false);
    let mut include = None;
    let mut staged = false;
    let mut patch = false;
    let mut unstage = false;
    let (mut context, mut inter_hunk) = (-1, -1);
    let mut manual = false;
    let mut paths = Vec::new();
    let mut message = Vec::new();
    if push {
        // Only the context options forbid negation; save has no path-file options.
        const NAMES: &[&[u8]] = &[
            b"unified",
            b"inter-hunk-context",
            b"keep-index",
            b"staged",
            b"patch",
            b"auto-advance",
            b"quiet",
            b"include-untracked",
            b"all",
            b"message",
            b"pathspec-from-file",
            b"pathspec-file-nul",
        ];
        let names = if op == b"save" { &NAMES[..NAMES.len() - 2] } else { NAMES };
        let mut file = crate::add::PathFile::default();
        let mut args = args.iter();
        let mut cluster = b"".as_slice();
        loop {
            let (flag, positive, inline) = if let Some((letter, tail)) = cluster.split_at_checked(1) {
                cluster = tail;
                let value = (matches!(letter, b"m" | b"U") && !tail.is_empty()).then(|| std::mem::take(&mut cluster));
                (letter, true, value)
            } else {
                let Some(arg) = args.next() else { break };
                match arg.as_bytes() {
                    b"--" | b"--end-of-options" => {
                        // KEEP_DASHDASH: only push removes a leading separator.
                        if arg == "--" {
                            paths.push(arg.clone());
                        }
                        paths.extend(args.cloned());
                        break;
                    }
                    b"--help" | b"--help-all" => (b"h".as_slice(), true, None),
                    [b'-', b'-', long @ ..] => {
                        let candidates =
                            if long.starts_with(b"no-") || matches!(long, b"n" | b"no") { &names[2..] } else { names };
                        let Some((name, positive)) = crate::options::long_option(long, candidates)? else {
                            eprintln!("{}", push_usage(op));
                            return Ok(ExitStatus::Usage);
                        };
                        (name, positive, long.splitn(2, |&c| c == b'=').nth(1))
                    }
                    [b'-', short @ ..] if !short.is_empty() => {
                        // -m and -U consume the suffix before Git checks for typos.
                        if !matches!(short.first(), Some(b'm' | b'U'))
                            && crate::options::short_typo(arg.as_bytes(), names)
                        {
                            return Ok(ExitStatus::Usage);
                        }
                        cluster = short;
                        continue;
                    }
                    _ => {
                        paths.push(arg.clone());
                        if op.is_empty() {
                            paths.extend(args.cloned());
                            break;
                        }
                        continue;
                    }
                }
            };
            let label = || {
                let name = String::from_utf8_lossy(flag);
                if flag.len() == 1 {
                    format!("switch `{name}'")
                } else if positive {
                    format!("option `{name}'")
                } else {
                    format!("option `no-{name}'")
                }
            };
            match flag {
                b"h" => {
                    ctx.line(push_usage(op).as_bytes())?;
                    return Ok(ExitStatus::Success);
                }
                b"m" | b"message" | b"U" | b"unified" | b"inter-hunk-context" | b"pathspec-from-file" if positive => {
                    let Some(value) = inline.or_else(|| args.next().map(|s| s.as_bytes())) else {
                        eprintln!("error: {} requires a value", label());
                        return Ok(ExitStatus::Usage);
                    };
                    if flag == b"pathspec-from-file" {
                        file.source(ctx, value)?;
                    } else if matches!(flag, b"m" | b"message") {
                        message = value.to_vec();
                    } else if let Some(n) = fori_repo::config_integer(value).ok().and_then(|v| i32::try_from(v).ok()) {
                        if flag == b"inter-hunk-context" {
                            inter_hunk = n;
                        } else {
                            context = n;
                        }
                    } else {
                        let expected = if value.is_empty() {
                            "a numerical value"
                        } else {
                            "an integer value with an optional k/m/g suffix"
                        };
                        eprintln!("error: {} expects {expected}", label());
                        return Ok(ExitStatus::Usage);
                    }
                }
                _ if inline.is_some() => {
                    eprintln!("error: {} takes no value", label());
                    return Ok(ExitStatus::Usage);
                }
                // Negating the filename does not discard an earlier input.
                b"pathspec-from-file" => continue,
                b"pathspec-file-nul" => file.nul = positive,
                b"message" => message.clear(),
                b"p" | b"patch" => patch = positive,
                b"auto-advance" => manual = !positive,
                b"k" | b"keep-index" => {
                    keep = positive;
                    unstage = !keep;
                }
                b"S" | b"staged" => staged = positive,
                b"u" | b"include-untracked" => include = positive.then_some(fori_work::Untracked::All),
                b"a" | b"all" => include = positive.then_some(fori_work::Untracked::Unfiltered),
                b"q" | b"quiet" => quiet = positive,
                _ => {
                    eprintln!("error: unknown {}", label());
                    eprintln!("{}", push_usage(op));
                    return Ok(ExitStatus::Usage);
                }
            }
        }
        if op == b"save" {
            // Legacy operands override -m, but later options still control cleanup.
            if !paths.is_empty() {
                message = paths.iter().map(|s| s.as_bytes()).collect::<Vec<_>>().join(&b' ');
                paths.clear();
            }
        } else if let Some(first) = paths.first() {
            if first == "--" {
                paths.remove(0);
            } else if op.is_empty() && !patch {
                return Err(unexpected(first.as_bytes()));
            }
        }
        let conflict = patch.then_some("--patch").or(staged.then_some("--staged"));
        if let Some(list) = file.read(ctx, &paths, conflict)? {
            paths = list;
        }
    } else {
        message = args.iter().map(|arg| arg.as_bytes()).collect::<Vec<_>>().join(&b' ');
    }
    for (name, value) in [("--unified", context), ("--inter-hunk-context", inter_hunk)] {
        if value < -1 && (patch || op == b"save") {
            return Err(Error::invalid(format!("'{name}' cannot be negative")));
        }
        if value != -1 && !patch {
            return Err(Error::invalid(format!("the option '{name}' requires '--patch'")));
        }
    }
    if manual && !patch {
        return Err(Error::invalid("the option '--no-auto-advance' requires '--patch'"));
    }
    let failed = if op.is_empty() { ExitStatus::Failure } else { ExitStatus::Fatal };
    if (patch || staged) && include.is_some() {
        let mode = if patch { "--patch" } else { "--staged" };
        eprintln!("Can't use {mode} and --include-untracked or --all at the same time");
        return Ok(failed);
    }
    if patch && capture.is_some() {
        return Err(Error::unsupported("combined interactive stash options"));
    }
    staged &= !patch;
    let prefix = &ctx.repo.layout.prefix;
    let spec = ctx.repo.config.pathspec(prefix, &paths)?;
    let attributes = spec.needs_attributes();
    if attributes && (!push || staged || patch || keep || spec.has_icase_exact()) {
        return Err(Error::unsupported("attribute pathspec with special stash mode"));
    }
    index::check_write_config(ctx)?;
    if push {
        let git = &ctx.repo.layout.git_dir;
        if ["MERGE_AUTOSTASH", "CHERRY_PICK_HEAD", "REVERT_HEAD", "sequencer"]
            .iter()
            .any(|name| git.join(name).exists())
        {
            return Err(Error::unsupported("stash during operation"));
        }
        if ctx.repo.config.raw("core.fsmonitor").is_some()
            || (cfg!(target_os = "macos") && !ctx.repo.config.boolean("core.protecthfs", true)?)
            || !ctx.repo.config.boolean("core.protectntfs", true)?
        {
            return Err(Error::unsupported("stash checkout configuration"));
        }
    }
    let hooks = fori_repo::Hooks::new(&ctx.repo)?;
    if hooks.find("post-index-change").is_some() || hooks.configured("post-index-change")?.next().is_some() {
        return Err(Error::unsupported("stash temporary-index hooks"));
    }
    let sparse = ctx.repo.config.boolean("core.sparsecheckout", false)?;
    // A private merge backup can stay in place; an autostash must support restoring it.
    if sparse && (capture.is_some() && !args.is_empty() || push && (keep || patch))
        || ctx.repo.config.boolean("submodule.recurse", false)?
    {
        return Err(Error::unsupported("sparse or recursive stash"));
    }
    // Capture the slot before filters or interactive selection can change it.
    let previous = if push { store::tip(store)? } else { None };
    let reuse_scan = push
        && !sparse
        && !keep
        && !staged
        && paths.is_empty()
        && include.is_none()
        && hooks.find("reference-transaction").is_none()
        && hooks.configured("reference-transaction")?.next().is_none();
    let head = store.resolve(RefName::new(b"HEAD")?)?;
    let Some(id) = head.id else {
        if quiet {
            return Ok(ExitStatus::Fatal);
        }
        return Err(Error::invalid("You do not have the initial commit yet"));
    };
    let objects = ctx.objects::<H>()?;
    let mut buf = Vec::new();
    objects.read(&id, &mut buf)?;
    let base = Commit::<H>::parse(&buf)?;
    let trees = Store(&objects).materialize(ctx)?;
    let branch = head.name.strip_prefix(b"refs/heads/").unwrap_or(b"(no branch)");
    let hex = id.hex();
    let short = revision::abbreviated(&objects, id, &hex, revision::minimum(&ctx.repo.config, &objects)?)?;
    let title = base.message().split(|b| *b == b'\n').next().unwrap_or_default();
    let label = [branch, b": ", short, b" ", title].concat();
    let summary = if message.is_empty() {
        [b"WIP on ".as_slice(), &label].concat()
    } else {
        [b"On ".as_slice(), branch, b": ", &message].concat()
    };
    let ident =
        [b"author ".as_slice(), &ctx.repo.config.author()?, b"\ncommitter ", &ctx.repo.config.committer()?, b"\n\n"]
            .concat();
    let snapshot = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let index = &snapshot.index;
    if index.conflicts().len() != 0 {
        crate::stage::needs_merge(ctx.out, index)?;
        if crate::write_tree::verify(index).is_err() && !quiet {
            eprintln!("Cannot save the current index state");
        }
        crate::status::refresh_unmerged(ctx, snapshot)?;
        return Ok(ExitStatus::Fatal);
    }
    let effective = trees.resolve(base.tree)?;
    if effective != base.tree && !fori_diff::merge::staged_paths(&trees, effective, index)?.is_empty() {
        return Err(Error::refused("stash index differs from replacement tree"));
    }
    let exact = index.cache_tree()?.and_then(|root| root.valid) == Some((index.len(), base.tree))
        || sparse && push && fori_diff::merge::staged_paths(&trees, base.tree, index)?.is_empty();
    if attributes && (sparse || !exact && !fori_diff::merge::staged_paths(&trees, base.tree, index)?.is_empty()) {
        return Err(Error::unsupported("attribute stash with sparse or staged paths"));
    }
    if sparse && push {
        snapshot.sparse_rules(ctx, true)?;
        crate::merge::preflight::sparse_merge(ctx, index)?;
        let rules = crate::sparse_checkout::Rules::open(ctx)?.ok_or_else(|| Error::invalid("missing sparse rules"))?;
        if !paths.is_empty()
            && include.is_some()
            && !spec.literal_prefixes().is_some_and(|prefixes| prefixes.iter().all(|path| rules.covers_subtree(path)))
        {
            return Err(Error::unsupported("untracked stash selection outside the sparse cone"));
        }
        crate::merge::preflight::sparse_paths(index, &rules, &mut crate::cleaner(&ctx.repo, index)?)?;
    }
    // A committed hook can redirect the slot to a branch with the same ID.
    let verify_saved = |ctx: &Context<'_>, stash| {
        cleanup::ready(
            exchange::read(&objects, stash, &mut Vec::new()).map(|_| ()),
            (|| {
                let live = revision::refs::<H>(&ctx.repo.layout)?;
                if live.resolve(RefName::new(b"HEAD")?)? != head {
                    return Err(Error::invalid("reference changed after saving stash"));
                }
                store::verify(&*live, stash, &[stash])
            })(),
            Ok(()),
        )
    };
    let save_index = |tree| commit(&objects, tree, &[id], &ident, &[b"index on ".as_slice(), &label, b"\n"].concat());
    if patch {
        let mut unified = crate::add::patch::configured(ctx)?;
        if let Ok(n) = usize::try_from(context) {
            unified.context = n;
        }
        if let Ok(n) = usize::try_from(inter_hunk) {
            unified.inter_hunk = n;
        }
        return crate::restore::patch::stash(
            ctx,
            &objects,
            snapshot,
            spec,
            crate::restore::patch::StashOptions { unified, manual, quiet, verify: &verify_saved },
            base.tree,
            |ctx, work_tree, index_tree| {
                let saved = save_index(index_tree)?;
                let Some(work_tree) = work_tree else { return Ok(None) };
                let stash = commit(&objects, work_tree, &[id, saved], &ident, &summary)?;
                store::publish(ctx, store, previous, stash, &summary)?;
                *recovery = Some((stash, Recovery::new("stash@{0}", stash)));
                verify_saved(ctx, stash)?;
                if !quiet {
                    ctx.line(&[b"Saved working directory and index state ".as_slice(), &summary].concat())?;
                }
                Ok(Some((
                    stash,
                    unstage.then(|| {
                        let mut args = vec!["-q".into(), "--refresh".into(), "--".into()];
                        args.extend(paths);
                        args
                    }),
                )))
            },
        )
        .map(|status| match status {
            ExitStatus::Failure => failed,
            other => other,
        });
    }
    if push && !exact {
        crate::checkout_index::preflight_tree(ctx, &objects, base.tree)?;
    }
    let scoped = !paths.is_empty();
    let mut attrs = crate::check_attr::path_attributes(ctx, index, &objects, &spec)?;
    let mut attr_tracked = std::collections::BTreeSet::new();
    let mut selected = Vec::new();
    let mut positive = false;
    let mut matched = false;
    let mut hits = vec![None; paths.len()];
    if scoped {
        let mut cursor = index.cursor();
        let mut missing = 0;
        while let Some(e) = cursor.advance()? {
            let rules =
                attrs.as_mut().map(|attrs| attrs.resolve_entry(&spec, e.path, e.mode == 0o160000)).transpose()?;
            if spec.match_index(e.path, e.mode == 0o160000, rules.as_ref(), &mut hits)? && attributes {
                if e.mode == 0o160000 {
                    return Err(Error::unsupported("attribute stash selecting a submodule"));
                }
                attr_tracked.insert(e.path.to_vec());
            }
            if !attributes {
                while hits.get(missing).is_some_and(Option::is_some) {
                    missing += 1;
                }
                if missing == hits.len() {
                    break;
                }
            }
        }
        if include.is_none() && hits.iter().any(Option::is_none) {
            let literal = ctx.repo.config.pathspec_defaults.resolved()?.literal == Some(true);
            let mut err = std::io::stderr().lock();
            for (i, (arg, hit)) in paths.iter().zip(&hits).enumerate() {
                if hit.is_none() {
                    let name = if literal { arg.as_bytes().to_vec() } else { spec.prefix_origin(i, arg.as_bytes())? };
                    err.write_all(b"error: pathspec '")
                        .and_then(|()| err.write_all(&name))
                        .and_then(|()| err.write_all(b"' did not match any file(s) known to git\n"))
                        .map_err(crate::output_error)?;
                }
            }
            writeln!(err, "Did you forget to 'git add'?").map_err(crate::output_error)?;
            return Ok(failed);
        }
        for ((arg, hit), excluded) in paths.iter().zip(&hits).zip(spec.exclusions()) {
            positive |= !excluded;
            matched |= !excluded && hit.is_some();
            if excluded || hit.is_some() {
                selected.push(arg.clone());
            }
        }
    }
    let mut sparse_deletions = Vec::new();
    if sparse && push && !exact {
        let plain = !ctx.repo.config.entries().any(|(_, key, _)| key.starts_with(b"filter."));
        let rules =
            (!scoped && !staged && plain).then(|| crate::sparse_checkout::Rules::open(ctx)).transpose()?.flatten();
        let work =
            rules.as_ref().map(|_| fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)).transpose()?;
        // The --staged reverse plan operates on the entire staged delta: do not
        // remove unrelated edits. No form may expand a hidden path after publication.
        if staged && (!scoped || spec.literal_prefixes().is_none()) {
            return Err(Error::unsupported("sparse stash with staged changes"));
        }
        fori_diff::staged(&trees, Some(base.tree), index, fori_diff::Intent::Show, |change| {
            if !spec.matches(change.path, None)? {
                // A path-limited restore does not touch the rest of the index.
                if staged {
                    return Err(Error::unsupported("unselected sparse --staged change"));
                }
            } else if !snapshot.materialized(change.path)? || staged && change.before.is_none() {
                let path = fori_core::RepoPath::new(change.path)?;
                if change.after.is_none()
                    && change.before.is_some_and(|item| matches!(item.mode, 0o100644 | 0o100755))
                    && rules.as_ref().is_some_and(|rules| rules.includes(change.path))
                    && let Some(work) = &work
                    && work.blocker(path)?.is_none()
                    && work.stat(path)?.is_none()
                {
                    sparse_deletions.push(change.path.to_vec());
                } else {
                    return Err(Error::unsupported("structural sparse staged change"));
                }
            }
            Ok(())
        })?;
    }
    let policy = index::policy(ctx)?;
    let prefixes = if scoped && include.is_some() && !spec.needs_attributes() {
        spec.literal_prefixes().unwrap_or_default()
    } else {
        Vec::new()
    };
    let plan = if index.has_sparse_directories() {
        Default::default()
    } else {
        fori_work::ScanPlan::listing(&ctx.repo, &prefixes)?
    };
    let scope = plan.scope();
    let (scan, empty_dirs) = if let Some(mode) = include.filter(|_| push && !scoped) {
        fori_work::scan_with_empty(&ctx.repo, index, mode)?
    } else {
        (
            fori_work::scan_scoped(
                &ctx.repo,
                index,
                include.unwrap_or(fori_work::Untracked::No),
                scope.untracked_only(),
            )?,
            Default::default(),
        )
    };
    let extras = untracked::Extras::scan(
        ctx,
        index,
        scan.untracked,
        |name| {
            if !scoped {
                return Ok(true);
            }
            let rules = if let Some(source) = &mut attrs {
                if !source.reachable(&spec, name.strip_suffix(b"/").unwrap_or(name))? {
                    return Ok(false);
                }
                Some(source.resolve(&spec, name)?)
            } else {
                None
            };
            if !hits.iter().all(Option::is_some) {
                spec.match_index(name, false, rules.as_ref(), &mut hits)?;
            }
            spec.matches(name, rules.as_ref())
        },
        empty_dirs,
    )?;
    drop(attrs);
    let selected_path =
        |name: &[u8]| if attributes { Ok(attr_tracked.contains(name)) } else { spec.matches(name, None) };
    let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
    let mut candidates = Vec::new();
    let mut missing_gitlinks = Vec::new();
    let mut attrs = (push && exact)
        .then(|| fori_work::SnapshotAttributes::from_index(&ctx.repo, index, |id, buf| objects.read(id, buf)))
        .transpose()?;
    let hfs = ctx.repo.config.boolean("core.protecthfs", cfg!(target_os = "macos"))?;
    let ntfs = ctx.repo.config.boolean("core.protectntfs", true)?;
    let mut cleaner = fori_work::Cleaner::with_blobs(&ctx.repo, index, |id, data| {
        objects.read(id, data)?;
        Ok(())
    })?;
    for (slot, actual) in index.slots().zip(scan.tracked.iter().copied()) {
        let e = index.entry(slot)?;
        // Git ignores gitlinks when deciding whether there is anything to stash.
        // If there is, its worktree tree records selected removals, but not a
        // different child HEAD or dirty files inside a populated child.
        if e.mode == 0o160000 && e.flags == Default::default() {
            if actual.is_none() {
                if capture.is_none()
                    && !staged
                    && (!scoped
                        || if attributes { selected_path(e.path)? } else { spec.matches_entry(e.path, true, None)? })
                {
                    missing_gitlinks.push(e.path);
                }
                continue;
            }
            if actual.is_some_and(|file| file.mode & 0o170000 == 0o040000) {
                continue;
            }
        }
        // Absent skipped entries stay in both saved trees, including collapsed subtrees.
        if sparse && e.flags.skip_worktree && actual.is_none() && !e.flags.intent_to_add && !e.flags.assume_valid {
            if push && scoped && spec.matches(e.path, None)? {
                return Err(Error::unsupported("stash selection includes skipped entries"));
            }
            continue;
        }
        let in_scope = !scoped || selected_path(e.path)?;
        // An untracked-only selection removes only the captured extras.
        // A skipped path outside it stays in both trees even when absent.
        if positive && !matched && !in_scope && e.flags.skip_worktree && !e.flags.intent_to_add && e.mode != 0o160000 {
            continue;
        }
        if push
            && !scoped
            && !staged
            && include.is_none()
            && capture.is_none()
            && e.flags.intent_to_add
            && actual.is_some()
        {
            // The index parent exists before saving the worktree fails; no stash ref is published.
            save_index(crate::stage::index_tree(&objects, index)?)?;
            eprintln!(
                "error: Entry '{}' not uptodate. Cannot merge.\nCannot save the current worktree state",
                String::from_utf8_lossy(e.path)
            );
            return Ok(ExitStatus::Failure);
        }
        if e.flags.skip_worktree || e.flags.assume_valid || e.flags.intent_to_add || e.mode == 0o160000 {
            return Err(Error::unsupported("stash special index entry"));
        }
        if in_scope && (keep || scoped) {
            fori_work::checkout::Smudge::preflight(&cleaner.checkout_attributes(e.path)?)?;
        }
        if let Some(file) = actual {
            if e.stat.compare(e.mode, &file.stat, file.mode, policy, e.id == empty, false)
                == fori_index::Comparison::Clean
                && !e.stat.is_racy(e.mode, snapshot.timestamp(), policy.nanoseconds)
            {
                continue;
            }
            index::mode(&file, Some(e.mode), policy)?;
            // Outside the stash we only refresh clean rows, never save the edited bytes.
            if !in_scope && cleaner.changed_size(&e, &file, false)? {
                continue;
            }
            cleaner.preflight(e.path)?;
        }
        if let Some(attrs) = &mut attrs {
            // This index already names the reset tree. Only a file which
            // reset may replace needs a checkout conversion preflight.
            fori_core::RepoPath::checked(e.path, hfs, ntfs)?;
            if e.mode & 0o170000 == 0o100000 {
                fori_work::checkout::Smudge::preflight(&attrs.query(e.path, false)?)?;
            }
        }
        candidates.push((slot, actual, in_scope));
    }
    // stash_working_tree starts with the index tree, then feeds diff-index
    // against HEAD into update-index. An added entry missing from disk is
    // absent on both sides of that diff, so its staged blob stays in W.
    let mut additions = std::collections::HashSet::new();
    let mut recreated = Vec::new();
    let mut deleted = Vec::new();
    let missing =
        !missing_gitlinks.is_empty() || candidates.iter().any(|(_, actual, selected)| *selected && actual.is_none());
    if !exact && !staged {
        fori_diff::staged(&trees, Some(base.tree), index, fori_diff::Intent::Show, |change| {
            if change.before.is_none() && missing {
                additions.insert(change.path.to_vec());
            }
            // Conversely a staged deletion is always reported against
            // HEAD. update-index --add --remove reads the path again even
            // if the new file is also saved in the untracked parent.
            if change.after.is_none() && (!scoped || selected_path(change.path)?) {
                let actual = cleaner.stat(change.path)?;
                if let Some(file) = actual
                    && matches!(file.mode & 0o170000, 0o100000 | 0o120000)
                {
                    cleaner.preflight(change.path)?;
                    let mode = index::mode(&file, None, policy)?;
                    recreated.push((change.path.to_vec(), file, mode));
                } else if push || capture.is_some() {
                    // A peer can recreate a staged deletion during the ref hook.
                    deleted.push((change.path.to_vec(), actual));
                }
            }
            Ok(())
        })?;
    }
    let original;
    let staged_image;
    let reverse = if staged {
        original = crate::restore::Leaves::explicit(&trees, Some(base.tree), index)?;
        // The reverse plan borrows names past publication of the refreshed index.
        staged_image = Snapshot::read(&ctx.repo.layout.index_file)?;
        Some(staged::Reverse::prepare(ctx, &objects, &original, &staged_image)?)
    } else {
        None
    };
    // A competing index writer must stop stash before it emits blobs or
    // updates refs/stash. Internal autostash callers own their lock order.
    let reservation = match capture.is_none().then(|| index::LockedIndex::reserve(ctx, &snapshot)).transpose() {
        Ok(lock) => lock,
        Err(error) => {
            let fori_core::Reason::Locked(path) = error.reason() else { return Err(error) };
            eprintln!("error: {}\nerror: could not write index", reset::lock_message(path));
            return Ok(ExitStatus::Fatal);
        }
    };
    let mut data = Vec::new();
    let mut edits = Vec::new();
    let mut transaction = objects.transaction();
    let mut refresh = index::Updates::for_image(&snapshot);
    let mut unstaged_match = false;
    // update-index sees the recreated file before any staged descendants.
    // It cannot add the file over that directory. Save the same parent
    // objects as Git, but never publish a stash or clean this checkout.
    let blocked =
        recreated.iter().map(|(path, _, _)| path.as_slice()).filter(|path| !index.directory(path).is_empty()).min();
    let batch = candidates.len() >= 64
        && !staged
        && !scoped
        && !ctx.repo.config.entries().any(|(_, k, _)| k.starts_with(b"filter."));
    let mut page = crate::stage::BlobPage::new();
    let record = |refresh: &mut index::Updates<H>,
                  edits: &mut Vec<_>,
                  (slot, mode, stat, racy_match): (fori_index::Slot, u32, StatData, bool),
                  id|
     -> Result<()> {
        let entry = index.entry(slot)?;
        if mode == entry.mode && id == entry.id {
            if !entry.stat.matches(&stat, policy) {
                refresh.push(entry.path, index::Action::Refresh(stat));
            }
        } else {
            if racy_match {
                refresh.push(entry.path, index::Action::Racy);
            }
            edits.push(Edit::Put(Entry { mode, id, stat: StatData::default(), ..entry }));
        }
        Ok(())
    };
    for (slot, actual, in_scope) in candidates {
        let entry = index.entry(slot)?;
        if blocked.is_some_and(|path| entry.path > path) {
            continue;
        }
        let Some(file) = actual else {
            if !in_scope {
                continue;
            }
            if staged {
                unstaged_match = true;
                continue;
            }
            if !additions.contains(entry.path) {
                edits.push(Edit::Remove(entry.path));
            }
            continue;
        };
        let mode = index::mode(&file, Some(entry.mode), policy)?;
        data.clear();
        let read = cleaner.read(entry.path, &file, &mut data)?;
        refresh.filter_ran |= read.filter_ran;
        let racy = entry.stat.is_racy(entry.mode, snapshot.timestamp(), policy.nanoseconds);
        if racy {
            refresh.compared(slot);
        }
        let racy_match = racy && entry.stat.matches(&file.stat, policy);
        let old = (mode == entry.mode).then_some(entry.id);
        if !in_scope || staged {
            if old.is_some() && Some(hash_object::<H>(ObjectKind::Blob, &data)?) == old {
                if !entry.stat.matches(&read.stat.stat, policy) {
                    refresh.push(entry.path, index::Action::Refresh(read.stat.stat));
                }
            } else {
                if racy_match {
                    refresh.push(entry.path, index::Action::Racy);
                }
                unstaged_match |= in_scope;
            }
            continue;
        }
        let meta = (slot, mode, read.stat.stat, racy_match);
        if batch {
            if page.push(meta, &mut data, old) {
                page.flush(&mut transaction, |m, id, _| record(&mut refresh, &mut edits, m, id))?;
            }
        } else {
            let id = transaction.write_blob_if_changed(&data, old)?;
            record(&mut refresh, &mut edits, meta, id)?;
        }
    }
    page.flush(&mut transaction, |m, id, _| record(&mut refresh, &mut edits, m, id))?;
    if !recreated.is_empty() || batch {
        for (path, file, mode) in &recreated {
            if blocked.is_some_and(|stop| path.as_slice() > stop) {
                continue;
            }
            data.clear();
            let read = cleaner.read(path, file, &mut data)?;
            refresh.filter_ran |= read.filter_ran;
            let id = transaction.write(ObjectKind::Blob, &data)?;
            edits.push(Edit::Put(Entry {
                path,
                mode: *mode,
                stage: 0,
                id,
                stat: StatData::default(),
                flags: Default::default(),
            }));
        }
    }
    // Git's test for local changes passes over submodules, staged or not.
    let mut staged_match = false;
    fori_diff::staged(&trees, Some(base.tree), index, fori_diff::Intent::Show, |change| {
        let link = |side: Option<fori_diff::Item<H>>| side.is_none_or(|item| item.mode == 0o160000);
        if !(link(change.before) && link(change.after)) && (paths.is_empty() || selected_path(change.path)?) {
            staged_match = true;
        }
        Ok(())
    })?;
    if edits.is_empty() && !unstaged_match && !staged_match && extras.is_empty() {
        transaction.commit()?;
        // Git refreshes the entire index before checking for changes, even
        // for a path-limited stash. Reuse the verified reads above.
        if let Some(lock) = reservation {
            refresh.force_write = true;
            lock.bind(snapshot)?.check(ctx, refresh)?.publish(ctx)?;
        }
        if push && !quiet {
            ctx.line(b"No local changes to save")?;
        }
        return Ok(ExitStatus::Success);
    }
    let sort_edits = !recreated.is_empty() || batch || !missing_gitlinks.is_empty();
    for path in missing_gitlinks {
        if !additions.contains(path) {
            edits.push(Edit::Remove(path));
            deleted.push((path.to_vec(), None));
        }
    }
    if sort_edits {
        edits.sort_unstable_by_key(|edit| match edit {
            Edit::Remove(path) | Edit::Stat(path, _) => *path,
            Edit::Put(entry) => entry.path,
        });
    }
    if scoped && include.is_some() {
        let literal = ctx.repo.config.pathspec_defaults.resolved()?.literal == Some(true);
        for (i, (path, arg)) in spec.patterns().zip(&paths).enumerate() {
            let name = if literal { arg.as_bytes().to_vec() } else { spec.prefix_origin(i, arg.as_bytes())? };
            crate::add::guard_gitlinks(&snapshot, path, Some(&name))?;
        }
        if include != Some(fori_work::Untracked::Unfiltered) {
            // The add used for cleanup also rejects explicitly named ignored paths,
            // even when the argument is an exclusion. Don't publish a partial stash.
            for (fixed, excluded) in spec.fixed_prefixes().zip(spec.exclusions()) {
                let name = fixed.strip_suffix(b"/").unwrap_or(fixed);
                if fori_core::RepoPath::new(name).is_err() {
                    continue;
                }
                if let Some(file) = cleaner.stat(name)?
                    && let Some(ignored) =
                        crate::add::ignored_path(ctx, &snapshot, name, file.mode & 0o170000 == 0o040000)?
                    && (excluded || ignored != name || index.cursor().get(name, 0)?.is_none())
                {
                    eprintln!(
                        "The following paths are ignored by one of your .gitignore files:\n{}",
                        String::from_utf8_lossy(ignored)
                    );
                    return Ok(failed);
                }
            }
        }
        for (i, (arg, hit)) in paths.iter().zip(&hits).enumerate() {
            if hit.is_some() {
                continue;
            }
            if let Some(name) = spec.add_fallback(i) {
                let leaf = name.strip_suffix(b"/").unwrap_or(name);
                if leaf.is_empty()
                    || cleaner.stat(leaf)?.is_some_and(|file| !name.ends_with(b"/") || file.mode & 0o170000 == 0o040000)
                {
                    continue;
                }
            }
            let name = if literal { arg.as_bytes().to_vec() } else { spec.prefix_origin(i, arg.as_bytes())? };
            return Err(Error::invalid(format!(
                "pathspec '{}' did not match any files",
                String::from_utf8_lossy(&name)
            )));
        }
    }
    transaction.commit()?;
    let tree_store = Store(&objects);
    // Explicit create, staged --keep-index and a failed update-index leave
    // the saved index in place. Retain TREE from the same traversal.
    let (index_tree, saved_cache) = if (!push || staged && keep || blocked.is_some()) && capture.is_none() && !exact {
        let (tree, payload) = crate::stage::build_trees(&objects, &index.splice(&[], &Default::default())?)?;
        (tree, Some(payload))
    } else {
        (crate::stage::index_tree(&objects, index)?, None)
    };
    let index_commit = save_index(index_tree)?;
    if staged && index_tree == base.tree {
        if !quiet {
            eprintln!("No staged changes");
        }
        return Ok(failed);
    }
    let mut parents = vec![id, index_commit];
    if include.is_some() {
        let tree = extras.tree(ctx, &objects, index)?;
        let message = [b"untracked files on ".as_slice(), &label, b"\n"].concat();
        parents.push(commit(&objects, tree, &[], &ident, &message)?);
    }
    if let Some(path) = blocked {
        if let (Some(lock), Some(payload)) = (reservation, saved_cache) {
            let mut checked = lock.bind(snapshot)?.check(ctx, refresh)?;
            checked.prime(ctx, &payload)?;
            checked.publish(ctx)?;
        }
        let path = String::from_utf8_lossy(path);
        eprintln!("error: '{path}' appears as both a file and as a directory");
        eprintln!("error: {path}: cannot add to the index - missing --add option?");
        eprintln!("fatal: Unable to process path {path}");
        if !quiet {
            eprintln!("Cannot save the current worktree state");
        }
        return Ok(ExitStatus::Fatal);
    }
    let work_tree = if staged || edits.is_empty() {
        index_tree
    } else {
        crate::stage::build_trees(&objects, &index.splice(&edits, &Default::default())?)?.0
    };
    let stash = commit(&objects, work_tree, &parents, &ident, &summary)?;
    if let Some(out) = capture {
        deleted.extend(recreated.into_iter().map(|(name, stat, _)| (name, Some(stat))));
        *out = Some(Capture { id: stash, snapshot, tracked: scan.tracked, outside: deleted });
        return Ok(ExitStatus::Success);
    }
    if !push {
        if let Some(lock) = reservation {
            refresh.force_write = true;
            let mut checked = lock.bind(snapshot)?.check(ctx, refresh)?;
            if let Some(payload) = saved_cache {
                checked.prime(ctx, &payload)?;
            }
            checked.publish(ctx)?;
        }
        ctx.line(stash.hex().as_bytes())?;
        return Ok(ExitStatus::Success);
    }
    // Refresh before the ref hook and before a path-limited cleanup can
    // skip clean paths outside the selection. A hard reset must also see
    // matching stats or it may needlessly replace those paths.
    let filter_ran = refresh.filter_ran;
    let snapshot = if refresh.is_empty() && saved_cache.is_none() {
        if let Some(lock) = reservation {
            lock.release_submodule()?;
        }
        snapshot
    } else {
        let lock = reservation.ok_or_else(|| Error::invalid("missing stash reservation"))?;
        let mut checked = lock.bind(snapshot)?.check(ctx, refresh)?;
        if let Some(payload) = saved_cache {
            checked.prime(ctx, &payload)?;
        }
        checked.publish(ctx)?;
        let updated = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        if fori_diff::trees_from_index(&tree_store, &updated.index)? != index_tree {
            return Err(Error::invalid("index changed while refreshing stash"));
        }
        updated
    };
    if !snapshot.unchanged(&ctx.repo.layout.index_file) {
        return Err(Error::invalid("index changed while stashing"));
    }
    let index = &snapshot.index;
    let verify_sparse_deletions = |ctx: &Context<'_>| -> Result<()> {
        if !sparse_deletions.is_empty() {
            if !snapshot.unchanged(&ctx.repo.layout.index_file) {
                return Err(Error::invalid("index changed during sparse stash"));
            }
            let work = fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)?;
            for (slot, &expected) in index.slots().zip(&scan.tracked) {
                let entry = index.entry(slot)?;
                if !entry.flags.skip_worktree && work.stat(fori_core::RepoPath::new(entry.path)?)? != expected {
                    return Err(Error::invalid("worktree changed during sparse stash"));
                }
            }
            for name in &sparse_deletions {
                let path = fori_core::RepoPath::new(name)?;
                if work.blocker(path)?.is_some() || work.stat(path)?.is_some() {
                    return Err(Error::invalid("sparse staged deletion was recreated during stash"));
                }
            }
        }
        Ok(())
    };
    verify_sparse_deletions(ctx)?;
    store::publish(ctx, store, previous, stash, &summary)?;
    *recovery = Some((stash, Recovery::new("stash@{0}", stash)));
    if !quiet {
        ctx.line(&[b"Saved working directory and index state ".as_slice(), &summary].concat())?;
    }
    // The reference transaction can run user code. A fresh reset or checkout
    // would otherwise adopt edits made after the saved trees were built.
    let _phase = fori_core::trace::region("stash", "cleanup");
    verify_saved(ctx, stash)?;
    if !snapshot.unchanged(&ctx.repo.layout.index_file) {
        return Err(Error::invalid("index changed after saving stash"));
    }
    if let Some(reverse) = reverse {
        reverse.apply(ctx, &objects)?;
        return if keep {
            Ok(ExitStatus::Success)
        } else {
            let mut args = vec!["-q".into(), "--refresh".into(), "--".into()];
            args.extend(paths);
            reset::run(ctx, &args)
        };
    }
    if positive && !matched || attributes && attr_tracked.is_empty() {
        // Git adds the selected paths to the index, then removes them
        // with the reverse patch. Invalidate the same cache-tree nodes.
        let mut updates = index::Updates::for_image(&snapshot);
        for (path, _) in extras.selected() {
            updates.push(path, index::Action::Remove);
        }
        updates.force_write = true;
        let lock = index::LockedIndex::after_preflight(ctx, snapshot)?;
        let checked = lock.check(ctx, updates)?;
        verify_saved(ctx, stash)?;
        extras.remove::<H>(ctx)?;
        checked.publish(ctx)?;
        return Ok(ExitStatus::Success);
    }
    // The fast reset consumes the original observations directly. For
    // paths outside the index, check even an expected absence before reset.
    let reuse = reuse_scan && !filter_ran;
    if !reuse || !deleted.is_empty() || !recreated.is_empty() {
        let work = fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)?;
        let mut saved = None;
        let mut check = |name: &[u8], expected: Option<fori_work::FileStat>| {
            let path = fori_core::RepoPath::new(name)?;
            // A staged child can be absent beneath a file saved in the
            // third parent. Its removal has its own identity check.
            if expected.is_none()
                && include.is_some()
                && let Some(parent) = work.blocker(path)?
            {
                let inputs = saved.get_or_insert_with(|| {
                    extras.selected().map(|(name, _)| name).collect::<std::collections::HashSet<_>>()
                });
                if inputs.contains(parent.as_bytes()) {
                    return Ok(());
                }
            }
            if work.stat(path)? != expected {
                return Err(Error::invalid(format!(
                    "path '{}' changed after saving stash",
                    String::from_utf8_lossy(name)
                )));
            }
            Ok(())
        };
        if !reuse {
            for (slot, actual) in index.slots().zip(&scan.tracked) {
                let entry = index.entry(slot)?;
                if !entry.flags.skip_worktree && (!scoped || selected_path(entry.path)?) {
                    check(entry.path, *actual)?;
                }
            }
        }
        for (name, actual) in &deleted {
            check(name, *actual)?;
        }
        for (name, actual, _) in &recreated {
            check(name, Some(*actual))?;
        }
    }
    if include.is_some() {
        // An untracked input can become tracked while refs/stash is saved.
        let guard = index::LockedIndex::reserve(ctx, &snapshot)?;
        verify_saved(ctx, stash)?;
        extras.remove::<H>(ctx)?;
        guard.release_submodule()?;
    }
    if reuse {
        return reset::after_stash(
            ctx,
            Some(crate::switch::Scanned { snapshot, tracked: scan.tracked }),
            &|ctx| verify_saved(ctx, stash),
            None,
        );
    }
    let removed: std::collections::HashSet<_> = extras.selected().map(|(name, _)| name).collect();
    let verify_inputs = |ctx: &Context<'_>| -> Result<()> {
        if !snapshot.unchanged(&ctx.repo.layout.index_file) {
            return Err(Error::invalid("index changed after saving stash"));
        }
        let work = fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)?;
        let check = |name: &[u8], mut expected: Option<fori_work::FileStat>| {
            // A saved file may have left, or a deleted file's name may have
            // been a directory that held only saved untracked files.
            let emptied = || {
                expected.is_some_and(|stat| stat.mode & 0o170000 == 0o040000)
                    && removed.iter().any(|other| other.strip_prefix(name).is_some_and(|rest| rest.starts_with(b"/")))
            };
            if removed.contains(name) || emptied() {
                expected = None;
            }
            let path = fori_core::RepoPath::new(name)?;
            if work.blocker(path)?.is_some() || work.stat(path)? != expected {
                return Err(Error::invalid(format!(
                    "path '{}' changed after saving stash",
                    String::from_utf8_lossy(name)
                )));
            }
            Ok(())
        };
        for (slot, &actual) in index.slots().zip(&scan.tracked) {
            let entry = index.entry(slot)?;
            if !entry.flags.skip_worktree && entry.mode != 0o160000 && (!scoped || selected_path(entry.path)?) {
                check(entry.path, actual)?;
            }
        }
        for (name, actual) in &deleted {
            check(name, *actual)?;
        }
        for (name, actual, _) in &recreated {
            check(name, Some(*actual))?;
        }
        Ok(())
    };
    paths = if attributes {
        // Do not let attributes changed after saving the stash widen cleanup.
        use std::os::unix::ffi::OsStringExt;
        attr_tracked.iter().map(|name| OsString::from_vec([b":(literal,top)".as_slice(), name].concat())).collect()
    } else {
        selected
    };
    let verify = |ctx: &Context<'_>| cleanup::ready(verify_saved(ctx, stash), Ok(()), verify_inputs(ctx));
    if sparse && !paths.is_empty() {
        return crate::restore::reverse_stash(ctx, paths, &verify);
    }
    let status = if paths.is_empty() {
        reset::after_stash::<H>(ctx, None, &|ctx| verify_saved(ctx, stash), Some(&verify_inputs))?
    } else {
        crate::restore::clear_stashed(ctx, &paths, &verify)?
    };
    if keep && !index.is_empty() && status == ExitStatus::Success {
        if paths.is_empty() {
            paths.push(":/".into());
        }
        // Git's stash dies when this checkout, its hook included, fails.
        verify_saved(ctx, stash)?;
        let status = crate::restore::keep_index(ctx, index_tree.hex().as_str().as_bytes(), paths)?;
        return Ok(if status == ExitStatus::Success { status } else { ExitStatus::Fatal });
    }
    Ok(status)
}
