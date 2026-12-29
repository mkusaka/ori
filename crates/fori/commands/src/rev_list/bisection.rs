//! rev-list uses the same midpoint as bisect, without starting a session.
use crate::{Context, ExitStatus, bisect::weights, log, output_error, ranges};
use fori_core::{Error, HashKind, Result};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(super) fn run<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut all = false;
    let mut vars = false;
    let mut first_parent = false;
    let mut revisions = Vec::new();
    let split = args.iter().position(|arg| arg == "--").unwrap_or(args.len());
    let (flags, paths) = args.split_at(split);
    for arg in flags {
        match arg.as_bytes() {
            b"--bisect" => log::bisect_refs::<H>(ctx, &mut revisions)?,
            b"--bisect-all" => all = true,
            b"--bisect-vars" => vars = true,
            b"--first-parent" => first_parent = true,
            b"--not" | b"--all" | b"--tags" | b"--branches" | b"--remotes" => revisions.push(arg.clone()),
            opt if opt.starts_with(b"-") => return Err(Error::refused_option("rev-list --bisect with", opt)),
            _ => revisions.push(arg.clone()),
        }
    }
    let store = ctx.display_objects::<H>()?;
    let mut history = ranges::display_history(ctx, &store)?;
    let mut range = ranges::Range::display();
    for arg in revisions {
        range.add_display_tip(ctx, &store, &mut history, arg.as_bytes())?;
    }
    let list = super::Listing::parse(ctx, paths)?;
    let limited = list.has_paths();
    list.filter(&mut history, &store);
    let options = fori_history::Options { first_parent, rewrite_parents: limited, ..list.walk };
    let (ids, edges) = weights::walk(&mut history, &range.tips, &range.negative, options)?;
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
        for (std::cmp::Reverse(distance), id, _) in ranking {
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
