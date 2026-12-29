//! Reset commits the new index before publishing ORIG_HEAD and HEAD, in
//! distinct reference transactions. A path-limited reset never moves refs.
use crate::{
    Context, ExitStatus,
    effects::{
        index::{self, Action, LockedIndex, Updates},
        refs,
    },
    restore::Leaves,
    revision,
    stage::{Snapshot, Store},
    switch,
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_index::StatData;
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName};
use fori_repo::Pathspec;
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
    kind: Kind,
    quiet: bool,
    refresh: bool,
    rev: &'a [u8],
    paths: &'a [OsString],
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => apply::<Sha1>(ctx, args),
        Format::Sha256 => apply::<Sha256>(ctx, args),
    }
}

fn parse<'a, H: HashKind>(ctx: &Context<'_>, mut args: &'a [OsString]) -> Result<Options<'a>> {
    let mut kind = None;
    let mut quiet = false;
    let mut refresh = true;
    while let Some((arg, rest)) = args.split_first() {
        let choice = match arg.as_bytes() {
            b"--soft" => Some(Kind::Soft),
            b"--mixed" => Some(Kind::Mixed),
            b"--hard" => Some(Kind::Hard),
            b"--keep" => Some(Kind::Keep),
            b"--merge" => Some(Kind::Merge),
            b"-q" | b"--quiet" => {
                quiet = true;
                None
            }
            b"--no-refresh" => {
                refresh = false;
                None
            }
            b"--refresh" => {
                refresh = true;
                None
            }
            b"--" => break,
            s if s.starts_with(b"-") => return Err(Error::unsupported("reset option")),
            _ => break,
        };
        if let Some(choice) = choice
            && kind.replace(choice).is_some()
        {
            return Err(Error::invalid("multiple reset modes"));
        }
        args = rest;
    }
    let mut rev = b"HEAD".as_slice();
    if let Some((arg, rest)) = args.split_first() {
        if arg == "--" {
            args = rest;
        } else if let Some((sep, paths)) = rest.split_first()
            && sep == "--"
        {
            rev = arg.as_bytes();
            args = paths;
        } else if arg == "HEAD" || revision::resolve::<H>(ctx, arg.as_bytes()).is_ok() {
            rev = arg.as_bytes();
            args = rest;
        }
    }
    if !args.is_empty() && kind.is_some_and(|k| k != Kind::Mixed) {
        return Err(Error::invalid("Cannot do this reset with paths."));
    }
    Ok(Options { kind: kind.unwrap_or(Kind::Mixed), quiet, refresh, rev, paths: args })
}

fn apply<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    checked::<H>(ctx, args, None)
}

pub(crate) fn replay<H: HashKind>(
    ctx: &mut Context<'_>,
    expected: Id<H>,
    target: Id<H>,
    operation: Option<&[u8]>,
) -> Result<ExitStatus> {
    checked(ctx, &["--merge".into(), target.to_string().into()], Some((expected, operation)))
}

