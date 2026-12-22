//! The modification times of the objects in cruft packs. Ported from
//! pack-mtimes.c.

use crate::bswap::get_be32;
use crate::hash::HashAlgo;
use crate::mmap::Mmap;
use crate::object_file::git_open;
use crate::packfile::PackedGit;
use crate::usage::b;
use crate::wrapper::{close, fstat};

pub const MTIMES_SIGNATURE: u32 = 0x4d54_4d45; // "MTME"
pub const MTIMES_VERSION: u32 = 1;

const MTIMES_HEADER_SIZE: usize = 12;

fn load_pack_mtimes_file(mtimes_file: &[u8], num_objects: u32) -> Option<Mmap> {
    let name = b(mtimes_file);
    let fd = git_open(mtimes_file);
    if fd < 0 {
        return None;
    }
    let Some(st) = fstat(fd) else {
        error_errno!("failed to read {}", name);
        close(fd);
        return None;
    };
    let mtimes_size = st.st_size as usize;
    if mtimes_size < MTIMES_HEADER_SIZE {
        error!("mtimes file {} is too small", name);
        close(fd);
        return None;
    }
    let data = Mmap::map_or_die(fd, 0, mtimes_size);
    close(fd);

    let [signature, version, hash_id] = [0, 4, 8].map(|pos| get_be32(&data, pos));
    if signature != MTIMES_SIGNATURE {
        error!("mtimes file {} has unknown signature", name);
        return None;
    }
    if version != MTIMES_VERSION {
        error!("mtimes file {} has unsupported version {}", name, version);
        return None;
    }
    let algo = match hash_id {
        1 => HashAlgo::Sha1,
        2 => HashAlgo::Sha256,
        _ => {
            error!("mtimes file {} has unsupported hash id {}", name, hash_id);
            return None;
        }
    };
    if mtimes_size != MTIMES_HEADER_SIZE + 4 * num_objects as usize + 2 * algo.rawsz() {
        error!("mtimes file {} is corrupt", name);
        return None;
    }
    Some(data)
}

impl PackedGit {
    /// `load_pack_mtimes()`: does nothing if this is not a cruft pack. False on
    /// failure.
    pub fn load_pack_mtimes(&self) -> bool {
        if !self.is_cruft.get() || self.mtimes_map.borrow().is_some() {
            return true;
        }
        if !self.open_pack_index() {
            return false;
        }
        let map = load_pack_mtimes_file(&self.sibling_path(".mtimes"), self.num_objects.get());
        let ok = map.is_some();
        *self.mtimes_map.borrow_mut() = map;
        ok
    }

    /// `nth_packed_mtime()`: `pos` is a position in the index.
    pub fn nth_packed_mtime(&self, pos: u32) -> u32 {
        let map = self.mtimes_map.borrow();
        let Some(map) = map.as_deref() else {
            BUG!("pack .mtimes file not loaded for {}", b(&self.pack_name));
        };
        if self.num_objects.get() <= pos {
            BUG!("pack .mtimes out-of-bounds ({} vs {})", pos, self.num_objects.get());
        }
        get_be32(map, MTIMES_HEADER_SIZE + 4 * pos as usize)
    }
}
