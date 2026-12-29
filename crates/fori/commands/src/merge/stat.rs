use crate::{
    Context,
    diff_tree::{LogDiff, queue::Queue, stats::compact},
    output_error,
};
use fori_core::{Error, HashKind, Id, Result};
use fori_odb::ObjectStore;
use std::io::Write;

pub(super) fn prepare(ctx: &Context<'_>, compact: bool) -> Result<LogDiff> {
    let style = if compact { "--compact-summary" } else { "--stat" };
    let diff = LogDiff::parse(ctx, &[style.into(), "--find-renames".into()])?;
    Ok(if compact { diff } else { diff.with_merge_summary() })
}

pub(super) fn render<H: HashKind>(
    diff: LogDiff,
    objects: &ObjectStore<H>,
    old: Id<H>,
    new: Id<H>,
    minimum: usize,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    diff.render(objects, minimum, Some(old), new, &mut out)?;
    Ok(out)
}

/// Consume the same ordered, rename-resolved queue as the diffstat. A
/// second tree walk would lose the chosen source of ambiguous renames.
pub(crate) fn summary<H: HashKind>(queue: &Queue<H>, out: &mut Vec<u8>, quote: bool) -> Result<()> {
    let name =
        |span: std::ops::Range<usize>| queue.paths.get(span).ok_or_else(|| Error::corrupt("missing summary path"));
    for pair in &queue.pairs {
        let path = name(pair.path.clone())?;
        let moved = matches!(pair.status, b'R' | b'C');
        let rewrite = matches!(pair.status, b'M' | b'T') && pair.score != 0;
        if moved {
            let from = pair.from.clone().ok_or_else(|| Error::corrupt("missing summary source"))?;
            out.extend_from_slice(if pair.status == b'C' { b" copy " } else { b" rename " });
            compact(out, name(from)?, path, quote);
        } else if rewrite {
            out.extend_from_slice(b" rewrite ");
            fori_diff::quote_path(out, path, quote);
        }
        if moved || rewrite {
            writeln!(out, " ({}%)", pair.score).map_err(output_error)?;
        }
        let old = pair.old.mode;
        let new = pair.new.mode;
        match (old, new) {
            (0, _) => write!(out, " create mode {new:06o} "),
            (_, 0) => write!(out, " delete mode {old:06o} "),
            _ if old != new && (moved || rewrite) => {
                writeln!(out, " mode change {old:06o} => {new:06o}").map_err(output_error)?;
                continue;
            }
            _ if old != new => write!(out, " mode change {old:06o} => {new:06o} "),
            _ => continue,
        }
        .map_err(output_error)?;
        fori_diff::quote_path(out, path, quote);
        out.push(b'\n');
    }
    Ok(())
}