fn checked<H: HashKind>(
    ctx: &mut Context<'_>,
    args: &[OsString],
    replay: Option<(Id<H>, Option<&[u8]>)>,
) -> Result<ExitStatus> {
    let opts = parse::<H>(ctx, args)?;
    let git = &ctx.repo.layout.git_dir;
    if ctx.repo.config.boolean("core.sparsecheckout", false)? || ctx.repo.config.boolean("submodule.recurse", false)? {
        return Err(Error::unsupported("sparse or recursive reset"));
    }
    let store = refs::store::<H>(ctx)?;
    let head = RefName::new(b"HEAD")?;
    let old = store.resolve(head)?.id;
    if replay.is_some_and(|(expected, _)| old != Some(expected)) {
        return Err(Error::invalid("HEAD changed during replay"));
    }
    let objects = ctx.objects::<H>()?;
    let mut next = if opts.rev == b"HEAD" { old } else { Some(revision::resolve::<H>(ctx, opts.rev)?.id) };
    let paths = !opts.paths.is_empty();
    if !paths && let Some(id) = next {
        next = Some(fori_history::peel(&objects, id, fori_history::Peel::To(ObjectKind::Commit), &mut Vec::new())?.0);
    }
    let tree = next.map(|id| revision::tree(&objects, id, &mut Vec::new())).transpose()?;
    let committer = if paths {
        Vec::new()
    } else {
        refs::log_policy(ctx)?;
        ctx.repo.config.committer()?
    };
    if matches!(opts.kind, Kind::Soft | Kind::Keep)
        && (git.join("MERGE_HEAD").exists()
            || Snapshot::<H>::read(&ctx.repo.layout.index_file)?.index.conflicts().len() > 0)
    {
        return Err(Error::invalid("Cannot reset in the middle of a merge."));
    }
    if !paths
        && replay.is_none()
        && ["MERGE_AUTOSTASH", "CHERRY_PICK_HEAD", "REVERT_HEAD", "sequencer"]
            .iter()
            .any(|file| git.join(file).exists())
    {
        return Err(Error::unsupported("reset during operation"));
    }
    match opts.kind {
        Kind::Soft => (),
        Kind::Mixed => mixed(ctx, &objects, tree, &opts)?,
        kind => {
            let tree = tree.ok_or_else(|| Error::unsupported("unborn worktree reset"))?;
            let from = if kind == Kind::Keep {
                old.map(|id| revision::tree(&objects, id, &mut Vec::new())).transpose()?
            } else {
                None
            };
            let op = match kind {
                Kind::Keep => switch::Operation::Keep,
                Kind::Merge => switch::Operation::Merge,
                _ => switch::Operation::Discard,
            };
            if !switch::transition(ctx, &objects, from, tree, op, true)? {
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
        let orig = RefName::new(b"ORIG_HEAD")?;
        let action = std::env::var_os("GIT_REFLOG_ACTION");
        let reason = |label: &[u8], fallback: &[u8]| {
            action.as_ref().map_or_else(|| fallback.to_vec(), |s| [s.as_bytes(), b": ", label].concat())
        };
        if let Some(before) = old {
            let prior = store.resolve(orig)?.id;
            let msg = reason(b"updating ORIG_HEAD", b"reset: updating ORIG_HEAD");
            let edit = Edit {
                name: orig,
                change: Change::Set(before),
                expected: prior.map_or(Expected::Missing, Expected::Id),
                follow: Follow::Dereference,
                message: &msg,
            };
            if let Err(error) = refs::try_publish_as(ctx, &*store, &[edit], &committer)? {
                eprintln!("error: {error}");
            }
        }
        let msg = reason(b"updating HEAD", &[b"reset: moving to ".as_slice(), opts.rev].concat());
        let edit = Edit {
            name: head,
            change: Change::Set(id),
            expected: old.map_or(Expected::Missing, Expected::Id),
            follow: Follow::Dereference,
            message: &msg,
        };
        if let Err(error) = refs::try_publish_as(ctx, &*store, &[edit], &committer)? {
            eprintln!("error: {error}");
            status = ExitStatus::Failure;
        } else if opts.kind == Kind::Hard && !opts.quiet {
            let mut buf = Vec::new();
            objects.read(&id, &mut buf)?;
            let title = buf
                .windows(2)
                .position(|s| s == b"\n\n")
                .and_then(|pos| buf.get(pos.saturating_add(2)..))
                .and_then(|s| s.split(|b| *b == b'\n').next())
                .unwrap_or_default();
            let hex = id.hex();
            let short = revision::abbreviated(&objects, id, &hex, revision::minimum(&ctx.repo.config, &objects)?)?;
            ctx.line(&[b"HEAD is now at ".as_slice(), short, b" ", title].concat())?;
        }
    }
    if let Some((_, Some(name))) = replay {
        crate::effects::sequence::operation_head(ctx, &*store, name, None)?;
    }
    switch::clear_state(ctx, &*store, &committer)?;
    Ok(status)
}

fn mixed<H: HashKind>(
    ctx: &mut Context<'_>,
    objects: &ObjectStore<H>,
    tree: Option<Id<H>>,
    opts: &Options<'_>,
) -> Result<()> {
    let source = Leaves::read(&Store(objects), tree)?;
    let spec = Pathspec::parse(&ctx.repo.layout.prefix, opts.paths)?;
    if spec.needs_attributes() {
        return Err(Error::unsupported("reset attribute pathspec"));
    }
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let mut updates = Updates::for_image(&base);
    updates.force_write = true;
    updates.updated_skipworktree = true;
    let policy = index::policy(ctx)?;
    let mut cleaner = fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| {
        if objects.read(id, buf)? != ObjectKind::Blob {
            return Err(Error::corrupt("expected blob"));
        }
        Ok(())
    })?;
    let mut data = Vec::new();
    let mut report = Vec::new();
    let mut cursor = base.index.cursor();
    let mut entry = cursor.advance()?;
    let mut pos = 0;
    let mut leaf = source.get(pos)?;
    while let Some(path) = entry.map(|e| e.path).into_iter().chain(leaf.map(|e| e.0)).min() {
        let cached = entry.filter(|e| e.path == path);
        while entry.is_some_and(|e| e.path == path) {
            entry = cursor.advance()?;
        }
        if cached.is_some_and(|e| e.flags.skip_worktree || e.flags.assume_valid) {
            return Err(Error::unsupported("reset special index flags"));
        }
        let target = leaf.filter(|e| e.0 == path).map(|e| e.1);
        if target.is_some() {
            pos = pos.saturating_add(1);
            leaf = source.get(pos)?;
        }
        let selected = opts.paths.is_empty() || spec.matches(path, None)?;
        if !selected && cached.is_some_and(|e| e.stage != 0) {
            continue;
        }
        let item = if selected { target } else { cached.map(|e| fori_diff::Item { id: e.id, mode: e.mode }) };
        let Some(item) = item else {
            if cached.is_some() {
                updates.push(path, Action::Remove);
            }
            continue;
        };
        let same =
            cached.is_some_and(|e| e.stage == 0 && e.id == item.id && e.mode == item.mode && !e.flags.intent_to_add);
        let mut stat = StatData::default();
        if opts.refresh {
            let change = if let Some(file) = cleaner.stat(path)? {
                if file.mode & 0o170000 == 0o040000 {
                    Some(b'D')
                } else if index::mode(&file, Some(item.mode), policy)? != item.mode {
                    Some(b'M')
                } else {
                    data.clear();
                    let cleaned = cleaner.read(path, &file, &mut data)?;
                    if hash_object::<H>(ObjectKind::Blob, &data)? == item.id {
                        stat = cleaned.stat.stat;
                        None
                    } else {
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
        } else if stat != StatData::default() {
            updates.push(path, Action::Refresh(stat));
        }
    }
    drop(cleaner);
    let lock = LockedIndex::after_preflight(ctx, base)?;
    lock.check(ctx, updates)?.publish(ctx)?;
    if !report.is_empty() {
        ctx.line(b"Unstaged changes after reset:")?;
        for row in report {
            ctx.line(&row)?;
        }
    }
    Ok(())
}
