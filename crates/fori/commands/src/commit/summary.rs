use crate::{output_error, show::Trees};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::{
    ReadTrees,
    text::{Options, ShortStat, Stat, Workspace, is_binary},
    tree_to_tree,
};
use fori_odb::{Batch, Body, ObjectStore, Reader};
use std::io::Write;

// Retain newly built trees and freshly cleaned blobs within one byte budget.
// Hooks may replace the index, so reuse only by the final object ID.
#[derive(Default)]
pub(crate) struct Bodies<H: HashKind> {
    data: Vec<u8>,
    spans: Vec<(Id<H>, std::ops::Range<usize>)>,
}
impl<H: HashKind> Bodies<H> {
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

struct SummaryTrees<'a, H: HashKind> {
    store: Trees<'a, H>,
    bodies: &'a Bodies<H>,
}

impl<H: HashKind> ReadTrees<H> for SummaryTrees<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if let Some(bytes) = self.bodies.get(id) {
            out.clear();
            out.extend_from_slice(bytes);
            Ok(())
        } else {
            self.store.read_tree(id, out)
        }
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

fn stored_blob<H: HashKind>(item: fori_diff::Item<H>, blobs: &Bodies<H>) -> bool {
    item.mode != 0 && item.mode != 0o160000 && blobs.get(item.id).is_none()
}

fn body<'a, H: HashKind>(
    reader: &mut Reader<'_, H>,
    item: fori_diff::Item<H>,
    blobs: &'a Bodies<H>,
    cached: Option<Result<Body<'a, H>>>,
    scratch: &'a mut Vec<u8>,
) -> Result<Option<&'a [u8]>> {
    // Index writes currently reject a non-default core.bigFileThreshold.
    const LIMIT: u64 = 512 << 20;
    if item.mode == 0 {
        return Ok(Some(b""));
    }
    if item.mode != 0o160000
        && let Some(data) = blobs.get(item.id)
    {
        return Ok(Some(data));
    }
    match cached.transpose()? {
        Some(Body::Bytes(ObjectKind::Blob, bytes)) => Ok(Some(bytes)),
        Some(Body::Stream(_)) | None => {
            scratch.clear();
            Ok(content(reader, item, scratch, LIMIT)?.then_some(scratch.as_slice()))
        }
        _ => Err(Error::corrupt("expected commit summary blob")),
    }
}

// Amending the root still diffs against an empty tree, but HEAD was not
// unborn. Only a first commit gets the root-commit label.
pub(crate) fn print_configured<H: HashKind>(
    out: &mut dyn Write,
    (objects, blobs): (&ObjectStore<H>, &mut Bodies<H>),
    (branch, unborn, quote, limit): (&[u8], bool, bool, usize),
    short: &[u8],
    title: &[u8],
    old: Option<Id<H>>,
    tree: Id<H>,
) -> Result<()> {
    blobs.spans.sort_unstable_by_key(|entry| entry.0);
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
    let trees = SummaryTrees { store: Trees::new(objects), bodies: blobs };
    let tree_phase = fori_core::trace::region("commit", "summary-trees");
    tree_to_tree(&trees, old, Some(tree), |change| {
        queue.add(change, false);
        Ok(())
    })?;
    drop(tree_phase);
    queue.detect(objects, crate::diff_tree::options::Detection::Renames, 0, limit)?;
    let mut reader = trees.store.take_reader()?;
    let mut page = Batch::new(4 << 20);
    let mut ids = Vec::new();
    for group in queue.pairs.chunks(32) {
        ids.clear();
        let phase = fori_core::trace::region("commit", "summary-objects");
        for item in group.iter().flat_map(|p| [p.old, p.new]) {
            if stored_blob(item, blobs) {
                ids.push(item.id);
            }
        }
        let mut cached = (ids.len() > 2).then(|| reader.read_into(&ids, &mut page));
        drop(phase);
        for pair in group {
            // Consume both ordinals even if an oversized old blob elides the new side.
            let mut take = |item| cached.as_mut().filter(|_| stored_blob(item, blobs)).and_then(Iterator::next);
            let old = take(pair.old);
            let new = take(pair.new);
            let Some(before) = body(&mut reader, pair.old, blobs, old, &mut before)? else {
                stat.files = stat.files.saturating_add(1);
                continue;
            };
            let Some(after) = body(&mut reader, pair.new, blobs, new, &mut after)? else {
                stat.files = stat.files.saturating_add(1);
                continue;
            };
            let mut added = 0usize;
            let mut deleted = 0usize;
            if is_binary(before) || is_binary(after) {
                stat.record(Stat::Binary { old: before.len(), new: after.len() });
            } else if (before.is_empty() || before.ends_with(b"\n"))
                && let Some(tail) = after.strip_prefix(before)
            {
                // Complete unchanged lines followed by an append need no edit graph.
                let added =
                    memchr::memchr_iter(b'\n', tail).count() + usize::from(!tail.is_empty() && !tail.ends_with(b"\n"));
                stat.record(Stat::Text { added, deleted: 0 });
            } else {
                for edit in workspace.diff(before, after, Options::default()) {
                    added = added.saturating_add(edit.new.len());
                    deleted = deleted.saturating_add(edit.old.len());
                }
                stat.record(Stat::Text { added, deleted });
            }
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
fn summary_trees_reuse_only_the_requested_object_id() -> Result<()> {
    let root = crate::effects::claim::Claimed::scratch(None)?;
    let store = ObjectStore::<fori_core::Sha1>::open(root.path(), &Default::default())?;
    let mut data = b"100644 file\0".to_vec();
    data.extend_from_slice(fori_core::hash_object::<fori_core::Sha1>(ObjectKind::Blob, b"draft")?.as_bytes());
    let draft = fori_core::hash_object(ObjectKind::Tree, &data)?;
    let other = store.write(ObjectKind::Tree, b"")?;
    let mut bodies = Bodies::default();
    bodies.remember(draft, &data);
    let trees = SummaryTrees { store: Trees::new(&store), bodies: &bodies };
    let mut out = Vec::new();
    trees.read_tree(draft, &mut out)?;
    assert_eq!(out, data);
    trees.read_tree(other, &mut out)?;
    assert!(out.is_empty());
    Ok(())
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
