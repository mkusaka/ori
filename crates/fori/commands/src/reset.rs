//! Reset commits the new index before publishing ORIG_HEAD and HEAD, in
//! distinct reference transactions. A path-limited reset never moves refs.
use crate::{
    Context, ExitStatus,
    effects::{
        index::{self, Action, LockedIndex, Updates},
        refs,
    },
    revision::{self, ambiguity::Hint},
    stage::{Snapshot, Store},
    switch,
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_index::{Comparison, StatData};
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Soft,
    Mixed,
    Hard,
    Keep,
    Merge,
}
struct Options<'a> {
    recurse: bool,
    kind: Kind,
    quiet: bool,
    refresh: bool,
    intent: bool,
    rev: &'a [u8],
    paths: &'a [OsString],
}

// Git lockfile.c:unable_to_lock_message, for non-fatal lock errors.
pub(super) fn lock_message(path: &std::path::Path) -> String {
    format!(
        "Unable to create '{}': File exists.\n\nAnother git process seems to be running in this repository, or the lock file may be stale",
        path.display()
    )
}

fn report_ref(name: &str, error: &Error) {
    if let fori_core::Reason::Locked(path) = error.reason() {
        eprintln!("error: update_ref failed for ref '{name}': cannot lock ref '{name}': {}", lock_message(path));
    } else {
        eprintln!("error: {error}");
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    use crate::restore::patch::{self, Target};
    if let Some(end) = patch::requested(Target::Reset, args) {
        return patch::run(ctx, Target::Reset, args, end);
    }
    if args.first().is_none_or(|flag| flag != "--no-auto-advance") {
        crate::add::patch::check_standalone(args)?;
    }
    match ctx.repo.layout.format {
        Format::Sha1 => apply::<Sha1>(ctx, args),
        Format::Sha256 => apply::<Sha256>(ctx, args),
    }
}

pub(super) fn path_input(arg: &[u8]) -> Option<&[u8]> {
    let flag = arg.strip_prefix(b"--")?;
    flag.strip_prefix(b"no-").unwrap_or(flag).starts_with(b"pathspec").then_some(flag)
}

pub(super) fn has_path_file(args: &[OsString]) -> bool {
    args.iter().take_while(|arg| *arg != "--").any(|arg| path_input(arg.as_bytes()).is_some())
}

const FROM_FILE: &[u8] = b"pathspec-from-file";
const FILE_NUL: &[u8] = b"pathspec-file-nul";

pub(super) fn takes_path_filename(arg: &[u8]) -> bool {
    path_input(arg).is_some_and(|name| FROM_FILE.starts_with(name) && !FILE_NUL.starts_with(name))
}

#[derive(Default)]
pub(super) struct PathInput<'a> {
    pub(super) file: crate::add::PathFile<'a>,
    pub(super) specified: bool,
    restricted: bool,
}

impl<'a> PathInput<'a> {
    pub(super) fn option(
        &mut self,
        ctx: &Context<'_>,
        flag: &'a [u8],
        next: impl FnOnce() -> Option<&'a [u8]>,
    ) -> Result<Option<ExitStatus>> {
        self.specified = true;
        let Some((name, positive)) = crate::options::long_option(flag, &[FROM_FILE, FILE_NUL])? else {
            return Ok(Some(ExitStatus::Usage));
        };
        let mut parts = flag.splitn(2, |&b| b == b'=');
        let spelling = parts.next().unwrap_or_default();
        self.restricted |= spelling.strip_prefix(b"no-").unwrap_or(spelling) != name;
        let attached = parts.next();
        if name == FILE_NUL || !positive {
            if attached.is_some() {
                return crate::options::no_value(name, positive).map(Some);
            }
            if name == FILE_NUL {
                self.file.nul = positive;
            } else {
                // Negating an OPTION_FILENAME leaves a previous source in force.
                self.restricted = true;
            }
        } else {
            let Some(value) = attached.or_else(next) else {
                eprintln!("error: option `pathspec-from-file' requires a value");
                return Ok(Some(ExitStatus::Usage));
            };
            self.restricted |= value.is_empty() || value.starts_with(b":(optional)");
            self.file.source(ctx, value)?;
        }
        Ok(None)
    }

    pub(super) fn check_patch(self, ctx: &Context<'_>, paths: &[OsString], reset: bool, detach: bool) -> Result<()> {
        // Checkout diagnoses explicit paths and detach before patch. Reset checks patch first.
        let flag = if detach { "--detach" } else { "--patch" };
        self.file.read(ctx, paths, (reset || paths.is_empty()).then_some(flag))?;
        if self.restricted && paths.is_empty() {
            return Err(Error::unsupported("unbounded interactive selection without a pathspec source"));
        }
        Ok(())
    }
}

// Shared by reset and checkout, but not restore.
pub(super) fn auto_advance(flag: &[u8]) -> Option<bool> {
    match flag {
        b"--auto-advance" => Some(true),
        b"--no-auto-advance" => Some(false),
        _ => None,
    }
}

