//! Writing packs and the files next to them. Ported from pack-write.c and
//! pack.h.

use crate::chunk_format::oid_version;
use crate::csum_file::{CSUM_CLOSE, CSUM_FSYNC, CSUM_HASH_IN_STREAM, Hashfile};
use crate::environment::{FSYNC_COMPONENT_PACK, FSYNC_COMPONENT_PACK_METADATA};
use crate::hash::{HashAlgo, HashCtx, ObjectId};
use crate::object_file::finalize_object_file;
use crate::odb::source::OdbSource;
use crate::pack_mtimes::{MTIMES_SIGNATURE, MTIMES_VERSION};
use crate::pack_revindex::{RIDX_SIGNATURE, RIDX_VERSION};
use crate::packfile::{PACK_IDX_SIGNATURE, PACK_SIGNATURE, PACK_VERSION};
use crate::path::adjust_shared_perm;
use crate::qsort::qsort_by;
use crate::repository::Repository;
use crate::usage::{b, errno};
use crate::wrapper::{read_in_full, stat, unlink, xfopen_write, xopen, xread};
use crate::write_or_die::{fsync_component_or_die, write_or_die};

/// Verify only, do not write the idx file.
pub const WRITE_IDX_VERIFY: u32 = 0o1;
pub const WRITE_IDX_STRICT: u32 = 0o2;
pub const WRITE_REV: u32 = 0o4;
pub const WRITE_REV_VERIFY: u32 = 0o10;
pub const WRITE_MTIMES: u32 = 0o20;

pub const DEFAULT_DELTA_BASE_CACHE_LIMIT: usize = 96 * 1024 * 1024;

/// The most that [`encode_in_pack_object_header`] returns for sizes up to 2^67.
pub const MAX_PACK_OBJECT_HEADER: usize = 10;

/// `struct pack_idx_option`
#[derive(Clone, Debug)]
pub struct PackIdxOption {
    pub flags: u32,
    pub version: u32,
    pub off32_limit: u32,
    /// Sorted list of offsets that would fit within `off32_limit` but need to be
    /// written out as 64-bit entity for byte-for-byte verification.
    pub anomaly: Vec<u32>,
    pub delta_base_cache_limit: usize,
}

impl Default for PackIdxOption {
    /// `reset_pack_idx_option()`
    fn default() -> PackIdxOption {
        PackIdxOption {
            flags: 0,
            version: 2,
            off32_limit: 0x7fff_ffff,
            anomaly: Vec::new(),
            delta_base_cache_limit: DEFAULT_DELTA_BASE_CACHE_LIMIT,
        }
    }
}

impl PackIdxOption {
    fn need_large_offset(&self, offset: i64) -> bool {
        offset >> 31 != 0
            || i64::from(self.off32_limit) < offset
            || self.anomaly.binary_search(&(offset as u32)).is_ok()
    }
}

/// `struct pack_idx_entry`: what the index says about an object.
#[derive(Clone, Copy, Debug)]
pub struct PackIdxEntry {
    pub oid: ObjectId,
    pub crc32: u32,
    pub offset: i64,
}

impl AsRef<PackIdxEntry> for PackIdxEntry {
    fn as_ref(&self) -> &PackIdxEntry {
        self
    }
}

/// Creates the file, or a temporary one in the pack directory.
fn create(r: &'static Repository, name: Option<&[u8]>, pattern: &str) -> (i32, Vec<u8>) {
    match name {
        None => r.objects().mkstemp(pattern),
        Some(name) => {
            unlink(name);
            (xopen(name, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY, 0o600), name.to_vec())
        }
    }
}

