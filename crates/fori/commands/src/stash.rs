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
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

mod apply;
mod autosave;
pub(super) use autosave::switch_with_local;
mod staged;
mod untracked;

const STASH: &[u8] = b"refs/stash";
pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => command::<Sha1>(ctx, args),
        Format::Sha256 => command::<Sha256>(ctx, args),
    }
}

fn command<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let (op, args) = match args.split_first() {
        Some((verb, rest)) if !verb.as_bytes().starts_with(b"-") => (verb.as_bytes(), rest),
        _ => (b"push".as_slice(), args),
    };
    let store = refs::store::<H>(ctx)?;
    let name = RefName::new(STASH)?;
    match op {
        b"apply" | b"pop" | b"drop" | b"branch" => return apply::run(ctx, &*store, op, args),
        b"list" if args.is_empty() => {
            if store.resolve(name)?.id.is_none() {
                return Ok(ExitStatus::Success);
            }
            for (n, entry) in store.reflog(name)?.entries().rev().enumerate() {
                ctx.line(&[format!("stash@{{{n}}}: ").as_bytes(), entry.message].concat())?;
            }
        }
        b"clear" if args.is_empty() => {
            if let Some(id) = store.resolve(name)?.id {
                clear(ctx, &*store, id)?;
            }
        }
        b"store" => {
            let (id, msg) = match args {
                [id] => (id, b"Created via \"git stash store\".".as_slice()),
                [flag, msg, id] if flag == "-m" || flag == "--message" => (id, msg.as_bytes()),
                _ => return Err(Error::unsupported("stash store arguments")),
            };
            let id = revision::resolve::<H>(ctx, id.as_bytes())?.id;
            let mut buf = Vec::new();
            let objects = ctx.objects::<H>()?;
            validate(&objects, id, &mut buf)?;
            save(ctx, &*store, id, msg)?;
        }
        b"show" => {
            let mut options = args;
            let mut n = 0;
            if let Some((last, rest)) = args.split_last()
                && !last.as_bytes().starts_with(b"-")
            {
                let text = last.as_bytes();
                let digits = text.strip_prefix(b"stash@{").and_then(|s| s.strip_suffix(b"}")).unwrap_or(text);
                n = revision::number(digits)?;
                options = rest;
            }
            let id = store
                .reflog(name)?
                .entries()
                .rev()
                .nth(n)
                .map(|e| e.new)
                .ok_or_else(|| Error::invalid("No stash entries found."))?;
            let objects = ctx.objects::<H>()?;
            let mut buf = Vec::new();
            let commit = validate(&objects, id, &mut buf)?;
            let default = [OsString::from("--stat")];
            let diff = LogDiff::parse(ctx, if options.is_empty() { &default } else { options })?;
            let mut out = Vec::new();
            diff.render(
                &objects,
                revision::minimum(&ctx.repo.config, &objects)?,
                commit.parents().next(),
                commit.tree,
                &mut out,
            )?;
            ctx.out.write_all(&out).map_err(crate::output_error)?;
        }
        b"create" | b"push" => return create(ctx, &*store, op == b"push", args, None),
        _ => return Err(Error::unsupported("stash subcommand or options")),
    }
    Ok(ExitStatus::Success)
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
fn save<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, id: Id<H>, message: &[u8]) -> Result<()> {
    let edit = fori_refs::Edit {
        name: RefName::new(STASH)?,
        change: Change::Set(id),
        expected: Expected::Any,
        follow: Follow::Dereference,
        message,
    };
    refs::publish(ctx, store, &[edit], true)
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
fn create<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    push: bool,
    args: &[OsString],
    capture: Option<&mut Option<Id<H>>>,
) -> Result<ExitStatus> {
    let (mut quiet, mut keep) = (false, false);
    let mut include = None;
    let mut staged = false;
    let mut paths = Vec::new();
    let mut message = Vec::new();
    if push {
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_bytes() {
                b"-m" | b"--message" => {
                    let Some(msg) = args.next() else { return Ok(ExitStatus::Usage) };
                    message = msg.as_bytes().to_vec();
                }
                b"-k" | b"--keep-index" => keep = true,
                b"-S" | b"--staged" => staged = true,
                b"-u" | b"--include-untracked" => include = Some(fori_work::Untracked::All),
                b"-a" | b"--all" => include = Some(fori_work::Untracked::Unfiltered),
                b"-q" | b"--quiet" => quiet = true,
                b"--" => {
                    paths.extend(args.cloned());
                    break;
                }
                path if !path.starts_with(b"-") => paths.push(arg.clone()),
                _ => return Err(Error::unsupported("stash push option")),
            }
        }
    } else {
        message = args.iter().map(|arg| arg.as_bytes()).collect::<Vec<_>>().join(&b' ');
    }
    if staged && include.is_some() {
        eprintln!("Can't use --staged and --include-untracked or --all at the same time");
        return Ok(ExitStatus::Failure);
    }
    let prefix = &ctx.repo.layout.prefix;
    let spec = fori_repo::Pathspec::parse(prefix, &paths)?;
    if spec.needs_attributes() || (!paths.is_empty() && (staged || include.is_some())) {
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
    if ctx.repo.config.boolean("core.sparsecheckout", false)? || ctx.repo.config.boolean("submodule.recurse", false)? {
        return Err(Error::unsupported("sparse or recursive stash"));
    }
    let head = store.resolve(RefName::new(b"HEAD")?)?;
    let id = head.id.ok_or_else(|| Error::invalid("You do not have the initial commit yet"))?;
    let objects = ctx.objects::<H>()?;
    let mut buf = Vec::new();
    objects.read(&id, &mut buf)?;
    let base = Commit::<H>::parse(&buf)?;
    if push {
        crate::checkout_index::preflight_tree(ctx, &objects, base.tree)?;
    }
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
        return Ok(ExitStatus::Failure);
    }
    if !paths.is_empty() {
        for arg in &paths {
            if arg.as_bytes().starts_with(b":!") || arg.as_bytes().starts_with(b":(exclude") {
                continue;
            }
            let single = fori_repo::Pathspec::parse(prefix, std::slice::from_ref(arg))?;
            let mut cursor = index.cursor();
            let mut found = false;
            while let Some(e) = cursor.advance()? {
                if single.matches(e.path, None)? {
                    found = true;
                    break;
                }
            }
            if !found {
                return Err(Error::unsupported("stash path not present in index"));
            }
        }
    }
    let policy = index::policy(ctx)?;
    let extras = untracked::Extras::scan(ctx, index, include)?;
    let mut cleaner = fori_work::Cleaner::with_blobs(&ctx.repo, index, |id, data| {
        objects.read(id, data)?;
        Ok(())
    })?;
    let mut cursor = index.cursor();
    while let Some(e) = cursor.advance()? {
        if e.flags.skip_worktree || e.flags.assume_valid || e.flags.intent_to_add || e.mode == 0o160000 {
            return Err(Error::unsupported("stash special index entry"));
        }
        if !paths.is_empty() && !spec.matches(e.path, None)? {
            continue;
        }
        cleaner.preflight(e.path)?;
        if keep || !paths.is_empty() {
            fori_work::checkout::Smudge::preflight(&cleaner.checkout_attributes(e.path)?)?;
        }
        if !staged && let Some(file) = cleaner.stat(e.path)? {
            index::mode(&file, Some(e.mode), policy)?;
        }
    }
    let original;
    let reverse = if staged {
        original = crate::restore::Leaves::read(&Store(&objects), Some(base.tree))?;
        Some(staged::Reverse::prepare(ctx, &objects, &original, &snapshot)?)
    } else {
        None
    };
    let mut cursor = index.cursor();
    let mut data = Vec::new();
    let mut edits = Vec::new();
    while !staged && let Some(entry) = cursor.advance()? {
        if !paths.is_empty() && !spec.matches(entry.path, None)? {
            continue;
        }
        let Some(file) = cleaner.stat(entry.path)? else {
            edits.push(Edit::Remove(entry.path));
            continue;
        };
        let mode = index::mode(&file, Some(entry.mode), policy)?;
        data.clear();
        cleaner.read(entry.path, &file, &mut data)?;
        if mode == entry.mode && hash_object::<H>(ObjectKind::Blob, &data)? == entry.id {
            continue;
        }
        let oid = objects.write(ObjectKind::Blob, &data)?;
        edits.push(Edit::Put(Entry { mode, id: oid, stat: StatData::default(), ..entry }));
    }
    let tree_store = Store(&objects);
    let index_tree = fori_diff::trees_from_index(&tree_store, index)?;
    let staged_match = if paths.is_empty() {
        index_tree != base.tree
    } else {
        let mut changed = false;
        for path in fori_diff::merge::staged_paths(&tree_store, base.tree, index)? {
            if spec.matches(&path, None)? {
                changed = true;
                break;
            }
        }
        changed
    };
    if edits.is_empty() && !staged_match && extras.is_empty() {
        if push && !quiet {
            ctx.line(b"No local changes to save")?;
        }
        return Ok(ExitStatus::Success);
    }
    let work_tree = if staged {
        index_tree
    } else {
        fori_diff::trees_for_splice(&tree_store, &index.splice(&edits, &Default::default())?)?.0
    };
    let index_commit = commit(&objects, index_tree, &[id], &ident, &[b"index on ".as_slice(), &label, b"\n"].concat())?;
    let mut parents = vec![id, index_commit];
    if include.is_some() {
        let tree = extras.tree(ctx, &objects, index)?;
        let message = [b"untracked files on ".as_slice(), &label, b"\n"].concat();
        parents.push(commit(&objects, tree, &[], &ident, &message)?);
    }
    let stash = commit(&objects, work_tree, &parents, &ident, &summary)?;
    if let Some(out) = capture {
        *out = Some(stash);
        return Ok(ExitStatus::Success);
    }
    if !push {
        ctx.line(stash.hex().as_bytes())?;
        return Ok(ExitStatus::Success);
    }
    if !snapshot.unchanged(&ctx.repo.layout.index_file) {
        return Err(Error::invalid("index changed while stashing"));
    }
    save(ctx, store, stash, &summary)?;
    if !quiet {
        ctx.line(&[b"Saved working directory and index state ".as_slice(), &summary].concat())?;
    }
    if let Some(reverse) = reverse {
        reverse.apply(ctx, &objects)?;
        return if keep {
            Ok(ExitStatus::Success)
        } else {
            reset::run(ctx, &["-q".into(), "--refresh".into(), "--".into()])
        };
    }
    extras.remove::<H>(ctx)?;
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