pub(super) fn patch_option(flag: &[u8]) -> Result<bool> {
    match flag {
        b"--hard" | b"--mixed" | b"--soft" | b"--merge" | b"--keep" => {
            Err(Error::invalid("options '--patch' and '--{hard,mixed,soft}' cannot be used together"))
        }
        // These control the ordinary reset that patch mode bypasses.
        b"q"
        | b"--quiet"
        | b"--no-quiet"
        | b"N"
        | b"--intent-to-add"
        | b"--no-intent-to-add"
        | b"--refresh"
        | b"--no-refresh"
        | b"--recurse-submodules"
        | b"--no-recurse-submodules" => Ok(true),
        _ => Ok(false),
    }
}

fn parse<'a, H: HashKind>(ctx: &Context<'_>, mut args: &'a [OsString]) -> Result<Options<'a>> {
    let mut kind = None;
    let mut quiet = false;
    let mut refresh = true;
    let mut intent = false;
    let mut advance = true;
    let mut recurse = ctx.repo.config.boolean("submodule.recurse", false)?;
    const LONG: &[&[u8]] = &[
        b"--soft",
        b"--mixed",
        b"--hard",
        b"--keep",
        b"--merge",
        b"--quiet",
        b"--refresh",
        b"--recurse-submodules",
        b"--patch",
        b"--intent-to-add",
        b"--auto-advance",
        b"--pathspec-from-file",
        b"--pathspec-file-nul",
    ];
    while let Some((arg, rest)) = args.split_first() {
        let (word, value) = crate::options::long_spelling(arg.as_bytes(), LONG)?;
        if let Some(raw) = value {
            if word == b"--recurse-submodules" {
                recurse = fori_repo::config_boolean(Some(raw)).map_err(|_| {
                    Error::invalid(format!("bad recurse-submodules argument: {}", String::from_utf8_lossy(raw)))
                })?;
                args = rest;
                continue;
            }
            return Err(Error::refused_option("reset", arg.as_bytes()));
        }
        let choice = match word {
            b"--soft" => Some(Kind::Soft),
            b"--mixed" => Some(Kind::Mixed),
            b"--hard" => Some(Kind::Hard),
            b"--keep" => Some(Kind::Keep),
            b"--merge" => Some(Kind::Merge),
            b"-q" | b"--quiet" | b"--no-quiet" => {
                quiet = word != b"--no-quiet";
                None
            }
            b"--recurse-submodules" | b"--no-recurse-submodules" => {
                recurse = word == b"--recurse-submodules";
                None
            }
            b"-N" | b"--intent-to-add" | b"--no-intent-to-add" => {
                intent = word != b"--no-intent-to-add";
                None
            }
            b"--auto-advance" | b"--no-auto-advance" => {
                advance = word == b"--auto-advance";
                None
            }
            b"-p" | b"--patch" | b"--no-patch" => None,
            b"--no-refresh" => {
                refresh = false;
                None
            }
            b"--refresh" => {
                refresh = true;
                None
            }
            b"--" => break,
            b"--end-of-options" => {
                args = rest;
                break;
            }
            s if s.starts_with(b"-") => return Err(Error::refused_option("reset", arg.as_bytes())),
            _ => break,
        };
        kind = choice.or(kind);
        args = rest;
    }
    if !advance {
        return Err(Error::invalid("the option '--no-auto-advance' requires '--patch'"));
    }
    let kind = kind.unwrap_or(Kind::Mixed);
    if intent && kind != Kind::Mixed {
        return Err(Error::invalid("the option '-N' requires '--mixed'"));
    }
    let (rev, paths) = operands::<H>(ctx, args)?;
    Ok(Options { recurse, kind, quiet, refresh, intent, rev, paths })
}

pub(super) fn operands<'a, H: HashKind>(
    ctx: &Context<'_>,
    mut args: &'a [OsString],
) -> Result<(&'a [u8], &'a [OsString])> {
    let mut rev = b"HEAD".as_slice();
    if let Some((arg, rest)) = args.split_first() {
        if arg == "--" {
            args = rest;
        } else if let Some((sep, paths)) = rest.split_first()
            && sep == "--"
        {
            rev = arg.as_bytes();
            args = paths;
        } else {
            let name = arg.as_bytes();
            let hint = if rest.is_empty() { Hint::Committish } else { Hint::Treeish };
            let revision = arg == "HEAD" || revision::resolve_as::<H>(ctx, name, hint, false).is_ok();
            // Without --, a missing literal must not silently unstage a deleted file.
            let mut escaped = false;
            let pattern = name.starts_with(b":(")
                || name.iter().any(|&byte| {
                    if std::mem::take(&mut escaped) {
                        return false;
                    }
                    escaped = byte == b'\\';
                    matches!(byte, b'*' | b'?' | b'[')
                });
            if ctx.repo.layout.worktree.is_some() && (revision || !pattern) {
                let (base, file) = if let Some(file) = name.strip_prefix(b":/") {
                    (ctx.root()?, file)
                } else {
                    (ctx.cwd.as_path(), name.strip_prefix(b":!").or_else(|| name.strip_prefix(b":^")).unwrap_or(name))
                };
                let path = base.join(std::ffi::OsStr::from_bytes(file));
                let exists = match path.symlink_metadata() {
                    Ok(_) => true,
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                        false
                    }
                    Err(e) => return Err(Error::io("inspect reset path", path, e)),
                };
                if exists == revision {
                    return Err(Error::invalid(format!("ambiguous argument '{}'", arg.to_string_lossy())));
                }
            }
            if revision {
                rev = name;
                args = rest;
            }
        }
    }
    Ok((rev, args))
}

