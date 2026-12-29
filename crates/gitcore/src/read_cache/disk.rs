//! Reading and writing the index file; the second half of read-cache.c.

use super::*;
use crate::cache_tree::{cache_tree_read, cache_tree_write};
use crate::csum_file::{CSUM_FSYNC, CSUM_HASH_IN_STREAM, Hashfile};
use crate::date::approxidate;
use crate::dir::read_dir;
use crate::dir::{
    add_untracked_cache, read_untracked_extension, remove_untracked_cache, untracked_cache_invalidate_stale_dirs,
    write_untracked_extension,
};
use crate::environment::{FSYNC_COMPONENT_INDEX, Text};
use crate::fsmonitor::{FsmonitorExtension, read_fsmonitor_extension};
use crate::hash::{HashAlgo, HashCtx};
use crate::hook::run_hooks_l;
use crate::mmap::{Mmap, mmap_os_err};
use crate::object_file::check_and_freshen_file;
use crate::parse::git_env_bool;
use crate::path::{adjust_shared_perm, dirname, file_exists, repo_git_path};
use crate::repository::UntrackedCacheSetting;
use crate::resolve_undo::{resolve_undo_read, resolve_undo_write};
use crate::split_index::{LinkExtension, read_link_extension};
use crate::tempfile::{Tempfile, mks_tempfile_sm};
use crate::thread_utils::online_cpus;
use crate::trace::{getnanotime, performance_enter, performance_fl};
use crate::trace2;
use crate::usage::Report;
use crate::varint::{decode_varint, encode_varint};
use crate::wrapper::{close, fstat, open, pread_in_full, stat, unlink};
use std::ops::Range;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::thread::{Builder, scope};

/// Mask for the name length in the flags of an entry in the file.
const CE_NAMEMASK: u32 = 0x0fff;

const CACHE_SIGNATURE: &[u8; 4] = b"DIRC";
const HEADER_LEN: usize = 12;
pub const INDEX_FORMAT_LB: u32 = 2;
pub const INDEX_FORMAT_UB: u32 = 4;
const INDEX_FORMAT_DEFAULT: u32 = 3;

/// Where the object name of an entry in the file starts, after the stat data.
const ONDISK_DATA: usize = 40;

/// Changes that can be kept in `$GIT_DIR/index` (basically all extensions).
const EXTMASK: u32 = RESOLVE_UNDO_CHANGED
    | CACHE_TREE_CHANGED
    | CE_ENTRY_ADDED
    | CE_ENTRY_REMOVED
    | CE_ENTRY_CHANGED
    | SPLIT_INDEX_ORDERED
    | UNTRACKED_CHANGED
    | FSMONITOR_CHANGED;

/// We cap the parallelism to online_cpus() threads, and we want to have at
/// least 10000 cache entries per thread for it to be worth starting a thread.
const THREAD_COST: usize = 10000;

/// Commit the lock after writing.
pub const COMMIT_LOCK: u32 = 1 << 0;
/// Write nothing if the index is unchanged.
pub const SKIP_IF_UNCHANGED: u32 = 1 << 1;

// enum write_extensions
const WRITE_NO_EXTENSION: u32 = 0;
const WRITE_SPLIT_INDEX_EXTENSION: u32 = 1 << 0;
const WRITE_CACHE_TREE_EXTENSION: u32 = 1 << 1;
const WRITE_RESOLVE_UNDO_EXTENSION: u32 = 1 << 2;
const WRITE_UNTRACKED_CACHE_EXTENSION: u32 = 1 << 3;
const WRITE_FSMONITOR_EXTENSION: u32 = 1 << 4;
const WRITE_ALL_EXTENSIONS: u32 = !0;

/// Allow fsck to force verification of the index checksum.
pub static VERIFY_INDEX_CHECKSUM: AtomicBool = AtomicBool::new(false);
/// Allow fsck to force verification of the cache entry order.
pub static VERIFY_CE_ORDER: AtomicBool = AtomicBool::new(false);

static ALTERNATE_INDEX_OUTPUT: Text = Text::new();

/// `set_alternate_index_output()`
pub fn set_alternate_index_output(name: Option<&[u8]>) {
    ALTERNATE_INDEX_OUTPUT.set(name.map(<[u8]>::to_vec));
}

/// Reads at an offset that is known to be inside of the file.
fn be32(map: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([map[offset], map[offset + 1], map[offset + 2], map[offset + 3]])
}

fn be16(map: &[u8], offset: usize) -> u32 {
    u32::from(map[offset]) << 8 | u32::from(map[offset + 1])
}

fn strtoul_all(s: &[u8]) -> Option<u32> {
    let (value, used) = crate::parse::strtoumax(s, 10);
    (used == s.len()).then_some(value as u32)
}

fn get_index_format_default(r: &'static Repository) -> u32 {
    let valid = |v: &u32| (INDEX_FORMAT_LB..=INDEX_FORMAT_UB).contains(v);
    if let Some(env) = crate::wrapper::getenv("GIT_INDEX_VERSION") {
        return strtoul_all(&env).filter(valid).unwrap_or_else(|| {
            warning!("GIT_INDEX_VERSION set, but the value is invalid.\nUsing version {}", INDEX_FORMAT_DEFAULT);
            INDEX_FORMAT_DEFAULT
        });
    }
    let configured = r.settings().index_version;
    let version = if configured >= 0 { configured as u32 } else { INDEX_FORMAT_DEFAULT };
    if !valid(&version) {
        warning!("index.version set, but the value is invalid.\nUsing version {}", INDEX_FORMAT_DEFAULT);
        return INDEX_FORMAT_DEFAULT;
    }
    version
}

fn verify_hdr(map: &[u8], algo: HashAlgo) -> bool {
    if &map[..4] != CACHE_SIGNATURE {
        // As stored, not converted from network byte order
        error!("bad signature 0x{:08x}", u32::from_ne_bytes([map[0], map[1], map[2], map[3]]));
        return false;
    }
    let version = be32(map, 4);
    if !(INDEX_FORMAT_LB..=INDEX_FORMAT_UB).contains(&version) {
        error!("bad index version {}", version as i32);
        return false;
    }
    if !VERIFY_INDEX_CHECKSUM.load(Relaxed) {
        return true;
    }
    let (data, checksum) = map.split_at(map.len() - algo.rawsz());
    let checksum = ObjectId::from_raw(checksum, algo);
    if checksum.is_null() {
        return true;
    }
    let mut c = HashCtx::new(algo);
    c.update(data);
    if c.finish() != checksum {
        error!("bad index file sha1 signature");
        return false;
    }
    true
}

/// A parsed extension. Extensions may be parsed by another thread, but only
/// change the index on the main thread, in the order of the file.
enum Extension {
    Tree(Option<Box<CacheTree>>),
    ResolveUndo(Option<ResolveUndo>),
    Link(LinkExtension),
    Untracked(Range<usize>),
    Fsmonitor(FsmonitorExtension),
    SparseDirectories,
}

/// `read_index_extension()`; `None` on a fatal error.
fn read_index_extension(
    repo: Option<i32>,
    map: &[u8],
    name: &[u8],
    data: Range<usize>,
    algo: HashAlgo,
    out: &mut Vec<Extension>,
) -> Option<()> {
    let bytes = &map[data.clone()];
    out.push(match name {
        b"TREE" => Extension::Tree(cache_tree_read(repo, bytes, algo)),
        b"REUC" => Extension::ResolveUndo(resolve_undo_read(bytes, algo)),
        b"link" => Extension::Link(read_link_extension(bytes, algo)?),
        b"UNTR" => Extension::Untracked(data),
        b"FSMN" => Extension::Fsmonitor(read_fsmonitor_extension(bytes)),
        // already handled in read_file()
        b"EOIE" | b"IEOT" => return Some(()),
        // no content, only an indicator
        b"sdir" => Extension::SparseDirectories,
        _ => {
            let optional = name[0].is_ascii_uppercase();
            let name = crate::cstdlib::c_str(name);
            if !optional {
                error!("index uses {} extension, which we do not understand", b(name));
                return None;
            }
            eprintf_ln!("{}", tr!("ignoring {} extension", b(name)));
            return Some(());
        }
    });
    Some(())
}

fn load_index_extensions(repo: Option<i32>, map: &[u8], algo: HashAlgo, mut offset: usize) -> Option<Vec<Extension>> {
    let mut out = Vec::new();
    while let Some((name, data, next)) = extension_at(map, algo, offset) {
        read_index_extension(repo, map, name, data, algo, &mut out)?;
        offset = next;
    }
    Some(out)
}

/// The name of the extension at `offset`, where its data is, and the offset of the next one; `None` at the end of the extensions.
fn extension_at(map: &[u8], algo: HashAlgo, offset: usize) -> Option<(&[u8], Range<usize>, usize)> {
    if offset > map.len() - algo.rawsz() - 8 {
        return None;
    }
    // After an array of active_nr index entries, there can be arbitrary
    // number of extended sections, each of which is prefixed with extension
    // name (4-byte) and section length in 4-byte network byte order.
    let size = be32(map, offset + 4) as usize;
    let start = offset + 8;
    // C reads past the end of the mapping when the size is wrong.
    Some((&map[offset..offset + 4], start..map.len().min(start + size), start + size))
}

/// What `parse_entry()` finds in an entry, apart from the fields with a fixed place.
struct ParsedEntry {
    flags: u32,
    /// How much of the previous name this one starts with.
    copy_len: usize,
    /// Where the rest of the name is in the entry.
    suffix: Range<usize>,
    /// The size of the entry, which may lie behind the end of the file with the padding of older versions.
    size: usize,
}

