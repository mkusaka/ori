//! Stash objects are ordinary commits. The second parent saves the candidate
//! index; the first is the original HEAD. Publish refs/stash before cleanup.
use crate::{
    Context, ExitStatus,
    diff_tree::LogDiff,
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
pub(super) use autosave::switch_with_local;

pub(crate) fn autostash_conflict() {
    eprintln!(
        "Your local changes are stashed, however applying them\nresulted in conflicts.  You can either resolve the conflicts\nand then discard the stash with \"git stash drop\", or, if you\ndo not want to resolve them now, run \"git reset --hard\" and\napply the local changes later by running \"git stash pop\"."
    );
}
mod exchange;
mod staged;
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

fn push_usage(save: bool) -> String {
    let (verb, operands, files) = if save {
        ("save", "[<message>]", "")
    } else {
        (
            "[push]",
            "[(-m | --message) <message>]\n                 [--pathspec-from-file=<file> [--pathspec-file-nul]]\n                 [--] [<pathspec>...]",
            "    --[no-]pathspec-from-file <file>\n                          read pathspec from file\n    --[no-]pathspec-file-nul\n                          with --pathspec-from-file, pathspec elements are separated with NUL character\n",
        )
    };
    format!(
        "usage: git stash {verb} [-p | --patch] [-S | --staged] [-k | --[no-]keep-index] [-q | --quiet]
                 [-u | --include-untracked] [-a | --all] {operands}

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
        ctx.line(push_usage(op == b"save").as_bytes())?;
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
    if matches!(op, b"apply" | b"pop" | b"drop" | b"show") {
        let revisions: Vec<_> = args.iter().filter(|arg| !arg.as_bytes().starts_with(b"-")).collect();
        if revisions.len() > 1 {
            eprint!("Too many revisions specified:");
            for arg in revisions {
                eprint!(" '{}'", arg.to_string_lossy());
            }
            eprintln!();
            return Ok(ExitStatus::Fatal);
        }
    }
    match op {
        b"export" => return exchange::export(ctx, &*store, args),
        b"import" => return exchange::import(ctx, &*store, args),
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
        b"list" if matches!(args, [flag] if flag == "-h") => {
            ctx.line(b"usage: git stash list [<log-options>]\n")?;
        }
        b"list" => {
            let Some(tip) = store.resolve(name)?.id else { return Ok(ExitStatus::Success) };
            let objects = ctx.display_objects::<H>()?;
            let mut out = Vec::new();
            let mut buf = Vec::new();
            let mut reader = objects.reader();
            // The ref must resolve even with --max-count=0. Older missing
            // objects are skipped without renumbering the reflog selectors.
            let mut read = |id: &Id<H>, buf: &mut Vec<u8>| match reader.read_display(id, buf) {
                Ok(kind) => Ok(kind == ObjectKind::Commit),
                Err(err) if matches!(err.reason(), fori_core::Reason::Missing(_)) => Ok(false),
                Err(err) => Err(err),
            };
            if !read(&tip, &mut buf)? {
                return Err(Error::invalid("bad object refs/stash"));
            }
            Commit::<H>::parse(&buf)?;
            let args = match args.split_last() {
                Some((last, rest)) if last == "--" => rest,
                _ => args,
            };
            if !args.iter().any(|s| matches!(s.as_bytes(), b"-p" | b"--patch" | b"--cc")) {
                // Like log -g, but always target the stash log even with a same-named branch.
                let mut options = vec![OsString::from("--format=%gd: %gs"), OsString::from("refs/stash")];
                if !ctx.repo.config.boolean("log.abbrevcommit", false)? {
                    options.push("--no-abbrev-commit".into());
                }
                for arg in args {
                    match arg.as_bytes() {
                        b"--" => return Err(Error::unsupported("stash list paths")),
                        b"--first-parent" => (),
                        b"--reverse" => {
                            return Err(Error::invalid(
                                "options '--reverse' and '--walk-reflogs' cannot be used together",
                            ));
                        }
                        _ => options.push(arg.clone()),
                    }
                }
                return crate::log::show_reflog(ctx, &*store, &options, false);
            }
            // Stash patches compare against the first parent, not the previous log entry.
            let (mut limit, mut selector_only, mut combined) = (usize::MAX, false, false);
            let mut end = b'\n';
            for arg in args {
                match arg.as_bytes() {
                    b"--format=%gd" | b"--format=tformat:%gd" | b"--pretty=tformat:%gd" => selector_only = true,
                    b"-z" => end = 0,
                    b"-p" | b"--patch" => (),
                    b"--cc" => combined = true,
                    word => {
                        let digits = word
                            .strip_prefix(b"--max-count=")
                            .or_else(|| word.strip_prefix(b"-"))
                            .filter(|n| !n.is_empty() && n.iter().all(u8::is_ascii_digit))
                            .ok_or_else(|| Error::unsupported("stash list options"))?;
                        limit = revision::number(digits)?;
                    }
                }
            }
            let label = list_name(&*store)?;
            let min = revision::minimum(&ctx.repo.config, &objects)?;
            let diff = LogDiff::parse(ctx, &[OsString::from("-p")])?;
            let mut shown = 0;
            let mut patch = Vec::new();
            for (n, entry) in store.reflog(name)?.entries().rev().enumerate() {
                if shown == limit {
                    break;
                }
                if (n != 0 || entry.new != tip) && !read(&entry.new, &mut buf)? {
                    continue;
                }
                let commit = Commit::<H>::parse(&buf)?;
                out.extend_from_slice(label);
                write!(out, "@{{{n}}}").map_err(crate::output_error)?;
                if !selector_only {
                    out.extend_from_slice(b": ");
                    out.extend_from_slice(entry.message);
                }
                out.push(end);
                patch.clear();
                if combined {
                    // Combined output terminates the header even for an empty diff.
                    out.push(end);
                    diff.merge(&objects, min, &commit, &mut patch)?;
                } else {
                    diff.render(&objects, min, commit.parents().next(), commit.tree, &mut patch)?;
                    if !patch.is_empty() {
                        out.push(b'\n');
                    }
                }
                out.extend_from_slice(&patch);
                shown += 1;
            }
            ctx.out.write_all(&out).map_err(crate::output_error)?;
        }
        b"clear" if args.is_empty() => {
            if let Some(id) = store.resolve(name)?.id {
                clear(ctx, &*store, id)?;
            }
        }
        b"store" => {
            let (id, msg) = match args {
                [id] => (id, b"Created via \"git stash store\".".as_slice()),
                [flag, id]
                    if let Some(msg) = flag
                        .as_bytes()
                        .strip_prefix(b"--message=")
                        .or_else(|| flag.as_bytes().strip_prefix(b"-m").filter(|s| !s.is_empty())) =>
                {
                    (id, msg)
                }
                [flag, msg, id] if flag == "-m" || flag == "--message" => (id, msg.as_bytes()),
                [flag, msg, quiet, id] | [quiet, flag, msg, id]
                    if (flag == "-m" || flag == "--message") && (quiet == "-q" || quiet == "--quiet") =>
                {
                    (id, msg.as_bytes())
                }
                _ => return Err(Error::unsupported("stash store arguments")),
            };
            let id = revision::resolve::<H>(ctx, id.as_bytes())?.id;
            let mut buf = Vec::new();
            let objects = ctx.objects::<H>()?;
            validate(&objects, id, &mut buf)?;
            save(ctx, &*store, id, msg)?;
        }
        b"show" => {
            enum Untracked {
                None,
                Include,
                Only,
            }
            let mut untracked = if ctx.repo.config.boolean("stash.showincludeuntracked", false)? {
                Untracked::Include
            } else {
                Untracked::None
            };
            let mut options = Vec::new();
            let mut selector = None;
            for arg in args {
                match arg.as_bytes() {
                    b"-u" | b"--include-untracked" => untracked = Untracked::Include,
                    b"--no-include-untracked" => untracked = Untracked::None,
                    b"--only-untracked" => untracked = Untracked::Only,
                    value if !value.starts_with(b"-") => selector = Some(value),
                    _ => options.push(arg.clone()),
                }
            }
            let Some((id, _)) = select(ctx, &*store, selector)? else {
                return Ok(ExitStatus::Fatal);
            };
            let objects = ctx.objects::<H>()?;
            let mut buf = Vec::new();
            let commit = validate(&objects, id, &mut buf)?;
            if options.is_empty() {
                if ctx.repo.config.boolean("stash.showstat", true)? {
                    options.push(OsString::from("--stat"));
                }
                if ctx.repo.config.boolean("stash.showpatch", false)? {
                    options.push(OsString::from("-p"));
                }
                if options.is_empty() {
                    return Ok(ExitStatus::Success);
                }
            }
            let diff = LogDiff::parse(ctx, &options)?;
            let mut out = Vec::new();
            let minimum = revision::minimum(&ctx.repo.config, &objects)?;
            let mut parents = commit.parents();
            let base = parents.next().ok_or_else(|| Error::invalid("missing stash base"))?;
            match (untracked, parents.nth(1)) {
                (Untracked::Only, None) => (),
                (Untracked::Only, Some(extra)) => {
                    diff.render(&objects, minimum, None, revision::tree(&objects, extra, &mut Vec::new())?, &mut out)?
                }
                (Untracked::Include, Some(extra)) => diff.render_stash(
                    &objects,
                    minimum,
                    [base, commit.tree, revision::tree(&objects, extra, &mut Vec::new())?],
                    &mut out,
                )?,
                _ => diff.render(&objects, minimum, Some(base), commit.tree, &mut out)?,
            }
            ctx.out.write_all(&out).map_err(crate::output_error)?;
        }
        b"" | b"save" | b"create" | b"push" => return create_with(ctx, &*store, op, args, None),
        _ => return Err(unexpected(op)),
    }
    Ok(ExitStatus::Success)
}
// Keep the original entry across the merge and its hooks. A concurrent
// push changes reverse positions; the backend verifies the cut under lock.
type Selection<H> = (Id<H>, Option<(usize, fori_refs::LogCut<H>)>);

fn select<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    argument: Option<&[u8]>,
) -> Result<Option<Selection<H>>> {
    let selector = argument.unwrap_or(b"0");
    let short = selector.strip_prefix(b"refs/").unwrap_or(selector);
    let digits = match short {
        b"stash" => b"0".as_slice(),
        _ => short.strip_prefix(b"stash@{").and_then(|s| s.strip_suffix(b"}")).unwrap_or(selector),
    };
    if !digits.is_empty() && digits.iter().all(u8::is_ascii_digit) {
        let n = revision::number(digits)?;
        let name = RefName::new(STASH)?;
        if store.resolve(name)?.id.is_some() {
            let log = store.reflog(name)?;
            if let Some(entry) = log.entries().rev().nth(n) {
                return Ok(Some((entry.new, Some((n, log.stash_cut(n)?)))));
            }
            let label = if selector.starts_with(b"stash@{") { "stash" } else { "refs/stash" };
            return Err(Error::invalid(format!("log for '{label}' only has {} entries", log.entries().count())));
        }
    } else {
        match revision::resolve::<H>(ctx, selector) {
            Ok(object) => return Ok(Some((object.id, None))),
            Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => {}
            Err(e) => return Err(e),
        }
    }
    match argument {
        None => eprintln!("No stash entries found."),
        Some(value) if !value.is_empty() && value.iter().all(u8::is_ascii_digit) => {
            eprintln!("error: refs/stash@{{{}}} is not a valid reference", String::from_utf8_lossy(value));
        }
        Some(value) => eprintln!("error: {} is not a valid reference", String::from_utf8_lossy(value)),
    }
    Ok(None)
}

fn validate<'a, H: HashKind>(objects: &ObjectStore<H>, id: Id<H>, buf: &'a mut Vec<u8>) -> Result<Commit<'a, H>> {
    if objects.read(&id, buf)? != ObjectKind::Commit {
        return Err(Error::invalid("not a stash-like commit"));
    }
    let commit = Commit::<H>::parse(buf)?;
    if commit.parents().count() < 2 {
        return Err(Error::invalid(format!("'{}' is not a stash-like commit", id.hex().as_str())));
    }
    Ok(commit)
}
fn clear<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, id: Id<H>) -> Result<()> {
    let edit = fori_refs::Edit {
        name: RefName::new(STASH)?,
        change: Change::Delete,
        expected: Expected::Id(id),
        follow: Follow::Dereference,
        message: b"",
    };
    refs::publish(ctx, store, &[edit], false)
}
pub(crate) fn save<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, id: Id<H>, message: &[u8]) -> Result<()> {
    let edit = fori_refs::Edit {
        name: RefName::new(STASH)?,
        change: Change::Set(id),
        expected: Expected::Any,
        follow: Follow::Dereference,
        message,
    };
    refs::publish(ctx, store, &[edit], true).inspect_err(|_| Recovery::published(store, edit.name, id, "stash@{0}"))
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

pub(crate) fn create<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    push: bool,
    args: &[OsString],
    capture: Option<&mut Option<Id<H>>>,
) -> Result<ExitStatus> {
    create_with(ctx, store, if push { b"push" } else { b"create" }, args, capture)
}

