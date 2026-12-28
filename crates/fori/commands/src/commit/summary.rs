use crate::{output_error, stage::Store};
use fori_core::{HashKind, Id, Result};
use fori_diff::{
    quote_path,
    text::{Options, ShortStat, Stat, Workspace, is_binary},
    tree_to_tree,
};
use fori_odb::ObjectStore;
use std::io::Write;

pub(super) fn print<H: HashKind>(
    out: &mut dyn Write,
    objects: &ObjectStore<H>,
    branch: &[u8],
    id: Id<H>,
    title: &[u8],
    old: Option<Id<H>>,
    tree: Id<H>,
) -> Result<()> {
    let mut line = Vec::new();
    line.push(b'[');
    line.extend_from_slice(branch.strip_prefix(b"refs/heads/").unwrap_or(b"detached HEAD"));
    if old.is_none() {
        line.extend_from_slice(b" (root-commit)");
    }
    line.push(b' ');
    line.extend_from_slice(id.hex().as_bytes().get(..7).unwrap_or_default());
    line.extend_from_slice(b"] ");
    line.extend_from_slice(title);
    line.push(b'\n');
    let mut workspace = Workspace::default();
    let mut stat = ShortStat::default();
    let mut before = Vec::new();
    let mut after = Vec::new();
    let mut modes = Vec::new();
    tree_to_tree(&Store(objects), old, Some(tree), |change| {
        before.clear();
        after.clear();
        if let Some(a) = change.before {
            objects.read(&a.id, &mut before)?;
        }
        if let Some(b) = change.after {
            objects.read(&b.id, &mut after)?;
        }
        let mut added = 0usize;
        let mut deleted = 0usize;
        if is_binary(&before) || is_binary(&after) {
            stat.record(Stat::Binary { old: before.len(), new: after.len() });
        } else {
            for edit in workspace.diff(&before, &after, Options::default()) {
                added = added.saturating_add(edit.new.len());
                deleted = deleted.saturating_add(edit.old.len());
            }
            stat.record(Stat::Text { added, deleted });
        }
        match (change.before, change.after) {
            (None, Some(b)) => write!(modes, " create mode {:06o} ", b.mode),
            (Some(a), None) => write!(modes, " delete mode {:06o} ", a.mode),
            (Some(a), Some(b)) if a.mode != b.mode => write!(modes, " mode change {:06o} => {:06o} ", a.mode, b.mode),
            _ => return Ok(()),
        }
        .map_err(output_error)?;
        quote_path(&mut modes, change.path, true);
        modes.push(b'\n');
        Ok(())
    })?;
    if stat.files != 0 {
        let plural = |n| if n == 1 { "" } else { "s" };
        write!(line, " {} file{} changed", stat.files, plural(stat.files)).map_err(output_error)?;
        if stat.added != 0 || stat.deleted == 0 {
            write!(line, ", {} insertion{}(+)", stat.added, plural(stat.added)).map_err(output_error)?;
        }
        if stat.deleted != 0 || stat.added == 0 {
            write!(line, ", {} deletion{}(-)", stat.deleted, plural(stat.deleted)).map_err(output_error)?;
        }
        line.push(b'\n');
        line.extend_from_slice(&modes);
    }
    out.write_all(&line).map_err(output_error)
}