/// The part of `create_from_disk()` that has to find its way through the entry at the start of `ondisk`. `previous` is the name of the
/// last entry in the same block.
///
/// Entries that do not lie within the file or whose name is not terminated are
/// refused, where C has undefined behaviour. So are names with a NUL within:
/// C takes some of them for longer than others, and a tree with one would be
/// damaged.
fn parse_entry(ondisk: &[u8], version: u32, algo: HashAlgo, previous: Option<&[u8]>) -> Result<ParsedEntry, Report> {
    let corrupt = || report!("index file corrupt");
    let flagsp = ONDISK_DATA + algo.rawsz();
    if ondisk.len() < flagsp + 4 {
        return Err(corrupt());
    }
    let mut name = flagsp + 2;
    // On-disk flags are just 16 bits
    let mut flags = be16(ondisk, flagsp);
    let len = (flags & CE_NAMEMASK) as usize;
    if flags & CE_EXTENDED != 0 {
        let extended = be16(ondisk, name) << 16;
        // We do not yet understand any bit out of CE_EXTENDED_FLAGS
        if extended & !CE_EXTENDED_FLAGS != 0 {
            return Err(report!("unknown index entry format 0x{:08x}", extended));
        }
        flags |= extended;
        name += 2;
    }

    // Adjacent cache entries tend to share the leading paths, so it makes sense
    // to only store the differences in later entries.  In the v4 on-disk format
    // of the index, each on-disk cache entry stores the number of bytes to be
    // stripped from the end of the previous name, and the bytes to append to the
    // result, to come up with its name.
    let mut copy_len = 0;
    if version == 4 {
        let mut rest = &ondisk[name..];
        let strip_len = decode_varint(&mut rest);
        name = ondisk.len() - rest.len();
        // If we're at the beginning of a block, ignore the previous name
        if let Some(previous) = previous {
            copy_len = usize::try_from(strip_len)
                .ok()
                .and_then(|strip_len| previous.len().checked_sub(strip_len))
                .ok_or_else(|| report!("malformed name field in the index, near path '{}'", b(previous)))?;
        }
    }

    let rest = &ondisk[name..];
    let suffix_len = if len == CE_NAMEMASK as usize {
        rest.iter().position(|&c| c == 0).ok_or_else(corrupt)?
    } else {
        len.checked_sub(copy_len).filter(|&n| n < rest.len()).ok_or_else(corrupt)?
    };
    if rest[..=suffix_len].iter().position(|&c| c == 0) != Some(suffix_len) {
        let name: Vec<u8> = rest[..suffix_len].iter().copied().take_while(|&c| c != 0).collect();
        return Err(report!("malformed name field in the index, near path '{}'", b(&name)));
    }
    let suffix = name..name + suffix_len;
    // The names of older versions are padded with one to eight NUL bytes.
    let size = if version == 4 { suffix.end + 1 } else { (suffix.end + 8) & !7 };
    Ok(ParsedEntry { flags, copy_len, suffix, size })
}

/// `create_from_disk()`: parses the entry at `start` and returns its size.
fn create_from_disk(
    out: &mut SendEntries,
    map: &[u8],
    version: u32,
    algo: HashAlgo,
    start: usize,
    first_in_block: bool,
) -> Result<usize, Report> {
    let ondisk = map.get(start..).ok_or_else(|| report!("index file corrupt"))?;
    let previous = out.last().filter(|_| !first_in_block).map(CacheEntry::name);
    let parsed = parse_entry(ondisk, version, algo, previous)?;
    Ok(store_entry(out, ondisk, algo, parsed))
}

/// Store an entry with the prefix length and suffix range checked by `parse_entry`.
fn store_entry(out: &mut SendEntries, ondisk: &[u8], algo: HashAlgo, parsed: ParsedEntry) -> usize {
    let ParsedEntry { flags, copy_len, suffix, size } = parsed;
    let ce = out.alloc_after(algo.null_oid(), copy_len, &ondisk[suffix]);
    let fields = parse_fields(ondisk, algo);
    ce.stat_data.set(fields.stat_data);
    ce.set_mode(fields.mode);
    ce.replace_flags(flags & !CE_NAMEMASK);
    ce.set_oid(&fields.oid);
    size
}

/// `load_cache_entry_block()`: returns the end of the entries.
fn load_cache_entry_block(
    out: &mut SendEntries,
    map: &[u8],
    version: u32,
    algo: HashAlgo,
    mut offset: usize,
    nr: usize,
) -> Result<usize, Report> {
    for i in 0..nr {
        offset += create_from_disk(out, map, version, algo, offset, i == 0)?;
    }
    Ok(offset)
}

/// The space for `nr` entries, unless the file is too small to hold them.
fn entries_with_capacity(map: &[u8], algo: HashAlgo, nr: usize) -> SendEntries {
    SendEntries::with_capacity(nr.min(map.len() / (ONDISK_DATA + algo.rawsz() + 2)))
}

/// A block of an "IEOT" extension; `struct index_entry_offset`.
struct IndexEntryOffset {
    /// Starting byte offset into the index file.
    offset: u32,
    /// Count of index entries in this block.
    nr: u32,
}

/// `load_cache_entries_threaded()`
fn load_cache_entries_threaded(
    map: &[u8],
    version: u32,
    algo: HashAlgo,
    nr_threads: usize,
    ieot: &[IndexEntryOffset],
) -> Result<Vec<CeRef>, Report> {
    // ensure we have no more threads than we have blocks to process
    let nr_threads = nr_threads.min(ieot.len());
    let load = |blocks: &[IndexEntryOffset]| {
        let nr = blocks.iter().map(|block| block.nr as usize).sum();
        let mut out = entries_with_capacity(map, algo, nr);
        for block in blocks {
            load_cache_entry_block(&mut out, map, version, algo, block.offset as usize, block.nr as usize)?;
        }
        Ok::<_, Report>(out)
    };
    scope(|s| {
        let threads: Vec<_> = ieot
            .chunks(ieot.len().div_ceil(nr_threads))
            .map(|blocks| {
                Builder::new()
                    .spawn_scoped(s, move || load(blocks))
                    .unwrap_or_else(|e| die!("unable to create load_cache_entries thread: {}", io_strerror(&e)))
            })
            .collect();
        let mut all = Vec::new();
        for thread in threads {
            let part = thread.join().unwrap_or_else(|_| die!("unable to join load_cache_entries thread"))?;
            let part = part.into_entries();
            if all.is_empty() {
                all = part;
            } else {
                all.extend(part);
            }
        }
        Ok(all)
    })
}

/// The length of the content of an "EOIE" extension: offset and hash. The hash
/// always has the length of SHA-1 here, as in C; see
/// [`read_eoie_extension`].
const EOIE_SIZE: usize = 4 + crate::hash::SHA1_RAWSZ;
const EOIE_SIZE_WITH_HEADER: usize = 4 + 4 + EOIE_SIZE;

/// The end of index entries (EOIE) extension is guaranteed to be last so that it
/// can be found by scanning backwards from the EOF.
///
/// "EOIE", 4-byte length, 4-byte offset, 20-byte hash
///
/// Returns the offset of the first extension. With SHA-256 the extension that
/// is written is longer than what is looked for here, so it is never found.
fn read_eoie_extension(map: &[u8], algo: HashAlgo) -> Option<usize> {
    // ensure we have an index big enough to contain an EOIE extension
    if map.len() < HEADER_LEN + EOIE_SIZE_WITH_HEADER + algo.rawsz() {
        return None;
    }
    // validate the extension signature and size
    let eoie = map.len() - EOIE_SIZE_WITH_HEADER - algo.rawsz();
    if &map[eoie..eoie + 4] != b"EOIE" || be32(map, eoie + 4) as usize != EOIE_SIZE {
        return None;
    }
    // Validate the offset we're going to look for the first extension signature
    // is after the index header and before the eoie extension.
    let offset = be32(map, eoie + 8) as usize;
    if offset < HEADER_LEN || offset >= eoie {
        return None;
    }

    // The hash is computed over extension types and their sizes (but not their
    // contents).  E.g. if we have "TREE" extension that is N-bytes long, "REUC"
    // extension that is M-bytes long, followed by "EOIE", then the hash would be:
    //
    // SHA-1("TREE" + <binary representation of N> +
    //	 "REUC" + <binary representation of M>)
    let mut src_offset = offset;
    let mut c = HashCtx::new(algo);
    while src_offset < eoie {
        c.update(&map[src_offset..src_offset + 8]);
        src_offset += 8 + be32(map, src_offset + 4) as usize;
    }
    let hash = c.finish();
    // The hash of the extension overlaps with the checksum of a SHA-256 index.
    if hash.raw() != map.get(eoie + 12..eoie + 12 + algo.rawsz())? {
        return None;
    }
    // Validate that the extension offsets returned us back to the eoie extension.
    (src_offset == eoie).then_some(offset)
}

const IEOT_VERSION: u32 = 1;

/// `read_ieot_extension()`
fn read_ieot_extension(map: &[u8], algo: HashAlgo, mut offset: usize) -> Option<Vec<IndexEntryOffset>> {
    // find the IEOT extension
    let data = loop {
        if offset > map.len() - algo.rawsz() - 8 {
            return None;
        }
        let size = be32(map, offset + 4) as usize;
        let start = offset + 8;
        if &map[offset..offset + 4] == b"IEOT" {
            break &map[start..map.len().min(start + size)];
        }
        offset = start + size;
    };
    // validate the version is IEOT_VERSION
    let version = data.first_chunk().map_or(0, |v| u32::from_be_bytes(*v));
    if version != IEOT_VERSION {
        error!("invalid IEOT version {}", version as i32);
        return None;
    }
    let (entries, _) = data[4..].as_chunks::<8>();
    if entries.is_empty() {
        error!("invalid number of IEOT entries {}", 0);
        return None;
    }
    Some(entries.iter().map(|e| IndexEntryOffset { offset: be32(e, 0), nr: be32(e, 4) }).collect())
}

/// `write_index_ext_header()`
fn write_index_ext_header(f: &mut Hashfile, eoie: Option<&mut HashCtx>, name: &[u8; 4], sz: usize) {
    let mut header = [0; 8];
    header[..4].copy_from_slice(name);
    header[4..].copy_from_slice(&(sz as u32).to_be_bytes());
    f.write(&header);
    if let Some(eoie) = eoie {
        eoie.update(header);
    }
}

fn write_extension(f: &mut Hashfile, eoie: Option<&mut HashCtx>, name: &[u8; 4], data: &[u8]) {
    write_index_ext_header(f, eoie, name, data.len());
    f.write(data);
}

/// The fields of an entry that have a fixed place, but for the flags.
#[derive(Debug, PartialEq, Eq)]
struct EntryFields {
    stat_data: StatData,
    mode: u32,
    oid: ObjectId,
}

/// Appends these fields as the file has them.
fn append_fields(ondisk: &mut Vec<u8>, EntryFields { stat_data: sd, mode, oid }: &EntryFields) {
    for field in
        [sd.ctime_sec, sd.ctime_nsec, sd.mtime_sec, sd.mtime_nsec, sd.dev, sd.ino, *mode, sd.uid, sd.gid, sd.size]
    {
        ondisk.extend_from_slice(&field.to_be_bytes());
    }
    ondisk.extend_from_slice(oid.raw());
}

/// Reads what `append_fields()` writes.
fn parse_fields(ondisk: &[u8], algo: HashAlgo) -> EntryFields {
    let field = |i: usize| be32(ondisk, 4 * i);
    EntryFields {
        stat_data: StatData {
            ctime_sec: field(0),
            ctime_nsec: field(1),
            mtime_sec: field(2),
            mtime_nsec: field(3),
            dev: field(4),
            ino: field(5),
            uid: field(7),
            gid: field(8),
            size: field(9),
        },
        mode: field(6),
        oid: ObjectId::from_raw(&ondisk[ONDISK_DATA..ONDISK_DATA + algo.rawsz()], algo),
    }
}

/// The flags of an entry in the file: of a name that is too long for its field the length is not there, and the reader looks for the end.
fn ondisk_flags(flags: u32, name_len: usize) -> u16 {
    (flags & !CE_NAMEMASK) as u16 | name_len.min(CE_NAMEMASK as usize) as u16
}

