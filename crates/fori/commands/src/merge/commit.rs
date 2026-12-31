use super::options::{FastForward, Options};
use crate::{
    Context,
    commit::{Cleanup, trailer},
    config::editor,
    effects::{
        hooks::{Hook, Outcome},
        sequence,
    },
};
use fori_core::{HashKind, Id, ObjectKind, Result};
use fori_odb::ObjectStore;

fn prepare<H: HashKind>(
    ctx: &Context<'_>,
    opts: &Options<'_>,
    next: &[Id<H>],
    title: &[u8],
) -> Result<Option<Vec<u8>>> {
    if opts.verify && ctx.hook(Hook::PreMergeCommit(opts.edit))? == Outcome::Veto {
        return Ok(None);
    }
    let mut template = title.to_vec();
    let comment = editor::comment(ctx)?;
    if (opts.edit || opts.signoff) && !template.ends_with(b"\n") {
        template.push(b'\n');
    }
    if opts.signoff {
        let committer = ctx.repo.config.committer()?;
        if let Some(end) = committer.iter().rposition(|&c| c == b'>') {
            trailer(
                &mut template,
                &[b"Signed-off-by: ".as_slice(), &committer[..=end], b"\n"].concat(),
                &ctx.repo.config,
            );
        }
    }
    if opts.edit {
        // Editor instructions from Git builtin/merge.c:prepare_to_commit.
        if opts.cleanup == Cleanup::Scissors {
            crate::commit::append_cut(&mut template, comment);
            template.extend_from_slice(comment);
            template.push(b'\n');
        }
        for line in [
            b" Please enter a commit message to explain why this merge is necessary,\n".as_slice(),
            b" especially if it merges an updated upstream into a topic branch.\n",
            b"\n",
        ] {
            template.extend_from_slice(comment);
            template.extend_from_slice(line);
        }
        template.extend_from_slice(comment);
        if opts.cleanup == Cleanup::Scissors {
            template.extend_from_slice(b" An empty message aborts the commit.\n");
        } else {
            template.extend_from_slice(b" Lines starting with '");
            template.extend_from_slice(comment);
            template.extend_from_slice(b"' will be ignored, and an empty message aborts\n");
            template.extend_from_slice(comment);
            template.extend_from_slice(b" the commit.\n");
        }
    }
    let draft = crate::effects::message::Message::merge(ctx, next, opts.ff == FastForward::Never, &template)?;
    if draft.prepare_merge(ctx, opts.edit)? == Outcome::Veto {
        return Ok(None);
    }
    if opts.edit
        && let Err(e) = draft.edit(ctx, &draft.read()?)
    {
        eprintln!("error: {e}");
        return Ok(None);
    }
    if opts.verify && draft.verify_merge(ctx, opts.edit)? == Outcome::Veto {
        return Ok(None);
    }
    let mut raw = draft.read()?;
    if opts.edit && opts.cleanup == Cleanup::Scissors {
        raw.truncate(crate::commit::cut_at(&raw, comment));
    }
    let mut message = Vec::new();
    if opts.cleanup == Cleanup::Verbatim {
        message = raw;
    } else {
        editor::strip(&raw, (opts.cleanup == Cleanup::Strip).then_some(comment), &mut message);
    }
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
    parents: (Option<Id<H>>, super::describe::Source<H>),
    tree: Id<H>,
    title: &[u8],
) -> Result<Option<Id<H>>> {
    let (before, source) = parents;
    let Some(message) = prepare(ctx, opts, &source.heads, title)? else {
        eprintln!("Not committing merge; use 'git commit' to complete the merge.");
        sequence::pending_merge(ctx, &source.heads, opts.ff == FastForward::Never, &[title, b"\n"].concat())?;
        return Ok(None);
    };
    let parents = before.into_iter().chain(source.parents);
    let mut body =
        fori_history::Commit::prefix(tree, parents, &ctx.repo.config.author()?, &ctx.repo.config.committer()?);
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
    if let Some(key) = opts.signing.as_deref() {
        crate::sequence::sign::<H>(ctx, &mut body, key)?;
    }
    objects.write(ObjectKind::Commit, &body).map(Some)
}
