//! Writing, expiring and repacking multi-pack indices. Ported from midx-write.c.

use crate::alloc::{CommitRef, ObjectRef};
use crate::chunk_format::{ChunkWriter, oid_version};
use crate::commit::{compare_commits_by_commit_date, list_iter};
use crate::csum_file::{CSUM_FSYNC, CSUM_HASH_IN_STREAM, Hashfile};
use crate::environment::FSYNC_COMPONENT_PACK_METADATA;
use crate::hash::{HashAlgo, ObjectId};
use crate::hash_lookup::oid_pos;
use crate::hex::parse_oid_hex;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::midx::{
    MIDX_CHUNK_ALIGNMENT, MIDX_CHUNK_BITMAPPED_PACKS_WIDTH, MIDX_CHUNK_OFFSET_WIDTH, MIDX_CHUNKID_BITMAPPEDPACKS,
    MIDX_CHUNKID_LARGEOFFSETS, MIDX_CHUNKID_OBJECTOFFSETS, MIDX_CHUNKID_OIDFANOUT, MIDX_CHUNKID_OIDLOOKUP,
    MIDX_CHUNKID_PACKNAMES, MIDX_CHUNKID_REVINDEX, MIDX_EXT_BITMAP, MIDX_EXT_MIDX, MIDX_EXT_REV,
    MIDX_LARGE_OFFSET_NEEDED, MIDX_PROGRESS, MIDX_SIGNATURE, MIDX_VERSION_V1, MIDX_VERSION_V2, MIDX_WRITE_BITMAP,
    MIDX_WRITE_BITMAP_HASH_CACHE, MIDX_WRITE_BITMAP_LOOKUP_TABLE, MIDX_WRITE_COMPACT, MIDX_WRITE_INCREMENTAL,
    MIDX_WRITE_NO_CHAIN, MIDX_WRITE_REV_INDEX, MultiPackIndex, clear_incremental_midx_files_ext, clear_midx_files_ext,
    cmp_idx_or_pack_name, get_midx_chain_filename, get_midx_filename, get_midx_filename_ext,
    get_split_midx_filename_ext, load_multi_pack_index,
};
use crate::object_file::finalize_object_file;
use crate::odb::source::OdbSource;
use crate::odb::source_packed::OdbSourcePacked;
use crate::oidset::OidSet;
use crate::pack_bitmap::{
    BITMAP_OPT_HASH_CACHE, BITMAP_OPT_LOOKUP_TABLE, NEEDS_BITMAP, bitmap_is_preferred_refname, prepare_midx_bitmap_git,
};
use crate::pack_bitmap_write::BitmapWriter;
use crate::pack_objects::PackingData;
use crate::pack_write::{WRITE_REV, write_rev_file_order};
use crate::packfile::{PackedGit, for_each_file_in_pack_dir, repo_packs, unlink_pack_path};
use crate::parse::git_env_bool;
use crate::path::{adjust_shared_perm, safe_create_leading_directories};
use crate::prio_queue::PrioQueue;
use crate::progress::{Progress, start_delayed_progress};
use crate::refs::{REF_ISBROKEN, REF_ISSYMREF, get_main_ref_store};
use crate::repository::Repository;
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::stdio::Stream;
use crate::strbuf;
use crate::string_list::StringList;
use crate::tempfile::{Tempfile, mks_tempfile_sm};
use crate::trace2;
use crate::usage::{b, errno};
use crate::wrapper::{link, unlink, xfopen_read};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::rc::Rc;

const PACK_EXPIRED: u32 = u32::MAX;
const BITMAP_POS_UNKNOWN: u32 = u32::MAX;
const MIDX_CHUNK_FANOUT_SIZE: u64 = 4 * 256;
const MIDX_CHUNK_LARGE_OFFSET_WIDTH: u64 = 8;

struct PackInfo {
    orig_pack_int_id: u32,
    /// Ends in ".idx".
    pack_name: Vec<u8>,
    p: &'static PackedGit,
    bitmap_pos: u32,
    bitmap_nr: u32,
    expired: bool,
}

impl PackInfo {
    /// `fill_pack_info()`
    fn new(p: &'static PackedGit, pack_name: &[u8], orig_pack_int_id: u32) -> PackInfo {
        PackInfo {
            orig_pack_int_id,
            pack_name: pack_name.to_vec(),
            p,
            bitmap_pos: BITMAP_POS_UNKNOWN,
            bitmap_nr: 0,
            expired: false,
        }
    }
}

#[derive(Clone, Copy)]
struct PackMidxEntry {
    oid: ObjectId,
    pack_int_id: u32,
    pack_mtime: i64,
    offset: u64,
    preferred: bool,
}

struct WriteMidxContext<'a> {
    repo: &'static Repository,
    source: &'static OdbSourcePacked,
    info: Vec<PackInfo>,
    /// The index whose packs and objects are taken over.
    m: Option<Rc<MultiPackIndex>>,
    base_midx: Option<Rc<MultiPackIndex>>,
    entries: Vec<PackMidxEntry>,
    pack_perm: Vec<u32>,
    pack_order: Vec<u32>,
    large_offsets_needed: bool,
    num_large_offsets: u32,
    preferred_pack_idx: Option<u32>,
    /// must be MIDX_VERSION_V1 or _V2
    version: u8,
    incremental: bool,
    num_multi_pack_indexes_before: u32,
    /// `compact_from` and `compact_to`
    compact: Option<(Rc<MultiPackIndex>, Rc<MultiPackIndex>)>,
    to_include: Option<&'a StringList>,
}

fn write_midx_header(algo: HashAlgo, f: &mut Hashfile, num_chunks: u8, num_packs: u32, version: u8) {
    if version != MIDX_VERSION_V1 && version != MIDX_VERSION_V2 {
        BUG!("unexpected MIDX version: {}", version);
    }
    f.write_be32(MIDX_SIGNATURE);
    f.write_u8(version);
    f.write_u8(oid_version(algo));
    f.write_u8(num_chunks);
    f.write_u8(0); // unused
    f.write_be32(num_packs);
}

/// `midx_oid_compare()`
fn midx_oid_compare(a: &PackMidxEntry, b: &PackMidxEntry) -> Ordering {
    // Sort objects in a preferred pack first when multiple copies exist.
    (a.oid.cmp(&b.oid))
        .then(b.preferred.cmp(&a.preferred))
        .then(b.pack_mtime.cmp(&a.pack_mtime))
        .then((a.pack_int_id.wrapping_sub(b.pack_int_id) as i32).cmp(&0))
}

fn midx_fanout_add_midx_fanout_1(
    fanout: &mut Vec<PackMidxEntry>,
    m: &MultiPackIndex,
    cur_fanout: u8,
    preferred_pack: Option<u32>,
) {
    for pos in m.fanout_range(cur_fanout) {
        let pack_int_id = m.nth_midxed_pack_int_id(pos);
        if preferred_pack == Some(pack_int_id) {
            // Objects from preferred packs are added
            // separately.
            continue;
        }
        let Some(oid) = m.nth_midxed_object_oid(pos) else { continue };
        // consider objects in midx to be from "old" packs
        fanout.push(PackMidxEntry {
            oid,
            pack_int_id,
            pack_mtime: 0,
            offset: m.nth_midxed_offset(pos) as u64,
            preferred: false,
        });
    }
}