fn apply<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    checked::<H>(ctx, args, None, None, switch::Operation::HardReset, None)
}

pub(super) struct WorktreeAdd<'a> {
    pub(super) check: &'a mut dyn FnMut(bool) -> Result<()>,
    pub(super) clone_from: Option<(&'a fori_repo::Repository, &'a crate::effects::claim::Claimed)>,
}

pub(super) fn worktree<H: HashKind>(
    ctx: &mut Context<'_>,
    args: &[OsString],
    worktree: WorktreeAdd<'_>,
) -> Result<ExitStatus> {
    checked::<H>(ctx, args, None, None, switch::Operation::HardReset, Some(worktree))
}

pub(super) fn after_stash<H: HashKind>(
    ctx: &mut Context<'_>,
    scanned: Option<switch::Scanned<H>>,
    verify: crate::stash::VerifyCleanup<'_>,
    verify_inputs: Option<crate::stash::VerifyCleanup<'_>>,
) -> Result<ExitStatus> {
    let stash = switch::StashReset { scanned, verify, verify_inputs };
    checked(ctx, &["--hard".into(), "-q".into()], None, Some(stash), switch::Operation::StashReset, None)
}

pub(crate) fn replay<H: HashKind>(
    ctx: &mut Context<'_>,
    expected: Id<H>,
    target: Id<H>,
    operation: Option<&[u8]>,
) -> Result<ExitStatus> {
    let mut args = vec!["--merge".into()];
    if !target.is_null() {
        args.push(target.to_string().into());
    }
    checked(ctx, &args, Some((expected, operation)), None, switch::Operation::Discard, None)
}

