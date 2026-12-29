//! rev-list uses the same midpoint as bisect, without starting a session.
use crate::{Context, ExitStatus, bisect::weights, log, output_error, ranges};
use fori_core::{Error, HashKind, Result};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(super) fn run<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut all = false;
    let mut vars = false;
    let mut first_parent = false;
    let mut revisions = Vec::new();
    let mut words = args.iter();
    while let Some(arg) = words.next() {
        match arg.as_bytes() {
            b"--bisect" => log::bisect_refs::<H>(ctx, &mut revisions)?,
            b"--bisect-all" => all = true,
            b"--bisect-vars" => vars = true,
            b"--first-parent" => first_parent = true,
            b"--" if words.len() == 0 => break,
            b"--" => return Err(Error::refused("rev-list --bisect with pathspecs")),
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
    let options = fori_history::Options { first_parent, ..Default::default() };
    let ids = history.excluding(&range.tips, &range.negative, options)?.collect::<Result<Vec<_>>>()?;
    if ids.is_empty() {
        return Ok(if vars { ExitStatus::Failure } else { ExitStatus::Success });
    }
    let weights = weights::measure_walk(&mut history, &ids, first_parent)?;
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
        if vars {
            ctx.line(b"------")?;
        }
    }
    let id = ids.get(best).ok_or_else(|| Error::corrupt("missing bisect tip"))?;
    if vars {
        let reach = *weights.reaches.get(best).ok_or_else(|| Error::corrupt("missing bisect weight"))?;
        let remaining = total.checked_sub(reach).ok_or_else(|| Error::corrupt("bad bisect weight"))?;
        let good = remaining as i128 - 1;
        let bad = reach as i128 - 1;
        writeln!(ctx.out, "bisect_rev='{id}'\nbisect_nr={}\nbisect_good={good}\nbisect_bad={bad}\nbisect_all={total}\nbisect_steps={}", good.max(bad), weights::steps(total)).map_err(output_error)?;
    } else if !all {
        ctx.line(id.hex().as_bytes())?;
    }
    Ok(ExitStatus::Success)
}
