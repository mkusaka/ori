//! Merge comparisons for diff-tree. Keep the parent outputs private until
//! every comparison succeeds; the heading repeats for separate diffs.
use super::{Command, Context, ExitStatus, LogDiff, Options, compare_with_ancestry, output_error, revision};
use fori_core::{Error, HashKind, ObjectKind, Result};
use fori_history::{Commit, Peel, peel};
use fori_repo::Pathspec;

// A strict rotation miss follows the heading and any first-parent stat.
pub(super) fn defer_rotation(result: Result<()>) -> Result<Option<Error>> {
    match result {
        Ok(()) => Ok(None),
        Err(error)
            if matches!(error.reason(), fori_core::Reason::Invalid(message)
            if message.starts_with("No such path '") && message.ends_with("' in the diff")) =>
        {
            Ok(Some(error))
        }
        Err(error) => Err(error),
    }
}

pub(super) fn show<H: HashKind>(
    ctx: &mut Context<'_>,
    mut opts: Options,
    paths: Pathspec,
    name: &[u8],
    capture: Option<(&mut Vec<u8>, &mut Option<Error>)>,
) -> Result<(ExitStatus, bool)> {
    let store = ctx.objects::<H>()?;
    let rev = revision::resolve::<H>(ctx, name)?;
    let id = peel(&store, rev.id, Peel::To(ObjectKind::Commit), &mut Vec::new())?.0;
    let mut ancestry = crate::ranges::display_overrides(ctx)?;
    let mut raw = Vec::new();
    store.read(&ancestry.resolve(id)?, &mut raw)?;
    let commit = Commit::<H>::parse(&raw)?;
    crate::ranges::read_ancestry(ctx, &mut ancestry)?;
    let rewritten = ancestry.parents(id);
    let parents = || crate::pretty::display_parents(&commit, rewritten);
    if parents().nth(1).is_none() {
        return compare_with_ancestry(
            ctx,
            Command::Tree,
            &opts,
            &[id.hex().as_bytes()],
            &paths,
            capture.map(|(bytes, _)| bytes),
            Some(&ancestry),
        )
        .map(|status| (status, false));
    }
    if (opts.reverse || opts.remerge && opts.rotate.is_some()) && opts.drivers.as_ref().is_some_and(|d| d.has_program())
        || !opts.combined_tree && (opts.check || opts.words.is_some() || opts.quiet || opts.exit)
        || opts.remerge && (opts.pickaxe.is_some() || opts.colour.enabled() || !opts.line_prefix.is_empty())
    {
        return Err(Error::unsupported("diff-tree merge output options"));
    }
    let mut result = Vec::new();
    let mut late_error = None;
    let (header, term) = (!opts.no_id, opts.term());
    // Combined output retains the merge heading even when no path survives.
    let combined = opts.combined_tree;
    if combined {
        opts.prepare_quick();
    }
    let prefix = opts.line_prefix.clone();
    let mut keep_heading = combined;
    let mut append = |body: &[u8], keep: bool| {
        if body.is_empty() && !keep {
            return;
        }
        if header {
            result.extend_from_slice(&prefix);
            result.extend_from_slice(id.hex().as_bytes());
            result.push(term);
        }
        result.extend_from_slice(body);
    };
    let mut body = Vec::new();
    if opts.separate {
        let limit = opts.walk_limit.insert(Default::default()).clone();
        for parent in parents() {
            body.clear();
            let comparison = compare_with_ancestry(
                ctx,
                Command::Tree,
                &opts,
                &[parent.hex().as_bytes(), id.hex().as_bytes()],
                &paths,
                Some(&mut body),
                Some(&ancestry),
            );
            late_error = defer_rotation(comparison.map(|_| ()))?;
            if late_error.is_some() {
                break;
            }
            append(&body, false);
        }
        super::warn_limit("diff.renameLimit", limit.take());
    } else {
        let minimum = if opts.remerge && opts.width() == 0 { revision::auto_minimum(&store)? } else { opts.width() };
        let diff =
            LogDiff { opts, paths, high: ctx.repo.config.boolean("core.quotepath", true)?, status: Default::default() };
        if diff.opts.remerge {
            // Header-only conflicts select the merge even without raw or stat rows.
            keep_heading =
                diff.remerge_from(ctx, &store, minimum, (commit.tree, parents()), Some(&ancestry), &mut body)?
                    && body.is_empty();
        } else {
            let mut resolved = Vec::new();
            let sources = crate::log::diff_parents(&commit, rewritten, Some(&ancestry), &mut resolved)?;
            let result = match sources {
                Some(ids) => diff.merge_parents(ctx, &store, minimum, (commit.tree, ids), None, &mut body),
                None => diff.merge(ctx, &store, minimum, &commit, None, &mut body),
            };
            late_error = defer_rotation(result)?;
        }
        append(&body, keep_heading);
    }
    if let Some((dest, error)) = capture {
        *dest = result;
        *error = late_error;
    } else {
        ctx.out.write_all(&result).map_err(output_error)?;
        if let Some(error) = late_error {
            return Err(error);
        }
    }
    Ok((ExitStatus::Success, keep_heading))
}