fn midx_fanout_add_midx_fanout(
    fanout: &mut Vec<PackMidxEntry>,
    m: &MultiPackIndex,
    cur_fanout: u8,
    preferred_pack: Option<u32>,
) {
    if let Some(base) = &m.base_midx {
        midx_fanout_add_midx_fanout(fanout, base, cur_fanout, preferred_pack);
    }
    midx_fanout_add_midx_fanout_1(fanout, m, cur_fanout, preferred_pack);
}

fn write_midx_pack_names(f: &mut Hashfile, ctx: &mut WriteMidxContext<'_>) -> i32 {
    let mut written = 0;
    for (i, info) in ctx.info.iter().enumerate().filter(|(_, info)| !info.expired) {
        if ctx.version == MIDX_VERSION_V1 && i > 0 && info.pack_name <= ctx.info[i - 1].pack_name {
            BUG!("incorrect pack-file order: {} before {}", b(&ctx.info[i - 1].pack_name), b(&info.pack_name));
        }
        f.write(&info.pack_name);
        f.write_u8(0);
        written += info.pack_name.len() as u64 + 1;
    }
    // add padding to be aligned
    for _ in written..written.next_multiple_of(MIDX_CHUNK_ALIGNMENT) {
        f.write_u8(0);
    }
    0
}

fn write_midx_bitmapped_packs(f: &mut Hashfile, ctx: &mut WriteMidxContext<'_>) -> i32 {
    for pack in ctx.info.iter().filter(|pack| !pack.expired) {
        if pack.bitmap_pos == BITMAP_POS_UNKNOWN && pack.bitmap_nr != 0 {
            BUG!(
                "pack '{}' has no bitmap position, but has {} bitmapped object(s)",
                b(&pack.pack_name),
                pack.bitmap_nr
            );
        }
        f.write_be32(pack.bitmap_pos);
        f.write_be32(pack.bitmap_nr);
    }
    0
}

/// Writes the first-level table (the list is sorted, but we use a 256-entry
/// lookup to be able to avoid having to do eight extra binary search
/// iterations).
fn write_midx_oid_fanout(f: &mut Hashfile, ctx: &mut WriteMidxContext<'_>) -> i32 {
    let mut count = 0;
    for i in 0..=255u8 {
        count += ctx.entries[count..].iter().take_while(|e| e.oid.raw()[0] == i).count();
        f.write_be32(count as u32);
    }
    0
}

fn write_midx_oid_lookup(f: &mut Hashfile, ctx: &mut WriteMidxContext<'_>) -> i32 {
    for (i, obj) in ctx.entries.iter().enumerate() {
        if let Some(next) = ctx.entries.get(i + 1)
            && obj.oid >= next.oid
        {
            BUG!("OIDs not in order: {} >= {}", obj.oid, next.oid);
        }
        f.write(obj.oid.raw());
    }
    0
}

fn write_midx_object_offsets(f: &mut Hashfile, ctx: &mut WriteMidxContext<'_>) -> i32 {
    let mut nr_large_offset = 0;
    for obj in &ctx.entries {
        let pack = ctx.midx_pack_perm(obj.pack_int_id);
        if pack == PACK_EXPIRED {
            BUG!("object {} is in an expired pack with int-id {}", obj.oid, obj.pack_int_id);
        }
        f.write_be32(pack);
        if ctx.large_offsets_needed && obj.offset >> 31 != 0 {
            f.write_be32(MIDX_LARGE_OFFSET_NEEDED | nr_large_offset);
            nr_large_offset += 1;
        } else if !ctx.large_offsets_needed && obj.offset >> 32 != 0 {
            BUG!(
                "object {} requires a large offset ({:x}) but the MIDX is not writing large offsets!",
                obj.oid,
                obj.offset
            );
        } else {
            f.write_be32(obj.offset as u32);
        }
    }
    0
}

fn write_midx_large_offsets(f: &mut Hashfile, ctx: &mut WriteMidxContext<'_>) -> i32 {
    for obj in ctx.entries.iter().filter(|obj| obj.offset >> 31 != 0) {
        f.write_be64(obj.offset);
    }
    0
}

fn write_midx_revindex(f: &mut Hashfile, ctx: &mut WriteMidxContext<'_>) -> i32 {
    let nr_base = ctx.objects_in_base();
    for &pos in &ctx.pack_order {
        f.write_be32(pos.wrapping_add(nr_base));
    }
    0
}

/// `compactible_packs_between()`
fn compactible_packs_between(from: &MultiPackIndex, to: &MultiPackIndex) -> usize {
    let Some(nr) = to.num_packs.checked_add(to.num_packs_in_base) else {
        die!("too many packs, unable to compact");
    };
    if nr < from.num_packs_in_base {
        BUG!("unexpected number of packs in base during compaction: {} < {}", nr, from.num_packs_in_base);
    }
    (nr - from.num_packs_in_base) as usize
}