/// `write_idx_file()`: `hash` is the one at the end of the pack. The objects will
/// be sorted by name on exit. Returns the name of the index, which is a
/// temporary file if none is given.
pub fn write_idx_file<E: AsRef<PackIdxEntry>>(
    r: &'static Repository,
    index_name: Option<&[u8]>,
    objects: &mut [&E],
    opts: &PackIdxOption,
    hash: &ObjectId,
) -> Vec<u8> {
    let last_obj_offset = objects.iter().map(|e| (**e).as_ref().offset).max().unwrap_or(0);
    qsort_by(objects, |a, b| (**a).as_ref().oid.cmp(&(**b).as_ref().oid));
    let entries = || objects.iter().map(|e| (**e).as_ref());

    let verify = opts.flags & WRITE_IDX_VERIFY != 0;
    let (mut f, index_name) = if verify {
        let name = index_name.expect("the index to be verified has a name");
        (Hashfile::check(r.hash_algo(), name), name.to_vec())
    } else {
        let (fd, name) = create(r, index_name, "pack/tmp_idx_XXXXXX");
        (Hashfile::new(r.hash_algo(), fd, &name), name)
    };

    // if last object's offset is >= 2^31 we should use index V2
    let index_version = if opts.need_large_offset(last_obj_offset) { 2 } else { opts.version };

    // index versions 2 and above need a header
    if index_version >= 2 {
        f.write_be32(PACK_IDX_SIGNATURE);
        f.write_be32(index_version);
    }

    // Write the first-level table (the list is sorted,
    // but we use a 256-entry lookup to be able to avoid
    // having to do eight extra binary search iterations).
    let mut next = 0;
    for i in 0..=255u8 {
        next += objects[next..].iter().take_while(|e| (***e).as_ref().oid.raw()[0] == i).count();
        f.write_be32(next as u32);
    }

    // Write the actual SHA1 entries..
    let mut previous: Option<&ObjectId> = None;
    for obj in entries() {
        if index_version < 2 {
            f.write_be32(obj.offset as u32);
        }
        f.write(obj.oid.raw());
        if opts.flags & WRITE_IDX_STRICT != 0 && previous == Some(&obj.oid) {
            die!("The same object {} appears twice in the pack", obj.oid);
        }
        previous = Some(&obj.oid);
    }

    if index_version >= 2 {
        // write the crc32 table
        for obj in entries() {
            f.write_be32(obj.crc32);
        }

        // write the 32-bit offset table
        let mut nr_large_offset = 0;
        for obj in entries() {
            f.write_be32(if opts.need_large_offset(obj.offset) {
                nr_large_offset += 1;
                0x8000_0000 | (nr_large_offset - 1)
            } else {
                obj.offset as u32
            });
        }

        // write the large offset table
        for obj in entries().filter(|obj| opts.need_large_offset(obj.offset)) {
            f.write_be64(obj.offset as u64);
        }
    }

    f.write(hash.raw());
    let sync = if verify { 0 } else { CSUM_FSYNC };
    f.finalize(FSYNC_COMPONENT_PACK_METADATA, CSUM_HASH_IN_STREAM | CSUM_CLOSE | sync);
    index_name
}

/// `write_rev_file()`: `objects` are in index order, as after
/// [`write_idx_file`]. `None` if the flags ask neither for writing nor for
/// verification, or if there is nothing to be verified.
pub fn write_rev_file<E: AsRef<PackIdxEntry>>(
    r: &'static Repository,
    rev_name: Option<&[u8]>,
    objects: &[&E],
    hash: &ObjectId,
    flags: u32,
) -> Option<Vec<u8>> {
    if flags & (WRITE_REV | WRITE_REV_VERIFY) == 0 {
        return None;
    }
    let mut pack_order: Vec<u32> = (0..objects.len() as u32).collect();
    pack_order.sort_by_key(|&i| objects[i as usize].as_ref().offset);
    write_rev_file_order(r, rev_name, &pack_order, hash, flags)
}

