//! rev-list uses the same midpoint as bisect, without starting a session.
use crate::{Context, ExitStatus, bisect::weights, log, output_error, ranges};
use fori_core::{Error, HashKind, Result};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(super) fn run<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut all = false;
    let mut vars = false;
    let mut first_parent = false;
    let mut count = false;
    let mut timestamp = false;
    let mut limit = None;
    let mut revisions = Vec::new();
    let mut selection = Vec::new();
    let mut display = Vec::new();
    let split = args.iter().position(|arg| arg == "--").unwrap_or(args.len());
    let (flags, paths) = args.split_at(split);
    for arg in flags {
        match arg.as_bytes() {
            b"--bisect" => log::bisect_refs::<H>(ctx, &mut revisions)?,
            b"--bisect-all" => all = true,
            b"--bisect-vars" => vars = true,
            b"--first-parent" => first_parent = true,
            b"--count" => count = true,
            b"--timestamp" => timestamp = true,
            opt if let Some(n) = opt.strip_prefix(b"-n").or_else(|| opt.strip_prefix(b"--max-count="))
                && !n.is_empty()
                && n.iter().all(u8::is_ascii_digit) =>
            {
                limit = Some(crate::revision::number(n)?);
            }
            b"--not" | b"--all" | b"--tags" | b"--branches" | b"--remotes" | b"--reflog" => revisions.push(arg.clone()),
            b"--all-match" | b"--invert-grep" | b"--in-commit-order" | b"--no-object-names" | b"--do-walk" => (),
            b"--full-history"
            | b"--simplify-merges"
            | b"--sparse"
            | b"--dense"
            | b"--ancestry-path"
            | b"--topo-order"
            | b"--date-order"
            | b"--author-date-order"
            | b"--exclude-first-parent-only"
            | b"--reverse" => selection.push(arg.clone()),
            b"--pretty"
            | b"--header"
            | b"--no-commit-header"
            | b"--quiet"
            | b"--abbrev-commit"
            | b"--oneline"
            | b"--merges"
            | b"--no-merges"
            | b"--missing=print" => display.push(arg.clone()),
            opt if [
                b"--pretty=".as_slice(),
                b"--format=",
                b"--abbrev=",
                b"--date=",
                b"--since=",
                b"--until=",
                b"--min-parents=",
                b"--max-parents=",
            ]
            .iter()
            .any(|prefix| opt.starts_with(prefix)) =>
            {
                display.push(arg.clone());
            }
            opt if [b"--branches=".as_slice(), b"--remotes=", b"--tags=", b"--exclude=", b"--exclude-hidden="]
                .iter()
                .any(|prefix| opt.starts_with(prefix)) =>
            {
                revisions.push(arg.clone())
            }
            opt if opt.starts_with(b"-") => return Err(Error::refused_option("rev-list --bisect with", opt)),
            _ => revisions.push(arg.clone()),
        }
    }
    if (all || vars) && (timestamp || limit.is_some() || !selection.is_empty() || !display.is_empty()) {
        return Err(Error::unsupported("count, limit or timestamp with bisect ranking or variables"));
    }
    let store = ctx.display_objects::<H>()?;
    let mut history = ranges::display_history(ctx, &store)?;
    let mut range = ranges::Range::display();
    for arg in revisions {
        range.add_display_tip(ctx, &store, &mut history, arg.as_bytes())?;
    }
    selection.extend_from_slice(paths);
    let list = super::Listing::parse(ctx, &selection)?;
    let limited = list.has_paths();
    list.filter(&mut history, &store);
    let options = fori_history::Options { first_parent, rewrite_parents: limited, ..list.walk };
    let (ids, edges) = weights::walk(&mut history, &range.tips, &range.negative, options)?;
    // The output limit does not participate in ranking the midpoint.
    if count && !vars && display.is_empty() {
        let count = if all { ids.len() } else { usize::from(!ids.is_empty() && limit != Some(0)) };
        ctx.line(count.to_string().as_bytes())?;
        return Ok(ExitStatus::Success);
    }
    if limit == Some(0) || ids.is_empty() && count && !vars {
        if count {
            ctx.line(b"0")?;
        }
        return Ok(ExitStatus::Success);
    }
    if ids.is_empty() {
        // Git reverses the input before ranking. An all-TREESAME range
        // retains that first entry for variables, but prints no ranked IDs.
        if vars && let Some(pos) = edges.last_hidden {
            return variables(ctx, history.id(pos)?, 0, 0, all);
        }
        return Ok(if vars { ExitStatus::Failure } else { ExitStatus::Success });
    }
    let weights = weights::measure(&mut history, &ids, first_parent, &edges)?;
    let total = ids.len();
    let mut best = weights.best;
    if all {
        let labels = log::bisect_labels(ctx, &store)?;
        let mut ranking: Vec<_> = ids
            .iter()
            .zip(&weights.reaches)
            .enumerate()
            .map(|(pos, (id, &reach))| (std::cmp::Reverse(reach.min(total.saturating_sub(reach))), id, pos))
            .collect();
        ranking.sort_unstable();
        best = ranking.first().ok_or_else(|| Error::corrupt("empty bisect ranking"))?.2;
        for (std::cmp::Reverse(distance), id, _) in ranking.into_iter().filter(|_| !count) {
            write!(ctx.out, "{id} (").map_err(output_error)?;
            if let Some(label) = labels.get(id) {
                ctx.out.write_all(label).map_err(output_error)?;
                ctx.out.write_all(b", ").map_err(output_error)?;
            }
            writeln!(ctx.out, "dist={distance})").map_err(output_error)?;
        }
    }
    let id = ids.get(best).ok_or_else(|| Error::corrupt("missing bisect tip"))?;
    if vars {
        let reach = *weights.reaches.get(best).ok_or_else(|| Error::corrupt("missing bisect weight"))?;
        return variables(ctx, id, total, reach, all);
    } else if !all {
        if !display.is_empty() {
            if timestamp {
                display.push("--timestamp".into());
            }
            if count {
                display.push("--count".into());
            }
            display.push("--no-walk=unsorted".into());
            display.push(id.hex().as_str().into());
            drop(history);
            return super::run(ctx, &display);
        }
        if timestamp {
            let pos = history.position(*id)?;
            write!(ctx.out, "{} ", history.get(pos)?.time).map_err(output_error)?;
        }
        ctx.line(id.hex().as_bytes())?;
    }
    Ok(ExitStatus::Success)
}

fn variables(
    ctx: &mut Context<'_>,
    id: impl std::fmt::Display,
    total: usize,
    reach: usize,
    all: bool,
) -> Result<ExitStatus> {
    let remaining = total.checked_sub(reach).ok_or_else(|| Error::corrupt("bad bisect weight"))?;
    if all {
        ctx.line(b"------")?;
    }
    let good = remaining as i128 - 1;
    let bad = reach as i128 - 1;
    writeln!(
        ctx.out,
        "bisect_rev='{id}'\nbisect_nr={}\nbisect_good={good}\nbisect_bad={bad}\nbisect_all={total}\nbisect_steps={}",
        good.max(bad),
        weights::steps(total)
    )
    .map_err(output_error)?;
    Ok(ExitStatus::Success)
}