/// How many bytes two names start with that are the same.
fn common_part(previous: &[u8], name: &[u8]) -> usize {
    let mut n = 0;
    while n < previous.len() && n < name.len() && previous[n] == name[n] && name[n] != 0 {
        n += 1;
    }
    n
}

/// Makes the previous name this one, of which it has the first `common` bytes.
fn replace_name(previous: &mut Vec<u8>, name: &[u8], common: usize) {
    previous.truncate(common);
    previous.extend_from_slice(&name[common..]);
}

/// Appends the flags and the name of an entry, which end it. For version 4 `previous` has the length of the previous name, and how many
/// bytes it has in common with this one.
fn append_name(ondisk: &mut Vec<u8>, flags: u32, name: &[u8], previous: Option<(usize, usize)>) {
    ondisk.extend_from_slice(&ondisk_flags(flags, name.len()).to_be_bytes());
    if flags & CE_EXTENDED != 0 {
        ondisk.extend_from_slice(&(((flags & CE_EXTENDED_FLAGS) >> 16) as u16).to_be_bytes());
    }

    match previous {
        None => {
            ondisk.extend_from_slice(name);
            ondisk.resize((ondisk.len() + 8) & !7, 0);
        }
        Some((len, common)) => {
            encode_varint((len - common) as u64, Some(ondisk));
            ondisk.extend_from_slice(&name[common..]);
            ondisk.push(0);
        }
    }
}

/// `ce_write_entry()`; `previous_name` is given for version 4.
fn ce_write_entry(f: &mut Hashfile, ce: &CacheEntry, previous_name: Option<&mut Vec<u8>>, ondisk: &mut Vec<u8>) {
    let name = if ce.has(CE_STRIP_NAME) { b"" } else { ce.name() };
    ondisk.clear();
    append_fields(ondisk, &EntryFields { stat_data: ce.stat_data.get(), mode: ce.mode(), oid: ce.oid() });
    let previous = previous_name.as_deref().map(|previous| (previous.len(), common_part(previous, name)));
    append_name(ondisk, ce.flags(), name, previous);
    if let (Some(name_before), Some((_, common))) = (previous_name, previous) {
        replace_name(name_before, name, common);
    }
    f.write(ondisk);
    ce.clear_flags(CE_STRIP_NAME);
}

/// Whether the index file is still the one whose stat data was recorded when the
/// index was read or written. This stands in for the checksum of an index written
/// without one, so unlike `StatData::compare()` it always compares the inode and
/// the mtime to the nanosecond, whatever core.checkStat and core.useNanosec say:
/// a false "unchanged" would discard an update made by another process, while a
/// false "changed" only skips an opportunistic write. The ctime is left out
/// because renaming the written lockfile into place changes it.
fn index_file_unchanged(sd: &StatData, st: &Stat) -> bool {
    let now = StatData::new(st);
    *sd == StatData { ctime_sec: sd.ctime_sec, ctime_nsec: sd.ctime_nsec, ..now }
}

/// `record_eoie()` and `record_ieot()`: as a convenience, the extensions used
/// for threading are written by default if the user explicitly requested
/// threaded index reads.
fn record_for_threads(key: &str) -> bool {
    let r = the_repository();
    r.config_get_bool(key).unwrap_or_else(|| r.config_get_index_threads().is_some_and(|n| n != 1))
}

fn cache_time(st: &Stat) -> CacheTime {
    CacheTime { sec: st.st_mtime as u32, nsec: st.st_mtime_nsec as u32 }
}

/// Signal that the shared index is used by updating its mtime.
///
/// This way, shared index can be removed if they have not been used for some
/// time.
fn freshen_shared_index(shared_index: &[u8], warn: bool) {
    if !check_and_freshen_file(shared_index, true, None) && warn {
        warning!("could not freshen shared index '{}'", b(shared_index));
    }
}

fn get_shared_index_expire_date() -> u64 {
    static DATE: OnceLock<u64> = OnceLock::new();
    *DATE.get_or_init(|| {
        let configured = the_repository().config_get_expiry("splitindex.sharedindexexpire");
        approxidate(configured.as_deref().unwrap_or(b"2.weeks.ago"))
    })
}

fn should_delete_shared_index(path: &[u8]) -> bool {
    let expiration = get_shared_index_expire_date();
    if expiration == 0 {
        return false;
    }
    match stat(path) {
        Some(st) => st.st_mtime as u64 <= expiration,
        None => {
            error_errno!("could not stat '{}'", b(path));
            false
        }
    }
}

fn clean_shared_index_files(current_hex: &str) {
    let r = the_repository();
    let Some(dir) = read_dir(r.git_dir()) else {
        error_errno!("unable to open git dir: {}", b(r.git_dir()));
        return;
    };
    for entry in dir {
        if entry.name.strip_prefix(b"sharedindex.").is_none_or(|hex| hex == current_hex.as_bytes()) {
            continue;
        }
        let path = repo_git_path(r, &entry.name);
        if should_delete_shared_index(&path) && unlink(&path) != 0 {
            warning_errno!("unable to unlink: {}", b(&path));
        }
    }
}

/// `commit_locked_index()`
fn commit_locked_index(lock: &mut LockFile) -> bool {
    match ALTERNATE_INDEX_OUTPUT.get() {
        Some(name) => lock.commit_to(&name),
        None => lock.commit(),
    }
}

impl IndexState {
    fn check_ce_order(&self) {
        if !VERIFY_CE_ORDER.load(Relaxed) {
            return;
        }
        for pair in self.entries().windows(2) {
            let (ce, next) = (&pair[0], &pair[1]);
            match ce.name().cmp(next.name()) {
                Ordering::Greater => die!("unordered stage entries in index"),
                Ordering::Equal if ce.stage() == 0 => {
                    die!("multiple stage entries for merged file '{}'", b(ce.name()))
                }
                Ordering::Equal if ce.stage() > next.stage() => {
                    die!("unordered stage entries for '{}'", b(ce.name()))
                }
                _ => {}
            }
        }
    }

    fn post_read(&self) {
        self.check_ce_order();
        let r = the_repository();
        let setting = r.settings().core_untracked_cache;
        match setting {
            UntrackedCacheSetting::Remove => remove_untracked_cache(self),
            UntrackedCacheSetting::Write => add_untracked_cache(self),
            // Either an explicit "core.untrackedCache=keep", the default if
            // "core.untrackedCache" isn't configured, or a fallback on an
            // unknown "core.untrackedCache" value.
            UntrackedCacheSetting::Keep => {}
        }
        match r.config_get_split_index() {
            None => {}
            Some(false) => self.remove_split_index(),
            Some(true) => self.add_split_index(),
        }
        self.tweak_fsmonitor();
    }

    fn set_new_index_sparsity(&self) {
        // If the index's repo exists, mark it sparse according to repo settings.
        let full = self.repo.settings().command_requires_full_index;
        if !full && self.is_sparse_index_allowed(0) {
            self.sparse_index.set(SparseIndexMode::Collapsed);
        }
    }

    fn apply_extension(&self, map: &[u8], extension: Extension) {
        match extension {
            Extension::Tree(tree) => *self.cache_tree.borrow_mut() = tree,
            Extension::ResolveUndo(list) => *self.resolve_undo.borrow_mut() = list,
            Extension::Link(link) => self.apply_link_extension(link),
            Extension::Untracked(range) => {
                *self.untracked.borrow_mut() = read_untracked_extension(&map[range], self.repo.hash_algo()).map(Rc::new)
            }
            Extension::Fsmonitor(fsmonitor) => self.apply_fsmonitor_extension(fsmonitor),
            Extension::SparseDirectories => self.sparse_index.set(SparseIndexMode::Collapsed),
        }
    }

    /// `do_read_index()`: reads a single file and returns the number of entries.
    /// Remember to discard the index before reading a different one!
    pub fn read_file(&self, path: &[u8], must_exist: bool) -> usize {
        if self.initialized.get() {
            return self.nr();
        }
        let algo = the_repository().hash_algo();
        self.timestamp.set(CacheTime::default());
        let fd = open(path, libc::O_RDONLY, 0);
        if fd < 0 {
            if !must_exist && errno() == libc::ENOENT {
                self.set_new_index_sparsity();
                self.initialized.set(true);
                return 0;
            }
            die_errno!("{}: index file open failed", b(path));
        }
        let Some(st) = fstat(fd) else { die_errno!("{}: cannot stat the open index", b(path)) };
        let size = st.st_size as usize;
        if size < HEADER_LEN + algo.rawsz() {
            die!("{}: index file smaller than expected", b(path));
        }
        let Some(map) = Mmap::map(fd, 0, size) else {
            die_errno!("{}: unable to map index file{}", b(path), mmap_os_err())
        };
        close(fd);
        let map = &*map;

        if !verify_hdr(map, algo) {
            die!("index file corrupt");
        }
        self.oid.set(ObjectId::from_raw(&map[size - algo.rawsz()..], algo));
        let version = be32(map, 4);
        let nr = be32(map, 8) as usize;
        self.version.set(version);
        self.initialized.set(true);

        let mut nr_threads = match the_repository().config_get_index_threads() {
            None => 1,
            Some(0) => (nr / THREAD_COST).min(online_cpus() as usize),
            Some(n) => n.max(0) as usize,
        };
        let mut extension_offset = None;
        if nr_threads > 1 {
            extension_offset = read_eoie_extension(map, algo);
            if extension_offset.is_some() {
                nr_threads -= 1;
            }
        }
        // Locate and read the index entry offset table so that we can use it to
        // multi-thread the reading of the cache entries.
        let ieot = extension_offset.filter(|_| nr_threads > 1).and_then(|off| read_ieot_extension(map, algo, off));

        let repo = Some(self.repo.trace2_repo_id.load(Relaxed));
        let (entries, extensions) = scope(|s| {
            let extension_thread = extension_offset.map(|offset| {
                Builder::new()
                    .spawn_scoped(s, move || load_index_extensions(repo, map, algo, offset))
                    .unwrap_or_else(|e| die!("unable to create load_index_extensions thread: {}", io_strerror(&e)))
            });
            let loaded = match ieot {
                Some(ieot) => load_cache_entries_threaded(map, version, algo, nr_threads, &ieot).map(|e| (e, 0)),
                None => {
                    let mut out = entries_with_capacity(map, algo, nr);
                    load_cache_entry_block(&mut out, map, version, algo, HEADER_LEN, nr)
                        .map(|end| (out.into_entries(), end))
                }
            };
            let (entries, end) = loaded.unwrap_or_else(|err| err.die());
            // C has undefined behaviour if the table does not match.
            if entries.len() != nr {
                die!("index file corrupt");
            }
            // if we created a thread, join it otherwise load the extensions on
            // the primary thread
            let extensions = match extension_thread {
                Some(t) => t.join().unwrap_or_else(|_| die!("unable to join load_index_extensions thread")),
                None => load_index_extensions(repo, map, algo, end),
            };
            (entries, extensions.unwrap_or_else(|| die!("index file corrupt")))
        });
        if entries.iter().any(|ce| ce.is_sparse_dir()) {
            self.sparse_index.set(SparseIndexMode::Collapsed);
        }
        *self.cache.borrow_mut() = entries;
        self.timestamp.set(cache_time(&st));
        self.file_stat.set(StatData::new(&st));
        for extension in extensions {
            self.apply_extension(map, extension);
        }

        trace2::data_intmax("index", Some(self.repo), "read/version", version.into());
        trace2::data_intmax("index", Some(self.repo), "read/cache_nr", nr as i64);

        // If the command explicitly requires a full index, force it to be full.
        // Otherwise, correct the sparsity based on repository settings and other
        // properties of the index (if necessary).
        let full = self.repo.settings().command_requires_full_index;
        if full {
            self.ensure_full_index();
        } else {
            self.ensure_correct_sparsity();
        }
        self.nr()
    }

