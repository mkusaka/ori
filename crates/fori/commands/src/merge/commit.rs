use super::options::{FastForward, Options};
use crate::{
    Context,
    config::editor,
    effects::{
        hooks::{Hook, Outcome},
        sequence,
    },
};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_odb::ObjectStore;

fn prepare<H: HashKind>(ctx: &Context<'_>, opts: &Options<'_>, next: Id<H>, title: &[u8]) -> Result<Option<Vec<u8>>> {
    if opts.verify && ctx.hook(Hook::PreMergeCommit(opts.edit))? == Outcome::Veto {
        return Ok(None);
    }
    let mut template = title.to_vec();
    let comment = editor::comment(ctx)?;
    if opts.edit {
        // Editor instructions from Git builtin/merge.c:prepare_to_commit.
        template.extend_from_slice(
            &[
                b"\n".as_slice(),
                comment,
                b" Please enter a commit message to explain why this merge is necessary,\n",
                comment,
                b" especially if it merges an updated upstream into a topic branch.\n",
                comment,
                b"\n",
                comment,
                b" Lines starting with '",
                comment,
                b"' will be ignored, and an empty message aborts\n",
                comment,
                b" the commit.\n",
            ]
            .concat(),
        );
    }
    sequence::pending_merge(ctx, next, opts.ff == FastForward::Never, &template)?;
    let path = ctx.repo.layout.git_dir.join("MERGE_MSG");
    let arg = path.strip_prefix(ctx.root()?).unwrap_or(&path).as_os_str();
    if ctx.hook(Hook::PrepareMergeMessage(arg, opts.edit))? == Outcome::Veto {
        return Ok(None);
    }
    let read = || std::fs::read(&path).map_err(|e| Error::io("read", &path, e));
    if opts.edit
        && let Err(e) = editor::edit(ctx, "MERGE_MSG", &read()?)
    {
        eprintln!("error: {e}");
        return Ok(None);
    }
    if opts.verify && ctx.hook(Hook::MergeMessage(arg, opts.edit))? == Outcome::Veto {
        return Ok(None);
    }
    let mut message = Vec::new();
    editor::strip(&read()?, opts.edit.then_some(comment), &mut message);
    if message.is_empty() {
        eprintln!("error: Empty commit message.");
        return Ok(None);
    }
    Ok(Some(message))
}

/// The merge tree is frozen before pre-merge-commit. A hook can change the
/// published index but not substitute a different tree in this commit.
pub(super) fn record<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    opts: &Options<'_>,
    parents: (Id<H>, super::describe::Source<H>),
    tree: Id<H>,
    title: &[u8],
) -> Result<Option<Id<H>>> {
    let (before, source) = parents;
    let next = source.parent;
    let Some(message) = prepare(ctx, opts, source.head, title)? else {
        eprintln!("Not committing merge; use 'git commit' to complete the merge.");
        sequence::pending_merge(ctx, source.head, opts.ff == FastForward::Never, &[title, b"\n"].concat())?;
        return Ok(None);
    };
    let mut body = format!("tree {tree}\nparent {before}\nparent {next}\nauthor ").into_bytes();
    body.extend_from_slice(&ctx.repo.config.author()?);
    body.extend_from_slice(b"\ncommitter ");
    body.extend_from_slice(&ctx.repo.config.committer()?);
    if let Some(raw) = source.signed_tag {
        body.extend_from_slice(b"\nmergetag");
        for line in raw.strip_suffix(b"\n").unwrap_or(&raw).split(|&b| b == b'\n') {
            body.push(b' ');
            body.extend_from_slice(line);
            body.push(b'\n');
        }
    } else {
        body.push(b'\n');
    }
    body.push(b'\n');
    body.extend_from_slice(&message);
    objects.write(ObjectKind::Commit, &body).map(Some)
}
