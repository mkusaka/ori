use crate::{output_error, show::Trees};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::{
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
    limit: u64,
) -> Result<bool> {
    if item.mode == 0o160000 {
        writeln!(out, "Subproject commit {}", item.id).map_err(output_error)?;
        return Ok(true);
    }
    // Like diff_populate_filespec, stop at the header for oversized binary stats.
    let mut oversized = false;
    let result = objects.display(&item.id, out, |_, kind, size| {
        if kind != ObjectKind::Blob {
            return Err(Error::corrupt("expected commit summary blob"));
        }
        if size > limit {
            oversized = true;
            return Err(Error::unsupported("blob exceeds shortstat limit"));
        }
        Ok(())
    });
    if oversized {
        return Ok(false);
    }
    result.map(|_| true)
}

// Amending the root still diffs against an empty tree, but HEAD was not
// unborn. Only a first commit gets the root-commit label.
pub(crate) fn print_configured<H: HashKind>(
    out: &mut dyn Write,
    (objects, blobs): (&ObjectStore<H>, &mut Blobs<H>),
    (branch, unborn, quote, limit): (&[u8], bool, bool, usize),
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
    let mut queue = crate::diff_tree::queue::Queue::default();
    tree_to_tree(&Trees::new(objects), old, Some(tree), |change| {
        queue.add(change, false);
        Ok(())
    })?;
    queue.detect(objects, crate::diff_tree::options::Detection::Renames, 0, limit)?;
    for pair in &queue.pairs {
        before.clear();
        after.clear();
        // Index writes currently reject a non-default core.bigFileThreshold.
        const LIMIT: u64 = 512 << 20;
        if pair.old.mode != 0 && !content(&mut reader, pair.old, &mut before, LIMIT)? {
            stat.files = stat.files.saturating_add(1);
            continue;
        }
        let after = match (pair.new.mode != 0).then_some(pair.new) {
            Some(b)
                if b.mode != 0o160000
                    && let Some(bytes) = blobs.get(b.id) =>
            {
                bytes
            }
            Some(b) => {
                if !content(&mut reader, b, &mut after, LIMIT)? {
                    stat.files = stat.files.saturating_add(1);
                    continue;
                }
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
    }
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
        crate::merge::stat::summary(&queue, &mut line, quote)?;
    }
    out.write_all(&line).map_err(output_error)
}

#[test]
fn summary_stops_at_blob_limit() -> Result<()> {
    let root = crate::effects::claim::Claimed::scratch(None)?;
    let store = ObjectStore::<fori_core::Sha1>::open(root.path(), &Default::default())?;
    let id = store.write(ObjectKind::Blob, b"line\n")?;
    let item = fori_diff::Item { id, mode: 0o100644 };
    let mut buf = Vec::new();
    assert!(!content(&mut store.reader(), item, &mut buf, 4)?);
    assert!(buf.is_empty());
    assert!(content(&mut store.reader(), item, &mut buf, 5)?);
    assert_eq!(buf, b"line\n");
    Ok(())
}