    /// `read_index_from()`: reads the index at `path` with its shared index, if
    /// any.
    pub fn read_from(&self, path: &[u8], gitdir: &[u8]) -> usize {
        // initialized covers both .git/index and .git/sharedindex.xxx
        if self.initialized.get() {
            return self.nr();
        }
        trace2::region_enter_printf("index", "do_read_index", Some(self.repo), format_args!("{}", b(path)));
        performance_enter();
        let mut ret = self.read_file(path, false);
        trace_performance_leave!("read cache {}", b(path));
        trace2::region_leave_printf("index", "do_read_index", Some(self.repo), format_args!("{}", b(path)));

        let split_index = self.split_index.borrow().clone();
        let Some(split_index) = split_index.filter(|si| !si.base_oid.get().is_null()) else {
            self.post_read();
            return ret;
        };

        performance_enter();
        let base = Rc::new(IndexState::new(self.repo));
        *split_index.base.borrow_mut() = Some(base.clone());

        let base_oid = split_index.base_oid.get();
        let base_path = xstrfmt!("{}/sharedindex.{}", b(gitdir), base_oid);
        let (read_path, must_exist) = if file_exists(&base_path) {
            (base_path.clone(), false)
        } else {
            (xstrfmt!("{}/sharedindex.{}", b(dirname(path)), base_oid), true)
        };
        trace2::region_enter_printf(
            "index",
            "shared/do_read_index",
            Some(the_repository()),
            format_args!("{}", b(&read_path)),
        );
        ret = base.read_file(&read_path, must_exist);
        trace2::region_leave_printf(
            "index",
            "shared/do_read_index",
            Some(the_repository()),
            format_args!("{}", b(&read_path)),
        );
        if base_oid != base.oid.get() {
            die!("broken index, expect {} in {}, got {}", base_oid, b(&base_path), base.oid.get());
        }

        freshen_shared_index(&base_path, false);
        self.merge_base_index();
        self.post_read();
        trace_performance_leave!("read cache {}", b(&base_path));
        ret
    }

    fn ce_smudge_racily_clean_entry(&self, ce: &CacheEntry) {
        // The only thing we care about in this function is to smudge the falsely
        // clean entry due to touch-update-touch race, so we leave everything else
        // as they are.  We are called for entries whose mtime match the index
        // file mtime.
        //
        // Note that this actually does not do much for gitlinks, for which
        // ce_match_stat_basic() always goes to the actual contents.  The caller
        // checks with is_racy_timestamp() which always says "no" for gitlinks, so
        // we are not called for them ;-)
        let Some(st) = lstat(ce.name()) else { return };
        if ce_match_stat_basic(ce, &st) == 0 && self.ce_modified_check_fs(ce, &st) != 0 {
            // This is "racily clean"; smudge it.  Note that this is a tricky
            // code.  At first glance, it may appear that it can break with this
            // sequence:
            //
            // $ echo xyzzy >frotz
            // $ git-update-index --add frotz
            // $ : >frotz
            // $ sleep 3
            // $ echo filfre >nitfol
            // $ git-update-index --add nitfol
            //
            // but it does not.  When the second update-index runs, it notices
            // that the entry "frotz" has the same timestamp as index, and if we
            // were to smudge it by resetting its size to zero here, then the
            // object name recorded in index is the 6-byte file but the cached
            // stat information becomes zero --- which would then match what we
            // would obtain from the filesystem next time we stat("frotz").
            //
            // However, the second update-index, before calling this function,
            // notices that the cached size is 6 bytes and what is on the
            // filesystem is an empty file, and never calls us, so the cached size
            // information for "frotz" stays 6 which does not match the
            // filesystem.
            ce.set_size(0);
        }
    }

    /// `verify_index_from()`: whether the index still has the checksum of the
    /// file, or, when the index was written without a checksum (index.skipHash),
    /// that the file's stat data has not changed. Any other failure just gives
    /// false.
    fn verify_from(&self, path: &[u8]) -> bool {
        if !self.initialized.get() {
            return false;
        }
        let fd = open(path, libc::O_RDONLY, 0);
        if fd < 0 {
            return false;
        }
        let oid = self.oid.get();
        let unchanged = fstat(fd).is_some_and(|st| {
            if oid.is_null() {
                return index_file_unchanged(&self.file_stat.get(), &st);
            }
            let mut hash = [0; crate::hash::MAX_RAWSZ];
            let hash = &mut hash[..oid.algo().rawsz()];
            st.st_size >= (HEADER_LEN + hash.len()) as i64
                && pread_in_full(fd, hash, st.st_size - hash.len() as i64) == hash.len() as isize
                && hash == oid.raw()
        });
        close(fd);
        unchanged
    }

    fn needs_write(&self) -> bool {
        self.cache_changed.get() != 0 || self.has_racy_timestamp()
    }

    /// `do_write_index()`: on success, `tempfile` is closed.
    fn do_write_index(&self, tempfile: &mut Tempfile, write_extensions: u32, flags: u32) -> bool {
        let start = getnanotime();
        let r = the_repository();
        let algo = r.hash_algo();
        let mut f = Hashfile::new(algo, tempfile.fd(), tempfile.path());
        f.skip_hash = self.repo.settings().index_skip_hash;

        let (mut removed, mut extended) = (0, false);
        for ce in self.entries().iter() {
            if ce.has(CE_REMOVE) {
                removed += 1;
            }
            // reduce extended entries if possible
            ce.clear_flags(CE_EXTENDED);
            if ce.has(CE_EXTENDED_FLAGS) {
                extended = true;
                ce.set_flags(CE_EXTENDED);
            }
        }

        if self.version.get() == 0 {
            self.version.set(get_index_format_default(self.repo));
        }
        // demote version 3 to version 2 when the latter suffices
        if matches!(self.version.get(), 2 | 3) {
            self.version.set(if extended { 3 } else { 2 });
        }
        let version = self.version.get();
        let entries = self.nr();

        f.write(CACHE_SIGNATURE);
        f.write(&version.to_be_bytes());
        f.write(&((entries - removed) as u32).to_be_bytes());

        let nr_threads = r.config_get_index_threads().unwrap_or(1);
        let mut ieot: Option<(usize, Vec<IndexEntryOffset>)> = None;
        if nr_threads != 1 && record_for_threads("index.recordoffsettable") {
            // ensure default number of ieot blocks maps evenly to the default
            // number of threads that will process them leaving room for the thread
            // to load the index extensions.
            let blocks = if nr_threads == 0 {
                (entries / THREAD_COST).min(online_cpus() as usize - 1)
            } else {
                entries.min(nr_threads.max(0) as usize)
            };
            // no reason to write out the IEOT extension if we don't have enough
            // blocks to utilize multi-threading
            if blocks > 1 {
                ieot = Some((entries.div_ceil(blocks), Vec::with_capacity(blocks)));
            }
        }

        let mut offset = f.total();
        let mut nr = 0;
        let mut drop_cache_tree = self.drop_cache_tree.get();
        let mut previous_name = (version == 4).then(Vec::new);
        let mut allow_null = None;
        let mut ondisk = Vec::new();
        for i in 0..entries {
            let ce = self.ce(i);
            if ce.has(CE_REMOVE) {
                continue;
            }
            if !ce.uptodate() && self.is_racy_timestamp(&ce) {
                self.ce_smudge_racily_clean_entry(&ce);
            }
            if ce.oid().is_null() {
                if !*allow_null.get_or_insert_with(|| git_env_bool("GIT_ALLOW_NULL_SHA1", false)) {
                    error!("cache entry has null sha1: {}", b(ce.name()));
                    return false;
                }
                warning!("cache entry has null sha1: {}", b(ce.name()));
                drop_cache_tree = true;
            }
            if let Some((block_len, table)) = &mut ieot
                && i > 0
                && i % *block_len == 0
            {
                table.push(IndexEntryOffset { offset: offset as u32, nr });
                // If we have a V4 index, set the first byte to an invalid
                // character to ensure there is nothing common with the previous
                // entry
                if let Some(first) = previous_name.as_mut().and_then(|name| name.first_mut()) {
                    *first = 0;
                }
                nr = 0;
                offset = f.total();
            }
            ce_write_entry(&mut f, &ce, previous_name.as_mut(), &mut ondisk);
            nr += 1;
        }
        if let Some((_, table)) = &mut ieot
            && nr > 0
        {
            table.push(IndexEntryOffset { offset: offset as u32, nr });
        }
        offset = f.total();

        // The extension headers must be hashed on their own for the EOIE
        // extension.
        let mut eoie = record_for_threads("index.recordendofindexentries").then(|| HashCtx::new(algo));

        // Lets write out CACHE_EXT_INDEXENTRYOFFSETTABLE first so that we can
        // minimize the number of extensions we have to scan through to find it
        // during load.  Write it out regardless of the write_extensions parameter
        // as we need it when loading the shared index.
        let mut sb = Vec::new();
        if let Some((_, table)) = &ieot {
            sb.extend_from_slice(&IEOT_VERSION.to_be_bytes());
            for block in table {
                sb.extend_from_slice(&block.offset.to_be_bytes());
                sb.extend_from_slice(&block.nr.to_be_bytes());
            }
            write_extension(&mut f, eoie.as_mut(), b"IEOT", &sb);
        }

        if write_extensions & WRITE_SPLIT_INDEX_EXTENSION != 0
            && let Some(si) = &*self.split_index.borrow()
        {
            if self.is_sparse() {
                die!("cannot write split index for a sparse index");
            }
            sb.clear();
            si.write_link_extension(&mut sb);
            write_extension(&mut f, eoie.as_mut(), b"link", &sb);
        }
        if write_extensions & WRITE_CACHE_TREE_EXTENSION != 0
            && !drop_cache_tree
            && let Some(tree) = &*self.cache_tree.borrow()
        {
            sb.clear();
            cache_tree_write(self.repo, &mut sb, tree);
            write_extension(&mut f, eoie.as_mut(), b"TREE", &sb);
        }
        if write_extensions & WRITE_RESOLVE_UNDO_EXTENSION != 0
            && let Some(list) = &*self.resolve_undo.borrow()
        {
            sb.clear();
            resolve_undo_write(&mut sb, list);
            write_extension(&mut f, eoie.as_mut(), b"REUC", &sb);
        }
        let with_fsmonitor =
            write_extensions & WRITE_FSMONITOR_EXTENSION != 0 && self.fsmonitor_last_update.borrow().is_some();
        if write_extensions & WRITE_UNTRACKED_CACHE_EXTENSION != 0 && self.untracked.borrow().is_some() {
            // The monitor could not say what changed (see the trivial response in
            // refresh_fsmonitor()), so nothing kept the valid bits up to date.
            // Check them before they are saved next to the new token, which later
            // commands trust even when this command did not look for untracked
            // files.
            if with_fsmonitor && self.untracked.borrow().as_ref().is_some_and(|u| !u.use_fsmonitor.get()) {
                let nr = untracked_cache_invalidate_stale_dirs(self) as i64;
                trace2::data_intmax("index", Some(self.repo), "extension/untr/invalidated", nr);
            }
            sb.clear();
            if let Some(untracked) = &*self.untracked.borrow() {
                write_untracked_extension(&mut sb, untracked, self.repo.hash_algo());
            }
            write_extension(&mut f, eoie.as_mut(), b"UNTR", &sb);
        }
        if with_fsmonitor {
            sb.clear();
            self.write_fsmonitor_extension(&mut sb);
            write_extension(&mut f, eoie.as_mut(), b"FSMN", &sb);
        }
        if self.is_sparse() {
            write_index_ext_header(&mut f, eoie.as_mut(), b"sdir", 0);
        }

        // CACHE_EXT_ENDOFINDEXENTRIES must be written as the last entry before
        // the SHA1 so that it can be found and processed before all the index
        // entries are read.  Write it out regardless of the write_extensions
        // parameter as we need it when loading the shared index.
        if let Some(eoie) = eoie {
            sb.clear();
            sb.extend_from_slice(&(offset as u32).to_be_bytes());
            sb.extend_from_slice(eoie.finish().raw());
            write_extension(&mut f, None, b"EOIE", &sb);
        }

        if !seal_index(
            flags,
            ALTERNATE_INDEX_OUTPUT.get().is_some(),
            |options| {
                self.oid.set(f.finalize(FSYNC_COMPONENT_INDEX, options).0);
            },
            || tempfile.close(),
        ) {
            error!("could not close '{}'", b(tempfile.path()));
            return false;
        }
        let Some(st) = stat(tempfile.path()) else { return false };
        self.timestamp.set(cache_time(&st));
        self.file_stat.set(StatData::new(&st));
        performance_fl(
            file!(),
            line!(),
            getnanotime() - start,
            Some(format_args!("write index, changed mask = {:x}", self.cache_changed.get())),
        );
        trace2::data_intmax("index", Some(self.repo), "write/version", version.into());
        trace2::data_intmax("index", Some(self.repo), "write/cache_nr", self.nr() as i64);
        true
    }