fn checked<H: HashKind>(
    ctx: &mut Context<'_>,
    args: &[OsString],
    replay: Option<(Id<H>, Option<&[u8]>)>,
    stash: Option<switch::StashReset<'_, H>>,
    hard_reset: switch::Operation,
    mut worktree: Option<WorktreeAdd<'_>>,
) -> Result<ExitStatus> {
    // Consume detached filenames before reordering, even if they look like flags.
    let mut input = PathInput::default();
    let mut filtered = Vec::new();
    let args = if has_path_file(args) {
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            if arg == "--" {
                filtered.push(arg.clone());
                filtered.extend(iter.cloned());
                break;
            } else if let Some(flag) = path_input(arg.as_bytes()) {
                if let Some(status) = input.option(ctx, flag, || iter.next().map(|a| a.as_bytes()))? {
                    return Ok(status);
                }
            } else {
                filtered.push(arg.clone());
            }
        }
        filtered.as_slice()
    } else {
        args
    };
    // parse-options permits flags after the revision. Keep the normal
    // borrowed path, and never reinterpret a dash-prefixed path after `--`.
    let mut reordered;
    let end = args.iter().position(|arg| arg == "--").unwrap_or(args.len());
    let (before, after) = args.split_at(end);
    let flag = |arg: &OsString| arg.as_bytes().starts_with(b"-");
    let args = if before.iter().skip_while(|arg| flag(arg)).any(flag) {
        reordered = Vec::with_capacity(args.len());
        reordered.extend(before.iter().filter(|arg| flag(arg)).cloned());
        reordered.extend(before.iter().filter(|arg| !flag(arg)).cloned());
        reordered.extend_from_slice(after);
        &reordered
    } else {
        args
    };
    let mut opts = parse::<H>(ctx, args)?;
    if opts.kind == Kind::Mixed && ctx.repo.layout.worktree.is_none() && ctx.repo.config.boolean("core.bare", true)? {
        return Err(Error::invalid("mixed reset is not allowed in a bare repository"));
    }
    let list = input.file.read(ctx, opts.paths, None)?;
    if let Some(paths) = &list {
        opts.paths = paths;
    }
    // Newly accepted spellings must not turn a path reset into a whole-tree reset.
    if input.restricted && opts.paths.is_empty() {
        return Err(Error::unsupported("unbounded reset without a pathspec source"));
    }
    if !opts.paths.is_empty() && opts.kind != Kind::Mixed {
        let mode = match opts.kind {
            Kind::Hard => "hard",
            Kind::Soft => "soft",
            Kind::Keep => "keep",
            Kind::Merge => "merge",
            Kind::Mixed => "mixed",
        };
        return Err(Error::invalid(format!("Cannot do {mode} reset with paths.")));
    }
    let git = &ctx.repo.layout.git_dir;
    let store = refs::store::<H>(ctx)?;
    let head = RefName::new(b"HEAD")?;
    let resolved = store.resolve(head)?;
    let old = resolved.id;
    // Implicit HEAD (or HEAD followed by the revision/path separator) can
    // mean the empty tree. A bare HEAD operand must actually resolve.
    let mut operands = args.iter().skip_while(|arg| flag(arg) && *arg != "--");
    if old.is_none()
        && operands.next().is_some_and(|arg| arg == "HEAD")
        && !operands.next().is_some_and(|arg| arg == "--")
    {
        if ctx.cwd.join("HEAD").symlink_metadata().is_ok() {
            return Err(Error::unsupported("unborn reset with HEAD filename"));
        }
        return Err(Error::invalid(
            "ambiguous argument 'HEAD': unknown revision or path not in the working tree.\nUse '--' to separate paths from revisions, like this:\n'git <command> [<revision>...] -- [<file>...]'",
        ));
    }
    if replay.is_some_and(|(expected, _)| old.unwrap_or_else(Id::null) != expected) {
        return Err(Error::invalid("HEAD changed during replay"));
    }
    let objects = ctx.objects::<H>()?;
    let (mut next, reference) = if opts.rev == b"HEAD" {
        (old, Some(resolved.name))
    } else {
        let hint = if opts.paths.is_empty() { Hint::Committish } else { Hint::Treeish };
        let rev = revision::resolve_as::<H>(ctx, opts.rev, hint, false).map_err(|error| {
            if !opts.paths.is_empty()
                && matches!(error.reason(), fori_core::Reason::Invalid(msg) if msg == "Needed a single revision")
            {
                Error::invalid(format!("Failed to resolve '{}' as a valid tree.", String::from_utf8_lossy(opts.rev)))
            } else {
                error
            }
        })?;
        (Some(rev.id), rev.name)
    };
    let paths = !opts.paths.is_empty();
    fori_core::trace::mode(match opts.kind {
        _ if paths => "path",
        Kind::Soft => "soft",
        Kind::Mixed => "mixed",
        Kind::Hard => "hard",
        Kind::Keep => "keep",
        Kind::Merge => "merge",
    });
    if !paths && let Some(id) = next {
        next = Some(fori_history::peel(&objects, id, fori_history::Peel::To(ObjectKind::Commit), &mut Vec::new())?.0);
    }
    let tree = next.map(|id| revision::tree(&objects, id, &mut Vec::new())).transpose()?;
    let committer = if paths {
        Vec::new()
    } else {
        refs::log_policy(ctx)?;
        ctx.repo.config.reflog_ident()?
    };
    if matches!(opts.kind, Kind::Soft | Kind::Keep)
        && (git.join("MERGE_HEAD").exists()
            || Snapshot::<H>::read(&ctx.repo.layout.index_file)?.index.conflicts().len() > 0)
    {
        let mode = if opts.kind == Kind::Soft { "soft" } else { "keep" };
        return Err(Error::invalid(format!("Cannot do a {mode} reset in the middle of a merge.")));
    }
    let mut cancel = Vec::new();
    let mut finished = false;
    let mut autostash = None;
    if !paths && replay.is_none() {
        if let Some(id) = store.resolve(RefName::new(b"MERGE_AUTOSTASH")?)?.id {
            autostash = Some(crate::pull::autostash::Saved::resume(ctx, id)?);
        }
        for name in [b"CHERRY_PICK_HEAD".as_slice(), b"REVERT_HEAD"] {
            if store.resolve(RefName::new(name)?)?.id.is_some() {
                cancel.push(name);
            }
        }
        if !cancel.is_empty() {
            finished = last_pick(git)?;
        }
    }
    match opts.kind {
        Kind::Soft => (),
        Kind::Mixed => mixed(ctx, &objects, tree, &opts)?,
        kind => {
            let tree = match tree {
                Some(id) => id,
                None if kind == Kind::Hard || replay.is_some() => hash_object::<H>(ObjectKind::Tree, b"")?,
                None => return Err(Error::unsupported("unborn merge or keep reset")),
            };
            let from = if kind == Kind::Keep {
                old.map(|id| revision::tree(&objects, id, &mut Vec::new())).transpose()?
            } else {
                None
            };
            let op = match kind {
                Kind::Keep => switch::Operation::Keep,
                Kind::Merge => switch::Operation::Merge,
                Kind::Hard => hard_reset,
                _ => switch::Operation::Discard,
            };
            let applied = match stash {
                Some(s) if opts.recurse && s.scanned.is_some() => {
                    return Err(Error::unsupported("recursive stash reset"));
                }
                _ if opts.recurse => switch::recursive_transition(ctx, &objects, from, tree, op)?,
                Some(s) => {
                    let branch = reference.as_deref().filter(|name| name.starts_with(b"refs/"));
                    switch::discard_stash(ctx, &objects, tree, s, next.map(|id| (id, branch)))?
                }
                None if let Some(commit) = next => switch::transition_with_clone(
                    ctx,
                    &objects,
                    from,
                    tree,
                    (op, switch::Ignored::Overwrite),
                    commit,
                    (
                        reference.as_deref().filter(|name| name.starts_with(b"refs/")),
                        worktree.as_ref().and_then(|add| add.clone_from),
                    ),
                )?,
                None => switch::transition(ctx, &objects, from, tree, (op, switch::Ignored::Overwrite), true)?,
            };
            if !applied {
                return Err(Error::invalid(format!(
                    "Could not reset index file to revision '{}'.",
                    String::from_utf8_lossy(opts.rev)
                )));
            }
        }
    }
    if paths {
        return Ok(ExitStatus::Success);
    }
    let mut status = ExitStatus::Success;
    if let Some(id) = next {
        let _phase = worktree.is_some().then(|| fori_core::trace::region("worktree", "checkout_refs"));
        let orig = RefName::new(b"ORIG_HEAD")?;
        let action = std::env::var_os("GIT_REFLOG_ACTION");
        let reason = |label: &[u8], fallback: &[u8]| {
            action.as_ref().map_or_else(|| fallback.to_vec(), |s| [s.as_bytes(), b": ", label].concat())
        };
        if let Some(before) = old {
            let (expected, follow) = if let Some(check) = &mut worktree {
                // The index hook can install a symbolic ORIG_HEAD pointing at another branch.
                (check.check)(true)?;
                (Expected::Missing, Follow::NoDeref)
            } else {
                (store.resolve(orig)?.id.map_or(Expected::Missing, Expected::Id), Follow::Dereference)
            };
            let msg = reason(b"updating ORIG_HEAD", b"reset: updating ORIG_HEAD");
            let edit = Edit { name: orig, change: Change::Set(before), expected, follow, message: &msg };
            if let Err(error) = refs::try_publish_as(ctx, &*store, &[edit], &committer)? {
                if worktree.is_some() || matches!(error.reason(), fori_core::Reason::Io { .. }) {
                    return Err(error);
                }
                report_ref("ORIG_HEAD", &error);
            }
        }
        let spelling = if opts.rev == b"@" { b"HEAD" } else { opts.rev };
        let msg = reason(b"updating HEAD", &[b"reset: moving to ".as_slice(), spelling].concat());
        let edit = Edit {
            name: head,
            change: Change::Set(id),
            expected: old.map_or(Expected::Missing, Expected::Id),
            follow: Follow::Dereference,
            message: &msg,
        };
        if let Err(error) = refs::try_publish_as(ctx, &*store, &[edit], &committer)? {
            report_ref("HEAD", &error);
            status = ExitStatus::Failure;
        }
    }
    let published = next.filter(|_| status == ExitStatus::Success);
    (|| {
        if let Some(id) = published.filter(|_| opts.kind == Kind::Hard && !opts.quiet) {
            let mut raw = Vec::new();
            objects.read(&id, &mut raw)?;
            let encoding = fori_history::Commit::<H>::parse(&raw)?.encoding();
            let mut converted = Vec::new();
            let output = crate::log::Encoding::configured(&ctx.repo.config)?;
            let raw = output.convert(encoding, &raw, &mut converted)?;
            let mut title = Vec::new();
            crate::pretty::commit_subject(fori_history::Commit::<H>::parse(raw)?.message(), &mut title);
            let hex = id.hex();
            let short = revision::abbreviated(&objects, id, &hex, revision::minimum(&ctx.repo.config, &objects)?)?;
            let mut line = [b"HEAD is now at ".as_slice(), short].concat();
            if !title.is_empty() {
                line.push(b' ');
                line.extend_from_slice(&title);
            }
            ctx.line(&line)?;
        }
        if let Some((_, Some(name))) = replay {
            crate::effects::sequence::operation_head(ctx, &*store, name, None)?;
        }
        for name in cancel {
            crate::effects::sequence::operation_head(ctx, &*store, name, None)?;
        }
        if finished {
            crate::effects::sequence::forget(ctx)?;
        }
        // Leave the marker recoverable until the stash reflog is published.
        if let Some(saved) = autostash {
            saved.save(ctx)?;
        }
        if let Some(check) = worktree {
            (check.check)(false)?;
            switch::clear_after_switch(ctx, &*store, &committer, false, || (check.check)(false))?;
        } else {
            switch::clear_state(ctx, &*store, &committer)?;
        }
        Ok(status)
    })()
    .inspect_err(|_| {
        // A retry could replace ORIG_HEAD. Report the committed edit, not a later peer's HEAD.
        if let (Some(id), Some(old)) = (published, old) {
            eprintln!(
                "warning: HEAD was updated to {} (previously {}); do not retry",
                id.hex().as_str(),
                old.hex().as_str()
            );
        }
    })
}

