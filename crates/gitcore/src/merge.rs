//! Helpers of the commands that merge. Ported from merge.c.

use crate::alloc::CommitRef;
use crate::convert::CheckoutMetadata;
use crate::hash::ObjectId;
use crate::lockfile::{LOCK_REPORT_ON_ERROR, LockFile};
use crate::read_cache::{COMMIT_LOCK, REFRESH_QUIET};
use crate::repository::{Repository, git_path_merge_labels};
use crate::run_command::{ChildProcess, run_command};
use crate::strbuf;
use crate::tree::parse_tree_indirect;
use crate::tree_walk::TreeDesc;
use crate::unpack_trees::{
    UnpackTreesOptions, clear_unpack_trees_porcelain, setup_unpack_trees_porcelain, twoway_merge, unpack_trees,
};
use crate::usage::b;
use crate::wrapper::{fopen_read, fopen_write, warn_on_fopen_errors};

/// Runs `git merge-<strategy>` and returns its exit code. The empty tree stands
/// for a missing commit, like the parent of a root commit that is picked.
pub fn try_merge_command(
    r: &'static Repository,
    strategy: &[u8],
    xopts: &[Vec<u8>],
    common: &[Option<CommitRef>],
    head_arg: &[u8],
    remotes: &[Option<CommitRef>],
) -> i32 {
    let mut cmd = ChildProcess { git_cmd: true, ..Default::default() };
    let empty_tree = *r.hash_algo().empty_tree();
    let name = |c: &Option<CommitRef>| c.map_or(empty_tree, |c| c.object.oid).to_string().into_bytes();
    cmd.args.push([b"merge-", strategy].concat());
    cmd.args.extend(xopts.iter().map(|x| [b"--", &x[..]].concat()));
    cmd.args.extend(common.iter().map(name));
    cmd.args.extend([b"--".to_vec(), head_arg.to_vec()]);
    cmd.args.extend(remotes.iter().map(name));
    let ret = run_command(&mut cmd);

    r.index().discard();
    r.read_index();
    r.index().resolve_undo_clear();
    ret
}

pub fn checkout_fast_forward(
    r: &'static Repository,
    head: &ObjectId,
    remote: &ObjectId,
    overwrite_ignore: bool,
) -> i32 {
    r.index().refresh(REFRESH_QUIET, None, None, None);
    let mut lock_file = LockFile::new();
    if r.hold_locked_index(&mut lock_file, LOCK_REPORT_ON_ERROR) < 0 {
        return -1;
    }
    let trees = || {
        let head = parse_tree_indirect(r, head)?;
        let remote = parse_tree_indirect(r, remote)?;
        let head = (head.parse(r) >= 0).then(|| head.buffer())??;
        Some((head, (remote.parse(r) >= 0).then(|| remote.buffer())??))
    };
    let Some((head_buf, remote_buf)) = trees() else {
        lock_file.rollback();
        return -1;
    };
    let t = [TreeDesc::new(r.hash_algo(), &head_buf), TreeDesc::new(r.hash_algo(), &remote_buf)];

    let mut opts = UnpackTreesOptions::new(r.index());
    opts.preserve_ignored = !overwrite_ignore;
    opts.head_idx = 1;
    opts.dst_index = Some(r.index());
    opts.update = true;
    opts.verbose_update = true;
    opts.merge = true;
    opts.func = Some(Box::new(twoway_merge));
    opts.meta = CheckoutMetadata::new(None, Some(remote), None);
    setup_unpack_trees_porcelain(&mut opts, "merge");
    let failed = unpack_trees(&t, &opts) != 0;
    clear_unpack_trees_porcelain(&mut opts);
    if failed {
        lock_file.rollback();
        return -1;
    }
    if !r.index().write_locked(&mut lock_file, COMMIT_LOCK) {
        return error!("unable to write new index file");
    }
    0
}

/// Remembers the names of the merge base and of the two sides, which are used in
/// conflict markers.
pub fn write_merge_labels(r: &'static Repository, labels: &[Vec<u8>; 3]) -> i32 {
    let path = git_path_merge_labels(r);
    let Some(mut f) = fopen_write(path, libc::O_TRUNC) else {
        warn_on_fopen_errors(path);
        return -1;
    };
    for label in labels {
        f.write(label);
        f.putc(b'\n');
    }
    if f.close() { 0 } else { error_errno!(raw "could not write '{}'", b(path)) }
}

/// The names of the merge base and of the two sides, if known.
pub fn read_merge_labels(r: &'static Repository) -> Option<[Vec<u8>; 3]> {
    let mut fp = fopen_read(git_path_merge_labels(r))?;
    let mut labels = [const { Vec::new() }; 3];
    // We ignore any trailing lines
    labels
        .iter_mut()
        .all(|label| strbuf::getline(label, &mut fp))
        .then(|| labels.map(|l| strbuf::until_nul(&l).to_vec()))
}