/// `write_rev_file_order()`
pub fn write_rev_file_order(
    r: &'static Repository,
    rev_name: Option<&[u8]>,
    pack_order: &[u32],
    hash: &ObjectId,
    flags: u32,
) -> Option<Vec<u8>> {
    let algo = r.hash_algo();
    if flags & WRITE_REV != 0 && flags & WRITE_REV_VERIFY != 0 {
        die!("cannot both write and verify reverse index");
    }
    let (mut f, path) = if flags & WRITE_REV != 0 {
        let (fd, path) = create(r, rev_name, "pack/tmp_rev_XXXXXX");
        (Hashfile::new(algo, fd, &path), path)
    } else if flags & WRITE_REV_VERIFY != 0 {
        let name = rev_name.expect("the reverse index to be verified has a name");
        if stat(name).is_none() {
            if errno() == libc::ENOENT {
                // .rev files are optional
                return None;
            }
            die_errno!("could not stat: {}", b(name));
        }
        (Hashfile::check(algo, name), name.to_vec())
    } else {
        return None;
    };

    f.write_be32(RIDX_SIGNATURE);
    f.write_be32(RIDX_VERSION);
    f.write_be32(u32::from(oid_version(algo)));
    for &pos in pack_order {
        f.write_be32(pos);
    }
    f.write(hash.raw());

    if adjust_shared_perm(r, &path) < 0 {
        die!("failed to make {} readable", b(&path));
    }
    // The flag that C tests is indeed the one for the index.
    let sync = if flags & WRITE_IDX_VERIFY != 0 { 0 } else { CSUM_FSYNC };
    f.finalize(FSYNC_COMPONENT_PACK_METADATA, CSUM_HASH_IN_STREAM | CSUM_CLOSE | sync);
    Some(path)
}

/// `write_mtimes_file()`: the objects must be in lexicographic (index) order.
fn write_mtimes_file(r: &'static Repository, mtimes: impl Iterator<Item = u32>, hash: &ObjectId) -> Vec<u8> {
    let (fd, name) = r.objects().mkstemp("pack/tmp_mtimes_XXXXXX");
    let mut f = Hashfile::new(r.hash_algo(), fd, &name);
    f.write_be32(MTIMES_SIGNATURE);
    f.write_be32(MTIMES_VERSION);
    f.write_be32(u32::from(oid_version(r.hash_algo())));
    for mtime in mtimes {
        f.write_be32(mtime);
    }
    f.write(hash.raw());

    if adjust_shared_perm(r, &name) < 0 {
        die!("failed to make {} readable", b(&name));
    }
    f.finalize(FSYNC_COMPONENT_PACK_METADATA, CSUM_HASH_IN_STREAM | CSUM_CLOSE | CSUM_FSYNC);
    name
}

fn pack_header(nr_entries: u32) -> [u8; 12] {
    let mut hdr = [0; 12];
    hdr[..4].copy_from_slice(&PACK_SIGNATURE.to_be_bytes());
    hdr[4..8].copy_from_slice(&PACK_VERSION.to_be_bytes());
    hdr[8..].copy_from_slice(&nr_entries.to_be_bytes());
    hdr
}

/// `write_pack_header()`: returns the size of the header.
pub fn write_pack_header(f: &mut Hashfile, nr_entries: u32) -> i64 {
    let hdr = pack_header(nr_entries);
    f.write(&hdr);
    hdr.len() as i64
}

fn rewind(fd: i32, pack_name: &[u8]) {
    // SAFETY: a plain system call.
    if unsafe { libc::lseek(fd, 0, libc::SEEK_SET) } != 0 {
        die_errno!("Failed seeking to start of '{}'", b(pack_name));
    }
}