impl WriteMidxContext<'_> {
    fn midx_pack_perm(&self, mut orig_pack_int_id: u32) -> u32 {
        if let Some((from, _)) = &self.compact {
            orig_pack_int_id -= from.num_packs_in_base;
        }
        self.pack_perm[orig_pack_int_id as usize]
    }

    /// The number of objects below the layer to be written.
    fn objects_in_base(&self) -> u32 {
        self.base_midx.as_ref().filter(|_| self.incremental).map_or(0, |m| m.total_objects())
    }

    fn should_include_pack(&self, file_name: &[u8]) -> bool {
        // Note that at most one of ctx->m and ctx->to_include are set,
        // so we are testing midx_contains_pack() and
        // string_list_has_string() independently (guarded by the
        // appropriate NULL checks).
        //
        // We could support passing to_include while reusing an existing
        // MIDX, but don't currently since the reuse process drags
        // forward all packs from an existing MIDX (without checking
        // whether or not they appear in the to_include list).
        //
        // If we added support for that, these next two conditional
        // should be performed independently (likely checking
        // to_include before the existing MIDX).
        !(self.m.as_ref().is_some_and(|m| m.contains_pack(file_name))
            || self.base_midx.as_ref().is_some_and(|m| m.contains_pack(file_name))
            || self.to_include.is_some_and(|list| !list.has_string(file_name)))
    }

    fn add_pack_to_midx(&mut self, full_path: &[u8], file_name: &[u8]) {
        if !self.should_include_pack(file_name) {
            return;
        }
        let Some(p) = PackedGit::add(self.repo, full_path, false) else {
            warning!("failed to add packfile '{}'", b(full_path));
            return;
        };
        if !p.open_pack_index() {
            warning!("failed to open pack-index '{}'", b(full_path));
            p.close();
            return;
        }
        self.info.push(PackInfo::new(p, file_name, self.info.len() as u32));
    }

    fn midx_fanout_add_pack_fanout(
        &self,
        fanout: &mut Vec<PackMidxEntry>,
        cur_pack: u32,
        preferred: bool,
        cur_fanout: u8,
    ) {
        let p = self.info[cur_pack as usize].p;
        let start = if cur_fanout > 0 { p.get_pack_fanout(cur_fanout - 1) } else { 0 };
        for cur_object in start..p.get_pack_fanout(cur_fanout) {
            // fill_pack_entry()
            let Some(oid) = p.nth_packed_object_id(cur_object) else {
                die!("failed to locate object {} in packfile", cur_object);
            };
            fanout.push(PackMidxEntry {
                oid,
                pack_int_id: cur_pack,
                pack_mtime: p.mtime.get(),
                offset: p.nth_packed_object_offset(cur_object) as u64,
                preferred,
            });
        }
    }

    fn midx_fanout_add(&self, fanout: &mut Vec<PackMidxEntry>, start_pack: u32, cur_fanout: u8) {
        if let Some(m) = &self.m
            && !self.incremental
        {
            midx_fanout_add_midx_fanout(fanout, m, cur_fanout, self.preferred_pack_idx);
        }
        for cur_pack in start_pack..self.info.len() as u32 {
            let preferred = Some(cur_pack) == self.preferred_pack_idx;
            self.midx_fanout_add_pack_fanout(fanout, cur_pack, preferred, cur_fanout);
        }
        if let Some(preferred) = self.preferred_pack_idx
            && preferred < start_pack
        {
            self.midx_fanout_add_pack_fanout(fanout, preferred, true, cur_fanout);
        }
    }

    /// The layers to be compacted, starting with the last one.
    fn compacted_layers(&self) -> impl Iterator<Item = Rc<MultiPackIndex>> + use<> {
        let base = self.compact.as_ref().and_then(|(from, _)| from.base_midx.clone());
        let is_base = move |m: &Rc<MultiPackIndex>| base.as_ref().is_some_and(|base| Rc::ptr_eq(m, base));
        let to = self.compact.as_ref().map(|(_, to)| Rc::clone(to));
        std::iter::successors(to, |m| m.base_midx.clone()).take_while(move |m| !is_base(m))
    }

    /// `compute_sorted_entries()`
    ///
    /// It is possible to artificially get into a state where there are many
    /// duplicate copies of objects. That can create high memory pressure if
    /// we are to create a list of all objects before de-duplication. To reduce
    /// this memory pressure without a significant performance drop, automatically
    /// group objects by the first byte of their object id. Use the IDX fanout
    /// tables to group the data, copy to a local array, then sort.
    ///
    /// Copy only the de-duplicated entries (selected by most-recent modified time
    /// of a packfile containing the object).
    fn compute_sorted_entries(&mut self, start_pack: u32) {
        let base = self.base_midx.clone().filter(|_| self.incremental);
        let mut entries: Vec<PackMidxEntry> = Vec::new();
        let mut fanout = Vec::new();
        for cur_fanout in 0..=255 {
            fanout.clear();
            if self.compact.is_some() {
                for m in self.compacted_layers() {
                    midx_fanout_add_midx_fanout_1(&mut fanout, &m, cur_fanout, None);
                }
            } else {
                self.midx_fanout_add(&mut fanout, start_pack, cur_fanout);
            }
            fanout.sort_by(midx_oid_compare);

            // The batch is now sorted by OID and then mtime (descending).
            // Take only the first duplicate.
            for (i, entry) in fanout.iter().enumerate() {
                if i > 0 && fanout[i - 1].oid == entry.oid || base.as_ref().is_some_and(|m| m.has_oid(&entry.oid)) {
                    continue;
                }
                entries.push(*entry);
            }
        }
        self.entries = entries;
    }

    fn midx_pack_order(&mut self) -> Vec<u32> {
        trace2::region_enter("midx", "midx_pack_order", Some(self.repo));
        let base_objects = self.objects_in_base();
        let mut data: Vec<(u32, u64, u32)> = (0..)
            .zip(&self.entries)
            .map(|(i, e)| {
                let mut pack = self.midx_pack_perm(e.pack_int_id);
                if !e.preferred || self.compact.is_some() {
                    pack |= 1 << 31;
                }
                (pack, e.offset, i)
            })
            .collect();
        data.sort_by_key(|&(pack, offset, _)| (pack, offset));

        for (i, &(_, _, nr)) in (0..).zip(&data) {
            let pack = self.midx_pack_perm(self.entries[nr as usize].pack_int_id);
            let pack = &mut self.info[pack as usize];
            if pack.bitmap_pos == BITMAP_POS_UNKNOWN {
                pack.bitmap_pos = i + base_objects;
            }
            pack.bitmap_nr += 1;
        }
        for pack in &mut self.info {
            if pack.bitmap_pos == BITMAP_POS_UNKNOWN {
                pack.bitmap_pos = 0;
            }
        }
        trace2::region_leave("midx", "midx_pack_order", Some(self.repo));
        data.into_iter().map(|(_, _, nr)| nr).collect()
    }

    /// The name of a file that belongs to the new index.
    fn sibling_path(&self, midx_hash: &ObjectId, ext: &str) -> Vec<u8> {
        if self.incremental {
            get_split_midx_filename_ext(self.source, midx_hash, ext)
        } else {
            get_midx_filename_ext(self.source, midx_hash, ext)
        }
    }

    fn write_midx_reverse_index(&self, midx_hash: &ObjectId) {
        trace2::region_enter("midx", "write_midx_reverse_index", Some(self.repo));
        let name = self.sibling_path(midx_hash, MIDX_EXT_REV);
        let tmp_file = write_rev_file_order(self.repo, None, &self.pack_order, midx_hash, WRITE_REV)
            .unwrap_or_else(|| BUG!("no reverse index was written"));
        if finalize_object_file(self.repo, &tmp_file, &name, 0) != 0 {
            die!("cannot store reverse index file");
        }
        trace2::region_leave("midx", "write_midx_reverse_index", Some(self.repo));
    }

    fn fill_packs_from_midx(&mut self) -> bool {
        let Some(m) = self.m.clone() else { return true };
        for m in m.layers() {
            for i in m.num_packs_in_base..m.total_packs() {
                let Some(info) = fill_pack_from_midx(m, i) else { return false };
                self.info.push(info);
            }
        }
        true
    }

    fn fill_packs_from_midx_range(&mut self, bitmap_order: bool) -> bool {
        let Some((from, to)) = self.compact.clone() else { return true };
        let packs_nr = compactible_packs_between(&from, &to);
        let mut layers = Vec::new();
        for m in self.compacted_layers() {
            let mut infos = Vec::new();
            let preferred_pack_id = if bitmap_order {
                m.midx_preferred_pack().unwrap_or_else(|| die!("could not determine preferred pack"))
            } else {
                m.num_packs_in_base
            };
            let others = (m.num_packs_in_base..m.total_packs()).filter(|&i| i != preferred_pack_id);
            for i in std::iter::once(preferred_pack_id).chain(others) {
                let Some(info) = fill_pack_from_midx(&m, i) else { return false };
                infos.push(info);
            }
            layers.push(infos);
        }
        self.info = layers.into_iter().rev().flatten().collect();
        assert_eq!(self.info.len(), packs_nr);
        true
    }

    fn midx_needs_update(&self, midx: &MultiPackIndex) -> bool {
        // Ensure that we have a valid checksum before consulting the
        // existing MIDX in order to determine if we can avoid an
        // update.
        //
        // This is necessary because the given MIDX is loaded directly
        // from the object store (because we still compare our proposed
        // update to any on-disk MIDX regardless of whether or not we
        // have assigned "ctx.m") and is thus not guaranteed to have a
        // valid checksum.
        if !midx.checksum_valid() {
            return true;
        }
        // If the version differs, we need to update.
        if midx.version != self.version {
            return true;
        }
        // Ignore incremental updates for now. The assumption is that any
        // incremental update would be either empty (in which case we will bail
        // out later) or it would actually cover at least one new pack.
        //
        // Compaction always requires an update.
        if self.incremental || self.compact.is_some() {
            return true;
        }

        // Otherwise, we need to verify that the packs covered by the existing
        // MIDX match the packs that we already have. The logic to do so is way
        // more complicated than it has any right to be. This is because:
        //
        //   - We cannot assume any ordering.
        //
        //   - The MIDX packs may not be loaded at all, and loading them would
        //     be wasteful. So we need to use the pack names tracked by the
        //     MIDX itself.
        //
        //   - The MIDX pack names are tracking the ".idx" files, whereas the
        //     packs themselves are tracking the ".pack" files. So we need to
        //     strip suffixes.
        if self.info.len() != midx.total_packs() as usize {
            return true;
        }
        let mut packs = HashSet::new();
        for info in &self.info {
            let name = info.p.basename();
            if !packs.insert(name.strip_suffix(b".pack").unwrap_or(name)) {
                BUG!("same pack added twice?");
            }
        }
        midx.layers().any(|m| {
            (0..m.num_packs)
                .map(|i| m.pack_name(i))
                .any(|name| !packs.remove(name.strip_suffix(b".idx").unwrap_or(name)))
        })
    }
}