// Git sequencer.c:have_finished_the_last_pick retains the sequencer for
// --abort when another line remains. Never clean an unfamiliar journal.
fn last_pick(git: &std::path::Path) -> Result<bool> {
    let dir = git.join("sequencer");
    if !dir.try_exists().map_err(|e| Error::io("inspect", &dir, e))? {
        return Ok(false);
    }
    if !dir.symlink_metadata().map_err(|e| Error::io("inspect", &dir, e))?.is_dir() {
        return Err(Error::unsupported("non-directory sequencer"));
    }
    for entry in std::fs::read_dir(&dir).map_err(|e| Error::io("read", &dir, e))? {
        let entry = entry.map_err(|e| Error::io("read", &dir, e))?;
        if !matches!(entry.file_name().as_bytes(), b"head" | b"todo" | b"opts" | b"abort-safety")
            || !entry.file_type().map_err(|e| Error::io("inspect", entry.path(), e))?.is_file()
        {
            return Err(Error::unsupported("unrecognized sequencer state"));
        }
    }
    let todo = dir.join("todo");
    let meta = todo.symlink_metadata().map_err(|e| Error::io("inspect", &todo, e))?;
    if !meta.is_file() || meta.len() > 1024 * 1024 {
        return Err(Error::unsupported("large or nonregular sequencer todo"));
    }
    let data = std::fs::read(&todo).map_err(|e| Error::io("read", &todo, e))?;
    Ok(!data.strip_suffix(b"\n").unwrap_or(&data).contains(&b'\n'))
}

