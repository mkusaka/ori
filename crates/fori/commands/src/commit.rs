//! Git builtin/commit.c:442-508,1101-1133,1936-1968. A plain commit publishes the
//! refreshed index first. With -a, hooks may replace the held candidate. After HEAD
//! moves we must not roll it back, even if final index publication fails.
mod message;
mod summary;

use crate::{
    Context, ExitStatus, add,
    effects::hooks::{Hook, Outcome},
    output_error, revision,
    stage::{Snapshot, Store},
    status, working,
};
use fori_core::{ClosedLock, Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_diff::trees_from_index;
use fori_history::Commit;
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, LogPolicy, Phase, RefName, RefStore, Transaction, TransactionHook};
use message::Options;
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::Write,
    os::unix::ffi::OsStrExt,
    path::Path,
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some(opts) = Options::parse(args)? else { return Ok(ExitStatus::Usage) };
    ctx.root()?;
    working::policy(ctx)?;
    let config = &ctx.repo.config;
    if config.boolean("commit.gpgsign", false)?
        || config.raw("i18n.commitencoding").is_some()
        || config.raw("commit.cleanup").is_some()
        || config.boolean("rerere.enabled", false)?
        || config.raw("maintenance.commit-graph.auto").is_some()
        || (opts.amend
            && (config.raw("notes.rewriteref").is_some() || std::env::var_os("GIT_NOTES_REWRITE_REF").is_some()))
        || ctx.storage()?.shared_repository != 0
    {
        return Err(Error::unsupported("commit configuration"));
    }
    for state in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "MERGE_AUTOSTASH",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
    ] {
        let path = ctx.repo.layout.git_dir.join(state);
        if path.try_exists().map_err(|e| Error::io("stat", &path, e))? {
            return Err(Error::unsupported("in-progress operation"));
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => record::<Sha1>(ctx, &opts),
        Format::Sha256 => record::<Sha256>(ctx, &opts),
    }
}

struct Candidate<H: HashKind> {
    tree: Id<H>,
    lock: Option<ClosedLock>,
}

fn prepare<H: HashKind>(ctx: &mut Context<'_>, objects: &ObjectStore<H>, all: bool) -> Result<Candidate<H>> {
    let locked = working::LockedIndex::<H>::take(ctx)?;
    let base = locked.base();
    if !all {
        let mut previous = None;
        let mut line = Vec::new();
        for slot in base.index.slots() {
            let entry = base.index.entry(slot)?;
            if entry.stage == 0 || previous == Some(entry.path) {
                continue;
            }
            previous = Some(entry.path);
            line.clear();
            line.extend_from_slice(b"U\t");
            fori_diff::quote_path(&mut line, entry.path, ctx.repo.config.boolean("core.quotepath", true)?);
            ctx.line(&line)?;
        }
        if previous.is_some() {
            let _ = writeln!(std::io::stderr(), "error: Committing is not possible because you have unmerged files.");
            return Err(Error::invalid("Exiting because of an unresolved conflict."));
        }
    }
    let updates = if all {
        add::tracked(ctx, base)?
    } else {
        let scan = fori_work::scan(&ctx.repo, &base.index, fori_work::Untracked::No)?;
        let mut updates = status::refresh(ctx, base, objects, &scan, |_, _, _, _| {})?;
        updates.force_write = false;
        updates
    };
    let mut checked = locked.check(ctx, updates)?;
    let tree = checked.tree(ctx, objects)?;
    let held = if all {
        Some(checked.close(ctx)?)
    } else {
        checked.publish(ctx)?;
        None
    };
    Ok(Candidate { tree, lock: held })
}