    fn do_write_locked_index(&self, lock: &mut LockFile, flags: u32, write_extensions: u32) -> bool {
        let was_full = !self.is_sparse();
        self.convert_to_sparse(0);

        finish_index(
            lock,
            flags,
            |lock| {
                let lock_path = lock.path().to_vec();
                trace2::region_enter_printf(
                    "index",
                    "do_write_index",
                    Some(self.repo),
                    format_args!("{}", b(&lock_path)),
                );
                let written = self.do_write_index(lock.temp(), write_extensions, flags);
                trace2::region_leave_printf(
                    "index",
                    "do_write_index",
                    Some(self.repo),
                    format_args!("{}", b(&lock_path)),
                );

                if was_full {
                    self.ensure_full_index();
                }
                written
            },
            commit_locked_index,
            |lock| lock.close(),
            || {
                let arg = |flag: &Cell<bool>| if flag.replace(false) { "1" } else { "0" };
                let args = [arg(&self.updated_workdir), arg(&self.updated_skipworktree)];
                run_hooks_l(Some(the_repository()), "post-index-change", &args);
            },
        )
    }

    fn write_split_index(&self, lock: &mut LockFile, flags: u32) -> bool {
        self.prepare_to_write_split_index();
        let ret = self.do_write_locked_index(lock, flags, WRITE_ALL_EXTENSIONS);
        self.finish_writing_split_index();
        ret
    }

    fn write_shared_index(&self, si: &SplitIndex, temp: &mut Tempfile, flags: u32) -> bool {
        let r = the_repository();
        let was_full = !self.is_sparse();
        let base = self.move_cache_to_base_index();
        self.convert_to_sparse(0);

        let temp_path = temp.path().to_vec();
        trace2::region_enter_printf("index", "shared/do_write_index", Some(r), format_args!("{}", b(&temp_path)));
        let written = base.do_write_index(temp, WRITE_NO_EXTENSION, flags);
        trace2::region_leave_printf("index", "shared/do_write_index", Some(r), format_args!("{}", b(&temp_path)));

        if was_full {
            self.ensure_full_index();
        }
        finish_shared(
            written,
            || {
                if adjust_shared_perm(r, &temp_path) != 0 {
                    error!("cannot fix permission bits on '{}'", b(&temp_path));
                    return false;
                }
                true
            },
            || {
                let hex = base.oid.get().to_string();
                temp.rename(&repo_git_path(r, format!("sharedindex.{hex}"))).then_some(hex)
            },
            |hex| {
                si.base_oid.set(base.oid.get());
                clean_shared_index_files(&hex);
            },
        )
    }

    fn too_many_not_shared_entries(&self) -> bool {
        const DEFAULT_MAX_PERCENT_SPLIT_CHANGE: i64 = 20;
        let max_split = match the_repository().config_get_max_percent_split_change() {
            // not or badly configured: use the default value
            -1 => DEFAULT_MAX_PERCENT_SPLIT_CHANGE,
            0 => return true,    // 0% means always write a new shared index
            100 => return false, // 100% means never write a new shared index
            n => n.into(),
        };
        // Count not shared entries
        let not_shared = self.entries().iter().filter(|ce| ce.index.get() == 0).count();
        (self.nr() as i64) * max_split < not_shared as i64 * 100
    }

    /// `write_locked_index()`: writes the index while holding an already-taken
    /// lock. Closes the lock, and if `COMMIT_LOCK` is given, commits it. Returns
    /// whether it succeeded.
    ///
    /// Unless a split index is in use, writes the index into the lockfile.
    ///
    /// With a split index, writes the shared index to a temporary file, adjusts
    /// its permissions and renames it into place, then writes the split index to
    /// the lockfile. If the temporary file for the shared index cannot be
    /// created, falls back to the behavior described in the previous paragraph.
    ///
    /// With `COMMIT_LOCK`, the lock is always committed or rolled back. Without
    /// it, the lock is closed, but neither committed nor rolled back.
    ///
    /// If `SKIP_IF_UNCHANGED` is given and the index is unchanged, nothing is
    /// written (and the lock is rolled back if `COMMIT_LOCK` is given).
    #[must_use]
    pub fn write_locked(&self, lock: &mut LockFile, flags: u32) -> bool {
        if git_env_bool("GIT_TEST_CHECK_CACHE_TREE", false) && !self.cache_tree_verify() {
            return false;
        }
        let skip = flags & SKIP_IF_UNCHANGED != 0 && self.cache_changed.get() == 0;
        with_index_lock(lock, flags, skip, |lock| {
            if self.fsmonitor_last_update.borrow().is_some() {
                self.fill_fsmonitor_bitmap();
            }
            self.write_locked_1(lock, flags)
        })
    }

    fn write_locked_1(&self, lock: &mut LockFile, flags: u32) -> bool {
        let r = the_repository();
        let test_split_index_env = git_env_bool("GIT_TEST_SPLIT_INDEX", false);
        let si = self.split_index.borrow().clone();
        if (si.is_none() && !test_split_index_env)
            || ALTERNATE_INDEX_OUTPUT.get().is_some()
            || self.cache_changed.get() & !EXTMASK != 0
        {
            return self.do_write_locked_index(lock, flags, !WRITE_SPLIT_INDEX_EXTENSION);
        }

        let si = match si {
            Some(si) => {
                if test_split_index_env && si.base_oid.get().raw()[0] & 15 < 6 {
                    self.mark_changed(SPLIT_INDEX_ORDERED);
                }
                si
            }
            None => {
                self.mark_changed(SPLIT_INDEX_ORDERED);
                self.init_split_index()
            }
        };
        if self.too_many_not_shared_entries() {
            self.mark_changed(SPLIT_INDEX_ORDERED);
        }

        let new_shared_index = self.cache_changed.get() & SPLIT_INDEX_ORDERED != 0;
        let ret = publish_split(
            lock,
            new_shared_index,
            |lock| {
                // Same initial permissions as the main .git/index file
                let Some(mut temp) = mks_tempfile_sm(&repo_git_path(r, "sharedindex_XXXXXX"), 0, 0o666) else {
                    return Err(self.do_write_locked_index(lock, flags, !WRITE_SPLIT_INDEX_EXTENSION));
                };
                Ok(with_shared_temp(&mut temp, |temp| self.write_shared_index(&si, temp, flags)))
            },
            |lock| self.write_split_index(lock, flags),
        );
        // Freshen the shared index only if the split-index was written
        if ret && !new_shared_index && !si.base_oid.get().is_null() {
            freshen_shared_index(&repo_git_path(r, format!("sharedindex.{}", si.base_oid.get())), true);
        }
        ret
    }
}

fn with_index_lock(lock: &mut LockFile, flags: u32, skip: bool, write: impl FnOnce(&mut LockFile) -> bool) -> bool {
    let result = skip || write(lock);
    if flags & COMMIT_LOCK != 0 {
        lock.rollback();
    }
    result
}

fn seal_index(flags: u32, alternate: bool, finalize: impl FnOnce(u32), close: impl FnOnce() -> bool) -> bool {
    let fsync = !alternate && flags & COMMIT_LOCK != 0;
    let csum_fsync = if fsync { CSUM_FSYNC } else { 0 };
    finalize(CSUM_HASH_IN_STREAM | csum_fsync);
    close()
}

fn finish_index<L>(
    lock: &mut L,
    flags: u32,
    write: impl FnOnce(&mut L) -> bool,
    commit: impl FnOnce(&mut L) -> bool,
    close: impl FnOnce(&mut L) -> bool,
    hook: impl FnOnce(),
) -> bool {
    if !write(lock) {
        return false;
    }
    let ret = if flags & COMMIT_LOCK != 0 { commit(lock) } else { close(lock) };
    hook();
    ret
}

fn with_shared_temp(temp: &mut Tempfile, write: impl FnOnce(&mut Tempfile) -> bool) -> bool {
    let written = write(temp);
    let saved_errno = errno();
    if temp.is_active() {
        temp.delete();
    }
    crate::usage::set_errno(saved_errno);
    written
}