// Like pathspec_needs_expanded_index, distinguish selecting a collapsed
// directory as a unit from selecting any subset of its leaves, even on a no-op.
fn expand_for_paths<H: HashKind>(
    ctx: &Context<'_>,
    base: &Snapshot<H>,
    rules: &crate::sparse_checkout::Rules,
    paths: &[OsString],
    spec: &fori_repo::Pathspec,
) -> Result<bool> {
    let defaults = ctx.repo.config.pathspec_defaults.resolved()?;
    if defaults.literal == Some(true)
        || defaults.glob
        || defaults.noglob
        || defaults.icase
        || paths.iter().any(|arg| match arg.as_bytes() {
            [b':', b'/' | b'!' | b'^', ..] => true,
            // An empty introducer or a serialized prefix alone sets no magic bits.
            [b':', b'(', rest @ ..] => rest.split(|&b| b == b')').next().is_some_and(|words| {
                words.split(|&b| b == b',').any(|word| !word.is_empty() && !word.starts_with(b"prefix:"))
            }),
            _ => false,
        })
    {
        return Ok(true);
    }
    let mut cursor = base.index.cursor();
    let mut directories = Vec::new();
    for pattern in spec.patterns() {
        let Some(n) = pattern.iter().position(|b| b"*?[\\".contains(b)) else {
            if !rules.includes(pattern)
                && !cursor.get(pattern, 0)?.is_some_and(|e| e.flags.skip_worktree)
                && base.index.directory(pattern).is_empty()
            {
                return Ok(true);
            }
            continue;
        };
        let (prefix, rest) = pattern.split_at(n);
        if rest.iter().all(|&b| b == b'*') && rules.includes(pattern) {
            continue;
        }
        if !base.index.has_sparse_directories() {
            continue;
        }
        if directories.is_empty() {
            for slot in base.index.slots() {
                let entry = base.index.entry(slot)?;
                if entry.mode == fori_diff::DIRECTORY {
                    directories.push(entry.path);
                }
            }
        }
        // Directory names are sorted and disjoint. Only the previous row
        // can contain the fixed prefix, and all its children are contiguous.
        let at = directories.partition_point(|&dir| dir < prefix);
        let (before, after) = directories.split_at(at);
        if before.last().is_some_and(|dir| prefix.starts_with(dir)) {
            return Ok(true);
        }
        let wildcard = fori_repo::Pattern::new(pattern, false, false);
        if after.iter().take_while(|dir| dir.starts_with(prefix)).any(|dir| !wildcard.matches(dir)) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn mixed<H: HashKind>(
    ctx: &mut Context<'_>,
    objects: &ObjectStore<H>,
    tree: Option<Id<H>>,
    opts: &Options<'_>,
) -> Result<()> {
    let (sparse, patterns) = crate::sparse_checkout::Rules::snapshot(&ctx.repo)?.unzip();
    let physical = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if sparse.is_some() && physical.index.extension(b"sdir").is_some() && physical.index.conflicts().len() != 0 {
        return Err(Error::unsupported("unmerged sparse-index reset"));
    }
    let sparse_work =
        sparse.as_ref().map(|_| fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)).transpose()?;
    let prefix = &ctx.repo.layout.prefix;
    let paths = opts.paths;
    let spec = ctx.repo.config.pathspec(prefix, paths)?;
    let mut attrs = crate::check_attr::path_attributes(ctx, &physical.index, objects, &spec)?;
    let early = if let Some(rules) = &sparse
        && !paths.is_empty()
        && physical.index.extension(b"sdir").is_some()
    {
        crate::sparse_checkout::materialized_directory(ctx, &physical)?
            || expand_for_paths(ctx, &physical, rules, paths, &spec)?
    } else {
        false
    };
    let mut names = Vec::new();
    let mut changes = Vec::new();
    let trees = Store(objects).materialize(ctx)?;
    // A logical root cache hit cannot prove the index still matches its replacement.
    let tree = tree.map(|id| trees.resolve(id)).transpose()?;
    let mut expand_at = early.then_some(0);
    fori_diff::staged(&trees, tree, &physical.index, fori_diff::Intent::Show, |change| {
        let directory = change.after.or(change.before).is_some_and(|item| item.mode == 0o160000);
        let rules = attrs.as_mut().map(|attrs| attrs.resolve_entry(&spec, change.path, directory)).transpose()?;
        if !opts.paths.is_empty() && !spec.matches_entry(change.path, directory, rules.as_ref())? {
            return Ok(());
        }
        if expand_at.is_none() && sparse.as_ref().is_some_and(|rules| !rules.includes(change.path)) {
            expand_at = Some(changes.len());
        }
        let start = names.len();
        names.extend_from_slice(change.path);
        changes.push((start..names.len(), change.before));
        Ok(())
    })?;
    drop(attrs);
    if opts.intent && sparse.is_some() && changes.iter().any(|(_, target)| target.is_none()) {
        return Err(Error::unsupported("reset intent-to-add outside a full index"));
    }
    let rebuild = expand_at == Some(0)
        && physical.index.extension(b"sdir").is_some()
        && physical.index.cache_tree()?.is_none_or(|tree| tree.valid.is_none());
    let (base, collapsed) =
        if expand_at.is_some() { crate::sparse_checkout::expand_snapshot(ctx, physical)? } else { (physical, false) };
    let mut updates = Updates::for_image(&base);
    // Git applies the diff in order. Looking up the first affected
    // collapsed directory expands the index, writing the cache tree of
    // the prefix already applied, not just the final reset tree.
    let mut prefix_edits = Vec::new();
    if collapsed {
        for (range, target) in changes.iter().take(expand_at.unwrap_or_default()) {
            let path = names.get(range.clone()).ok_or_else(|| Error::corrupt("reset path offset"))?;
            prefix_edits.push(match target {
                Some(item) => fori_index::Edit::Put(fori_index::Entry {
                    path,
                    stage: 0,
                    mode: item.mode,
                    id: item.id,
                    flags: Default::default(),
                    stat: Default::default(),
                }),
                None => fori_index::Edit::Remove(path),
            });
        }
        let mut reader =
            fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| objects.read(id, buf).map(|_| ()))?;
        index::preflight_racy(&base, &mut reader)?;
    }
    let mut attrs = crate::check_attr::path_attributes(ctx, &base.index, objects, &spec)?;
    let mut changes = changes.into_iter().map(|(range, target)| {
        names.get(range).map(|path| (path, target)).ok_or_else(|| Error::corrupt("reset path offset"))
    });
    let scan = (opts.refresh && ctx.repo.layout.worktree.is_some())
        .then(|| fori_work::scan(&ctx.repo, &base.index, fori_work::Untracked::No))
        .transpose()?;
    let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
    updates.force_write = true;
    updates.updated_skipworktree = true;
    let policy = index::policy(ctx)?;
    let mut cleaner = None;
    let mut data = Vec::new();
    let mut report = Vec::new();
    let mut write_intent = false;
    let mut slots = base.index.slots();
    let mut current = slots.next();
    let mut entry = current.map(|slot| base.index.entry(slot)).transpose()?;
    let mut leaf = changes.next().transpose()?;
    while let Some(path) = entry.map(|e| e.path).into_iter().chain(leaf.map(|e| e.0)).min() {
        let cached = entry.filter(|e| e.path == path);
        let position = current.filter(|_| cached.is_some());
        while entry.is_some_and(|e| e.path == path) {
            current = slots.next();
            entry = current.map(|slot| base.index.entry(slot)).transpose()?;
        }
        if sparse.is_some() && cached.is_some_and(|e| e.mode == fori_diff::DIRECTORY) {
            continue;
        }
        if cached.is_some_and(|e| {
            (e.flags.skip_worktree && sparse.is_none())
                || e.flags.assume_valid
                || (sparse.is_some() && e.flags.intent_to_add)
        }) {
            return Err(Error::unsupported("reset special index flags"));
        }
        let target = if let Some((_, item)) = leaf.filter(|e| e.0 == path) {
            leaf = changes.next().transpose()?;
            item
        } else {
            cached.map(|e| fori_diff::Item { id: e.id, mode: e.mode })
        };
        let directory =
            target.is_some_and(|item| item.mode == 0o160000) || cached.is_some_and(|entry| entry.mode == 0o160000);
        let rules = attrs.as_mut().map(|attrs| attrs.resolve_entry(&spec, path, directory)).transpose()?;
        let selected = opts.paths.is_empty() || spec.matches_entry(path, directory, rules.as_ref())?;
        if !selected
            && let Some(e) = cached
            && (e.stage != 0 || e.flags.intent_to_add)
        {
            // A path reset refreshes the whole index without staging other paths.
            if !opts.quiet
                && let Some(scan) = &scan
            {
                let change = if e.stage != 0 {
                    b'U'
                } else if position
                    .and_then(|slot| scan.tracked.get(slot.index()))
                    .is_some_and(|file| file.is_some_and(|file| file.mode & 0o170000 != 0o040000))
                {
                    b'A'
                } else {
                    b'D'
                };
                report.push([&[change, b'\t'][..], path].concat());
            }
            continue;
        }
        let item = if selected { target } else { cached.map(|e| fori_diff::Item { id: e.id, mode: e.mode }) };
        let Some(item) = item else {
            if cached.is_some() {
                if opts.intent {
                    let flags = fori_index::Flags { intent_to_add: true, ..Default::default() };
                    updates.push(path, Action::Stage(0, empty, 0o100644, StatData::default(), flags));
                    write_intent = true;
                    if !opts.quiet
                        && let (Some(scan), Some(slot)) = (&scan, position)
                    {
                        let code = if scan
                            .tracked
                            .get(slot.index())
                            .is_some_and(|file| file.is_some_and(|f| f.mode & 0o170000 != 0o040000))
                        {
                            b'A'
                        } else {
                            b'D'
                        };
                        report.push([&[code, b'\t'][..], path].concat());
                    }
                } else {
                    updates.push(path, Action::Remove);
                }
            }
            continue;
        };
        let same =
            cached.is_some_and(|e| e.stage == 0 && e.id == item.id && e.mode == item.mode && !e.flags.intent_to_add);
        // An absent excluded file is not a working-tree deletion. Preserve
        // its skip bit and stage changed tree entries without reading blobs.
        let outside = sparse.as_ref().is_some_and(|rules| !rules.includes(path));
        if outside && cached.is_none_or(|entry| entry.flags.skip_worktree) {
            let present = match (&scan, position) {
                (Some(scan), Some(slot)) => scan.tracked.get(slot.index()).is_some_and(Option::is_some),
                _ => sparse_work
                    .as_ref()
                    .ok_or_else(|| Error::invalid("missing sparse worktree"))?
                    .stat(fori_core::RepoPath::new(path)?)?
                    .is_some(),
            };
            if !present {
                if !same {
                    let flags = fori_index::Flags { skip_worktree: true, ..Default::default() };
                    updates.push(path, Action::Stage(0, item.id, item.mode, StatData::default(), flags));
                }
                continue;
            }
        }
        let same = same && !cached.is_some_and(|entry| entry.flags.skip_worktree);
        let mut stat = StatData::default();
        if let Some(scan) = &scan {
            let observed = position
                .map(|slot| scan.tracked.get(slot.index()).copied().ok_or_else(|| Error::invalid("missing reset stat")))
                .transpose()?;
            // The stat data of a nested repository says nothing about its HEAD.
            if same
                && item.mode != 0o160000
                && let (Some(e), Some(Some(file))) = (cached, observed)
                && e.stat.compare(e.mode, &file.stat, file.mode, policy, e.id == empty, false) == Comparison::Clean
                && !e.stat.is_racy(e.mode, base.timestamp(), policy.nanoseconds)
            {
                continue;
            }
            let reader = match &mut cleaner {
                Some(reader) => reader,
                None => cleaner.insert(fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| {
                    if objects.read(id, buf)? != ObjectKind::Blob {
                        return Err(Error::corrupt("expected blob"));
                    }
                    Ok(())
                })?),
            };
            let actual = match observed {
                Some(file) => file,
                None => reader.stat(path)?,
            };
            let change = if let Some(file) = actual {
                if item.mode == 0o160000 && file.mode & 0o170000 == 0o040000 {
                    crate::ls_files::gitlink::<H>(&ctx.repo, &ctx.overrides, path)?
                        .filter(|head| *head != item.id)
                        .map(|_| b'M')
                } else if file.mode & 0o170000 == 0o040000 {
                    Some(b'D')
                } else if index::mode(&file, Some(item.mode), policy)? != item.mode
                    || matches!(cached, Some(e) if same && reader.changed_size(&e, &file, false)?)
                {
                    Some(b'M')
                } else {
                    data.clear();
                    let cleaned = reader.read(path, &file, &mut data)?;
                    if let Some(slot) = position {
                        // A replacement already has a fresh stat or an empty
                        // one. Never re-run its clean filter on the old row.
                        updates.compared(slot);
                    }
                    if hash_object::<H>(ObjectKind::Blob, &data)? == item.id {
                        stat = cleaned.stat.stat;
                        None
                    } else {
                        if same
                            && let Some(e) = cached
                            && e.stat.compare(e.mode, &file.stat, file.mode, policy, true, false) == Comparison::Clean
                        {
                            updates.push(path, Action::Racy);
                        }
                        Some(b'M')
                    }
                }
            } else {
                Some(b'D')
            };
            if let Some(code) = change
                && !opts.quiet
            {
                report.push([&[code, b'\t'][..], path].concat());
            }
        }
        if !same {
            updates.push(path, Action::Stage(0, item.id, item.mode, stat, Default::default()));
        } else if stat != StatData::default() && cached.is_some_and(|e| e.stat != stat) {
            updates.push(path, Action::Refresh(stat));
        }
    }
    drop(cleaner);
    drop(attrs);
    let verify = || crate::sparse_checkout::verify_patterns(ctx, patterns.as_deref(), "reset");
    if let Some(rules) = sparse.filter(|_| collapsed) {
        // Do not announce expansion on a preflight refusal or lock failure.
        // Validate the intermediate image before writing any tree objects.
        let advise = crate::sparse_checkout::advise_expansion(ctx)?;
        let partial =
            (!prefix_edits.is_empty()).then(|| base.index.splice(&prefix_edits, &Default::default())).transpose()?;
        let reservation = LockedIndex::reserve(ctx, &base)?;
        verify()?;
        if advise {
            crate::sparse_checkout::expansion_advice(ctx);
        }
        // Once we have emitted an intermediate tree, retrying the command
        // through fallback would no longer be a preflight refusal.
        let committed = |err: Error| {
            if matches!(err.reason(), fori_core::Reason::Unsupported(_)) {
                Error::invalid(err.to_string())
            } else {
                err
            }
        };
        if let Some(partial) = partial {
            crate::stage::build_trees(objects, &partial).map_err(committed)?;
        }
        let mut checked = reservation.bind(base)?.check(ctx, updates).map_err(committed)?;
        if rebuild {
            checked.store_expanded_tree(objects).map_err(committed)?;
        }
        checked.recollapse(ctx, &rules).map_err(committed)?;
        checked.publish(ctx).map_err(committed)?;
    } else {
        let lock = LockedIndex::after_preflight(ctx, base)?;
        let checked = lock.check(ctx, updates)?;
        verify()?;
        if write_intent {
            checked.publish_after(ctx, || {
                objects.write(ObjectKind::Blob, b"")?;
                verify()
            })?;
        } else {
            checked.publish(ctx)?;
        }
    }
    if !report.is_empty() {
        ctx.line(b"Unstaged changes after reset:")?;
        for row in report {
            ctx.line(&row)?;
        }
    }
    Ok(())
}