fn fill_pack_from_midx(m: &MultiPackIndex, pack_int_id: u32) -> Option<PackInfo> {
    m.prepare_midx_pack(pack_int_id);
    let Some(p) = m.nth_midxed_pack(pack_int_id) else {
        error!("could not load pack {}", pack_int_id);
        return None;
    };
    Some(PackInfo::new(p, m.pack_name(pack_int_id - m.num_packs_in_base), pack_int_id))
}

fn link_midx_to_chain(m: Option<&MultiPackIndex>) -> bool {
    // Either no MIDX previously existed, or it was already
    // part of a MIDX chain. In both cases, we have nothing
    // to link, so return early.
    let Some(m) = m.filter(|m| !m.has_chain) else { return true };
    let hash = m.checksum();
    for (non_split, split) in [("", MIDX_EXT_MIDX), (MIDX_EXT_BITMAP, MIDX_EXT_BITMAP), (MIDX_EXT_REV, MIDX_EXT_REV)] {
        let from = if non_split.is_empty() {
            get_midx_filename(m.source)
        } else {
            get_midx_filename_ext(m.source, &hash, non_split)
        };
        let to = get_split_midx_filename_ext(m.source, &hash, split);
        if link(&from, &to) < 0 && errno() != libc::ENOENT {
            error_errno!("unable to link '{}' to '{}'", b(&from), b(&to));
            return false;
        }
    }
    true
}

/// `clear_midx_files()`
///
/// if incremental:
///   - remove all non-incremental MIDX files
///   - remove any incremental MIDX files not in the current one
///
/// if non-incremental:
///   - remove all incremental MIDX files
///   - remove any non-incremental MIDX files not matching the current hash
fn clear_midx_files(source: &OdbSourcePacked, hashes: &[ObjectId], incremental: bool) {
    let names: Vec<Vec<u8>> = hashes.iter().map(|hash| hash.to_string().into_bytes()).collect();
    for ext in [MIDX_EXT_BITMAP, MIDX_EXT_REV, MIDX_EXT_MIDX] {
        clear_incremental_midx_files_ext(source, ext, &names);
        for hash in hashes {
            clear_midx_files_ext(source, ext, Some(hash));
        }
    }
    let name = if incremental { get_midx_filename(source) } else { get_midx_chain_filename(source) };
    if unlink(&name) != 0 && errno() != libc::ENOENT {
        die_errno!("failed to clear multi-pack-index at {}", b(&name));
    }
}

/// `struct write_midx_opts`
struct WriteMidxOpts<'a> {
    source: &'static OdbSourcePacked,
    packs_to_include: Option<&'a StringList>,
    packs_to_drop: Option<&'a StringList>,
    /// `compact_from` and `compact_to`
    compact: Option<(Rc<MultiPackIndex>, Rc<MultiPackIndex>)>,
    preferred_pack_name: Option<&'a [u8]>,
    refs_snapshot: Option<&'a [u8]>,
    incremental_base: Option<&'a [u8]>,
    flags: u32,
}