/// `fixup_pack_header_footer()`: updates the pack header with `object_count`,
/// computes the new hash for the pack data associated to `pack_fd`, and writes
/// that hash at the end. The new hash is also returned.
///
/// With `partial`, the hash of the existing pack (without the header update) up
/// to the given offset is computed and validated against the given one. The hash
/// of the remaining data (i.e. from the offset to the end) is then computed and
/// returned as well.
pub fn fixup_pack_header_footer(
    algo: HashAlgo,
    pack_fd: i32,
    pack_name: &[u8],
    object_count: u32,
    partial: Option<(&ObjectId, i64)>,
) -> (ObjectId, Option<ObjectId>) {
    const BUF_SZ: usize = 8 * 1024;
    let (mut old_hash_ctx, mut new_hash_ctx) = (HashCtx::new(algo), HashCtx::new(algo));

    rewind(pack_fd, pack_name);
    let mut hdr = [0; 12];
    let read_result = read_in_full(pack_fd, &mut hdr);
    if read_result < 0 {
        die_errno!("Unable to reread header of '{}'", b(pack_name));
    } else if read_result as usize != hdr.len() {
        die_errno!("Unexpected short read for header of '{}'", b(pack_name));
    }
    rewind(pack_fd, pack_name);
    old_hash_ctx.update(hdr);
    hdr[8..].copy_from_slice(&object_count.to_be_bytes());
    new_hash_ctx.update(hdr);
    write_or_die(pack_fd, &hdr);
    let mut partial_pack_offset = partial.map_or(0, |(_, offset)| offset - hdr.len() as i64);

    let mut buf = vec![0; BUF_SZ];
    let mut aligned_sz = BUF_SZ - hdr.len();
    loop {
        let m = if partial.is_some() && partial_pack_offset < aligned_sz as i64 {
            partial_pack_offset as usize
        } else {
            aligned_sz
        };
        let n = xread(pack_fd, &mut buf[..m]);
        if n == 0 {
            break;
        }
        if n < 0 {
            die_errno!("Failed to checksum '{}'", b(pack_name));
        }
        let data = &buf[..n as usize];
        new_hash_ctx.update(data);

        aligned_sz -= data.len();
        if aligned_sz == 0 {
            aligned_sz = BUF_SZ;
        }

        let Some((partial_pack_hash, _)) = partial else { continue };
        old_hash_ctx.update(data);
        partial_pack_offset -= n as i64;
        if partial_pack_offset == 0 {
            if std::mem::replace(&mut old_hash_ctx, HashCtx::new(algo)).finish() != *partial_pack_hash {
                die!("Unexpected checksum for {} (disk corruption?)", b(pack_name));
            }
            // Now let's compute the SHA1 of the remainder of the
            // pack, which also means making partial_pack_offset
            // big enough not to matter anymore.
            partial_pack_offset = i64::MAX;
        }
    }

    let rest = partial.map(|_| old_hash_ctx.finish());
    let new_pack_hash = new_hash_ctx.finish();
    write_or_die(pack_fd, new_pack_hash.raw());
    fsync_component_or_die(FSYNC_COMPONENT_PACK, pack_fd, pack_name);
    (new_pack_hash, rest)
}

/// `read_index_pack_report()`: reads what git-index-pack(1) writes to its
/// standard output after the packfile is written. Returns the hexadecimal name
/// of the packfile, and whether a ".keep" file was written.
pub fn read_index_pack_report(r: &Repository, ip_out: i32) -> Option<(Vec<u8>, bool)> {
    // The first thing we expect from index-pack's output is
    // "pack\t<name>\n" or "keep\t<name>\n", where <name> is the hexadecimal
    // name of the packfile it has just written. The line is therefore five
    // bytes of prefix, `hexsz` bytes of name, and a trailing newline. A
    // "keep" prefix tells us that index-pack has also created the
    // corresponding ".keep" file.
    let mut line = vec![0; r.hash_algo().hexsz() + 6];
    if read_in_full(ip_out, &mut line) != line.len() as isize || line.pop() != Some(b'\n') {
        return None;
    }
    // C handles the name as a string.
    let name = |name: &[u8]| name.split(|&c| c == 0).next().unwrap_or_default().to_vec();
    if let Some(rest) = line.strip_prefix(b"pack\t") {
        Some((name(rest), false))
    } else {
        line.strip_prefix(b"keep\t").map(|rest| (name(rest), true))
    }
}