fn create_with<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    op: &[u8],
    args: &[OsString],
    capture: Option<&mut Option<Id<H>>>,
) -> Result<ExitStatus> {
    let mut recovery = None;
    let result = create_inner(ctx, store, op, args, capture, &mut recovery);
    if let Some(saved) = recovery {
        if matches!(result, Ok(ExitStatus::Success)) {
            saved.done();
        } else {
            drop(saved);
            let _ = writeln!(
                std::io::stderr().lock(),
                "Worktree cleanup may be incomplete. Check 'git status' before retrying; another stash push may save unintended deletions."
            );
        }
    }
    result
}

fn create_inner<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    op: &[u8],
    args: &[OsString],
    capture: Option<&mut Option<Id<H>>>,
    recovery: &mut Option<Recovery>,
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
        let mut file = crate::add::PathFile::default();
        let mut args = args.iter();
        let mut cluster = b"".as_slice();
        loop {
            let (flag, inline) = if let Some((letter, tail)) = cluster.split_at_checked(1) {
                cluster = tail;
                let value = (matches!(letter, b"m" | b"U") && !tail.is_empty()).then(|| std::mem::take(&mut cluster));
                (letter, value)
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
                    b"--pathspec-from-file" if op != b"save" && args.as_slice().is_empty() => {
                        eprintln!("error: option `pathspec-from-file' requires a value");
                        return Ok(ExitStatus::Usage);
                    }
                    // The negated filename switch does not discard an earlier input.
                    b"--no-pathspec-from-file" if op != b"save" => continue,
                    bytes if op != b"save" && file.option(bytes, &mut args)? => continue,
                    long @ [b'-', b'-', ..] => {
                        let mut parts = long.splitn(2, |&c| c == b'=');
                        (parts.next().unwrap_or_default(), parts.next())
                    }
                    [b'-', short @ ..] if !short.is_empty() => {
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
            let label = || match flag.strip_prefix(b"--") {
                Some(name) => format!("option `{}'", String::from_utf8_lossy(name)),
                None => format!("switch `{}'", String::from_utf8_lossy(flag)),
            };
            match flag {
                b"m" | b"--message" | b"U" | b"--unified" | b"--inter-hunk-context" => {
                    let Some(value) = inline.or_else(|| args.next().map(|s| s.as_bytes())) else {
                        eprintln!("error: {} requires a value", label());
                        return Ok(ExitStatus::Usage);
                    };
                    if matches!(flag, b"m" | b"--message") {
                        message = value.to_vec();
                    } else if let Some(n) = fori_repo::config_integer(value).ok().and_then(|v| i32::try_from(v).ok()) {
                        if flag == b"--inter-hunk-context" {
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
                b"--no-message" => message.clear(),
                b"p" | b"--patch" | b"--no-patch" => patch = flag != b"--no-patch",
                b"--auto-advance" | b"--no-auto-advance" => manual = flag == b"--no-auto-advance",
                b"k" | b"--keep-index" | b"--no-keep-index" => {
                    keep = flag != b"--no-keep-index";
                    unstage = !keep;
                }
                b"S" | b"--staged" | b"--no-staged" => staged = flag != b"--no-staged",
                b"u" | b"--include-untracked" => include = Some(fori_work::Untracked::All),
                b"a" | b"--all" => include = Some(fori_work::Untracked::Unfiltered),
                b"--no-all" | b"--no-include-untracked" => include = None,
                b"q" | b"--quiet" | b"--no-quiet" => quiet = flag != b"--no-quiet",
                _ => {
                    eprintln!("error: unknown {}", label());
                    if op.is_empty() {
                        return crate::help::usage_error(b"stash");
                    }
                    eprintln!("{}", push_usage(op == b"save"));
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
    if patch && (manual || quiet || capture.is_some()) {
        return Err(Error::unsupported("combined interactive stash options"));
    }
    staged &= !patch;
    let prefix = &ctx.repo.layout.prefix;
    let spec = ctx.repo.config.pathspec(prefix, &paths)?;
    if spec.needs_attributes() {
        return Err(Error::unsupported("stash pathspec combination"));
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
    if !paths.is_empty()
        && (hooks.find("post-checkout").is_some() || hooks.configured("post-checkout")?.next().is_some())
    {
        return Err(Error::unsupported("stash path checkout hook"));
    }
    if hooks.find("post-index-change").is_some() || hooks.configured("post-index-change")?.next().is_some() {
        return Err(Error::unsupported("stash temporary-index hooks"));
    }
    let sparse = ctx.repo.config.boolean("core.sparsecheckout", false)?;
    if sparse && (capture.is_some() || push && (keep || patch || !paths.is_empty() && include.is_some()))
        || ctx.repo.config.boolean("submodule.recurse", false)?
    {
        return Err(Error::unsupported("sparse or recursive stash"));
    }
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
    if sparse && push {
        snapshot.sparse_rules(ctx, true)?;
        crate::merge::preflight::sparse_merge(ctx, index)?;
        let rules = crate::sparse_checkout::Rules::open(ctx)?.ok_or_else(|| Error::invalid("missing sparse rules"))?;
        crate::merge::preflight::sparse_paths(index, &rules, &mut fori_work::Cleaner::new(&ctx.repo, index)?)?;
    }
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
            unified,
            base.tree,
            |ctx, work_tree, index_tree| {
                let saved = save_index(index_tree)?;
                let Some(work_tree) = work_tree else { return Ok(None) };
                let stash = commit(&objects, work_tree, &[id, saved], &ident, &summary)?;
                save(ctx, store, stash, &summary)?;
                *recovery = Some(Recovery::new("stash@{0}", stash));
                ctx.line(&[b"Saved working directory and index state ".as_slice(), &summary].concat())?;
                Ok(unstage.then(|| {
                    let mut args = vec!["-q".into(), "--refresh".into(), "--".into()];
                    args.extend(paths);
                    args
                }))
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
    let mut selected = Vec::new();
    let mut positive = false;
    let mut matched = false;
    if scoped {
        let mut hits = vec![None; paths.len()];
        let mut cursor = index.cursor();
        while !hits.iter().all(Option::is_some)
            && let Some(e) = cursor.advance()?
        {
            spec.match_index(e.path, false, None, &mut hits)?;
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
        for ((arg, hit), excluded) in paths.iter().zip(hits).zip(spec.exclusions()) {
            positive |= !excluded;
            matched |= !excluded && hit.is_some();
            if excluded || hit.is_some() {
                selected.push(arg.clone());
            }
        }
    }
    if sparse && push && !exact {
        // The reverse plan operates on the entire staged delta. Do not
        // remove unrelated edits or expand a hidden path after publication.
        if !staged || !scoped || spec.literal_prefixes().is_none() {
            return Err(Error::unsupported("sparse stash with staged changes"));
        }
        fori_diff::staged(&trees, Some(base.tree), index, fori_diff::Intent::Show, |change| {
            if !spec.matches(change.path, None)? || !snapshot.materialized(change.path)? || change.before.is_none() {
                return Err(Error::unsupported("unselected or structural sparse staged change"));
            }
            Ok(())
        })?;
    }
    let policy = index::policy(ctx)?;
    let (scan, empty_dirs) = if let Some(mode) = include.filter(|_| push && !scoped) {
        fori_work::scan_with_empty(&ctx.repo, index, mode)?
    } else {
        (fori_work::scan(&ctx.repo, index, include.unwrap_or(fori_work::Untracked::No))?, Default::default())
    };
    let extras = untracked::Extras::scan(ctx, index, scan.untracked, scoped.then_some(&spec), empty_dirs)?;
    let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
    let mut candidates = Vec::new();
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
        // Non-recursive stash records the indexed gitlink, not the child HEAD or dirty files.
        if (capture.is_some() || !scoped && !staged && !keep && include.is_none())
            && e.mode == 0o160000
            && exact
            && e.flags == Default::default()
            && actual.map_or(capture.is_some(), |file| file.mode & 0o170000 == 0o040000)
        {
            continue;
        }
        // Absent skipped entries stay in both saved trees, including collapsed subtrees.
        if sparse && e.flags.skip_worktree && actual.is_none() && !e.flags.intent_to_add && !e.flags.assume_valid {
            if push && scoped && spec.matches(e.path, None)? {
                return Err(Error::unsupported("stash selection includes skipped entries"));
            }
            continue;
        }
        let in_scope = !scoped || spec.matches(e.path, None)?;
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
            cleaner.preflight(e.path)?;
            index::mode(&file, Some(e.mode), policy)?;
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
    let missing = candidates.iter().any(|(_, actual, selected)| *selected && actual.is_none());
    if !exact && !staged {
        fori_diff::staged(&trees, Some(base.tree), index, fori_diff::Intent::Show, |change| {
            if change.before.is_none() && missing {
                additions.insert(change.path.to_vec());
            }
            // Conversely a staged deletion is always reported against
            // HEAD. update-index --add --remove reads the path again even
            // if the new file is also saved in the untracked parent.
            if change.after.is_none() && (!scoped || spec.matches(change.path, None)?) {
                let actual = cleaner.stat(change.path)?;
                if let Some(file) = actual
                    && matches!(file.mode & 0o170000, 0o100000 | 0o120000)
                {
                    cleaner.preflight(change.path)?;
                    let mode = index::mode(&file, None, policy)?;
                    recreated.push((change.path.to_vec(), file, mode));
                } else if push {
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
        edits.sort_unstable_by_key(|edit| match edit {
            Edit::Remove(path) | Edit::Stat(path, _) => *path,
            Edit::Put(entry) => entry.path,
        });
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
    let staged_match = if paths.is_empty() {
        index_tree != base.tree
    } else {
        let mut changed = false;
        for path in fori_diff::merge::staged_paths(&trees, base.tree, index)? {
            if spec.matches(&path, None)? {
                changed = true;
                break;
            }
        }
        changed
    };
    if edits.is_empty() && !unstaged_match && !staged_match && extras.is_empty() {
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
        *out = Some(stash);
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
    save(ctx, store, stash, &summary)?;
    *recovery = Some(Recovery::new("stash@{0}", stash));
    if !quiet {
        ctx.line(&[b"Saved working directory and index state ".as_slice(), &summary].concat())?;
    }
    // The reference transaction can run user code. A fresh reset or checkout
    // would otherwise adopt edits made after the saved trees were built.
    let live = revision::refs::<H>(&ctx.repo.layout)?;
    if live.resolve(RefName::new(b"HEAD")?)? != head || live.resolve(RefName::new(STASH)?)?.id != Some(stash) {
        return Err(Error::invalid("reference changed after saving stash"));
    }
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
    if positive && !matched {
        // Git adds the selected paths to the index, then removes them
        // with the reverse patch. Invalidate the same cache-tree nodes.
        let mut updates = index::Updates::for_image(&snapshot);
        for (path, _) in extras.selected() {
            updates.push(path, index::Action::Remove);
        }
        updates.force_write = true;
        let lock = index::LockedIndex::after_preflight(ctx, snapshot)?;
        let checked = lock.check(ctx, updates)?;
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
                if !entry.flags.skip_worktree && (!scoped || spec.matches(entry.path, None)?) {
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
        extras.remove::<H>(ctx)?;
        guard.release_submodule()?;
    }
    if reuse {
        return reset::after_stash(ctx, crate::switch::Scanned { snapshot, tracked: scan.tracked });
    }
    paths = selected;
    if sparse && !paths.is_empty() {
        return crate::restore::reverse_stash(ctx, paths);
    }
    let status = if paths.is_empty() {
        reset::run(ctx, &["--hard".into(), "-q".into()])?
    } else {
        crate::restore::checkout_paths(ctx, &["--no-overlay".into(), "HEAD".into()], &paths)?
    };
    if keep && !index.is_empty() && status == ExitStatus::Success {
        let before = ["--no-overlay".into(), index_tree.hex().as_str().into()];
        if paths.is_empty() {
            paths.push(":/".into());
        }
        return crate::restore::checkout_paths(ctx, &before, &paths);
    }
    Ok(status)
}
