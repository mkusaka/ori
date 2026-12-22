//! Reachability bitmaps. To be ported from pack-bitmap.c; only the verification
//! of the files' checksums exists.

use crate::csum_file::hashfile_checksum_valid;
use crate::hash::HashAlgo;
use crate::midx::{MIDX_EXT_BITMAP, MultiPackIndex};
use crate::mmap::Mmap;
use crate::object_file::git_open;
use crate::odb::source::OdbSource;
use crate::odb::source_packed::OdbSourcePacked;
use crate::packfile::PackedGit;
use crate::usage::b;
use crate::wrapper::{access, close, fstat};

/// `midx_bitmap_filename()`
pub fn midx_bitmap_filename(midx: &MultiPackIndex) -> Vec<u8> {
    midx.sibling_path(MIDX_EXT_BITMAP)
}

/// `pack_bitmap_filename()`
pub fn pack_bitmap_filename(p: &PackedGit) -> Vec<u8> {
    p.sibling_path(".bitmap")
}

/// Whether the multi-pack index has a usable bitmap.
pub fn midx_bitmap_exists(midx: &MultiPackIndex) -> bool {
    let name = midx_bitmap_filename(midx);
    if access(&name, libc::F_OK) != 0 {
        return false;
    }
    die!("not ported: reading the bitmap file {}", b(&name));
}

fn verify_bitmap_file(algo: HashAlgo, name: &[u8]) -> bool {
    let fd = git_open(name);
    // It is OK to not have the file.
    if fd < 0 {
        return true;
    }
    let Some(st) = fstat(fd) else {
        close(fd);
        return true;
    };
    let data = Mmap::map_or_die(fd, 0, st.st_size as usize);
    close(fd);
    if !hashfile_checksum_valid(algo, &data) {
        error!("bitmap file '{}' has invalid checksum", b(name));
        return false;
    }
    true
}

/// `verify_bitmap_files()`: whether all bitmap files of the source are intact.
pub fn verify_bitmap_files(source: &'static OdbSourcePacked) -> bool {
    let algo = source.base().odb.repo.hash_algo();
    let mut ok = true;
    if let Some(m) = source.get_multi_pack_index() {
        ok &= verify_bitmap_file(algo, &midx_bitmap_filename(&m));
    }
    for p in source.get_packs() {
        ok &= verify_bitmap_file(algo, &pack_bitmap_filename(p));
    }
    ok
}
