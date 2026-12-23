//! The result of a trivial merge for one file. Ported from merge-blobs.c.

use crate::hash::ObjectId;
use crate::merge_ll::{LlMergeFile, LlMergeOptions, LlMergeResult, ll_merge};
use crate::object::ObjectType;
use crate::read_cache::IndexState;
use crate::repository::Repository;
use crate::usage::b;

fn fill_mmfile_blob(r: &'static Repository, oid: &ObjectId) -> Option<Vec<u8>> {
    r.objects().read_object(oid).filter(|(ty, _)| *ty == ObjectType::Blob).map(|(_, buf)| buf)
}

fn three_way_filemerge(istate: &IndexState, path: &[u8], [base, our, their]: [Vec<u8>; 3]) -> Option<Vec<u8>> {
    // This function is only used by cmd_merge_tree, which
    // does not respect the merge.conflictstyle option.
    // There is no need to worry about a label for the
    // common ancestor.
    let (merge_status, res) = ll_merge(
        path,
        LlMergeFile { content: base, label: None },
        LlMergeFile { content: our, label: Some(b".our") },
        LlMergeFile { content: their, label: Some(b".their") },
        Some(istate),
        &LlMergeOptions::default(),
    );
    match merge_status {
        LlMergeResult::Error => return None,
        LlMergeResult::BinaryConflict => {
            warning!("Cannot merge binary files: {} ({} vs. {})", b(path), ".our", ".their");
        }
        _ => {}
    }
    Some(res)
}

pub fn merge_blobs(
    r: &'static Repository,
    path: &[u8],
    base: Option<&ObjectId>,
    our: Option<&ObjectId>,
    their: Option<&ObjectId>,
) -> Option<Vec<u8>> {
    // Removed in either branch?
    //
    // NOTE! This depends on the caller having done the
    // proper warning about removing a file that got
    // modified in the other branch!
    let (Some(our), Some(their)) = (our, their) else {
        if base.is_some() {
            return None;
        }
        return r.objects().read_object(our.or(their)?).map(|(_, buf)| buf);
    };

    let f1 = fill_mmfile_blob(r, our)?;
    let f2 = fill_mmfile_blob(r, their)?;
    let common = match base {
        Some(base) => fill_mmfile_blob(r, base)?,
        None => Vec::new(),
    };
    three_way_filemerge(&r.index(), path, [common, f1, f2])
}