impl<'a> WriteMidxOpts<'a> {
    fn new(source: &'static OdbSourcePacked, flags: u32) -> WriteMidxOpts<'a> {
        WriteMidxOpts {
            source,
            packs_to_include: None,
            packs_to_drop: None,
            compact: None,
            preferred_pack_name: None,
            refs_snapshot: None,
            incremental_base: None,
            flags,
        }
    }
}

/// Returns 0, or -1 after an error.
fn write_midx_internal(opts: &WriteMidxOpts<'_>) -> i32 {
    let r = opts.source.base().odb.repo;
    trace2::region_enter("midx", "write_midx_internal", Some(r));

    let compact = opts.flags & MIDX_WRITE_COMPACT != 0;
    let mut version = i32::from(if compact { MIDX_VERSION_V2 } else { MIDX_VERSION_V1 });
    if let Some(v) = r.config_get_int("midx.version") {
        version = v;
    }
    if version != i32::from(MIDX_VERSION_V1) && version != i32::from(MIDX_VERSION_V2) {
        die!("unknown MIDX version: {}", version);
    }
    let mut ctx = WriteMidxContext {
        repo: r,
        source: opts.source,
        info: Vec::new(),
        m: None,
        base_midx: None,
        entries: Vec::new(),
        pack_perm: Vec::new(),
        pack_order: Vec::new(),
        large_offsets_needed: false,
        num_large_offsets: 0,
        preferred_pack_idx: None,
        version: version as u8,
        incremental: opts.flags & MIDX_WRITE_INCREMENTAL != 0,
        num_multi_pack_indexes_before: 0,
        compact: opts.compact.clone(),
        to_include: None,
    };
    let mut midx_to_free = None;
    let result = write_midx_with_context(opts, &mut ctx, &mut midx_to_free);

    for info in &ctx.info {
        info.p.close();
    }
    if let Some(m) = midx_to_free {
        m.close();
    }
    trace2::region_leave("midx", "write_midx_internal", Some(r));
    if result.is_some() { 0 } else { -1 }
}

/// `None` after an error.
fn write_midx_with_context<'a>(
    opts: &WriteMidxOpts<'a>,
    ctx: &mut WriteMidxContext<'a>,
    midx_to_free: &mut Option<Rc<MultiPackIndex>>,
) -> Option<()> {
    let r = ctx.repo;
    let compact = opts.flags & MIDX_WRITE_COMPACT != 0;
    if compact {
        if ctx.version != MIDX_VERSION_V2 {
            die!("cannot perform MIDX compaction with v1 format");
        }
        if ctx.compact.is_none() {
            BUG!("expected two MIDXs during compaction");
        }
    }

    let midx_name = if ctx.incremental {
        xstrfmt!("{}/pack/multi-pack-index.d/tmp_midx_XXXXXX", b(opts.source.base().path()))
    } else {
        get_midx_filename(opts.source)
    };
    if safe_create_leading_directories(Some(r), &midx_name).is_err() {
        die_errno!("unable to create leading directories of {}", b(&midx_name));
    }

    if opts.packs_to_include.is_none() || ctx.incremental {
        let mut m = opts.source.get_multi_pack_index();
        if m.as_ref().is_some_and(|m| !m.checksum_valid()) {
            warning!("ignoring existing multi-pack-index; checksum mismatch");
            m = None;
        }
        // Only reference an existing MIDX when not filtering
        // which packs to include, since all packs and objects
        // are copied blindly from an existing MIDX if one is
        // present.
        if ctx.incremental {
            ctx.base_midx = m.clone();
        }
        if opts.packs_to_include.is_none() {
            ctx.m = m;
        }
    }

    // If compacting MIDX layer(s) in the range [from, to], then the
    // compacted MIDX will share the same base MIDX as 'from',
    // unless a custom --base is specified (see below).
    if let Some((from, _)) = &ctx.compact {
        ctx.base_midx = from.base_midx.clone();
    }

    if let Some(base) = opts.incremental_base {
        if base == b"none" {
            ctx.base_midx = None;
        } else {
            while let Some(m) = ctx.base_midx.clone().filter(|m| m.checksum().to_string().as_bytes() != base) {
                ctx.base_midx = m.base_midx.clone();
            }
            if ctx.base_midx.is_none() {
                error!("could not find base MIDX '{}'", b(base));
                return None;
            }
        }
    }

    if ctx.incremental {
        for m in ctx.base_midx.iter().flat_map(|m| m.layers()) {
            if opts.flags & MIDX_WRITE_BITMAP != 0 && !m.load_midx_revindex() {
                error!("could not load reverse index for MIDX {}", m.checksum());
                return None;
            }
            ctx.num_multi_pack_indexes_before += 1;
        }
    } else if !compact && !ctx.fill_packs_from_midx() {
        return None;
    }

    let start_pack = ctx.info.len() as u32;

    let mut progress: Option<Progress> =
        (opts.flags & MIDX_PROGRESS != 0).then(|| start_delayed_progress(r, "Adding packfiles to multi-pack-index", 0));
    if compact {
        let bitmap_order =
            opts.preferred_pack_name.is_some() || opts.flags & (MIDX_WRITE_REV_INDEX | MIDX_WRITE_BITMAP) != 0;
        // C goes on without the packs, and crashes.
        if !ctx.fill_packs_from_midx_range(bitmap_order) {
            return None;
        }
    } else {
        ctx.to_include = opts.packs_to_include;
        let mut pack_paths_checked = 0;
        for_each_file_in_pack_dir(opts.source.base().path(), &mut |full_path, file_name| {
            if file_name.ends_with(b".idx") {
                pack_paths_checked += 1;
                if let Some(progress) = &mut progress {
                    progress.display(pack_paths_checked);
                }
                ctx.add_pack_to_midx(full_path, file_name);
            }
        });
    }
    if let Some(progress) = progress {
        progress.stop();
    }

    if opts.packs_to_drop.is_none() {
        // If there is no MIDX then either it doesn't exist, or we're
        // doing a geometric repack. Try to load it from the source to
        // tell these two cases apart.
        let midx = ctx.m.clone().or_else(|| {
            *midx_to_free = load_multi_pack_index(ctx.source);
            midx_to_free.clone()
        });
        if let Some(midx) = midx
            && !ctx.midx_needs_update(&midx)
        {
            let want_bitmap = opts.flags & MIDX_WRITE_BITMAP != 0;
            if prepare_midx_bitmap_git(&midx).is_some() || !want_bitmap {
                // The correct MIDX already exists, and so does a
                // corresponding bitmap (or one wasn't requested).
                if !want_bitmap {
                    clear_midx_files_ext(ctx.source, MIDX_EXT_BITMAP, None);
                }
                return Some(());
            }
        }
        if let Some(m) = midx_to_free.take() {
            m.close();
        }
    }

    if ctx.incremental && ctx.info.is_empty() {
        return Some(()); // nothing to do
    }

    if let Some(name) = opts.preferred_pack_name {
        let found = ctx.info.iter().position(|info| cmp_idx_or_pack_name(name, &info.pack_name).is_eq());
        ctx.preferred_pack_idx = found.map(|i| i as u32);
        if found.is_none() {
            warning!("unknown preferred pack: '{}'", b(name));
        }
    } else if !ctx.info.is_empty() && opts.flags & (MIDX_WRITE_REV_INDEX | MIDX_WRITE_BITMAP) != 0 {
        let mut oldest = ctx.info[0].p;
        ctx.preferred_pack_idx = Some(0);

        // Attempt opening the pack index to populate num_objects.
        // Ignore failures as they can be expected and are not
        // fatal during this selection time.
        oldest.open_pack_index();

        if opts.packs_to_drop.is_some_and(|list| !list.is_empty()) {
            BUG!("cannot write a MIDX bitmap during expiration");
        }

        // set a preferred pack when writing a bitmap to ensure that
        // the pack from which the first object is selected in pseudo
        // pack-order has all of its objects selected from that pack
        // (and not another pack containing a duplicate)
        for (i, info) in (0..).zip(&ctx.info).skip(1) {
            if oldest.num_objects.get() == 0 || info.p.mtime.get() < oldest.mtime.get() {
                oldest = info.p;
                oldest.open_pack_index();
                ctx.preferred_pack_idx = Some(i);
            }
        }

        if oldest.num_objects.get() == 0 {
            // If all packs are empty; unset the preferred index.
            // This is acceptable since there will be no duplicate
            // objects to resolve, so the preferred value doesn't
            // matter.
            ctx.preferred_pack_idx = None;
        }
    } else {
        // otherwise don't mark any pack as preferred to avoid
        // interfering with expiration logic below
        ctx.preferred_pack_idx = None;
    }

    if let Some(i) = ctx.preferred_pack_idx {
        let preferred = &ctx.info[i as usize];
        if !preferred.p.open_pack_index() {
            die!("failed to open preferred pack {}", b(&preferred.pack_name));
        }
        if preferred.p.num_objects.get() == 0 {
            error!("cannot select preferred pack {} with no objects", b(&preferred.p.pack_name));
            return None;
        }
    }

    ctx.compute_sorted_entries(start_pack);

    ctx.num_large_offsets = ctx.entries.iter().filter(|e| e.offset > 0x7fff_ffff).count() as u32;
    ctx.large_offsets_needed = ctx.entries.iter().any(|e| e.offset > 0xffff_ffff);

    if !compact {
        ctx.info.sort_by(|a, b| a.pack_name.cmp(&b.pack_name));
    }

    if let Some(packs_to_drop) = opts.packs_to_drop.filter(|list| !list.is_empty()) {
        assert!(!compact);
        let mut to_drop = packs_to_drop.strings().peekable();
        let mut missing_drops = false;
        for info in &mut ctx.info {
            while let Some(name) = to_drop.next_if(|name| info.pack_name.as_slice() > *name) {
                error!("did not see pack-file {} to drop", b(name));
                missing_drops = true;
            }
            info.expired = to_drop.next_if(|name| info.pack_name == *name).is_some();
        }
        if missing_drops {
            return None;
        }
    }

    // pack_perm stores a permutation between pack-int-ids from the
    // previous multi-pack-index to the new one we are writing:
    //
    // pack_perm[old_id] = new_id
    let mut dropped_packs = 0;
    ctx.pack_perm = vec![0; ctx.info.len()];
    let from_base = ctx.compact.as_ref().map_or(0, |(from, _)| from.num_packs_in_base);
    for (i, info) in (0..).zip(&ctx.info) {
        ctx.pack_perm[(info.orig_pack_int_id - from_base) as usize] = if info.expired {
            dropped_packs += 1;
            PACK_EXPIRED
        } else {
            i - dropped_packs
        };
    }
    let num_packs = ctx.info.len() as u32 - dropped_packs;

    let pack_name_concat_len: u64 =
        ctx.info.iter().filter(|info| !info.expired).map(|info| info.pack_name.len() as u64 + 1).sum();

    // Check that the preferred pack wasn't expired (if given).
    if let Some(name) = opts.preferred_pack_name
        && let Ok(i) = ctx.info.binary_search_by(|info| cmp_idx_or_pack_name(name, &info.pack_name).reverse())
        && ctx.midx_pack_perm(ctx.info[i].orig_pack_int_id) == PACK_EXPIRED
    {
        warning!("preferred pack '{}' is expired", b(name));
    }

    if num_packs == 0 {
        error!("no pack files to index.");
        return None;
    }
    if ctx.entries.is_empty() {
        return Some(());
    }

    let mut lk = LockFile::default();
    let mut incr: Option<Tempfile> = None;
    let mut f = if ctx.incremental {
        if opts.flags & MIDX_WRITE_NO_CHAIN == 0 {
            lk.hold(r, &get_midx_chain_filename(opts.source), LOCK_DIE_ON_ERROR);
        }
        let Some(tempfile) = mks_tempfile_sm(&midx_name, 0, 0o444) else {
            error!("unable to create temporary MIDX layer");
            return None;
        };
        if adjust_shared_perm(r, tempfile.path()) != 0 {
            error!("unable to adjust shared permissions for '{}'", b(tempfile.path()));
            return None;
        }
        let f = Hashfile::new(r.hash_algo(), tempfile.fd(), tempfile.path());
        incr = Some(tempfile);
        f
    } else {
        lk.hold(r, &midx_name, LOCK_DIE_ON_ERROR);
        Hashfile::new(r.hash_algo(), lk.fd(), lk.path())
    };

    let nr_entries = ctx.entries.len() as u64;
    let mut cf: ChunkWriter<WriteMidxContext<'_>> = ChunkWriter::default();
    let names_size = pack_name_concat_len.next_multiple_of(MIDX_CHUNK_ALIGNMENT);
    cf.add(MIDX_CHUNKID_PACKNAMES, names_size, write_midx_pack_names);
    cf.add(MIDX_CHUNKID_OIDFANOUT, MIDX_CHUNK_FANOUT_SIZE, write_midx_oid_fanout);
    cf.add(MIDX_CHUNKID_OIDLOOKUP, nr_entries * r.hash_algo().rawsz() as u64, write_midx_oid_lookup);
    cf.add(MIDX_CHUNKID_OBJECTOFFSETS, nr_entries * MIDX_CHUNK_OFFSET_WIDTH as u64, write_midx_object_offsets);
    if ctx.large_offsets_needed {
        let size = u64::from(ctx.num_large_offsets) * MIDX_CHUNK_LARGE_OFFSET_WIDTH;
        cf.add(MIDX_CHUNKID_LARGEOFFSETS, size, write_midx_large_offsets);
    }
    if opts.flags & (MIDX_WRITE_REV_INDEX | MIDX_WRITE_BITMAP) != 0 {
        ctx.pack_order = ctx.midx_pack_order();
        cf.add(MIDX_CHUNKID_REVINDEX, nr_entries * 4, write_midx_revindex);
        let size = u64::from(num_packs) * MIDX_CHUNK_BITMAPPED_PACKS_WIDTH as u64;
        cf.add(MIDX_CHUNKID_BITMAPPEDPACKS, size, write_midx_bitmapped_packs);
    }

    write_midx_header(r.hash_algo(), &mut f, cf.len() as u8, num_packs, ctx.version);
    cf.write(&mut f, ctx);
    let (midx_hash, _) = f.finalize(FSYNC_COMPONENT_PACK_METADATA, CSUM_FSYNC | CSUM_HASH_IN_STREAM);

    if opts.flags & MIDX_WRITE_REV_INDEX != 0 && git_env_bool("GIT_TEST_MIDX_WRITE_REV", false) {
        ctx.write_midx_reverse_index(&midx_hash);
    }

    if opts.flags & MIDX_WRITE_BITMAP != 0 {
        if !write_midx_bitmap(ctx, &midx_hash, opts) {
            error!("could not write multi-pack bitmap");
            return None;
        }
    }

    if ctx.num_multi_pack_indexes_before == u32::MAX {
        die!("too many multi-pack-indexes");
    }

    if !lk.is_locked() {
        printf!("{}\n", midx_hash);
    } else if opts.flags & MIDX_WRITE_NO_CHAIN != 0 {
        BUG!("lockfile held with MIDX_WRITE_NO_CHAIN set?");
    }

    let mut keep_hashes = Vec::new();
    if let Some(mut incr) = incr {
        if !link_midx_to_chain(ctx.base_midx.as_deref()) {
            return None;
        }
        if !incr.rename(&get_split_midx_filename_ext(opts.source, &midx_hash, MIDX_EXT_MIDX)) {
            error_errno!("unable to rename new multi-pack-index layer");
            return None;
        }

        keep_hashes.extend(ctx.base_midx.iter().flat_map(|m| m.layers()).map(|m| m.checksum()));
        keep_hashes.reverse();
        keep_hashes.push(midx_hash);
        if let Some((_, to)) = &ctx.compact {
            let to = to.checksum();
            let layers = ctx.m.iter().flat_map(|m| m.layers()).map(|m| m.checksum());
            let above: Vec<_> = layers.take_while(|hash| *hash != to).collect();
            keep_hashes.extend(above.into_iter().rev());
        }

        if lk.is_locked() {
            let chain = lk.fdopen();
            for hash in &keep_hashes {
                chain.printf(format_args!("{}\n", hash));
            }
        }
    } else {
        keep_hashes.push(midx_hash);
    }

    if ctx.m.is_some() || ctx.base_midx.is_some() {
        r.objects().close();
    }

    if lk.is_locked() {
        if !lk.commit() {
            die_errno!("could not write multi-pack-index");
        }
        clear_midx_files(opts.source, &keep_hashes, ctx.incremental);
    }
    Some(())
}