/// `index_pack_lockfile()`: `None` if the report is not well-formed, and
/// `Some(None)` if there is no ".keep" file.
pub fn index_pack_lockfile(source: &dyn OdbSource, ip_out: i32) -> Option<Option<Vec<u8>>> {
    let (pack_name, is_keep) = read_index_pack_report(source.base().odb.repo, ip_out)?;
    Some(is_keep.then(|| xstrfmt!("{}/pack/pack-{}.keep", b(source.base().path()), b(&pack_name))))
}

/// `encode_in_pack_object_header()`: `ty` is the raw type of the entry. Returns
/// the length.
///
/// The per-object header is a pretty dense thing, which is
///  - first byte: low four bits are "size", then three bits of "type",
///    and the high bit is "size continues".
///  - each byte afterwards: low seven bits are size continuation,
///    with the high bit being "size continues"
pub fn encode_in_pack_object_header(hdr: &mut [u8], ty: i32, mut size: u64) -> usize {
    if !(1..=7).contains(&ty) {
        die!("bad type {}", ty);
    }
    let mut n = 1;
    let mut c = (ty as u8) << 4 | (size & 15) as u8;
    size >>= 4;
    while size != 0 {
        if n == hdr.len() {
            die!("object size is too enormous to format");
        }
        hdr[n - 1] = c | 0x80;
        c = (size & 0x7f) as u8;
        size >>= 7;
        n += 1;
    }
    hdr[n - 1] = c;
    n
}

/// Deltas with relative base contain an additional encoding of the relative
/// offset for the delta base from this object's position in the pack.
pub fn encode_ofs_delta(mut ofs: i64, buf: &mut [u8; MAX_PACK_OBJECT_HEADER]) -> &[u8] {
    let mut pos = buf.len() - 1;
    buf[pos] = (ofs & 127) as u8;
    ofs >>= 7;
    while ofs != 0 {
        ofs -= 1;
        pos -= 1;
        buf[pos] = 128 | (ofs & 127) as u8;
        ofs >>= 7;
    }
    &buf[pos..]
}

/// `create_tmp_packfile()`: returns the file and its name.
pub fn create_tmp_packfile(r: &'static Repository) -> (Hashfile, Vec<u8>) {
    let (fd, name) = r.objects().mkstemp("pack/tmp_pack_XXXXXX");
    (Hashfile::new(r.hash_algo(), fd, &name), name)
}

fn rename_tmp_packfile(r: &'static Repository, name_prefix: &[u8], source: &[u8], ext: &str) {
    let name = pack_destination(name_prefix, ext);
    if finalize_object_file(r, source, &name, 0) != 0 {
        die!("unable to rename temporary file to '{}'", b(&name));
    }
}

fn pack_destination(name_prefix: &[u8], ext: &str) -> Vec<u8> {
    [name_prefix, ext.as_bytes()].concat()
}

const INDEX_EXTENSION: &str = "idx";

/// `rename_tmp_packfile_idx()`: makes the staged pack visible to other
/// processes. `name_prefix` ends with a dot.
pub fn rename_tmp_packfile_idx(r: &'static Repository, name_prefix: &[u8], idx_tmp_name: &[u8]) {
    rename_tmp_packfile(r, name_prefix, idx_tmp_name, INDEX_EXTENSION);
}

