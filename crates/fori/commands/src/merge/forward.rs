use super::{
    Input, checkout, integrate,
    options::{self, FastForward, Options},
};
use crate::{
    Context, ExitStatus,
    effects::{hooks::Hook, refs, sequence},
    ranges, revision, stage, switch,
};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_refs::{Change, Edit, Expected, Follow, RefName};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, args),
        Format::Sha256 => execute::<Sha256>(ctx, args),
    }
}

fn title<H: HashKind>(ctx: &Context<'_>, opts: &Options<'_>, branch: &[u8]) -> Result<Vec<u8>> {
    if let Some(msg) = &opts.message {
        return Ok(msg.clone());
    }
    let source = revision::resolve::<H>(ctx, opts.name)?;
    let kind = match source.name.as_deref() {
        Some(s) if s.starts_with(b"refs/heads/") => b"branch".as_slice(),
        Some(s) if s.starts_with(b"refs/remotes/") => b"remote-tracking branch",
        None => b"commit",
        _ => return Err(Error::unsupported("merge source description")),
    };
    let mut title = [b"Merge ".as_slice(), kind, b" '", opts.name, b"'"].concat();
    let dest = opts.into.or_else(|| branch.strip_prefix(b"refs/heads/"));
    if let Some(dest) = dest
        && !matches!(dest, b"main" | b"master")
    {
        title.extend_from_slice(b" into ");
        title.extend_from_slice(dest);
    }
    Ok(title)
}

