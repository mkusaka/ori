//! Merge comparisons for diff-tree. Keep the parent outputs private until
//! every comparison succeeds; the heading repeats for separate diffs.
use super::{Command, Context, ExitStatus, LogDiff, Options, compare, output_error, revision};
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
    let mut raw = Vec::new();
    store.read(&id, &mut raw)?;
    let commit = Commit::<H>::parse(&raw)?;
    if commit.parents().count() < 2 {
        return compare::<H>(ctx, Command::Tree, &opts, &[name], &paths, capture.map(|(bytes, _)| bytes))
            .map(|status| (status, false));
    }
    if opts.combined_tree && opts.quiet && capture.is_some() {
        return Ok((ExitStatus::Success, true));
    }
    if opts.check
        || opts.words.is_some()
        || opts.reverse
        || opts.remerge && (opts.pickaxe.is_some() || opts.colour.enabled() || !opts.line_prefix.is_empty())
        || opts.quiet
        || opts.exit
    {
        return Err(Error::unsupported("diff-tree merge output options"));
    }
    let mut result = Vec::new();
    let mut late_error = None;
    let (header, term) = (!opts.no_id, opts.term());
    // Combined output retains the merge heading even when no path survives.
    let combined = opts.combined_tree;
    let prefix = opts.line_prefix.clone();
    let mut append = |body: &[u8]| {
        if body.is_empty() && !combined {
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
        for parent in commit.parents() {
            body.clear();
            compare::<H>(
                ctx,
                Command::Tree,
                &opts,
                &[parent.hex().as_bytes(), id.hex().as_bytes()],
                &paths,
                Some(&mut body),
            )?;
            append(&body);
        }
        super::warn_limit("diff.renameLimit", limit.take());
    } else {
        let minimum = if opts.remerge && opts.width() == 0 { revision::auto_minimum(&store)? } else { opts.width() };
        let diff = LogDiff { opts, paths, high: ctx.repo.config.boolean("core.quotepath", true)? };
        if diff.opts.remerge {
            diff.remerge(ctx, &store, minimum, &commit, &mut body)?;
        } else {
            late_error = defer_rotation(diff.merge(&store, minimum, &commit, &mut body))?;
        }
        append(&body);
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
    Ok((ExitStatus::Success, combined))
}
