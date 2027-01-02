//! A sorted sequence of top-level path components and digests of their index rows.
use fori_core::{FileDigest, HashKind, Sha256};
use fori_index::Image;
use fori_work::watch_root;

type Digest = <Sha256 as HashKind>::File;

// Include the slash in a directory key: `a`, `a-`, and `a/` may be
// interleaved, but every row under `a/` is consecutive in the index.
pub(super) fn build<H: HashKind>(index: &Image<H>, limit: usize) -> Option<Vec<u8>> {
    let _region = fori_core::trace::region("watch", "index_summary");
    let mut out = Vec::new();
    let mut key = &b""[..];
    let mut digest = Digest::default();
    let append = |out: &mut Vec<u8>, name: &[u8], digest: Digest| {
        if !name.is_empty() {
            if out.len().checked_add(name.len() + 36)? > limit {
                return None;
            }
            out.extend_from_slice(&u32::try_from(name.len()).ok()?.to_be_bytes());
            out.extend_from_slice(name);
            out.extend_from_slice(digest.finish().as_bytes());
        }
        Some(())
    };
    for slot in index.slots() {
        let (path, fixed) = index.evidence_row(slot).ok()?;
        let n = watch_root(path).len();
        let next = &path[..(n + 1).min(path.len())];
        if key != next {
            append(&mut out, key, std::mem::take(&mut digest))?;
            key = next;
        }
        digest.update(&u32::try_from(path.len()).ok()?.to_be_bytes());
        digest.update(path);
        digest.update(fixed);
    }
    append(&mut out, key, digest)?;
    Some(out)
}

fn next<'a>(input: &mut &'a [u8]) -> Option<Option<(&'a [u8], &'a [u8])>> {
    if input.is_empty() {
        return Some(None);
    }
    let (header, rest) = input.split_at_checked(4)?;
    let (key, rest) = rest.split_at_checked(u32::from_be_bytes(header.try_into().ok()?) as usize)?;
    let (digest, rest) = rest.split_at_checked(32)?;
    *input = rest;
    Some(Some((key, digest)))
}

pub(super) fn changes(mut a: &[u8], mut b: &[u8], mut include: impl FnMut(&[u8]) -> Option<()>) -> Option<()> {
    let (mut left, mut right) = (next(&mut a)?, next(&mut b)?);
    while left.is_some() || right.is_some() {
        if left == right {
            (left, right) = (next(&mut a)?, next(&mut b)?);
        } else if let Some((key, _)) = left
            && right.is_none_or(|r| key <= r.0)
        {
            include(key)?;
            left = next(&mut a)?;
        } else if let Some((key, _)) = right {
            include(key)?;
            right = next(&mut b)?;
        }
    }
    Some(())
}