/// `stage_tmp_packfiles()`: writes the other files for a pack, and moves all of
/// them but the index into place. Returns the name of the temporary index, which
/// must be passed to [`rename_tmp_packfile_idx`] once everything else about the
/// pack is in place. `cruft_mtime` is required by `WRITE_MTIMES`.
pub fn stage_tmp_packfiles<E: AsRef<PackIdxEntry>>(
    r: &'static Repository,
    name_prefix: &[u8],
    pack_tmp_name: &[u8],
    written_list: &mut [&E],
    cruft_mtime: Option<&dyn Fn(&E) -> u32>,
    opts: &PackIdxOption,
    hash: &ObjectId,
) -> Vec<u8> {
    if adjust_shared_perm(r, pack_tmp_name) != 0 {
        die_errno!("unable to make temporary pack file readable");
    }

    let idx_tmp_name = write_idx_file(r, None, written_list, opts, hash);
    if adjust_shared_perm(r, &idx_tmp_name) != 0 {
        die_errno!("unable to make temporary index file readable");
    }

    let rev_tmp_name = write_rev_file(r, None, written_list, hash, opts.flags);
    let mtimes_tmp_name = (opts.flags & WRITE_MTIMES != 0).then(|| {
        let Some(cruft_mtime) = cruft_mtime else {
            BUG!("cannot call write_mtimes_file with NULL packing_data");
        };
        write_mtimes_file(r, written_list.iter().map(|e| cruft_mtime(e)), hash)
    });

    stage_names(pack_tmp_name, rev_tmp_name, mtimes_tmp_name, idx_tmp_name, |source, ext| {
        rename_tmp_packfile(r, name_prefix, source, ext)
    })
}

fn stage_names<T: AsRef<[u8]>>(
    pack: &[u8],
    rev: Option<T>,
    mtimes: Option<T>,
    index: T,
    mut rename: impl FnMut(&[u8], &'static str),
) -> T {
    rename(pack, "pack");
    if let Some(name) = rev {
        rename(name.as_ref(), "rev");
    }
    if let Some(name) = mtimes {
        rename(name.as_ref(), "mtimes");
    }
    index
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(10)]
fn s13_names() {
    let (rev, times): (bool, bool) = kani::any();
    let count = std::cell::Cell::new(0);
    crate::object_file::publish_pack(
        || {
            stage_names(&[1], rev.then_some([2]), times.then_some([3]), [4], |source, ext| {
                let step = count.get();
                let expected = if step == 0 {
                    1
                } else if step == 1 && rev {
                    2
                } else {
                    3
                };
                assert!(source == [expected], "pack renamed first");
                assert!(
                    pack_destination(b"p.", ext)
                        == match expected {
                            1 => b"p.pack".as_slice(),
                            2 => b"p.rev",
                            _ => b"p.mtimes",
                        },
                    "no index rename"
                );
                count.set(step + 1);
            })
        },
        |idx| {
            assert!(idx == [4] && count.get() == 1 + i32::from(rev) + i32::from(times), "all names staged");
            assert!(pack_destination(b"p.", INDEX_EXTENSION) == b"p.idx", "publish matching index");
            count.set(4);
        },
    );
    assert!(count.get() == 4, "index published last");
    kani::cover!(true, "the end is reached");
}

/// `write_promisor_file()`: lists the names and references that were asked for.
pub fn write_promisor_file<'a>(promisor_name: &[u8], sought: impl IntoIterator<Item = (&'a ObjectId, &'a [u8])>) {
    let mut output = xfopen_write(promisor_name, false);
    for (oid, name) in sought {
        output.printf(format_args!("{} {}\n", oid, b(name)));
    }
    let err = output.error();
    if !output.close() || err {
        die!("could not write '{}' promisor file", b(promisor_name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packfile::unpack_object_header_buffer;

    #[test]
    fn object_headers_round_trip() {
        for size in [0, 1, 15, 16, 2047, 2048, 262_143, 262_144, u64::from(u32::MAX), (1 << 60) - 1] {
            for ty in 1..=7 {
                let mut hdr = [0; MAX_PACK_OBJECT_HEADER];
                let len = encode_in_pack_object_header(&mut hdr, ty, size);
                assert_eq!(unpack_object_header_buffer(&hdr), (ty, size as usize, len));
            }
        }
    }

    #[test]
    fn anomalies_need_large_offsets() {
        let opts = PackIdxOption { off32_limit: 1000, anomaly: vec![12, 40], ..Default::default() };
        let need: Vec<_> =
            [11, 12, 40, 41, 1000, 1001, 1 << 31].into_iter().map(|o| opts.need_large_offset(o)).collect();
        assert_eq!(need, [false, true, true, false, false, true, true]);
    }
}