/// The tips to select commits from, with those of `pack.preferBitmapTips` marked.
fn bitmap_tips(r: &'static Repository, refs_snapshot: Option<&[u8]>) -> Vec<CommitRef> {
    let mut tips = Vec::new();
    let mut add = |object: ObjectRef, preferred: bool| {
        if preferred {
            object.set_flags(NEEDS_BITMAP);
        }
        // handle_commit()
        let mut object = object;
        while let Some(tag) = object.as_tag() {
            let (oid, needs_bitmap) = (tag.tagged_oid(), object.has(NEEDS_BITMAP));
            object = r.parse_object(&oid).unwrap_or_else(|| die!("bad object {}", oid));
            if needs_bitmap {
                object.set_flags(NEEDS_BITMAP);
            }
        }
        tips.extend(object.as_commit());
    };
    if let Some(refs_snapshot) = refs_snapshot {
        // read_refs_snapshot()
        let mut f = xfopen_read(refs_snapshot);
        let mut line = Vec::new();
        while strbuf::getline(&mut line, &mut f) {
            let preferred = line.starts_with(b"+");
            let Some((oid, end)) = parse_oid_hex(&line[usize::from(preferred)..], r.hash_algo()) else {
                die!("could not parse line: {}", b(&line));
            };
            if !end.is_empty() {
                die!("malformed line: {}", b(&line));
            }
            add(r.parse_object_or_die(&oid, None), preferred);
        }
        f.close();
    } else {
        // add_ref_to_pending()
        get_main_ref_store(r).for_each_ref(&mut |ref_| {
            if ref_.flags & REF_ISSYMREF != 0 && ref_.flags & REF_ISBROKEN != 0 {
                warning!("symbolic ref is dangling: {}", b(ref_.name));
                return 0;
            }
            let oid = ref_.get_peeled_oid(r).unwrap_or(ref_.oid);
            let object = r.parse_object_or_die(&oid, Some(ref_.name));
            if object.as_commit().is_some() {
                add(object, bitmap_is_preferred_refname(r, ref_.name));
            }
            0
        });
    }
    tips
}