fn record<H: HashKind>(ctx: &mut Context<'_>, opts: &Options) -> Result<ExitStatus> {
    let refs = revision::refs_with_sync::<H>(&ctx.repo.layout, ctx.storage()?.fsync_reference)?;
    let head = refs.resolve(RefName::new(b"HEAD")?)?;
    let objects = ctx.objects::<H>()?;
    let minimum = revision::minimum(&ctx.repo.config, &objects)?;
    log_policy(ctx)?;
    let mut old = Vec::new();
    let current = if let Some(id) = head.id {
        if objects.read(&id, &mut old)? != ObjectKind::Commit {
            return Err(Error::corrupt("HEAD is not a commit"));
        }
        Some(Commit::<H>::parse(&old)?)
    } else {
        None
    };
    let mut author = ctx.repo.config.author()?;
    let committer = ctx.repo.config.committer()?;
    let mut parents = Vec::new();
    let mut extra = Vec::new();
    if opts.amend {
        let commit = current.as_ref().ok_or_else(|| Error::invalid("You have nothing to amend."))?;
        parents.extend(commit.parents());
        author = commit.headers().find_map(|h| h.value(b"author")).ok_or_else(|| Error::corrupt("author"))?.to_vec();
        for header in commit.headers() {
            if ![b"tree".as_slice(), b"parent", b"author", b"committer", b"gpgsig", b"gpgsig-sha256"]
                .iter()
                .any(|key| header.value(key).is_some())
            {
                extra.extend_from_slice(header.bytes);
            }
        }
    } else {
        parents.extend(head.id);
    }
    let old_tree = if opts.amend {
        parents.first().map(|p| revision::tree(&objects, *p, &mut Vec::new())).transpose()?
    } else {
        current.as_ref().map(|c| c.tree)
    };
    let mut candidate = prepare(ctx, &objects, opts.all)?;
    ctx.author_env = Some(author_environment(&author)?);
    let layout = &ctx.repo.layout;
    let index = candidate.lock.as_ref().map_or(layout.index_file.as_path(), ClosedLock::path);
    let pre = if opts.verify { ctx.hook(Hook::PreCommit(index))? } else { Outcome::Absent };
    if pre == Outcome::Veto {
        return Ok(ExitStatus::Failure);
    }
    let path = layout.git_dir.join("COMMIT_EDITMSG");
    let message = opts.read(ctx)?;
    fs::write(&path, &message).map_err(|e| Error::io("write", &path, e))?;
    // Git decides emptiness from the original candidate, even when pre-commit replaced it.
    let empty = fori_core::hash_object::<H>(ObjectKind::Tree, b"")?;
    let compare = if pre == Outcome::Passed && !opts.amend && !opts.allow_empty {
        let now = refs.resolve(RefName::new(b"HEAD")?)?.id;
        if now == head.id {
            old_tree
        } else {
            now.map(|id| revision::tree(&objects, id, &mut Vec::new())).transpose()?
        }
    } else {
        old_tree
    };
    if !opts.allow_empty && parents.len() < 2 && candidate.tree == compare.unwrap_or(empty) {
        ctx.out.write_all(b"nothing to commit, working tree clean\n").map_err(output_error)?;
        return Ok(ExitStatus::Failure);
    }
    if pre == Outcome::Passed {
        let after = Snapshot::<H>::read(index)?;
        candidate.tree = trees_from_index(&Store(&objects), &after.index)?;
    }
    let message_arg = path.strip_prefix(ctx.root()?).unwrap_or(&path).as_os_str();
    if ctx.hook(Hook::PrepareMessage(index, message_arg))? == Outcome::Veto
        || opts.verify && ctx.hook(Hook::CommitMessage(index, message_arg))? == Outcome::Veto
    {
        return Ok(ExitStatus::Failure);
    }
    let mut message = fs::read(&path).map_err(|e| Error::io("read", &path, e))?;
    message::clean(&mut message)?;
    if message.is_empty() {
        let _ = writeln!(std::io::stderr(), "Aborting commit due to empty commit message.");
        return Ok(ExitStatus::Failure);
    }
    let mut body = Vec::new();
    writeln!(body, "tree {}", candidate.tree).map_err(output_error)?;
    for parent in &parents {
        writeln!(body, "parent {parent}").map_err(output_error)?;
    }
    for (key, value) in [(b"author ".as_slice(), author), (b"committer ", committer.clone())] {
        body.extend_from_slice(key);
        body.extend_from_slice(&value);
        body.push(b'\n');
    }
    body.extend_from_slice(&extra);
    body.push(b'\n');
    body.extend_from_slice(&message);
    message::repair_utf8(&mut body);
    let id = objects.write(ObjectKind::Commit, &body)?;
    let mut stored = Vec::new();
    if objects.read(&id, &mut stored)? != ObjectKind::Commit || stored != body {
        return Err(Error::corrupt("stored commit"));
    }
    let title = message.split(|c| *c == b'\n').next().unwrap_or_default();
    let action = std::env::var_os("GIT_REFLOG_ACTION").unwrap_or_else(|| {
        if opts.amend {
            "commit (amend)"
        } else if head.id.is_none() {
            "commit (initial)"
        } else {
            "commit"
        }
        .into()
    });
    let log = [action.as_bytes(), b": ", title].concat();
    let edit = Edit {
        name: RefName::new(b"HEAD")?,
        expected: head.id.map_or(Expected::Missing, Expected::Id),
        change: Change::Set(id),
        follow: Follow::Dereference,
        message: &log,
    };
    update(ctx, &*refs, edit, &committer)?;
    cleanup(ctx, &*refs, &committer)?;
    if let Some(lock) = candidate.lock {
        lock.commit()?;
    }
    let _ = ctx.hook(Hook::PostCommit);
    if opts.amend
        && let Some(old) = head.id
    {
        let input = format!("{old} {id}\n");
        let _ = ctx.hook(Hook::Rewrite(input.as_bytes()));
    }
    if !opts.quiet {
        let hex = id.hex();
        let short = revision::abbreviated(&objects, id, &hex, minimum)?;
        summary::print(ctx.out, &objects, &head.name, short, title, old_tree, candidate.tree)?;
    }
    Ok(ExitStatus::Success)
}

