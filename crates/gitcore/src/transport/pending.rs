//! What bundle.c offers to transports, until it is ported. To be replaced by
//! the real functions.

use crate::hash::{HashAlgo, ObjectId};
use crate::repository::Repository;
use crate::stdio::Stream;
use crate::usage::b;
use crate::wrapper::fopen_read;

pub(crate) const VERIFY_BUNDLE_QUIET: u32 = 1 << 1;
pub(crate) const VERIFY_BUNDLE_FSCK: u32 = 1 << 2;

/// `struct bundle_header`, as far as transports use it.
pub(crate) struct BundleHeader {
    pub references: Vec<(Vec<u8>, ObjectId)>,
    pub hash_algo: HashAlgo,
    /// Whether `filter.choice` says anything.
    pub has_filter: bool,
}

/// Tells files that cannot be bundles from those that need a look at the header.
pub(crate) fn is_bundle(path: &[u8]) -> bool {
    let first_line = |mut fp: Stream| {
        let mut line = Vec::new();
        fp.read_until(b'\n', &mut line);
        line
    };
    if !matches!(&fopen_read(path).map(first_line).unwrap_or_default()[..], b"# v2 git bundle\n" | b"# v3 git bundle\n")
    {
        return false;
    }
    die!("not ported: checking the header of the bundle '{}'", b(path));
}

/// The descriptor behind the header, and the header.
pub(crate) fn read_bundle_header(path: &[u8]) -> Option<(i32, BundleHeader)> {
    die!("not ported: reading the header of the bundle '{}'", b(path));
}

/// Closes `bundle_fd`. Returns 0 upon success.
pub(crate) fn unbundle(
    _r: &'static Repository,
    _header: &BundleHeader,
    _bundle_fd: i32,
    _extra_index_pack_args: &[Vec<u8>],
    _flags: u32,
    _fsck_msg_types: &[u8],
) -> i32 {
    die!("not ported: unpacking a bundle");
}