/// `find_commits_for_midx_bitmap()`. In C, this is a revision walk that excludes
/// promisor objects; it is done here without revision.c for repositories that
/// have none.
fn find_commits_for_midx_bitmap(ctx: &WriteMidxContext<'_>, refs_snapshot: Option<&[u8]>) -> Vec<CommitRef> {
    let r = ctx.repo;
    trace2::region_enter("midx", "find_commits_for_midx_bitmap", Some(r));
    if repo_packs(r).iter().any(|p| p.pack_promisor.get()) {
        die!("not ported: excluding promisor objects from a walk (revision.c)");
    }
    let tips = bitmap_tips(r, refs_snapshot);
    r.fetch_if_missing.set(false);
    let mut commits = Vec::new();
    let mut seen = OidSet::default();
    let mut queue = PrioQueue::new(|a: &CommitRef, b: &CommitRef| compare_commits_by_commit_date(*a, *b));
    let mut put = |queue: &mut PrioQueue<'_, CommitRef>, c: CommitRef| {
        if seen.insert(c.object.oid) {
            queue.put(c);
        }
    };
    for tip in tips {
        put(&mut queue, tip);
    }
    while let Some(c) = queue.get() {
        for p in list_iter(c.parents()) {
            if p.parse(r) != 0 {
                die!("Failed to traverse parents of commit {}", c.object.oid);
            }
            put(&mut queue, p);
        }
        // bitmap_show_commit()
        if oid_pos(&c.object.oid, ctx.entries.len(), |i| ctx.entries[i].oid).is_ok() {
            commits.push(c);
        }
    }
    trace2::region_leave("midx", "find_commits_for_midx_bitmap", Some(r));
    commits
}

fn prepare_midx_packing_data(ctx: &WriteMidxContext<'_>) -> PackingData {
    trace2::region_enter("midx", "prepare_midx_packing_data", Some(ctx.repo));
    let mut pdata = PackingData::new(ctx.repo);
    for &pos in &ctx.pack_order {
        let from = &ctx.entries[pos as usize];
        let to = pdata.alloc(&from.oid);
        pdata.set_in_pack(to, ctx.info[ctx.midx_pack_perm(from.pack_int_id) as usize].p);
    }
    trace2::region_leave("midx", "prepare_midx_packing_data", Some(ctx.repo));
    pdata
}

fn write_midx_bitmap(ctx: &mut WriteMidxContext<'_>, midx_hash: &ObjectId, opts: &WriteMidxOpts<'_>) -> bool {
    if ctx.entries.is_empty() {
        BUG!("cannot write a bitmap without any objects");
    }
    let mut pdata = prepare_midx_packing_data(ctx);
    let commits = find_commits_for_midx_bitmap(ctx, opts.refs_snapshot);
    // The previous steps translated the information from
    // 'entries' into information suitable for constructing
    // bitmaps. We no longer need that array, so clear it to
    // reduce memory pressure.
    ctx.entries = Vec::new();

    trace2::region_enter("midx", "write_midx_bitmap", Some(ctx.repo));
    let mut options = 0;
    if opts.flags & MIDX_WRITE_BITMAP_HASH_CACHE != 0 {
        options |= BITMAP_OPT_HASH_CACHE;
    }
    if opts.flags & MIDX_WRITE_BITMAP_LOOKUP_TABLE != 0 {
        options |= BITMAP_OPT_LOOKUP_TABLE;
    }

    let mut writer = BitmapWriter::new(ctx.repo, ctx.base_midx.clone().filter(|_| ctx.incremental));
    writer.show_progress(opts.flags & MIDX_PROGRESS != 0);
    // The objects of pdata are already in MIDX order; c.f., midx_pack_order()
    // for the definition of this order.
    let mut index: Vec<usize> = (0..pdata.objects.len()).collect();
    writer.build_type_index(&mut pdata, &index);

    // finish() expects objects in lex order, but pack_order
    // gives us exactly that. use it directly instead of re-sorting the
    // array.
    for (i, &pos) in ctx.pack_order.iter().enumerate() {
        index[pos as usize] = i;
    }

    writer.select_commits(&pdata, commits);
    let ok = writer.build(&mut pdata);
    if ok {
        writer.set_checksum(midx_hash);
        writer.finish(&pdata, &index, &ctx.sibling_path(midx_hash, MIDX_EXT_BITMAP), options);
    }
    trace2::region_leave("midx", "write_midx_bitmap", Some(ctx.repo));
    ok
}

/// `write_midx_file()`: covers all packs. The functions that write return 0 on
/// success.
pub fn write_midx_file(
    source: &'static OdbSourcePacked,
    preferred_pack_name: Option<&[u8]>,
    refs_snapshot: Option<&[u8]>,
    flags: u32,
) -> i32 {
    write_midx_internal(&WriteMidxOpts { preferred_pack_name, refs_snapshot, ..WriteMidxOpts::new(source, flags) })
}

/// `write_midx_file_only()`: covers the given packs, which are named by their
/// ".idx" file.
pub fn write_midx_file_only(
    source: &'static OdbSourcePacked,
    packs_to_include: Option<&StringList>,
    preferred_pack_name: Option<&[u8]>,
    refs_snapshot: Option<&[u8]>,
    incremental_base: Option<&[u8]>,
    flags: u32,
) -> i32 {
    write_midx_internal(&WriteMidxOpts {
        packs_to_include,
        preferred_pack_name,
        refs_snapshot,
        incremental_base,
        ..WriteMidxOpts::new(source, flags)
    })
}