fn author_environment(ident: &[u8]) -> Result<[OsString; 3]> {
    let invalid = || Error::corrupt("author identity");
    let mut fields = ident.splitn(2, |b| *b == b'<');
    let name = fields.next().ok_or_else(invalid)?.trim_ascii_end();
    let mut tail = fields.next().ok_or_else(invalid)?.splitn(2, |b| *b == b'>');
    let email = tail.next().ok_or_else(invalid)?;
    let stamp = tail.next().ok_or_else(invalid)?.trim_ascii_start();
    let mut date = OsString::from("@");
    date.push(OsStr::from_bytes(stamp));
    Ok([OsStr::from_bytes(name).to_owned(), OsStr::from_bytes(email).to_owned(), date])
}

struct RefHook<'a, 'b>(&'a Context<'b>, bool);

impl TransactionHook for RefHook<'_, '_> {
    fn run(&mut self, phase: Phase, input: &[u8]) -> Result<()> {
        if self.0.hook(Hook::Reference(phase, input))? == Outcome::Veto {
            if matches!(phase, Phase::Preparing | Phase::Prepared) {
                self.1 = true;
            }
            return Err(Error::invalid("ref updates aborted by hook"));
        }
        Ok(())
    }
}

fn update<H: HashKind>(ctx: &Context<'_>, refs: &dyn RefStore<H>, edit: Edit<'_, H>, committer: &[u8]) -> Result<()> {
    let logs = log_policy(ctx)?;
    let mut hook = RefHook(ctx, false);
    refs.prepare(Transaction { edits: &[edit], committer, logs, hook: Some(&mut hook) })?.commit()
}

fn log_policy(ctx: &Context<'_>) -> Result<LogPolicy> {
    Ok(match ctx.repo.config.get("core.logallrefupdates") {
        Some(v) if v.eq_ignore_ascii_case(b"always") => LogPolicy::Always,
        _ if ctx.repo.config.boolean("core.logallrefupdates", true)? => LogPolicy::Normal,
        _ => LogPolicy::Existing,
    })
}

fn cleanup<H: HashKind>(ctx: &Context<'_>, refs: &dyn RefStore<H>, committer: &[u8]) -> Result<()> {
    let edit = Edit {
        name: RefName::new(b"AUTO_MERGE")?,
        expected: Expected::Any,
        change: Change::Delete,
        follow: Follow::NoDeref,
        message: b"",
    };
    // sequencer.c: removal is best effort, except for a hook abort.
    let mut hook = RefHook(ctx, false);
    let result = refs
        .prepare(Transaction { edits: &[edit], committer, logs: log_policy(ctx)?, hook: Some(&mut hook) })
        .and_then(|txn| txn.commit());
    if hook.1 {
        result?;
    }
    for state in ["MERGE_HEAD", "MERGE_LABELS", "MERGE_MSG", "MERGE_MODE", "SQUASH_MSG"] {
        let _ = fs::remove_file(ctx.repo.layout.git_dir.join(Path::new(state)));
    }
    Ok(())
}