fn finish_shared<N>(
    written: bool,
    chmod: impl FnOnce() -> bool,
    rename: impl FnOnce() -> Option<N>,
    record: impl FnOnce(N),
) -> bool {
    if !written || !chmod() {
        return false;
    }
    let Some(name) = rename() else { return false };
    record(name);
    true
}

fn publish_split<L>(
    lock: &mut L,
    new_base: bool,
    shared: impl FnOnce(&mut L) -> Result<bool, bool>,
    split: impl FnOnce(&mut L) -> bool,
) -> bool {
    if new_base {
        match shared(lock) {
            Err(full_index_result) => return full_index_result,
            Ok(false) => return false,
            Ok(true) => (),
        }
    }
    split(lock)
}

impl Repository {
    /// `repo_update_index_if_able()`: the index is written if it has changed
    /// since it was read, but the file has not.
    pub fn update_index_if_able(&'static self, lock: &mut LockFile) {
        let index = self.index();
        if index.needs_write() && index.verify_from(self.index_file()) {
            let _ = index.write_locked(lock, COMMIT_LOCK);
        } else {
            lock.rollback();
        }
    }

    /// `repo_lock_and_update_index_if_able()`
    pub fn lock_and_update_index_if_able(&'static self) {
        let mut lock = LockFile::new();
        if self.index().needs_write() && self.hold_locked_index(&mut lock, 0) >= 0 {
            self.update_index_if_able(&mut lock);
        }
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::proofs::reporting;

    use crate::tempfile::publication as io;

    #[allow(dead_code, reason = "only named by attributes")]
    fn alternate_name(_: &Text) -> Option<Vec<u8>> {
        Some(b"other".to_vec())
    }

    #[allow(dead_code, reason = "only named by attributes")]
    fn alternate_rename(from: &[u8], to: &[u8]) -> i32 {
        assert!(to == b"other", "alternate publication target");
        // Reuse the normal descriptor and phase observer after checking the actual destination.
        io::rename(from, b"index")
    }

    reporting! {
    #[kani::stub(crate::wrapper::close, io::close)]
    #[kani::stub(crate::wrapper::rmdir_or_warn, io::no_directory)]
    #[kani::unwind(24)]
    #[kani::stub(crate::tempfile::Tempfile::deactivate, io::deactivate)]
    #[kani::stub(crate::wrapper::rename, alternate_rename)]
    #[kani::stub(crate::wrapper::unlink_or_warn, io::unlink)]
    #[kani::stub(crate::usage::errno, io::errno)]
    #[kani::stub(crate::usage::set_errno, io::set_errno)]
    #[kani::stub(Text::get, alternate_name)]
    fn s03_alternate() {
        let (data, closed, fail, flags): (bool, bool, bool, u32) = kani::any();
        let mut lock = LockFile::held_for_proof(io::start(false, closed, fail));
        let result = with_index_lock(&mut lock, flags, false, |lock| {
            finish_index(lock, flags, |lock| data && seal_index(
                flags, ALTERNATE_INDEX_OUTPUT.get().is_some(), |options| {
                    assert!(options & CSUM_HASH_IN_STREAM != 0 && options & CSUM_FSYNC == 0);
                    io::sealed();
                }, || lock.temp().close()), commit_locked_index, LockFile::close, || {})
        });
        let commit = flags & COMMIT_LOCK != 0;
        let written = data && closed;
        assert!(result == (written && (!commit || !fail)));
        assert!(lock.is_locked() != commit);
        let phase = if commit { if result { 3 } else { 4 } } else { u8::from(written) };
        assert!(io::phase() == phase, "alternate lock lifecycle");
        kani::cover!(commit & result, "alternate committed");
        kani::cover!(commit & written & fail, "rename failed");
        kani::cover!(commit & data & !closed, "close failed");
        kani::cover!(!commit & result, "caller owns lock");
        std::mem::forget(lock);
        kani::cover!(true, "the end is reached");
    }
    }

    fn seal_for_publication(temp: &mut Tempfile, flags: u32) -> bool {
        seal_index(
            flags,
            false,
            |options| {
                assert!(options & CSUM_HASH_IN_STREAM != 0);
                assert!((options & CSUM_FSYNC != 0) == (flags & COMMIT_LOCK != 0), "sync requested before publication");
                io::sealed();
            },
            || temp.close(),
        )
    }

    reporting! {
    #[kani::stub(crate::wrapper::close, io::close)]
    #[kani::stub(crate::wrapper::rmdir_or_warn, io::no_directory)]
    #[kani::unwind(24)]
    #[kani::stub(crate::tempfile::Tempfile::deactivate, io::deactivate)]
    #[kani::stub(crate::wrapper::rename, io::rename)]
    #[kani::stub(crate::wrapper::unlink_or_warn, io::unlink)]
    #[kani::stub(crate::usage::errno, io::errno)]
    #[kani::stub(crate::usage::set_errno, io::set_errno)]
    fn s03_names() {
        let (data, closed, fail, skip, flags): (bool, bool, bool, bool, u32) = kani::any();
        let mut lock = LockFile::held_for_proof(io::start(false, closed, fail));
        let result = with_index_lock(&mut lock, flags, skip, |lock| {
            finish_index(lock, flags, |lock| data && seal_for_publication(lock.temp(), flags),
                LockFile::commit, LockFile::close, || {})
        });
        let written = data && closed;
        let commit = flags & COMMIT_LOCK != 0;
        assert!(result == (skip || (written && (!commit || !fail))));
        let expected = if commit {
            if !skip && written && !fail { 3 } else { 4 }
        } else if !skip && written { 1 } else { 0 };
        assert!(io::phase() == expected, "commit or attempt lock cleanup");
        kani::cover!(true, "the end is reached");
    }

    #[kani::stub(crate::wrapper::close, io::close)]
    #[kani::stub(crate::wrapper::rmdir_or_warn, io::no_directory)]
    #[kani::unwind(24)]
    #[kani::stub(crate::tempfile::Tempfile::deactivate, io::deactivate)]
    #[kani::stub(crate::wrapper::rename, io::rename)]
    #[kani::stub(crate::wrapper::unlink_or_warn, io::unlink)]
    #[kani::stub(crate::usage::errno, io::errno)]
    #[kani::stub(crate::usage::set_errno, io::set_errno)]
    fn s04_names() {
        let (data, closed, mode, fail, index): (bool, bool, bool, bool, bool) = kani::any();
        let mut temp = io::start(true, closed, fail);
        let recorded = Cell::new(false);
        let result = publish_split(&mut (), true, |_| {
            Ok(with_shared_temp(&mut temp, |temp| {
                let written = data && seal_for_publication(temp, COMMIT_LOCK);
                finish_shared(written, || mode, || temp.rename(b"sharedindex.a").then_some(()), |_| {
                    assert!(io::phase() == 3, "reference only renamed base");
                    recorded.set(true);
                })
            }))
        }, |_| {
            assert!(recorded.get() && io::phase() == 3, "split references published base");
            index
        });
        let published = data && closed && mode && !fail;
        assert!(result == (published && index));
        assert!(io::phase() == if published { 3 } else { 4 }, "shared rename or cleanup");
        kani::cover!(true, "the end is reached");
    }

    }

    #[kani::proof]
    fn s03_seal() {
        let (flags, alternate, closed): (u32, bool, bool) = kani::any();
        let trace = Cell::new(None);
        let result = seal_index(
            flags,
            alternate,
            |options| trace.set(Some(options)),
            || {
                let Some(bits) = trace.get() else { panic!("finalize before close") };
                assert!(bits & CSUM_HASH_IN_STREAM != 0);
                assert!((bits & CSUM_FSYNC != 0) == (!alternate && flags & COMMIT_LOCK != 0), "request index sync");
                trace.set(None);
                closed
            },
        );
        assert!(trace.get().is_none() && result == closed);
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    fn s03_finish() {
        let flags: u32 = kani::any();
        let (written, finished): (bool, bool) = kani::any();
        let mut trace = 0;
        let mut hooked = false;
        let result = finish_index(
            &mut trace,
            flags,
            |t| {
                *t = 1;
                written
            },
            |t| {
                assert!(*t == 1 && written, "commit after write");
                *t = 2;
                finished
            },
            |t| {
                assert!(*t == 1 && written, "close after write");
                *t = 3;
                finished
            },
            || hooked = true,
        );
        assert!(
            trace
                == if !written {
                    1
                } else if flags & COMMIT_LOCK != 0 {
                    2
                } else {
                    3
                }
        );
        assert!(hooked == written && result == (written && finished));
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    fn s04_shared() {
        let (written, mode, moved): (bool, bool, bool) = kani::any();
        let token: u32 = kani::any();
        let trace = Cell::new(0);
        let ok = finish_shared(
            written,
            || {
                trace.set(1);
                mode
            },
            || {
                assert!(written && trace.get() == 1 && mode, "shared rename after write and chmod");
                trace.set(2);
                moved.then_some(token)
            },
            |name| {
                assert!(trace.get() == 2 && moved && name == token, "record after rename");
                trace.set(3);
            },
        );
        assert!(ok == (written && mode && moved));
        assert!(
            trace.get()
                == if !written {
                    0
                } else if !mode {
                    1
                } else if !moved {
                    2
                } else {
                    3
                }
        );
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    fn s04_split() {
        let (new, fallback, base, index): (bool, bool, bool, bool) = kani::any();
        let mut trace = 0;
        let result = publish_split(
            &mut trace,
            new,
            |t| {
                *t = 1;
                if fallback { Err(base) } else { Ok(base) }
            },
            |t| {
                assert!(!new || (*t == 1 && !fallback && base), "shared before split");
                *t = 2;
                index
            },
        );
        let split = !new || (!fallback && base);
        assert!(trace == if split { 2 } else { 1 });
        assert!(result == if split { index } else { fallback && base });
        kani::cover!(true, "the end is reached");
    }

    /// Stand for the hash functions, which are correct (T5): the hash of some data is any hash.
    #[allow(dead_code, reason = "only named by attributes")]
    fn hash_update(_: &mut HashCtx, _: impl AsRef<[u8]>) {}

    #[allow(dead_code, reason = "only named by attributes")]
    fn hash_finish(_: HashCtx) -> ObjectId {
        let algo = if kani::any() { HashAlgo::Sha1 } else { HashAlgo::Sha256 };
        ObjectId::from_raw(&kani::any::<[u8; 32]>()[..algo.rawsz()], algo)
    }

    fn any_algo() -> HashAlgo {
        if kani::any() { HashAlgo::Sha1 } else { HashAlgo::Sha256 }
    }

    /// A file is refused before if it has no room for the header and the hash.
    fn any_file<'a>(map: &'a [u8], algo: HashAlgo) -> &'a [u8] {
        let end: usize = kani::any_where(|&end| HEADER_LEN + algo.rawsz() <= end && end <= map.len());
        &map[..end]
    }

    reporting! {
        #[kani::unwind(82)]
        #[kani::stub(crate::hash::HashCtx::update, hash_update)]
        #[kani::stub(crate::hash::HashCtx::finish, hash_finish)]
        fn e16_end_of_entries_is_total() {
            let algo = any_algo();
            let bytes: [u8; 100] = kani::any();
            let map = any_file(&bytes, algo);
            let got = read_eoie_extension(map, algo);
            assert!(got.is_none_or(|offset| HEADER_LEN <= offset && offset + 8 <= map.len()), "within the file");
            kani::cover!(got.is_some(), "accepted");
            kani::cover!(got.is_none(), "refused");
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(10)]
        fn e16_offset_table_is_total() {
            let algo = any_algo();
            let bytes: [u8; 84] = kani::any();
            let map = any_file(&bytes, algo);
            let got = read_ieot_extension(map, algo, kani::any());
            assert!(got.as_ref().is_none_or(|blocks| !blocks.is_empty() && 8 * blocks.len() <= map.len()), "within the file");
            kani::cover!(got.is_some_and(|blocks| blocks.len() == 2), "a table");
            kani::cover!(true, "the end is reached");
        }

        /// One extension at any place. The next one is behind it, so that the loop over them ends.
        #[kani::unwind(10)]
        fn e16_extension_is_total() {
            let algo = any_algo();
            let bytes: [u8; 84] = kani::any();
            let map = any_file(&bytes, algo);
            let offset: usize = kani::any();
            let got = extension_at(map, algo, offset);
            if let Some((name, data, next)) = &got {
                assert!(name.len() == 4 && data.start <= data.end && data.end <= map.len(), "the extension is in the file");
                assert!(offset < *next, "it goes on");
            }
            kani::cover!(got.as_ref().is_some_and(|(_, data, next)| data.end < *next), "longer than the file");
            kani::cover!(got.is_none(), "the end");
            kani::cover!(true, "the end is reached");
        }
    }

    /// Any entry, behind one with a name of up to three bytes or none.
    fn entry<const SIZE: usize>(algo: HashAlgo, version: u32) {
        let bytes: [u8; SIZE] = kani::any();
        let end: usize = kani::any_where(|&end| end <= SIZE);
        let previous: [u8; 3] = kani::any();
        let len: usize = kani::any_where(|&len| len <= 3);
        let previous = kani::any::<bool>().then_some(&previous[..len]);
        let got = parse_entry(&bytes[..end], version, algo, previous);
        if let Ok(entry) = &got {
            assert!(ONDISK_DATA + algo.rawsz() + 2 <= entry.suffix.start, "behind the flags");
            assert!(entry.suffix.start <= entry.suffix.end && entry.suffix.end < end, "within the file");
            assert!(entry.copy_len <= previous.map_or(0, <[u8]>::len), "within the previous name");
            assert!(entry.size > entry.suffix.end, "it goes on");
            let i: usize = kani::any();
            assert!(!entry.suffix.contains(&i) || bytes[i] != 0, "no NUL in the name");
            assert!(bytes[entry.suffix.end] == 0, "a NUL behind it");
        }
        kani::cover!(got.as_ref().is_ok_and(|entry| version != 4 || entry.copy_len == 2), "an entry");
        kani::cover!(got.is_err(), "refused");
    }

    reporting! {
        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e15_entry_sha1_is_total() {
            entry::<70>(HashAlgo::Sha1, 4);
            entry::<70>(HashAlgo::Sha1, 3);
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e15_entry_sha256_is_total() {
            entry::<82>(HashAlgo::Sha256, 4);
            entry::<82>(HashAlgo::Sha256, 3);
            kani::cover!(true, "the end is reached");
        }
    }

    /// An entry behind `others` others, the last one with a name of `OLD` bytes of which the new one has `COMMON`. It is written as
    /// `ce_write_entry()` does (E13, E14), so that the solver knows the sizes. With `fields` they are any and the
    /// names fixed, without it the other way round.
    fn stored<const COMMON: usize, const OLD: usize, const N: usize>(
        algo: HashAlgo,
        version: u32,
        others: usize,
        fields: bool,
    ) {
        let (old, mut name) = if fields { ([b'o'; OLD], [b'n'; N]) } else { (any_name::<OLD>(), any_name::<N>()) };
        let flags = some_flags(true);
        name[..COMMON].copy_from_slice(&old[..COMMON]);
        let mut out = SendEntries::with_capacity(8);
        if others == 2 {
            out.alloc_after(algo.null_oid(), 0, &[b'a'; 256]);
        }
        out.alloc_after(algo.null_oid(), 0, part_of(&old)).set_mode(7);

        let mut ondisk = Vec::with_capacity(128);
        let head: [u8; 72] = if fields { kani::any() } else { [0; 72] };
        ondisk.extend_from_slice(&head[..ONDISK_DATA + algo.rawsz()]);
        append_name(&mut ondisk, flags, part_of(&name), (version == 4).then_some((OLD, COMMON)));
        let size = ondisk.len();
        ondisk.extend_from_slice(b"next");
        let got = if fields {
            let Ok(n) = create_from_disk(&mut out, &ondisk, version, algo, 0, false) else { panic!("refused") };
            n
        } else {
            // Version 4, short name: the suffix ends just before its terminating NUL.
            let suffix = size - 1 - (N - COMMON)..size - 1;
            let flags = (flags & !CE_NAMEMASK) | N as u32;
            let parsed = ParsedEntry { flags, copy_len: COMMON, suffix, size };
            store_entry(&mut out, &ondisk, algo, parsed)
        };
        assert!(got == size, "length");

        let entries = out.into_entries();
        assert!(entries.len() == others + 1, "one more");
        let (last, ce) = (&entries[others - 1], &entries[others]);
        let got = parse_fields(&ondisk, algo);
        assert!(ce.namelen() == N && last.namelen() == OLD, "length of the names");
        if fields {
            assert!(ce.mode() == got.mode, "the mode");
            assert!(ce.stat_data.get() == got.stat_data, "the state of the file");
            let (oid, expected) = (ce.oid(), got.oid);
            assert!((0..algo.rawsz()).all(|i| oid.raw()[i] == expected.raw()[i]), "the hash");
        }
        assert!((0..N).all(|i| ce.name()[i] == name[i]), "the name");
        assert!((0..OLD).all(|i| last.name()[i] == old[i]), "the name of the other");
        assert!(last.mode() == 7, "the mode of the other");
        assert!(ce.flags() == kept(flags, true), "the flags");
        std::mem::forget(entries);
    }

    fn prefixed(roll: bool) {
        let algo = HashAlgo::Sha1;
        let mut out = SendEntries::with_capacity(3);
        if roll {
            out.alloc_after(algo.null_oid(), 0, &[b'a'; 256]);
        }
        let prev = out.alloc_after(algo.null_oid(), 0, b"old");
        prev.set_mode(7);
        let snapshot = (prev.mode(), prev.flags(), prev.stat_data.get(), prev.oid());
        // Offset 1, 60 field bytes, flags with length 3, strip one, suffix and NUL, then a sentinel.
        let mut map = [0u8; 67];
        let head: [u8; 60] = kani::any();
        map[1..61].copy_from_slice(&head);
        let suffix = any_name::<1>()[0];
        map[61..].copy_from_slice(&[0x90, 3, 1, suffix, 0, 42]);
        let size = 65;
        let bad = create_from_disk(&mut out, &map[..61], 4, algo, 1, false);
        kani::cover!(bad.is_err(), "missing flags");
        assert!(bad.is_err());
        // Separate parsing (e15_entry_sha1_is_total) from storage: the concrete v4 header
        // above strips one byte from "old" and adds one byte at offset 63 of the entry.
        let parsed = ParsedEntry { flags: 0x9003, copy_len: 2, suffix: 63..64, size };
        assert!(store_entry(&mut out, &map[1..], algo, parsed) == size, "compressed advance");
        let entries = out.into_entries();
        let i = if roll { 2 } else { 1 };
        assert!(entries.len() == i + 1, "only one append");
        let prev = &entries[i - 1];
        assert!(prev.mode() == snapshot.0, "previous mode unchanged");
        assert!(prev.flags() == snapshot.1 && prev.stat_data.get() == snapshot.2);
        assert!(prev.name() == b"old");
        let ce = &entries[i];
        let fields = parse_fields(&head, algo);
        assert!(ce.mode() == fields.mode && ce.stat_data.get() == fields.stat_data);
        let (old, new) = (prev.oid(), ce.oid());
        for j in 0..5 {
            assert!(be32(old.raw(), 4 * j) == be32(snapshot.3.raw(), 4 * j));
            assert!(be32(new.raw(), 4 * j) == be32(fields.oid.raw(), 4 * j));
        }
        assert!(ce.flags() == 0x9000 && ce.name() == [b'o', b'l', suffix]);
        std::mem::forget(entries);
    }

    reporting! {
        #[kani::unwind(8)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e15_prefix_same() {
            prefixed(false);
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(8)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e15_prefix_roll() {
            prefixed(true);
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e15_name_is_stored() {
            stored::<2, 3, 4>(HashAlgo::Sha1, 4, 1, false);
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(34)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e15_fields_are_stored_sha1() {
            stored::<2, 3, 4>(HashAlgo::Sha1, 4, 1, true);
            kani::cover!(true, "the end is reached");
        }
    }

    reporting! {
        #[kani::unwind(34)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e15_fields_are_stored_sha256() {
            stored::<0, 1, 3>(HashAlgo::Sha256, 3, 1, true);
            kani::cover!(true, "the end is reached");
        }

        /// There is no room for it in the chunk of the others.
        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e15_name_is_stored_in_a_new_chunk() {
            stored::<2, 3, 4>(HashAlgo::Sha1, 4, 2, false);
            kani::cover!(true, "the end is reached");
        }
    }

    /// The fields with a fixed place, with anything behind them.
    fn fields<const SIZE: usize>(algo: HashAlgo) {
        let stat_data = StatData {
            ctime_sec: kani::any(),
            ctime_nsec: kani::any(),
            mtime_sec: kani::any(),
            mtime_nsec: kani::any(),
            dev: kani::any(),
            ino: kani::any(),
            uid: kani::any(),
            gid: kani::any(),
            size: kani::any(),
        };
        let raw: [u8; 32] = kani::any();
        let written = EntryFields { stat_data, mode: kani::any(), oid: ObjectId::from_raw(&raw[..algo.rawsz()], algo) };
        let mut ondisk = Vec::with_capacity(128);
        append_fields(&mut ondisk, &written);
        assert!(ondisk.len() == SIZE && SIZE == ONDISK_DATA + algo.rawsz(), "length");
        ondisk.extend_from_slice(&kani::any::<[u8; 8]>());
        let read = parse_fields(&ondisk, algo);
        assert!(read.stat_data == written.stat_data && read.mode == written.mode, "the fields");
        let i: usize = kani::any_where(|&i| i < algo.rawsz());
        assert!(read.oid.algo() == algo && read.oid.raw()[i] == raw[i], "the name of the object");
    }

    /// Text without a NUL.
    fn any_name<const N: usize>() -> [u8; N] {
        let name: [u8; N] = kani::any();
        for c in name {
            kani::assume(c != 0);
        }
        name
    }

    /// An empty name as the start of something: the solver takes a pointer to nothing for one to anything.
    fn part_of(name: &[u8]) -> &[u8] {
        if name.is_empty() { &b"none"[..0] } else { name }
    }

    /// Flags of an entry. They are fixed here, since one of them decides about the size; `e13_all_flags()` has the others.
    fn some_flags(extended: bool) -> u32 {
        if extended { CE_EXTENDED | CE_EXTENDED_FLAGS | 0x9000 | 0x123 } else { 0xb000 | 0xfff }
    }

    /// Those of the flags that the file has.
    fn kept(flags: u32, extended: bool) -> u32 {
        flags & (0xf000 | if extended { CE_EXTENDED_FLAGS } else { 0 })
    }

    /// Flags and name of versions 2 and 3; the fields before them do not count for the reader. With `long` the entry is that of a name whose
    /// length does not fit, see `e13_length_of_any_name()`.
    fn name<const N: usize>(algo: HashAlgo, extended: bool, long: bool) {
        let flags = some_flags(extended);
        let name = any_name::<N>();
        let mut ondisk = Vec::with_capacity(128);
        ondisk.extend_from_slice(&[0; 72][..ONDISK_DATA + algo.rawsz()]);
        let at = ondisk.len();
        append_name(&mut ondisk, flags, part_of(&name), None);
        let size = ondisk.len();
        assert!(size % 8 == 0 && ondisk[size - 1] == 0, "padding");
        if long {
            ondisk[at] |= 0xf;
            ondisk[at + 1] = 0xff;
        }
        ondisk.extend_from_slice(&kani::any::<[u8; 8]>());
        let Ok(got) = parse_entry(&ondisk, 3, algo, None) else { panic!("refused") };
        assert!(got.size == size, "length");
        assert!(got.flags & !CE_NAMEMASK == kept(flags, extended), "the flags");
        assert!(got.copy_len == 0 && got.suffix.len() == N, "length of the name");
        let i: usize = kani::any();
        assert!(i >= N || ondisk[got.suffix.start + i] == name[i], "the name");
    }

    /// `others` are flags that the file does not have.
    fn flags_round_trip(flags: u32, others: u32) {
        let mut ondisk = Vec::with_capacity(128);
        ondisk.extend_from_slice(&[0; 72][..60]);
        append_name(&mut ondisk, flags | others, b"ab", None);
        let Ok(got) = parse_entry(&ondisk, 3, HashAlgo::Sha1, None) else { panic!("refused") };
        assert!(got.flags & !CE_NAMEMASK == flags && got.suffix.len() == 2, "the flags");
    }

    // Keep the flags constant in each unrolled call: reading a symbolic length back from the entry is expensive.
    fn extended_flags(extended: u32) {
        for i in 0..8 {
            let flags = CE_EXTENDED | extended | (i & 4) << 13 | (i & 3) << 12;
            flags_round_trip(flags, 0);
            flags_round_trip(flags, !(0xf000 | CE_EXTENDED_FLAGS));
        }
    }

    reporting! {
        #[kani::unwind(12)]
        fn e13_fields_sha1() {
            fields::<60>(HashAlgo::Sha1);
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(12)]
        fn e13_fields_sha256() {
            fields::<72>(HashAlgo::Sha256);
            kani::cover!(true, "the end is reached");
        }

        /// One to eight bytes of padding, and nine different lengths.
        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e13_name_sha1() {
            name::<1>(HashAlgo::Sha1, false, false);
            name::<2>(HashAlgo::Sha1, false, false);
            name::<3>(HashAlgo::Sha1, false, false);
            name::<4>(HashAlgo::Sha1, false, false);
            name::<5>(HashAlgo::Sha1, false, false);
            name::<6>(HashAlgo::Sha1, false, false);
            name::<7>(HashAlgo::Sha1, false, false);
            name::<8>(HashAlgo::Sha1, false, false);
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e13_name_left_out() {
            name::<0>(HashAlgo::Sha1, false, false);
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e13_name_sha256() {
            name::<1>(HashAlgo::Sha256, false, false);
            name::<4>(HashAlgo::Sha256, false, false);
            name::<5>(HashAlgo::Sha256, false, false);
            name::<6>(HashAlgo::Sha256, false, false);
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e13_name_with_extended_flags() {
            name::<1>(HashAlgo::Sha1, true, false);
            name::<3>(HashAlgo::Sha1, true, false);
            name::<7>(HashAlgo::Sha1, true, false);
            name::<1>(HashAlgo::Sha256, true, false);
            name::<3>(HashAlgo::Sha256, true, false);
            kani::cover!(true, "the end is reached");
        }

        /// Each of the flags that the file has, without and with all those that it does not have.
        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e13_all_flags() {
            for i in 0..8 {
                flags_round_trip((i & 4) << 13 | (i & 3) << 12, 0);
                flags_round_trip((i & 4) << 13 | (i & 3) << 12, !(0xf000 | CE_EXTENDED));
            }
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e13_all_extended_flags() {
            extended_flags(CE_EXTENDED_FLAGS);
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e13_extended_intent() {
            extended_flags(CE_INTENT_TO_ADD);
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e13_extended_skip() {
            extended_flags(CE_SKIP_WORKTREE);
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e13_extended_neither() {
            extended_flags(0);
            kani::cover!(true, "the end is reached");
        }

        /// The reader does not know the length, and finds the end.
        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e13_name_of_unknown_length() {
            name::<4>(HashAlgo::Sha1, false, true);
            name::<8>(HashAlgo::Sha1, false, true);
            name::<8>(HashAlgo::Sha256, true, true);
            kani::cover!(true, "the end is reached");
        }
    }

    /// The length is in the file if it fits, and the field has its largest value for all others.
    #[kani::proof]
    fn e13_length_of_any_name() {
        let (flags, len): (u32, usize) = (kani::any(), kani::any());
        let got = u32::from(ondisk_flags(flags, len));
        assert!(got & !CE_NAMEMASK == flags & 0xf000, "the flags");
        assert!((got & CE_NAMEMASK) as usize == if len < 4095 { len } else { 4095 }, "length of the name");
        kani::cover!(len > 1 << 20, "a long name");
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn e14_common_part() {
        let (old, name): ([u8; 4], [u8; 4]) = (kani::any(), kani::any());
        let (old_len, len): (usize, usize) = (kani::any_where(|&n| n <= 4), kani::any_where(|&n| n <= 4));
        let got = common_part(&old[..old_len], &name[..len]);
        assert!(got <= old_len && got <= len, "within both names");
        let i: usize = kani::any();
        assert!(i >= got || old[i] == name[i] && name[i] != 0, "the same bytes");
        assert!(got == old_len || got == len || old[got] != name[got] || name[got] == 0, "no longer one");
        kani::cover!(got == 3, "a common part");
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn e14_previous_name() {
        let (old, name): ([u8; 4], [u8; 4]) = (kani::any(), kani::any());
        let (old_len, len): (usize, usize) = (kani::any_where(|&n| n <= 4), kani::any_where(|&n| n <= 4));
        let mut previous = Vec::with_capacity(16);
        previous.extend_from_slice(&old[..old_len]);
        let common = common_part(&previous, &name[..len]);
        replace_name(&mut previous, &name[..len], common);
        let i: usize = kani::any();
        assert!(previous.len() == len && (i >= len || previous[i] == name[i]), "the name");
        kani::cover!(old_len < len, "longer");
        kani::cover!(old_len == len && len > 0, "equal length");
        kani::cover!(old_len > 0 && len == 0, "empty");
        kani::cover!(common == 2, "a common part");
        kani::cover!(true, "the end is reached");
    }

    /// One entry of version 4 behind one with a name of `OLD` bytes, of which `COMMON` are the same: the reader gets the same name, and the
    /// writer goes on with it (`e14_previous_name()`). As both start with no name, they agree on all names of a sequence. The bytes that are compared are fixed, see
    /// `e14_common_part()`, so that the solver knows the sizes; the others are any.
    fn compressed<const COMMON: usize, const OLD: usize, const N: usize>(algo: HashAlgo, extended: bool) {
        let (mut old, mut name, flags) = (any_name::<OLD>(), any_name::<N>(), some_flags(extended));
        for i in 0..COMMON {
            old[i] = b'a' + i as u8;
            name[i] = old[i];
        }
        if COMMON < OLD && COMMON < N {
            old[COMMON] = b'x';
            name[COMMON] = b'y';
        }
        let mut ondisk = Vec::with_capacity(128);
        ondisk.extend_from_slice(&[0; 72][..ONDISK_DATA + algo.rawsz()]);
        append_name(&mut ondisk, flags, part_of(&name), Some((OLD, COMMON)));
        let size = ondisk.len();
        ondisk.extend_from_slice(b"next");
        let Ok(got) = parse_entry(&ondisk, 4, algo, Some(&old)) else { panic!("refused") };
        assert!(got.size == size, "length");
        assert!(got.flags & !CE_NAMEMASK == kept(flags, extended), "the flags");
        assert!(got.copy_len == COMMON && got.suffix.len() == N - COMMON, "length of the name");
        let i: usize = kani::any();
        if i < N {
            let c = if i < got.copy_len { old[i] } else { ondisk[got.suffix.start + i - got.copy_len] };
            assert!(c == name[i], "the name");
        }
    }

    reporting! {
        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e14_first_name() {
            compressed::<0, 0, 1>(HashAlgo::Sha1, false);
            compressed::<0, 0, 3>(HashAlgo::Sha1, true);
            compressed::<0, 0, 3>(HashAlgo::Sha256, false);
            kani::cover!(true, "the end is reached");
        }

        /// The old name is the start of the new one, or a part of it.
        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e14_longer_name() {
            compressed::<1, 1, 3>(HashAlgo::Sha1, false);
            compressed::<2, 3, 4>(HashAlgo::Sha1, true);
            compressed::<1, 3, 4>(HashAlgo::Sha256, false);
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e14_name_with_nothing_in_common() {
            compressed::<0, 3, 3>(HashAlgo::Sha1, false);
            compressed::<0, 2, 3>(HashAlgo::Sha256, true);
            kani::cover!(true, "the end is reached");
        }

        /// As in a split index.
        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e14_name_left_out() {
            compressed::<0, 3, 0>(HashAlgo::Sha1, false);
            kani::cover!(true, "the end is reached");
        }

        /// Also the same name again, of another stage.
        #[kani::unwind(12)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn e14_shorter_name() {
            compressed::<1, 4, 2>(HashAlgo::Sha1, false);
            compressed::<3, 3, 3>(HashAlgo::Sha1, false);
            kani::cover!(true, "the end is reached");
        }
    }
}
