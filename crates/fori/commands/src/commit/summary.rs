use crate::{output_error, show::Trees};
use fori_core::{HashKind, Id, Result};
use fori_diff::{
    quote_path,
    text::{Options, ShortStat, Stat, Workspace, is_binary},
    tree_to_tree,
};
use fori_odb::ObjectStore;
use std::io::Write;

// Keep a bounded copy of freshly cleaned blobs for the post-commit stat.
// A pre-commit hook may replace the index, so only reuse by final object ID.
#[derive(Default)]
pub(crate) struct Blobs<H: HashKind> {
    data: Vec<u8>,
    spans: Vec<(Id<H>, std::ops::Range<usize>)>,
}
impl<H: HashKind> Blobs<H> {
    pub(crate) fn remember(&mut self, id: Id<H>, bytes: &[u8]) {
        let start = self.data.len();
        if self.spans.len() < 2048 && start.saturating_add(bytes.len()) <= 4 * 1024 * 1024 {
            self.data.extend_from_slice(bytes);
            self.spans.push((id, start..self.data.len()));
        }
    }
    fn get(&self, id: Id<H>) -> Option<&[u8]> {
        let i = self.spans.binary_search_by_key(&id, |entry| entry.0).ok()?;
        self.data.get(self.spans.get(i)?.1.clone())
    }
}

// Git renders a gitlink as one synthetic line. Its commit belongs to the
// submodule, so looking it up in the superproject would fail after HEAD moved.
fn content<H: HashKind>(
    objects: &mut fori_odb::Reader<'_, H>,
    item: fori_diff::Item<H>,
    out: &mut Vec<u8>,
) -> Result<()> {
    if item.mode == 0o160000 {
        writeln!(out, "Subproject commit {}", item.id).map_err(output_error)?;
    } else {
        objects.read(&item.id, out)?;
    }
    Ok(())
}

pub(crate) fn print<H: HashKind>(
    out: &mut dyn Write,
    objects: &ObjectStore<H>,
    branch: &[u8],
    short: &[u8],
    title: &[u8],
    old: Option<Id<H>>,
    tree: Id<H>,
) -> Result<()> {
    print_cached(out, (objects, &mut Blobs::default()), (branch, old.is_none()), short, title, old, tree)
}

// Amending the root still diffs against an empty tree, but HEAD was not
// unborn. Only a first commit gets the root-commit label.
pub(crate) fn print_cached<H: HashKind>(
    out: &mut dyn Write,
    (objects, blobs): (&ObjectStore<H>, &mut Blobs<H>),
    (branch, unborn): (&[u8], bool),
    short: &[u8],
    title: &[u8],
    old: Option<Id<H>>,
    tree: Id<H>,
) -> Result<()> {
    blobs.spans.sort_unstable_by_key(|entry| entry.0);
    let mut reader = objects.reader();
    let mut line = Vec::new();
    line.push(b'[');
    line.extend_from_slice(branch.strip_prefix(b"refs/heads/").unwrap_or(b"detached HEAD"));
    if unborn {
        line.extend_from_slice(b" (root-commit)");
    }
    line.push(b' ');
    line.extend_from_slice(short);
    line.extend_from_slice(b"] ");
    line.extend_from_slice(title);
    line.push(b'\n');
    let mut workspace = Workspace::default();
    let mut stat = ShortStat::default();
    let mut before = Vec::new();
    let mut after = Vec::new();
    let mut modes = Vec::new();
    tree_to_tree(&Trees::new(objects), old, Some(tree), |change| {
        before.clear();
        after.clear();
        if let Some(a) = change.before {
            content(&mut reader, a, &mut before)?;
        }
        let after = match change.after {
            Some(b)
                if b.mode != 0o160000
                    && let Some(bytes) = blobs.get(b.id) =>
            {
                bytes
            }
            Some(b) => {
                content(&mut reader, b, &mut after)?;
                after.as_slice()
            }
            None => &[],
        };
        let mut added = 0usize;
        let mut deleted = 0usize;
        if is_binary(&before) || is_binary(after) {
            stat.record(Stat::Binary { old: before.len(), new: after.len() });
        } else if (before.is_empty() || before.ends_with(b"\n"))
            && let Some(tail) = after.strip_prefix(before.as_slice())
        {
            // Complete unchanged lines followed by an append need no edit graph.
            let added =
                memchr::memchr_iter(b'\n', tail).count() + usize::from(!tail.is_empty() && !tail.ends_with(b"\n"));
            stat.record(Stat::Text { added, deleted: 0 });
        } else {
            for edit in workspace.diff(&before, after, Options::default()) {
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
