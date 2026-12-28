//! Removing loose objects that are also in packs. Ported from prune-packed.c.

use crate::object_file::for_each_loose_file_in_source;
use crate::packfile::has_object_pack;
use crate::progress::start_delayed_progress;
use crate::repository::Repository;
use crate::usage::b;
use crate::wrapper::{rmdir, unlink_or_warn};

pub(crate) mod decision;

pub const PRUNE_PACKED_DRY_RUN: u32 = 1;
pub const PRUNE_PACKED_VERBOSE: u32 = 2;

pub fn prune_packed_objects(r: &'static Repository, opts: u32) {
    let mut progress =
        (opts & PRUNE_PACKED_VERBOSE != 0).then(|| start_delayed_progress(r, tr!("Removing duplicate objects"), 256));
    let dry_run = opts & PRUNE_PACKED_DRY_RUN != 0;
    for_each_loose_file_in_source(
        r.objects().source(),
        Some(&mut |oid, path| {
            match decision::duplicate(has_object_pack(r, oid), dry_run) {
                decision::Action::Keep => {}
                decision::Action::Show => {
                    printf!("rm -f {}\n", b(path));
                }
                decision::Action::Delete => {
                    unlink_or_warn(path);
                }
            }
            0
        }),
        None,
        Some(&mut |nr, path| {
            if let Some(progress) = &mut progress {
                progress.display(u64::from(nr) + 1);
            }
            if !dry_run {
                rmdir(path);
            }
            0
        }),
    );
    // Ensure we show 100% before finishing progress
    if let Some(mut progress) = progress {
        progress.display(256);
        progress.stop();
    }
}