/// `write_midx_file_compact()`: merges the layers from `from` to `to`.
pub fn write_midx_file_compact(
    source: &'static OdbSourcePacked,
    from: &Rc<MultiPackIndex>,
    to: &Rc<MultiPackIndex>,
    incremental_base: Option<&[u8]>,
    flags: u32,
) -> i32 {
    write_midx_internal(&WriteMidxOpts {
        compact: Some((Rc::clone(from), Rc::clone(to))),
        incremental_base,
        ..WriteMidxOpts::new(source, flags | MIDX_WRITE_COMPACT)
    })
}

/// `expire_midx_packs()`: removes the packs of which no object is used.
pub fn expire_midx_packs(source: &'static OdbSourcePacked, flags: u32) -> i32 {
    let r = source.base().odb.repo;
    let Some(m) = source.get_multi_pack_index() else { return 0 };
    if m.base_midx.is_some() {
        die!("cannot expire packs from an incremental multi-pack-index");
    }

    let start = |title, total| (flags & MIDX_PROGRESS != 0).then(|| start_delayed_progress(r, title, u64::from(total)));
    let mut count = vec![0u32; m.num_packs as usize];
    let mut progress = start("Counting referenced objects", m.num_objects);
    for i in 0..m.num_objects {
        count[m.nth_midxed_pack_int_id(i) as usize] += 1;
        if let Some(progress) = &mut progress {
            progress.display(u64::from(i) + 1);
        }
    }
    if let Some(progress) = progress {
        progress.stop();
    }

    let mut packs_to_drop: StringList = StringList::new();
    let mut progress = start("Finding and deleting unreferenced packfiles", m.num_packs);
    for i in 0..m.num_packs {
        if let Some(progress) = &mut progress {
            progress.display(u64::from(i) + 1);
        }
        if count[i as usize] != 0 || !m.prepare_midx_pack(i) {
            continue;
        }
        let Some(p) = m.nth_midxed_pack(i).filter(|p| !p.pack_keep.get() && !p.is_cruft.get()) else { continue };
        p.close();
        packs_to_drop.insert(m.pack_name(i));
        unlink_pack_path(&p.pack_name, false);
    }
    if let Some(progress) = progress {
        progress.stop();
    }

    if packs_to_drop.is_empty() {
        return 0;
    }
    write_midx_internal(&WriteMidxOpts {
        packs_to_drop: Some(&packs_to_drop),
        ..WriteMidxOpts::new(source, flags & MIDX_PROGRESS)
    })
}

/// `want_included_pack()`
fn want_included_pack(m: &MultiPackIndex, pack_kept_objects: bool, pack_int_id: u32) -> Option<&'static PackedGit> {
    m.prepare_midx_pack(pack_int_id);
    m.nth_midxed_pack(pack_int_id).filter(|p| {
        (pack_kept_objects || !p.pack_keep.get())
            && !p.is_cruft.get()
            && p.open_pack_index()
            && p.num_objects.get() != 0
    })
}

/// `fill_included_packs_batch()`
fn fill_included_packs_batch(m: &MultiPackIndex, pack_kept_objects: bool, batch_size: u64) -> Vec<bool> {
    let mut include_pack = vec![false; m.num_packs as usize];
    let mut referenced_objects = vec![0u32; m.num_packs as usize];
    for i in 0..m.num_objects {
        referenced_objects[m.nth_midxed_pack_int_id(i) as usize] += 1;
    }
    let mut packs: Vec<(i64, u32)> = (0..m.num_packs)
        .map(|i| {
            m.prepare_midx_pack(i);
            (m.nth_midxed_pack(i).map_or(0, |p| p.mtime.get()), i)
        })
        .collect();
    packs.sort_by_key(|&(mtime, _)| mtime);

    let mut total_size = 0u64;
    for (_, pack_int_id) in packs {
        if total_size >= batch_size {
            break;
        }
        let Some(p) = want_included_pack(m, pack_kept_objects, pack_int_id) else { continue };

        // Use shifted integer arithmetic to calculate the
        // expected pack size to ~4 significant digits without
        // overflow for packsizes less that 1PB.
        let share = (u64::from(referenced_objects[pack_int_id as usize]) << 14) / u64::from(p.num_objects.get());
        let pack_size = p.pack_size.get() as u64;
        let Some(expected_size) = share.checked_mul(pack_size) else {
            die!("uint64_t overflow: {} * {}", share, pack_size);
        };
        let Some(expected_size) = expected_size.checked_add(1 << 13) else {
            die!("uint64_t overflow: {} + {}", expected_size, 1 << 13);
        };
        let expected_size = expected_size >> 14;
        if expected_size >= batch_size {
            continue;
        }
        total_size = total_size.saturating_add(expected_size);
        include_pack[pack_int_id as usize] = true;
    }
    include_pack
}

/// `midx_repack()`: puts the objects of several packs into a new one; the packs
/// remain until they are expired. With a `batch_size`, chooses small packs until
/// their expected size reaches that.
pub fn midx_repack(source: &'static OdbSourcePacked, batch_size: u64, flags: u32) -> i32 {
    let r = source.base().odb.repo;
    let Some(m) = source.get_multi_pack_index() else { return 0 };
    if m.base_midx.is_some() {
        die!("cannot repack an incremental multi-pack-index");
    }

    let pack_kept_objects = r.config_get_bool("repack.packkeptobjects").unwrap_or(false);
    let include_pack = if batch_size != 0 {
        fill_included_packs_batch(&m, pack_kept_objects, batch_size)
    } else {
        (0..m.num_packs).map(|i| want_included_pack(&m, pack_kept_objects, i).is_some()).collect()
    };
    if include_pack.iter().filter(|&&include| include).count() <= 1 {
        return 0;
    }

    // When updating the default for these configuration
    // variables in builtin/repack.c, these must be adjusted
    // to match.
    let delta_base_offset = r.config_get_bool("repack.usedeltabaseoffset").unwrap_or(true);
    let use_delta_islands = r.config_get_bool("repack.usedeltaislands").unwrap_or(false);

    let mut cmd = ChildProcess::new();
    cmd.arg("pack-objects").arg(xstrfmt!("{}/pack/pack", b(source.base().path())));
    if delta_base_offset {
        cmd.arg("--delta-base-offset");
    }
    if use_delta_islands {
        cmd.arg("--delta-islands");
    }
    cmd.arg(if flags & MIDX_PROGRESS != 0 { "--progress" } else { "-q" });
    cmd.git_cmd = true;
    cmd.in_ = -1;
    cmd.out = -1;
    if start_command(&mut cmd) != 0 {
        error!("could not start pack-objects");
        return 1;
    }

    let mut cmd_in = Stream::from_fd(cmd.in_);
    for i in 0..m.num_objects {
        if include_pack[m.nth_midxed_pack_int_id(i) as usize]
            && let Some(oid) = m.nth_midxed_object_oid(i)
        {
            cmd_in.printf(format_args!("{}\n", oid));
        }
    }
    cmd_in.close();

    if finish_command(&mut cmd) != 0 {
        error!("could not finish pack-objects");
        return 1;
    }
    write_midx_internal(&WriteMidxOpts::new(source, flags))
}