fn original<H: HashKind>(ctx: &Context<'_>, store: &dyn fori_refs::RefStore<H>, before: Id<H>) -> Result<()> {
    let edit = Edit {
        name: RefName::new(b"ORIG_HEAD")?,
        change: Change::Set(before),
        // ORIG_HEAD records the observed tip; only HEAD is a compare-and-swap.
        expected: Expected::Any,
        follow: Follow::Dereference,
        message: b"updating ORIG_HEAD",
    };
    refs::publish(ctx, store, &[edit], false)
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let store = refs::store::<H>(ctx)?;
    if let [arg] = args
        && arg == "--continue"
    {
        return crate::sequence::continue_merge(ctx, &*store);
    }
    if let [arg] = args
        && (arg == "--quit" || arg == "--abort")
    {
        if store.resolve(RefName::new(b"MERGE_AUTOSTASH")?)?.id.is_some() {
            return Err(Error::unsupported("merge autostash"));
        }
        if arg == "--abort" {
            if !ctx.repo.layout.git_dir.join("MERGE_HEAD").exists() {
                return Err(Error::invalid("There is no merge to abort (MERGE_HEAD missing)."));
            }
            return crate::reset::run(ctx, &[OsString::from("--merge")]);
        }
        sequence::finish_merge(ctx, &*store)?;
        return Ok(ExitStatus::Success);
    }
    let opts = options::parse(ctx, args)?;
    let rerere = crate::rerere::enabled(ctx)?;
    let name = opts.name;
    let objects = ctx.objects::<H>()?;
    let head = RefName::new(b"HEAD")?;
    let resolved = store.resolve(head)?;
    let before = resolved.id.ok_or_else(|| Error::unsupported("merge into unborn branch"))?;
    let next = ranges::commit(ctx, &objects, name)?;
    let layout = &ctx.repo.layout;
    for file in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "MERGE_AUTOSTASH"] {
        let path = layout.git_dir.join(file);
        if path.try_exists().map_err(|e| Error::io("stat", path, e))? {
            return Err(Error::unsupported("operation in progress"));
        }
    }
    let snapshot = stage::Snapshot::<H>::read(&layout.index_file)?;
    super::preflight::index(ctx, &snapshot.index)?;
    if snapshot.index.conflicts().len() > 0 {
        return Err(Error::invalid("Merging is not possible because you have unmerged files."));
    }
    let mut graph = ranges::history(ctx, &objects)?;
    if graph.is_ancestor(next, before)? {
        original(ctx, &*store, before)?;
        if !opts.quiet {
            ctx.line(if opts.squash { b"Already up to date. (nothing to squash)" } else { b"Already up to date." })?;
        }
        sequence::finish_merge(ctx, &*store)?;
        return Ok(ExitStatus::Success);
    }
    let mut scratch = Vec::new();
    let old = revision::tree(&objects, before, &mut scratch)?;
    let squash = opts.squash.then(|| super::squash::message(ctx, &objects, before, next)).transpose()?;
    let minimum = revision::minimum(&ctx.repo.config, &objects)?;
    if opts.ff == FastForward::Never || !graph.is_ancestor(before, next)? {
        if opts.ff == FastForward::Only {
            original(ctx, &*store, before)?;
            if ctx.repo.config.boolean("advice.diverging", true)? {
                eprintln!(
                    "hint: Diverging branches can't be fast-forwarded, you need to either:\nhint:\nhint: \tgit merge --no-ff\nhint:\nhint: or:\nhint:\nhint: \tgit rebase\nhint:\nhint: Disable this message with \"git config set --global advice.diverging false\""
                );
            }
            return Err(Error::invalid("Not possible to fast-forward, aborting."));
        }
        let mut message = if opts.squash { Vec::new() } else { title::<H>(ctx, &opts, &resolved.name)? };
        let strategy = fori_diff::merge::Options { labels: [b"", b"HEAD", name], ..opts.strategy };
        let (merged, label) = integrate(ctx, &objects, Input::Heads([before, next], opts.unrelated), &strategy)?;
        let clean = merged.plan.clean();
        if clean
            && opts.commit
            && (ctx.repo.config.boolean("commit.gpgsign", false)?
                || ctx.repo.config.get("i18n.commitencoding").is_some())
        {
            return Err(Error::unsupported("merge commit signing or encoding"));
        }
        let mut output = Vec::new();
        super::display(&mut output, &merged.plan, [b"HEAD", name], false)?;
        super::preflight::target(ctx, &objects, old, merged.root, Some(&merged.plan))?;
        let diff = (clean && opts.commit && opts.stat && !opts.quiet).then(|| super::stat::prepare(ctx)).transpose()?;
        super::install(&objects, &merged.plan)?;
        let stats = if let Some(diff) = diff {
            super::stat::render(diff, &objects, old, merged.root, minimum)?
        } else {
            Vec::new()
        };
        if !opts.squash && (!clean || !opts.commit) {
            message.push(b'\n');
        }
        if !merged.plan.conflicts.is_empty() {
            message.extend_from_slice(b"\n# Conflicts:\n");
            for path in merged.plan.conflicts.keys() {
                message.extend_from_slice(b"#\t");
                message.extend_from_slice(path);
                message.push(b'\n');
            }
        }
        original(ctx, &*store, before)?;
        sequence::prepare_strategy(ctx, &objects)?;
        if !checkout::installed(ctx, &objects, old, &merged, [&label, b"HEAD", name])? {
            return Ok(ExitStatus::Failure);
        }
        ctx.out.write_all(&output).map_err(crate::output_error)?;
        if clean && opts.commit {
            let Some(id) = super::commit::record(ctx, &objects, &opts, [before, next], merged.root, &message)? else {
                return Ok(ExitStatus::Failure);
            };
            return finish(ctx, &*store, &opts, before, id, b"Merge made by the 'ort' strategy.", &stats);
        }
        if let Some(text) = squash {
            super::squash::publish(ctx, &text, &[])?;
            if !clean {
                sequence::state(ctx, "MERGE_MSG", &message)?;
            }
        } else {
            sequence::pending_merge(ctx, next, opts.ff == FastForward::Never, &message)?;
        }
        if clean {
            eprintln!("Automatic merge went well; stopped before committing as requested");
            return Ok(ExitStatus::Success);
        }
        if rerere {
            crate::rerere::record::<H>(ctx)?;
        }
        super::submodule_advice(&merged.plan, &ctx.repo.config)?;
        ctx.line(b"Automatic merge failed; fix conflicts and then commit the result.")?;
        return Ok(ExitStatus::Failure);
    }
    let target = revision::tree(&objects, next, &mut scratch)?;
    super::preflight::target(ctx, &objects, old, target, None)?;
    let stats = if opts.stat && !opts.quiet {
        super::stat::render(super::stat::prepare(ctx)?, &objects, old, target, minimum)?
    } else {
        Vec::new()
    };
    original(ctx, &*store, before)?;
    if !opts.quiet {
        let (a, b) = (before.hex(), next.hex());
        ctx.line(
            &[
                b"Updating ".as_slice(),
                revision::abbreviated(&objects, before, &a, minimum)?,
                b"..",
                revision::abbreviated(&objects, next, &b, minimum)?,
            ]
            .concat(),
        )?;
    }
    if !switch::transition(ctx, &objects, Some(old), target, switch::Operation::Switch, true)? {
        return Ok(ExitStatus::Failure);
    }
    let text = if opts.message.is_some() {
        b"Fast-forward (no commit created; -m option ignored)".as_slice()
    } else {
        b"Fast-forward"
    };
    if let Some(message) = squash {
        if !opts.quiet {
            ctx.line(text)?;
        }
        super::squash::publish(ctx, &message, &stats)?;
        sequence::finish_merge(ctx, &*store)?;
        return Ok(ExitStatus::Success);
    }
    finish(ctx, &*store, &opts, before, next, text, &stats)
}

fn finish<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn fori_refs::RefStore<H>,
    opts: &Options<'_>,
    before: Id<H>,
    next: Id<H>,
    text: &[u8],
    stats: &[u8],
) -> Result<ExitStatus> {
    let name = opts.name;
    let head = RefName::new(b"HEAD")?;
    if !opts.quiet {
        ctx.line(text)?;
    }
    let action = std::env::var_os("GIT_REFLOG_ACTION")
        .map_or_else(|| [b"merge ".as_slice(), name].concat(), |s| s.as_bytes().to_vec());
    let message = [action.as_slice(), b": ", text].concat();
    let update = Edit {
        name: head,
        change: Change::Set(next),
        expected: Expected::Id(before),
        follow: Follow::Dereference,
        message: &message,
    };
    refs::publish(ctx, store, &[update], false)?;
    ctx.out.write_all(stats).map_err(crate::output_error)?;
    ctx.hook(Hook::PostMerge(false))?;
    sequence::finish_merge(ctx, store)?;
    Ok(ExitStatus::Success)
}
