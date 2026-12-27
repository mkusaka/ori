//! `git index-pack`. Ported from builtin/index-pack.c.

use crate::alloc::ObjectRef;
use crate::blob::lookup_blob;
use crate::commit::{detach_commit_buffer, list_iter};
use crate::config::{git_config_bool, git_config_int, git_config_ulong, repo_config};
use crate::csum_file::Hashfile;
use crate::environment::{FSYNC_COMPONENT_PACK, git_default_config};
use crate::fsck::{FsckOptions, FsckOptionsType, fsck_finish, fsck_object, fsck_walk};
use crate::git_zlib::*;
use crate::hash::{HashAlgo, HashCtx, ObjectId};
use crate::hex::get_oid_hex;
use crate::object::{ObjectType, s_isdir};
use crate::object_file::{check_object_signature, finalize_object_file, format_object_header, hash_object_file};
use crate::odb::{OBJECT_INFO_FOR_PREFETCH, ODB_HAS_OBJECT_FETCH_PROMISOR, ObjectInfo, WANT_SOURCE};
use crate::oidset::OidSet;
use crate::pack_write::*;
use crate::packfile::{
    BadOfsDelta, OBJ_BAD, OBJ_BLOB, OBJ_OFS_DELTA, OBJ_REF_DELTA, PACK_SIGNATURE, PackedGit, full_object_type,
    is_delta, odb_pack_name, pack_version_ok, parse_ofs_delta, parse_pack_header_option,
};
use crate::parse::{git_env_bool, strtoumax};
use crate::patch_delta::patch_delta;
use crate::path::safe_create_file_with_leading_directories;
use crate::progress::{Progress, start_delayed_progress, start_progress};
use crate::promisor_remote::{promisor_remote_get_direct, repo_has_promisor_remote};
use crate::qsort::qsort_by_key;
use crate::replace_object::disable_replace_refs;
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::setup::have_repository;
use crate::stdio::Stream;
use crate::strbuf::{self, add_humanised_bytes, skip_to_optional_arg};
use crate::thread_utils::online_cpus;
use crate::tree_walk::TreeDesc;
use crate::usage::{b, errno, io_strerror, show_usage_if_asked};
use crate::wrapper::*;
use crate::write_or_die::{fsync_component_or_die, write_or_die};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

const USAGE: &str = "git index-pack [-v] [-o <index-file>] [--keep | --keep=<msg>] [--[no-]rev-index] [--verify] \
     [--strict[=<msg-id>=<severity>...]] [--fsck-objects[=<msg-id>=<severity>...]] \
     (<pack-file> | --stdin [--fix-thin] [<pack-file>])";

const GIT_TEST_NO_WRITE_REV_INDEX: &str = "GIT_TEST_NO_WRITE_REV_INDEX";

const DEFAULT_IO_BUFFER_SIZE: usize = 128 * 1024;
const PACK_HEADER_SIZE: usize = 12;
/// How much is read from the pack or inflated at once.
const CHUNK: usize = 64 * 1024;

const FLAG_LINK: u32 = 1 << 20;
const FLAG_CHECKED: u32 = 1 << 21;

/// `struct object_entry`
#[derive(Clone, Copy)]
struct ObjectEntry {
    idx: PackIdxEntry,
    size: usize,
    hdr_size: u8,
    ty: i8,
    /// The type of the object that a delta makes, once it is resolved.
    real_type: i8,
}

impl AsRef<PackIdxEntry> for ObjectEntry {
    fn as_ref(&self) -> &PackIdxEntry {
        &self.idx
    }
}

impl ObjectEntry {
    fn is_delta(&self) -> bool {
        is_delta(self.ty.into())
    }

    fn object_type(&self) -> ObjectType {
        full_object_type(self.real_type.into()).expect("the type is checked in the first pass")
    }
}

/// `struct object_stat`
#[derive(Clone, Copy, Default)]
struct ObjectStat {
    delta_depth: u32,
    base_object_no: usize,
}

fn bad_object(offset: i64, msg: std::fmt::Arguments<'_>) -> ! {
    die!("pack has bad object at offset {}: {}", offset, msg)
}

fn display(progress: &mut Option<Progress>, n: usize) {
    if let Some(progress) = progress {
        progress.display(n as u64);
    }
}

fn stop(progress: &mut Option<Progress>) {
    if let Some(progress) = progress.take() {
        progress.stop();
    }
}

/// The pack as it is read from a file or the standard input.
struct Input {
    buffer: Vec<u8>,
    offset: usize,
    len: usize,
    consumed_bytes: i64,
    max_input_size: i64,
    ctx: HashCtx,
    crc32: u32,
    input_fd: i32,
    /// Where the input is copied to, or negative.
    output_fd: i32,
    from_stdin: bool,
    progress: Option<Progress>,
}

impl Input {
    /// Discard current buffer used content.
    fn flush(&mut self) {
        if self.offset != 0 {
            let used = &self.buffer[..self.offset];
            if self.output_fd >= 0 {
                write_or_die(self.output_fd, used);
            }
            self.ctx.update(used);
            self.buffer.copy_within(self.offset..self.offset + self.len, 0);
            self.offset = 0;
        }
    }

    /// Makes sure at least `min` bytes are available in the buffer, and
    /// returns what is there.
    fn fill(&mut self, min: usize) -> &[u8] {
        if min > self.len {
            if min > self.buffer.len() {
                die!(Q_(min as u64, "cannot fill {} byte", "cannot fill {} bytes"), min);
            }
            self.flush();
            while self.len < min {
                match xread(self.input_fd, &mut self.buffer[self.len..]) {
                    0 => die!("early EOF"),
                    n if n < 0 => die_errno!("read error on input"),
                    n => self.len += n as usize,
                }
                if self.from_stdin
                    && let Some(progress) = &mut self.progress
                {
                    progress.throughput(self.consumed_bytes as u64 + self.len as u64);
                }
            }
        }
        &self.buffer[self.offset..self.offset + self.len]
    }

    /// `use()`
    fn consume(&mut self, bytes: usize) {
        if bytes > self.len {
            die!("used more bytes than were available");
        }
        self.crc32 = crc32(self.crc32, &self.buffer[self.offset..self.offset + bytes]);
        self.len -= bytes;
        self.offset += bytes;

        // make sure off_t is sufficiently large not to wrap
        let Some(consumed_bytes) = self.consumed_bytes.checked_add(bytes as i64) else {
            die!("pack too large for current definition of off_t");
        };
        self.consumed_bytes = consumed_bytes;
        if self.max_input_size != 0 && consumed_bytes > self.max_input_size {
            let mut limit = Vec::new();
            add_humanised_bytes(&mut limit, self.max_input_size, false);
            die!("pack exceeds maximum allowed size ({})", b(&limit));
        }
    }

    fn byte(&mut self) -> u8 {
        let c = self.fill(1)[0];
        self.consume(1);
        c
    }

    fn oid(&mut self, algo: HashAlgo) -> ObjectId {
        let oid = ObjectId::from_raw(&self.fill(algo.rawsz())[..algo.rawsz()], algo);
        self.consume(algo.rawsz());
        oid
    }

    /// Returns the number of objects.
    fn parse_pack_header(&mut self) -> u32 {
        let hdr = self.fill(PACK_HEADER_SIZE);
        let word = |i: usize| u32::from_be_bytes(*hdr[i..].first_chunk().expect("filled"));

        // Header consistency check
        if word(0) != PACK_SIGNATURE {
            die!("pack signature mismatch");
        }
        if !pack_version_ok(word(4)) {
            die!("pack version {} unsupported", word(4));
        }
        let nr_objects = word(8);
        self.consume(PACK_HEADER_SIZE);
        nr_objects
    }

    /// Returns the data, or nothing for a large blob, and the name of the
    /// object unless it is a delta.
    fn unpack_entry_data(
        &mut self,
        algo: HashAlgo,
        offset: i64,
        size: usize,
        ty: i32,
        big_file_threshold: u64,
    ) -> (Option<Vec<u8>>, Option<ObjectId>) {
        const EAGER_ALLOC: usize = 1 << 20;
        let mut c = full_object_type(ty).map(|ty| {
            let mut c = HashCtx::new(algo);
            c.update(format_object_header(ty, size));
            c
        });
        let large = ty == OBJ_BLOB && size as u64 > big_file_threshold;
        let bufsize = if large { 8192 } else { size };
        let mut buf = xmallocz(bufsize);
        buf.resize(bufsize.min(EAGER_ALLOC), 0);

        let mut stream = GitZstream::inflate_init();
        let mut filled = 0;
        let status = loop {
            // Do not touch more memory than the data needs.
            if filled == buf.len() && filled < size {
                buf.resize(size.min(2 * filled), 0);
            }
            let io = stream.inflate(self.fill(1), &mut buf[filled..], 0);
            self.consume(io.consumed);
            if let Some(c) = &mut c {
                c.update(&buf[filled..filled + io.produced]);
            }
            if !large {
                filled += io.produced;
            }
            if io.status != Z_OK {
                break io.status;
            }
        };
        if stream.total_out() != size || status != Z_STREAM_END {
            bad_object(offset, fmt!(_("inflate returned {status}")));
        }
        stream.inflate_end();
        ((!large).then_some(buf), c.map(HashCtx::finish))
    }
}

/// What `unpack_raw_entry()` learns about the base of a delta.
enum DeltaBase {
    None,
    Offset(i64),
    Name(ObjectId),
}

impl Input {
    fn unpack_raw_entry(
        &mut self,
        algo: HashAlgo,
        big_file_threshold: u64,
    ) -> (ObjectEntry, Option<Vec<u8>>, DeltaBase) {
        let offset = self.consumed_bytes;
        self.crc32 = crc32(0, &[]);

        let mut c = self.byte();
        let ty = i32::from((c >> 4) & 7);
        let mut size = usize::from(c & 15);
        let mut shift = 4;
        while c & 0x80 != 0 {
            if usize::BITS - 7 < shift {
                die!("object size too large for this platform");
            }
            c = self.byte();
            size += usize::from(c & 0x7f) << shift;
            shift += 7;
        }

        let base = match ty {
            OBJ_REF_DELTA => DeltaBase::Name(self.oid(algo)),
            OBJ_OFS_DELTA => DeltaBase::Offset(parse_ofs_delta(offset, || self.byte()).unwrap_or_else(|e| match e {
                BadOfsDelta::Overflow => bad_object(offset, fmt!(_("offset value overflow for delta base object"))),
                BadOfsDelta::OutOfBound => bad_object(offset, fmt!(_("delta base offset is out of bound"))),
            })),
            _ if full_object_type(ty).is_some() => DeltaBase::None,
            _ => bad_object(offset, fmt!(_("unknown object type {ty}"))),
        };
        let hdr_size = (self.consumed_bytes - offset) as u8;

        let (data, oid) = self.unpack_entry_data(algo, offset, size, ty, big_file_threshold);
        let idx = PackIdxEntry { oid: oid.unwrap_or(algo.null_oid()), crc32: self.crc32, offset };
        (ObjectEntry { idx, size, hdr_size, ty: ty as i8, real_type: ty as i8 }, data, base)
    }
}

/// `unpack_data()`: inflates an object which ends at the given offset of the
/// pack. If there is a consumer, the data goes there in pieces.
fn unpack_data(pack_fd: i32, obj: &ObjectEntry, end: i64, mut consume: Option<&mut dyn FnMut(&[u8])>) -> Vec<u8> {
    let mut from = obj.idx.offset + i64::from(obj.hdr_size);
    let mut len = end - from;
    let chunk = |len: i64| len.min(CHUNK as i64) as usize;
    let size = if consume.is_some() { CHUNK } else { obj.size };
    let mut data = xmallocz(size);
    data.resize(size, 0);
    let mut inbuf = vec![0; chunk(len)];
    let mut stream = GitZstream::inflate_init();
    let mut filled = 0;

    let status = loop {
        let n = xpread(pack_fd, &mut inbuf[..chunk(len)], from);
        if n < 0 {
            die_errno!("cannot pread pack file");
        }
        if n == 0 {
            die!(
                Q_(
                    len as u64,
                    "premature end of pack file, {} byte missing",
                    "premature end of pack file, {} bytes missing"
                ),
                len
            );
        }
        from += n as i64;
        len -= n as i64;
        let mut input = &inbuf[..n as usize];
        let status = loop {
            let io = stream.inflate(input, &mut data[filled..], 0);
            input = &input[io.consumed..];
            match &mut consume {
                Some(consume) => {
                    consume(&data[..io.produced]);
                    if io.status == Z_OK && !input.is_empty() {
                        continue;
                    }
                }
                None => filled += io.produced,
            }
            break io.status;
        };
        if len == 0 || status != Z_OK || !input.is_empty() {
            break status;
        }
    };

    // This has been inflated OK when first encountered, so...
    if status != Z_STREAM_END || stream.total_out() != obj.size {
        die!("serious inflate inconsistency");
    }
    stream.inflate_end();
    data
}

/// What is guarded by `read_mutex`: access to the repository, and what is
/// learned about its objects.
struct Checks {
    repo: &'static Repository,
    have_repository: bool,
    big_file_threshold: u64,
    strict: bool,
    do_fsck_object: bool,
    record_outgoing_links: bool,
    fsck_options: FsckOptions,
    outgoing_links: OidSet,
}

// SAFETY: this is only shared as `Mutex<Checks>`. The threads use the
// repository and its objects exclusively while they hold that mutex, and the
// main thread, which has access without it, waits for them in the meantime.
unsafe impl Send for Checks {}

fn mark_link(obj: Option<ObjectRef>, ty: ObjectType, _: &mut FsckOptions) -> i32 {
    let Some(obj) = obj else { return -1 };
    if ty != ObjectType::Any && obj.type_() != ty {
        die!("object type mismatch at {}", obj.oid);
    }
    obj.set_flags(FLAG_LINK);
    0
}

/// The content of each linked object must have been checked
/// or it must be already present in the object database
fn check_object(repo: &'static Repository, obj: Option<ObjectRef>) -> bool {
    let Some(obj) = obj else { return false };
    if !obj.has(FLAG_LINK) || obj.has(FLAG_CHECKED) {
        return false;
    }
    let Some(ty) = repo.objects().object_info(&obj.oid).map(|(ty, _)| ty) else {
        die!("did not receive expected object {}", obj.oid);
    };
    if ty != obj.type_() {
        die!("object {}: expected type {}, found {}", obj.oid, obj.type_().name(), ty.name());
    }
    obj.set_flags(FLAG_CHECKED);
    true
}

/// Returns the number of objects that were not in the pack.
fn check_objects(repo: &'static Repository, verbose: bool) -> usize {
    let max = repo.parsed_objects.max_index();
    let mut progress = verbose.then(|| start_delayed_progress(repo, tr!("Checking objects"), max as u64));
    let mut foreign_nr = 0;
    for i in 0..max {
        foreign_nr += usize::from(check_object(repo, repo.parsed_objects.indexed(i)));
        display(&mut progress, i + 1);
    }
    stop(&mut progress);
    foreign_nr
}

fn collision(oid: &ObjectId) -> ! {
    die!("SHA1 COLLISION FOUND WITH {} !", oid)
}

impl Checks {
    /// `check_collison()`: compares a large blob with the one in the object
    /// database. Returns false if that is not possible.
    fn check_collision(&self, pack_fd: i32, entry: &ObjectEntry, end: i64) -> bool {
        if entry.size as u64 <= self.big_file_threshold || i32::from(entry.ty) != OBJ_BLOB {
            return false;
        }
        let oid = &entry.idx.oid;
        let Some(mut st) = self.repo.objects().stream_object(oid, None) else { return false };
        if st.size != entry.size || st.type_ != ObjectType::Blob {
            collision(oid);
        }
        let mut theirs = Vec::new();
        unpack_data(
            pack_fd,
            entry,
            end,
            Some(&mut |mut ours| {
                theirs.resize(CHUNK, 0);
                while !ours.is_empty() {
                    match st.read(&mut theirs[..ours.len()]) {
                        n if n < 0 => die!("unable to read {}", oid),
                        n if n == 0 || theirs[..n as usize] != ours[..n as usize] => collision(oid),
                        n => ours = &ours[n as usize..],
                    }
                }
            }),
        );
        true
    }

    fn do_record_outgoing_links(&mut self, obj: ObjectRef) {
        let links = &mut self.outgoing_links;
        if let Some(tree) = obj.as_tree() {
            let Some(buffer) = tree.buffer() else { return };
            let Some(mut desc) = TreeDesc::new_gently(self.repo.hash_algo(), &buffer, 0) else {
                // Error messages are given when packs are
                // verified, so do not print any here.
                return;
            };
            while let Some(entry) = desc.next_entry_gently() {
                // Checking only trees here results in a significantly faster packfile
                // indexing, but the drawback is that if the packfile to be indexed
                // references a local blob only directly (that is, never through a
                // local tree), that local blob is in danger of being garbage
                // collected. Such a situation may arise if we push local commits,
                // including one with a change to a blob in the root tree, and then the
                // server incorporates them into its main branch through a "rebase" or
                // "squash" merge strategy, and then we fetch the new main branch from
                // the server.
                //
                // This situation has not been observed yet - we have only noticed
                // missing commits, not missing trees or blobs. (In fact, if it were
                // believed that only missing commits are problematic, one could argue
                // that we should also exclude trees during the outgoing link check;
                // but it is safer to include them.)
                //
                // Due to the rarity of the situation (it has not been observed to
                // happen in real life), and because the "penalty" in such a situation
                // is merely to refetch the missing blob when it's needed (and this
                // happens only once - when refetched, the blob goes into a promisor
                // pack, so it won't be GC-ed, the tradeoff seems worth it.
                if s_isdir(entry.mode) {
                    links.insert(entry.oid);
                }
            }
        } else if let Some(commit) = obj.as_commit() {
            links.extend(commit.tree_oid(self.repo));
            links.extend(list_iter(commit.parents()).map(|parent| parent.object.oid));
        } else if let Some(tag) = obj.as_tag() {
            links.insert(tag.tagged_oid());
        }
    }

    /// The checks of the contents of an object, which only a large blob lacks.
    fn check_contents(&mut self, data: Option<&[u8]>, ty: ObjectType, oid: &ObjectId) {
        if ty == ObjectType::Blob {
            let Some(blob) = lookup_blob(self.repo, oid) else { die!("invalid blob object {}", oid) };
            blob.object.set_flags(FLAG_CHECKED);
            if self.do_fsck_object && fsck_object(blob.obj(), data, &mut self.fsck_options) != 0 {
                die!("fsck error in packed object");
            }
            return;
        }
        let data = data.expect("only large blobs come without data");
        let Some(obj) = self.repo.parse_object_buffer(oid, ty, data.to_vec()) else { die!("invalid {}", ty.name()) };
        if self.do_fsck_object && fsck_object(obj, Some(data), &mut self.fsck_options) != 0 {
            die!("fsck error in packed object");
        }
        if self.strict && fsck_walk(Some(obj), &mut self.fsck_options, &mut mark_link) != 0 {
            die!("Not all child objects of {} are reachable", obj.oid);
        }
        if self.record_outgoing_links {
            self.do_record_outgoing_links(obj);
        }

        if let Some(tree) = obj.as_tree() {
            tree.free_buffer();
        }
        if let Some(commit) = obj.as_commit() {
            detach_commit_buffer(commit);
        }
        obj.set_flags(FLAG_CHECKED);
    }
}

/// `sha1_object()`: compares the object with the one of that name in the
/// repository, if any, and checks its contents if that was requested. For a
/// large blob, `data` is where to find it instead: its entry and end.
fn sha1_object(
    checks: &Mutex<Checks>,
    pack_fd: i32,
    data: Result<&[u8], (&ObjectEntry, i64)>,
    size: usize,
    ty: ObjectType,
    oid: &ObjectId,
) {
    let lock = || checks.lock().unwrap();
    let mut collision_test_needed = {
        let checks = lock();
        checks.have_repository && checks.repo.objects().has_object(oid, ODB_HAS_OBJECT_FETCH_PROMISOR)
    };
    if collision_test_needed && let Err((entry, end)) = data {
        collision_test_needed = !lock().check_collision(pack_fd, entry, end);
    }
    let mut from_pack = Vec::new();
    if collision_test_needed {
        let has = {
            let checks = lock();
            let odb = checks.repo.objects();
            match odb.object_info(oid) {
                None => die!("cannot read existing object info {}", oid),
                Some(has) if has != (ty, size) => collision(oid),
                Some(_) => odb.read_object(oid),
            }
        };
        let data = data.unwrap_or_else(|(entry, end)| {
            from_pack = unpack_data(pack_fd, entry, end, None);
            &from_pack
        });
        let Some((has_type, has_data)) = has else { die!("cannot read existing object {}", oid) };
        if ty != has_type || data != has_data {
            collision(oid);
        }
    }

    let mut checks = lock();
    if checks.strict || checks.do_fsck_object || checks.record_outgoing_links {
        let from_pack = (!from_pack.is_empty()).then_some(from_pack.as_slice());
        checks.check_contents(data.ok().or(from_pack), ty, oid);
    }
}

/// `struct base_data`: an object that is the base of deltas. Upstream keeps
/// pointers to them; here they are numbered.
struct BaseData {
    base: Option<usize>,
    obj: usize,
    // Which deltas have this base and are yet to be handed out.
    refs: std::ops::Range<usize>,
    ofs: std::ops::Range<usize>,
    /// Threads increment this if they are about to call patch_delta() using
    /// this struct's data as a base, and decrement this when they are done.
    /// While it is nonzero, this struct's data will not be freed even if the
    /// delta base cache limit is exceeded.
    retain_data: u32,
    /// The number of direct children that have not been fully processed. When
    /// this number reaches zero, this struct can be freed.
    children_remaining: usize,
    /// The key in `done_head`.
    done_seq: u64,
    data: Option<Arc<Vec<u8>>>,
}

/// What is guarded by `work_mutex`.
#[derive(Default)]
struct Work {
    /// One more than there are objects, to find the end of the last one.
    objects: Vec<ObjectEntry>,
    /// Empty unless statistics are to be shown.
    obj_stat: Vec<ObjectStat>,
    deepest_delta: u32,
    nr_dispatched: usize,
    bases: Vec<Option<BaseData>>,
    free_bases: Vec<usize>,
    /// Stack of bases that have unprocessed children. second_pass() uses this
    /// as a source of work (the other being the objects array).
    work_head: Vec<usize>,
    /// Bases that have children, all of whom have been processed or are being
    /// processed, and at least one child is being processed. They must be kept
    /// around until the last child is processed. The oldest comes first.
    done_head: BTreeMap<u64, usize>,
    done_seq: u64,
    /// All threads share one delta base cache.
    base_cache_used: usize,
}

impl Work {
    fn nr_objects(&self) -> usize {
        self.objects.len() - 1
    }

    fn base(&mut self, c: usize) -> &mut BaseData {
        self.bases[c].as_mut().expect("in use")
    }

    fn get_data_from_pack(&self, pack_fd: i32, obj: usize) -> Vec<u8> {
        unpack_data(pack_fd, &self.objects[obj], self.objects[obj + 1].idx.offset, None)
    }

    fn free_base_data(&mut self, c: usize) {
        if let Some(data) = self.base(c).data.take() {
            self.base_cache_used -= data.len();
        }
    }

    fn prune_base_data(&mut self, limit: usize, retain: Option<usize>) {
        if self.base_cache_used <= limit {
            return;
        }
        for &c in self.done_head.values().chain(&self.work_head) {
            let base = self.bases[c].as_mut().expect("in use");
            if base.retain_data != 0 || Some(c) == retain {
                continue;
            }
            if let Some(data) = base.data.take() {
                self.base_cache_used -= data.len();
                if self.base_cache_used <= limit {
                    return;
                }
            }
        }
    }

    fn set_base_data(&mut self, c: usize, data: Vec<u8>, limit: usize) {
        self.base_cache_used += data.len();
        self.base(c).data = Some(Arc::new(data));
        self.prune_base_data(limit, Some(c));
    }

    /// Ensure that this node has been reconstructed and return its contents.
    ///
    /// In the typical and best case, this node would already be reconstructed
    /// (through the invocation to resolve_delta() in second_pass()) and it
    /// would not be pruned. However, if pruning of this node was necessary due to
    /// reaching delta_base_cache_limit, this function will find the closest
    /// ancestor with reconstructed data that has not been pruned (or if there is
    /// none, the ultimate base object), and reconstruct each node in the delta
    /// chain in order to generate the reconstructed data for this node.
    fn get_base_data(&mut self, pack_fd: i32, c: usize, limit: usize) -> Arc<Vec<u8>> {
        let mut delta = Vec::new();
        let mut top = c;
        while self.base(top).data.is_none() {
            let obj = self.base(top).obj;
            if !self.objects[obj].is_delta() {
                let data = self.get_data_from_pack(pack_fd, obj);
                self.set_base_data(top, data, limit);
                break;
            }
            delta.push(top);
            top = self.base(top).base.expect("a delta has a base");
        }
        let mut data = Arc::clone(self.base(top).data.as_ref().expect("just loaded"));
        while let Some(c) = delta.pop() {
            let obj = self.base(c).obj;
            let raw = self.get_data_from_pack(pack_fd, obj);
            let Some(result) = patch_delta(&data, &raw) else {
                bad_object(self.objects[obj].idx.offset, fmt!(_("failed to apply delta")));
            };
            self.set_base_data(c, result, limit);
            data = Arc::clone(self.base(c).data.as_ref().expect("just loaded"));
        }
        data
    }
}

/// `struct thread_local_data` and what the threads only read.
struct Resolver<'a> {
    algo: HashAlgo,
    pack_fd: i32,
    show_stat: bool,
    base_cache_limit: usize,
    /// Offsets of bases and numbers of the deltas, sorted.
    ofs_deltas: Vec<(i64, usize)>,
    /// Names of bases and numbers of the deltas, sorted.
    ref_deltas: Vec<(ObjectId, usize)>,
    checks: &'a Mutex<Checks>,
    work: Mutex<Work>,
    /// The progress and `nr_resolved_deltas`.
    counter: Mutex<(Option<Progress>, usize)>,
}

/// What `second_pass()` found to do.
struct Job {
    child: usize,
    entry: ObjectEntry,
    end: i64,
}

fn equal_range<T: Ord + Copy>(deltas: &[(T, usize)], key: T) -> std::ops::Range<usize> {
    let first = deltas.partition_point(|&(base, _)| base < key);
    first..first + deltas[first..].iter().take_while(|&&(base, _)| base == key).count()
}

impl Resolver<'_> {
    fn nr_deltas(&self) -> usize {
        self.ofs_deltas.len() + self.ref_deltas.len()
    }

    fn make_base(&self, entry: &ObjectEntry, obj: usize, base: Option<usize>) -> BaseData {
        let refs = equal_range(&self.ref_deltas, entry.idx.oid);
        let ofs = equal_range(&self.ofs_deltas, entry.idx.offset);
        let children_remaining = refs.len() + ofs.len();
        BaseData { base, obj, refs, ofs, retain_data: 0, children_remaining, done_seq: 0, data: None }
    }

    /// Returns the data of the delta's object, and sets the name in the entry.
    fn resolve_delta(&self, pack_fd: i32, job: &mut Job, base: &[u8]) -> Vec<u8> {
        let delta_data = unpack_data(pack_fd, &job.entry, job.end, None);
        let Some(result) = patch_delta(base, &delta_data) else {
            bad_object(job.entry.idx.offset, fmt!(_("failed to apply delta")));
        };
        let ty = job.entry.object_type();
        job.entry.idx.oid = hash_object_file(self.algo, &result, ty);
        sha1_object(self.checks, pack_fd, Ok(&result), result.len(), ty, &job.entry.idx.oid);
        self.counter.lock().unwrap().1 += 1;
        result
    }

    /// Takes a child from the parent at the top of the stack.
    fn take_child(&self, work: &mut Work, parent: usize) -> Option<usize> {
        let base = work.bases[parent].as_mut().expect("in use");
        let real_type = work.objects[base.obj].real_type;
        let mut child = base.refs.by_ref().map(|i| self.ref_deltas[i].1).find(|&obj| {
            // The same base may have been resolved already.
            i32::from(work.objects[obj].real_type) == OBJ_REF_DELTA
        });
        if child.is_none() {
            child = base.ofs.next().map(|i| self.ofs_deltas[i].1);
        }
        if let Some(child) = child {
            work.objects[child].real_type = real_type;
        }
        if base.refs.is_empty() && base.ofs.is_empty() {
            // This parent has run out of children, so move
            // it to done_head.
            work.done_seq += 1;
            base.done_seq = work.done_seq;
            work.work_head.pop();
            work.done_head.insert(work.done_seq, parent);
        }
        child
    }

    /// `threaded_second_pass()`
    fn second_pass(&self, pack_fd: i32) {
        loop {
            {
                let (progress, nr_resolved_deltas) = &mut *self.counter.lock().unwrap();
                display(progress, *nr_resolved_deltas);
            }

            let mut work = self.work.lock().unwrap();
            let parent = work.work_head.last().copied();
            let child = match parent {
                // Take an object from the object array.
                None => {
                    while work.nr_dispatched < work.nr_objects() && work.objects[work.nr_dispatched].is_delta() {
                        work.nr_dispatched += 1;
                    }
                    if work.nr_dispatched >= work.nr_objects() {
                        break;
                    }
                    work.nr_dispatched += 1;
                    Some(work.nr_dispatched - 1)
                }
                // Peek at the top of the stack, and take a child from
                // it.
                Some(parent) => self.take_child(&mut work, parent),
            };
            // Ensure that the parent has data, since we will need
            // it later.
            //
            // NEEDSWORK: If parent data needs to be reloaded, this
            // prolongs the time that the current thread spends in
            // the mutex. A mitigating factor is that parent data
            // needs to be reloaded only if the delta base cache
            // limit is exceeded, so in the typical case, this does
            // not happen.
            let parent_data = parent.map(|parent| {
                let data = work.get_base_data(pack_fd, parent, self.base_cache_limit);
                work.base(parent).retain_data += 1;
                data
            });
            let job =
                child.map(|child| Job { child, entry: work.objects[child], end: work.objects[child + 1].idx.offset });
            drop(work);

            let done = job.map(|mut job| {
                let resolved = parent_data.map(|base| self.resolve_delta(pack_fd, &mut job, &base));
                let mut base = self.make_base(&job.entry, job.child, parent);
                if base.children_remaining != 0 {
                    // Since this child has its own delta children,
                    // we will need this data in the future.
                    // Inflate now so that future iterations will
                    // have access to this object's data while
                    // outside the work mutex.
                    let data = resolved.unwrap_or_else(|| unpack_data(pack_fd, &job.entry, job.end, None));
                    base.data = Some(Arc::new(data));
                }
                (job, base)
            });

            let mut work = self.work.lock().unwrap();
            if let Some(parent) = parent {
                work.base(parent).retain_data -= 1;
            }
            let Some((job, base)) = done else { continue };
            work.objects[job.child].idx.oid = job.entry.idx.oid;
            if self.show_stat
                && let Some(parent) = parent
            {
                let base_object_no = work.base(parent).obj;
                let delta_depth = work.obj_stat[base_object_no].delta_depth + 1;
                work.deepest_delta = work.deepest_delta.max(delta_depth);
                work.obj_stat[job.child] = ObjectStat { delta_depth, base_object_no };
            }
            if let Some(data) = &base.data {
                // This child has its own children, so add it to
                // work_head.
                work.base_cache_used += data.len();
                let c = work.free_bases.pop().unwrap_or_else(|| {
                    work.bases.push(None);
                    work.bases.len() - 1
                });
                work.bases[c] = Some(base);
                work.work_head.push(c);
                work.prune_base_data(self.base_cache_limit, None);
            } else {
                // This child does not have its own children. It may be
                // the last descendant of its ancestors; free those
                // that we can.
                let mut next = parent;
                while let Some(p) = next {
                    let base = work.base(p);
                    base.children_remaining -= 1;
                    if base.children_remaining != 0 {
                        break;
                    }
                    next = base.base;
                    let seq = base.done_seq;
                    work.free_base_data(p);
                    work.done_head.remove(&seq);
                    work.bases[p] = None;
                    work.free_bases.push(p);
                }
            }
        }
    }
}

/// The options that more than one step needs.
struct Options {
    from_stdin: bool,
    verbose: bool,
    progress_title: Option<Vec<u8>>,
    show_resolving_progress: bool,
    show_stat: bool,
    nr_threads: usize,
}

/// First pass:
/// - find locations of all objects;
/// - calculate SHA1 of all non-delta objects;
/// - remember base (SHA1 or offset) for all deltas.
///
/// Returns the work for the second pass and the hash of the pack.
fn parse_pack_objects<'a>(
    r: &'static Repository,
    input: &mut Input,
    pack_fd: i32,
    checks: &'a Mutex<Checks>,
    opts: &Options,
    idx_opts: &PackIdxOption,
) -> (Resolver<'a>, ObjectId) {
    let algo = r.hash_algo();
    let big_file_threshold = checks.lock().unwrap().big_file_threshold;
    let nr_objects = input.parse_pack_header();
    // This is signed in upstream.
    match nr_objects as i32 {
        -1 => die!(raw "size_t overflow: {} + {}", usize::MAX, 1),
        ..0 => die!(raw "data too large to fit into virtual memory space"),
        _ => {}
    }
    let mut objects: Vec<ObjectEntry> = Vec::new();
    let reserve = || objects.try_reserve_exact(nr_objects as usize + 1).is_ok();
    if !may_run_out_of_memory(reserve) {
        die!("Out of memory, calloc failed");
    }
    let (mut ofs_deltas, mut ref_deltas, mut delayed) = (Vec::new(), Vec::new(), Vec::new());

    if opts.verbose {
        let title = match &opts.progress_title {
            Some(title) => title.clone(),
            None if opts.from_stdin => tr!("Receiving objects").0,
            None => tr!("Indexing objects").0,
        };
        input.progress = Some(start_progress(r, b(&title), u64::from(nr_objects)));
    }
    for i in 0..nr_objects as usize {
        let (mut obj, data, base) = input.unpack_raw_entry(algo, big_file_threshold);
        match (base, &data) {
            (DeltaBase::Offset(offset), _) => ofs_deltas.push((offset, i)),
            (DeltaBase::Name(oid), _) => ref_deltas.push((oid, i)),
            (DeltaBase::None, Some(data)) => {
                sha1_object(checks, pack_fd, Ok(data), obj.size, obj.object_type(), &obj.idx.oid);
            }
            (DeltaBase::None, None) => {
                // large blobs, check later
                obj.real_type = OBJ_BAD as i8;
                delayed.push(i);
            }
        }
        objects.push(obj);
        display(&mut input.progress, i + 1);
    }
    let idx = PackIdxEntry { oid: algo.null_oid(), crc32: 0, offset: input.consumed_bytes };
    objects.push(ObjectEntry { idx, size: 0, hdr_size: 0, ty: 0, real_type: 0 });
    stop(&mut input.progress);
    // stop_progress() of upstream looks its text up even without progress. So the translations are
    // read before the threads open the pack, after which there may be no file descriptor left.
    let _ = tr!("done");

    // Check pack integrity
    input.flush();
    let hash = input.ctx.clone().finish();
    if input.fill(algo.rawsz())[..algo.rawsz()] != *hash.raw() {
        die!("pack is corrupted (SHA1 mismatch)");
    }
    input.consume(algo.rawsz());

    // If input_fd is a file, we should have reached its end now.
    let Some(st) = fstat(input.input_fd) else { die_errno!("cannot fstat packfile") };
    // SAFETY: a plain system call.
    let position = || unsafe { libc::lseek(input.input_fd, 0, libc::SEEK_CUR) };
    if s_isreg(st.st_mode) && position() - input.len as i64 != st.st_size {
        die!("pack has junk at the end");
    }

    for i in delayed {
        objects[i].real_type = objects[i].ty;
        let (obj, end) = (&objects[i], objects[i + 1].idx.offset);
        sha1_object(checks, pack_fd, Err((obj, end)), obj.size, obj.object_type(), &obj.idx.oid);
    }

    let obj_stat = if opts.show_stat { vec![ObjectStat::default(); objects.len()] } else { Vec::new() };
    let resolver = Resolver {
        algo,
        pack_fd,
        show_stat: opts.show_stat,
        base_cache_limit: idx_opts.delta_base_cache_limit.saturating_mul(opts.nr_threads),
        ofs_deltas,
        ref_deltas,
        checks,
        work: Mutex::new(Work { objects, obj_stat, ..Work::default() }),
        counter: Mutex::new((None, 0)),
    };
    (resolver, hash)
}

/// Second pass:
/// - for all non-delta objects, look if it is used as a base for
///   deltas;
/// - if used as a base, uncompress the object and apply all deltas,
///   recursively checking if the resulting object is used as a base
///   for some more deltas.
fn resolve_deltas(r: &'static Repository, resolver: &mut Resolver<'_>, curr_pack: &[u8], opts: &Options) {
    if resolver.nr_deltas() == 0 {
        return;
    }

    // Sort deltas by base SHA1/offset for fast searching
    qsort_by_key(&mut resolver.ofs_deltas, |delta| delta.0);
    qsort_by_key(&mut resolver.ref_deltas, |delta| delta.0);

    if opts.verbose || opts.show_resolving_progress {
        let progress = start_progress(r, tr!("Resolving deltas"), resolver.nr_deltas() as u64);
        resolver.counter.get_mut().unwrap().0 = Some(progress);
    }

    if opts.nr_threads > 1 || getenv("GIT_FORCE_THREADS").is_some() {
        let resolver = &*resolver;
        let pack_fds: Vec<i32> = (0..opts.nr_threads).map(|_| xopen(curr_pack, libc::O_RDONLY, 0)).collect();
        std::thread::scope(|s| {
            for &pack_fd in &pack_fds {
                if let Err(err) = std::thread::Builder::new().spawn_scoped(s, move || resolver.second_pass(pack_fd)) {
                    die!("unable to create thread: {}", io_strerror(&err));
                }
            }
        });
        pack_fds.into_iter().for_each(|fd| _ = close(fd));
    } else {
        resolver.second_pass(resolver.pack_fd);
    }
}

/// Third pass:
/// - append objects to convert thin pack to full pack if required
/// - write the final pack hash
fn conclude_pack(
    r: &'static Repository,
    resolver: &mut Resolver<'_>,
    input: &mut Input,
    fix_thin_pack: bool,
    curr_pack: &[u8],
    pack_hash: &mut ObjectId,
) {
    let nr_deltas = resolver.nr_deltas();
    let nr_unresolved = |resolver: &mut Resolver<'_>| nr_deltas - resolver.counter.get_mut().unwrap().1;
    if nr_unresolved(resolver) == 0 {
        stop(&mut resolver.counter.get_mut().unwrap().0);
        // Flush remaining pack final hash.
        input.flush();
        return;
    }

    if fix_thin_pack {
        let algo = r.hash_algo();
        let nr_objects_initial = resolver.work.get_mut().unwrap().nr_objects();
        let mut f = Hashfile::new(algo, input.output_fd, curr_pack);
        fix_unresolved_deltas(r, resolver, &mut f);
        let nr_objects = resolver.work.get_mut().unwrap().nr_objects();
        let nr_added = nr_objects - nr_objects_initial;
        if let Some(progress) = resolver.counter.get_mut().unwrap().0.take() {
            progress.stop_msg(trn!(
                nr_added as u64,
                "completed with {} local object",
                "completed with {} local objects",
                nr_added
            ));
        }
        let (tail_hash, _) = f.finalize(FSYNC_COMPONENT_PACK, 0);
        let partial = (&*pack_hash, input.consumed_bytes - algo.rawsz() as i64);
        let (new_hash, read_hash) =
            fixup_pack_header_footer(algo, input.output_fd, curr_pack, nr_objects as u32, Some(partial));
        *pack_hash = new_hash;
        if read_hash != Some(tail_hash) {
            die!("Unexpected tail checksum for {} (disk corruption?)", b(curr_pack));
        }
    }
    let nr_unresolved = nr_unresolved(resolver);
    if nr_unresolved != 0 {
        die!(Q_(nr_unresolved as u64, "pack has {} unresolved delta", "pack has {} unresolved deltas"), nr_unresolved);
    }
}

/// Returns the compressed size.
fn write_compressed(r: &'static Repository, f: &mut Hashfile, mut input: &[u8]) -> usize {
    let mut stream = GitZstream::deflate_init(r.cfg().zlib_compression_level.get());
    let mut outbuf = [0; 4096];
    let status = loop {
        let io = stream.deflate(input, &mut outbuf, Z_FINISH);
        input = &input[io.consumed..];
        f.write(&outbuf[..io.produced]);
        if io.status != Z_OK {
            break io.status;
        }
    };
    if status != Z_STREAM_END {
        die!("unable to deflate appended object ({})", status);
    }
    let size = stream.total_out();
    stream.deflate_end();
    size
}

fn append_obj_to_pack(
    r: &'static Repository,
    objects: &mut Vec<ObjectEntry>,
    f: &mut Hashfile,
    oid: ObjectId,
    buf: &[u8],
    ty: ObjectType,
) {
    let mut header = [0; MAX_PACK_OBJECT_HEADER];
    let n = encode_in_pack_object_header(&mut header, ty as i32, buf.len() as u64);
    f.crc32_begin();
    f.write(&header[..n]);
    let compressed = write_compressed(r, f, buf);
    // The last entry holds the current end of the pack.
    let obj = objects.last_mut().expect("never empty");
    let end = obj.idx.offset + (n + compressed) as i64;
    *obj = ObjectEntry {
        idx: PackIdxEntry { oid, crc32: f.crc32_end(), offset: obj.idx.offset },
        size: buf.len(),
        hdr_size: n as u8,
        ty: ty as i8,
        real_type: ty as i8,
    };
    f.flush();
    let idx = PackIdxEntry { oid: r.hash_algo().null_oid(), crc32: 0, offset: end };
    objects.push(ObjectEntry { idx, size: 0, hdr_size: 0, ty: 0, real_type: 0 });
}

fn fix_unresolved_deltas(r: &'static Repository, resolver: &mut Resolver<'_>, f: &mut Hashfile) {
    // Since many unresolved deltas may well be themselves base objects
    // for more unresolved deltas, we really want to include the
    // smallest number of base objects that would cover as much delta
    // as possible by picking the
    // trunc deltas first, allowing for other deltas to resolve without
    // additional base objects.  Since most base objects are to be found
    // before deltas depending on them, a good heuristic is to start
    // resolving deltas in the same order as their position in the pack.
    let mut sorted_by_pos = resolver.ref_deltas.clone();
    sorted_by_pos.sort_by_key(|&(_, obj_no)| obj_no);

    if repo_has_promisor_remote(r) {
        // Prefetch the delta bases.
        let missing = |oid: &ObjectId| r.objects().read_object_info(oid, None, OBJECT_INFO_FOR_PREFETCH).is_err();
        let to_fetch: Vec<ObjectId> = sorted_by_pos.iter().map(|&(oid, _)| oid).filter(missing).collect();
        promisor_remote_get_direct(r, &to_fetch);
    }

    for (oid, obj_no) in sorted_by_pos {
        let work = resolver.work.get_mut().unwrap();
        if i32::from(work.objects[obj_no].real_type) != OBJ_REF_DELTA {
            continue;
        }
        let Some((ty, data)) = r.objects().read_object(&oid) else { continue };
        if !check_object_signature(r, &oid, &data, ty) {
            die!("local object {} is corrupt", oid);
        }

        // Add this as an object to the objects array and call
        // second_pass() (which will pick up the added
        // object).
        append_obj_to_pack(r, &mut work.objects, f, oid, &data, ty);
        resolver.second_pass(resolver.pack_fd);

        let (progress, nr_resolved_deltas) = resolver.counter.get_mut().unwrap();
        display(progress, *nr_resolved_deltas);
    }
}

fn derive_filename(pack_name: &[u8], strip: &str, suffix: &str) -> Vec<u8> {
    match pack_name.strip_suffix(strip.as_bytes()) {
        Some(base) if base.ends_with(b".") => [base, suffix.as_bytes()].concat(),
        _ => die!("packfile name '{}' does not end with '.{}'", b(pack_name), strip),
    }
}

/// Returns whether the file is new.
fn write_special_file(
    r: &'static Repository,
    suffix: &str,
    msg: &[u8],
    pack_name: Option<&[u8]>,
    hash: &ObjectId,
) -> bool {
    let filename = match pack_name {
        Some(pack_name) => derive_filename(pack_name, "pack", suffix),
        None => odb_pack_name(r, hash, suffix),
    };
    let fd = safe_create_file_with_leading_directories(r, &filename);
    if fd < 0 {
        if errno() != libc::EEXIST {
            die_errno!("cannot write {} file '{}'", suffix, b(&filename));
        }
        return false;
    }
    if !msg.is_empty() {
        write_or_die(fd, msg);
        write_or_die(fd, b"\n");
    }
    if close(fd) != 0 {
        die_errno!("cannot close written {} file '{}'", suffix, b(&filename));
    }
    true
}

/// Returns the final name.
fn rename_tmp_packfile(
    r: &'static Repository,
    final_name: Option<&[u8]>,
    curr_name: &[u8],
    hash: &ObjectId,
    ext: &str,
    make_read_only_if_same: bool,
) -> Vec<u8> {
    let name = final_name.map_or_else(|| odb_pack_name(r, hash, ext), <[u8]>::to_vec);
    if name != curr_name || final_name.is_none() {
        if finalize_object_file(r, curr_name, &name, 0) != 0 {
            die!("unable to rename temporary '*.{}' file to '{}'", ext, b(&name));
        }
    } else if make_read_only_if_same {
        chmod(&name, 0o444);
    }
    name
}

/// The names of a file as requested and as written.
struct Names<'a> {
    final_name: Option<&'a [u8]>,
    curr_name: &'a [u8],
}

/// `final()`
fn finish(
    r: &'static Repository,
    input: &Input,
    pack: Names<'_>,
    index: Names<'_>,
    rev_index: Option<Names<'_>>,
    keep_msg: Option<&[u8]>,
    promisor_msg: Option<&[u8]>,
    hash: &ObjectId,
    do_fsck_object: bool,
) {
    let mut report = "pack";
    if !input.from_stdin {
        close(input.input_fd);
    } else {
        fsync_component_or_die(FSYNC_COMPONENT_PACK, input.output_fd, pack.curr_name);
        if close(input.output_fd) != 0 {
            die_errno!("error while closing pack file");
        }
    }

    if let Some(keep_msg) = keep_msg
        && write_special_file(r, "keep", keep_msg, pack.final_name, hash)
    {
        report = "keep";
    }
    if let Some(promisor_msg) = promisor_msg {
        write_special_file(r, "promisor", promisor_msg, pack.final_name, hash);
    }

    rename_tmp_packfile(r, pack.final_name, pack.curr_name, hash, "pack", input.from_stdin);
    if let Some(rev_index) = rev_index {
        rename_tmp_packfile(r, rev_index.final_name, rev_index.curr_name, hash, "rev", true);
    }
    let index_name = rename_tmp_packfile(r, index.final_name, index.curr_name, hash, "idx", true);

    if do_fsck_object && have_repository() {
        r.objects().source().files().primary().packed.load_pack(&index_name, false);
    }

    if !input.from_stdin {
        printf!("{}\n", hash);
    } else {
        write_or_die(1, &xstrfmt!("{}\t{}\n", report, hash));

        // Write the last part of the buffer to stdout
        let _ = write_in_full(1, &input.buffer[input.offset..input.offset + input.len]);
    }
}

/// The large offsets of an index that would fit in 32 bits.
fn read_v2_anomalous_offsets(p: &PackedGit, opts: &mut PackIdxOption) {
    let num_objects = p.num_objects.get() as usize;
    p.with_index(|index| {
        let word = |at: usize| u32::from_be_bytes(*index[at..].first_chunk().expect("4 bytes"));
        // The address of the 4-byte offset table
        let idx1 = p.crc_offset() + 4 * num_objects;
        // The address of the 8-byte offset table
        let idx2 = idx1 + 4 * num_objects;
        for i in 0..num_objects {
            let off = word(idx1 + 4 * i);
            if off & 0x8000_0000 == 0 {
                continue;
            }
            let at = idx2 + 8 * (off & 0x7fff_ffff) as usize;
            p.check_pack_index_pos(at, index.len());
            // The real offset is in high 4 octets and low 4 octets.
            // But the high ones are Zero!!!
            if word(at) == 0 {
                opts.anomaly.push(word(at + 4));
            }
        }
    });
    opts.anomaly.sort();
}

fn read_idx_option(r: &'static Repository, opts: &mut PackIdxOption, pack_name: &[u8]) {
    let Some(p) = PackedGit::add(r, pack_name, true) else {
        die!("Cannot open existing pack file '{}'", b(pack_name));
    };
    if !p.open_pack_index() {
        die!("Cannot open existing pack idx file for '{}'", b(pack_name));
    }

    // Read the attributes from the existing idx file
    opts.version = p.index_version() as u32;
    if opts.version == 2 {
        read_v2_anomalous_offsets(p, opts);
    }

    // Get rid of the idx file as we do not need it anymore.
    p.close_pack_index();
}

fn show_pack_info(work: &Work, nr_deltas: usize, stat_only: bool) {
    let mut chain_histogram = vec![0u64; work.deepest_delta as usize];
    for (i, obj) in work.objects[..work.nr_objects()].iter().enumerate() {
        let stat = &work.obj_stat[i];
        if obj.is_delta() {
            chain_histogram[stat.delta_depth as usize - 1] += 1;
        }
        if stat_only {
            continue;
        }
        let disk_size = work.objects[i + 1].idx.offset - obj.idx.offset;
        let type_name = obj.object_type().name();
        printf!("{} {:<6} {} {} {}", obj.idx.oid, type_name, obj.size, disk_size, obj.idx.offset);
        if obj.is_delta() {
            printf!(" {} {}", stat.delta_depth, work.objects[stat.base_object_no].idx.oid);
        }
        printf!("\n");
    }

    let baseobjects = (work.nr_objects() - nr_deltas) as u64;
    if baseobjects != 0 {
        printf!("{}\n", trn!(baseobjects, "non delta: {} object", "non delta: {} objects", baseobjects));
    }
    for (i, &n) in chain_histogram.iter().enumerate().filter(|&(_, &n)| n != 0) {
        printf!("{}\n", trn!(n, "chain length = {}: {} object", "chain length = {}: {} objects", i + 1, n));
    }
}

fn repack_local_links(r: &'static Repository, outgoing_links: &OidSet) {
    let mut cmd = ChildProcess { git_cmd: true, in_: -1, out: -1, ..ChildProcess::default() };
    for oid in outgoing_links.iter() {
        let mut info = ObjectInfo::new(WANT_SOURCE);
        if r.objects().read_object_info(oid, Some(&mut info), 0).is_err() {
            // Missing; assume it is a promisor object
            continue;
        }
        if info.source.is_some_and(|source| source.packed.is_some_and(|(pack, ..)| pack.pack_promisor.get())) {
            continue;
        }

        if cmd.args.is_empty() {
            cmd.arg("pack-objects").arg("--exclude-promisor-objects-best-effort");
            cmd.arg(mkpath!("{}/pack/pack", b(r.objects().source_path())));
            if start_command(&mut cmd) != 0 {
                die!("could not start pack-objects to repack local links");
            }
        }

        if !write_in_full(cmd.in_, oid.to_string().as_bytes()) || !write_in_full(cmd.in_, b"\n") {
            die!("failed to feed local object to pack-objects");
        }
    }

    if cmd.args.is_empty() {
        return;
    }

    close(cmd.in_);

    let mut out = Stream::from_fd(cmd.out);
    let mut line = Vec::new();
    let algo = r.hash_algo();
    while strbuf::getdelim(&mut line, &mut out, b'\n') {
        let hash = get_oid_hex(&line, algo).filter(|_| line.len() == algo.hexsz());
        let Some(hash) = hash else {
            die!("index-pack: Expecting full hex object ID lines only from pack-objects.");
        };
        // pack-objects creates the .pack and .idx files, but not the
        // .promisor file. Create the .promisor file, which is empty.
        write_special_file(r, "promisor", b"", None, &hash);
    }
    out.close();
    if finish_command(&mut cmd) != 0 {
        die!("could not finish pack-objects to repack local links");
    }
}

fn default_threads() -> usize {
    // Experiments show that going above 20 threads doesn't help,
    // no matter how many cores you have. Below that, we tend to
    // max at half the number of online_cpus(), presumably because
    // half of those are hyperthreads rather than full cores. We'll
    // never reduce the level below "3", though, to match a
    // historical value that nobody complained about.
    match online_cpus() {
        n if n < 4 => n as usize, // too few cores to consider capping
        4 | 5 => 3,               // historic cap
        n if n < 40 => n as usize / 2,
        _ => 20, // hard cap
    }
}

pub fn cmd_index_pack(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let usage = || -> ! { usagef!("{}", USAGE) };
    show_usage_if_asked(&args, USAGE);

    // index-pack never needs to fetch missing objects except when
    // REF_DELTA bases are missing (which are explicitly handled). It only
    // accesses the repo to do hash collision checks and to check which
    // REF_DELTA bases need to be fetched.
    r.fetch_if_missing.set(false);

    disable_replace_refs();

    let mut fsck_options = FsckOptions::new(r, FsckOptionsType::MissingGitmodules);
    let mut idx_opts = PackIdxOption { flags: WRITE_REV, ..PackIdxOption::default() };
    let mut nr_threads = 0;
    repo_config(Some(r), &mut |k, v, kvi| {
        match k {
            b"pack.indexversion" => {
                idx_opts.version = git_config_int(k, v, kvi) as u32;
                if idx_opts.version > 2 {
                    die!("bad pack.indexVersion={}", idx_opts.version);
                }
                return 0;
            }
            b"pack.threads" => {
                nr_threads = git_config_int(k, v, kvi);
                if nr_threads < 0 {
                    die!("invalid number of threads specified ({})", nr_threads);
                }
                return 0;
            }
            b"pack.writereverseindex" => {
                if git_config_bool(k, v) {
                    idx_opts.flags |= WRITE_REV;
                } else {
                    idx_opts.flags &= !WRITE_REV;
                }
            }
            b"core.deltabasecachelimit" => {
                idx_opts.delta_base_cache_limit = git_config_ulong(k, v, kvi) as usize;
                return 0;
            }
            _ => {}
        }
        git_default_config(k, v, kvi)
    });
    if prefix.is_some_and(|prefix| chdir(prefix) != 0) {
        die!("Cannot come back to cwd");
    }

    let mut rev_index =
        !git_env_bool(GIT_TEST_NO_WRITE_REV_INDEX, false) && idx_opts.flags & (WRITE_REV_VERIFY | WRITE_REV) != 0;
    let (mut from_stdin, mut fix_thin_pack, mut verify, mut stat_only, mut show_stat) =
        (false, false, false, false, false);
    let (mut strict, mut do_fsck_object, mut check_self_contained_and_connected) = (false, false, false);
    let (mut verbose, mut show_resolving_progress, mut report_end_of_input) = (false, false, false);
    let (mut index_name, mut pack_name): (Option<Vec<u8>>, Option<Vec<u8>>) = (None, None);
    let (mut keep_msg, mut promisor_msg, mut progress_title) = (None, None, None);
    let (mut max_input_size, mut hash_algo) = (0, None);
    let mut buffer = vec![0; DEFAULT_IO_BUFFER_SIZE];
    let mut input_len = 0;

    let mut iter = args[1..].iter();
    while let Some(arg) = iter.next() {
        let optional = |prefix: &str| skip_to_optional_arg(arg, prefix.as_bytes()).map(Option::unwrap_or_default);
        if !arg.starts_with(b"-") {
            if pack_name.is_some() {
                usage();
            }
            pack_name = Some(arg.clone());
        } else if let Some(msg_types) = optional("--strict") {
            strict = true;
            do_fsck_object = true;
            fsck_options.set_msg_types(msg_types);
        } else if let Some(msg_types) = optional("--fsck-objects") {
            do_fsck_object = true;
            fsck_options.set_msg_types(msg_types);
        } else if let Some(msg) = optional("--keep") {
            keep_msg = Some(msg);
        } else if let Some(msg) = optional("--promisor") {
            promisor_msg = Some(msg);
        } else if let Some(value) = arg.strip_prefix(b"--threads=") {
            let (n, used) = strtoumax(value, 0);
            nr_threads = n as i32;
            if value.is_empty() || used != value.len() || nr_threads < 0 {
                usage();
            }
        } else if let Some(value) = arg.strip_prefix(b"--pack_header=") {
            let Some(hdr) = parse_pack_header_option(value) else { die!("bad --pack_header: {}", b(value)) };
            buffer[..PACK_HEADER_SIZE].copy_from_slice(&hdr);
            input_len = PACK_HEADER_SIZE;
        } else if let Some(value) = arg.strip_prefix(b"--index-version=") {
            let (version, used) = strtoumax(value, 10);
            idx_opts.version = version as u32;
            if idx_opts.version > 2 {
                die!("bad {}", b(arg));
            }
            let mut rest = &value[used..];
            if let Some(limit) = rest.strip_prefix(b",") {
                let (limit32, used) = strtoumax(limit, 0);
                idx_opts.off32_limit = limit32 as u32;
                rest = &limit[used..];
            }
            if !rest.is_empty() || idx_opts.off32_limit & 0x8000_0000 != 0 {
                die!("bad {}", b(arg));
            }
        } else if let Some(value) = arg.strip_prefix(b"--max-input-size=") {
            max_input_size = strtoumax(value, 10).0 as i64;
        } else if let Some(value) = arg.strip_prefix(b"--object-format=") {
            hash_algo = HashAlgo::by_name(value);
            match hash_algo {
                Some(algo) => r.set_hash_algo(algo),
                None => die!("unknown hash algorithm '{}'", b(value)),
            }
        } else {
            match arg.as_slice() {
                b"--stdin" => from_stdin = true,
                b"--fix-thin" => fix_thin_pack = true,
                b"--check-self-contained-and-connected" => {
                    strict = true;
                    check_self_contained_and_connected = true;
                }
                b"--verify" => verify = true,
                b"--verify-stat" => (verify, show_stat) = (true, true),
                b"--verify-stat-only" => (verify, show_stat, stat_only) = (true, true, true),
                b"-v" => verbose = true,
                b"--progress-title" if progress_title.is_none() => {
                    progress_title = Some(iter.next().unwrap_or_else(|| usage()).clone());
                }
                b"--show-resolving-progress" => show_resolving_progress = true,
                b"--report-end-of-input" => report_end_of_input = true,
                b"-o" if index_name.is_none() => index_name = Some(iter.next().unwrap_or_else(|| usage()).clone()),
                b"--rev-index" => rev_index = true,
                b"--no-rev-index" => rev_index = false,
                _ => usage(),
            }
        }
    }

    if pack_name.is_none() && !from_stdin {
        usage();
    }
    if fix_thin_pack && !from_stdin {
        die!("the option '{}' requires '{}'", "--fix-thin", "--stdin");
    }
    if promisor_msg.is_some() && pack_name.is_some() {
        die!("--promisor cannot be used with a pack name");
    }
    if from_stdin && !have_repository() {
        die!("--stdin requires a git repository");
    }
    if from_stdin && hash_algo.is_some() {
        die!("options '{}' and '{}' cannot be used together", "--object-format", "--stdin");
    }
    if index_name.is_none()
        && let Some(pack_name) = &pack_name
    {
        index_name = Some(derive_filename(pack_name, "pack", "idx"));
    }

    // Packfiles and indices do not carry enough information to be able to
    // identify their object hash. So when we are neither in a repository
    // nor has the user told us which object hash to use we have no other
    // choice but to guess the object hash.
    if r.hash_algo_opt().is_none() {
        r.set_hash_algo(HashAlgo::Sha1);
    }
    let algo = r.hash_algo();

    idx_opts.flags &= !(WRITE_REV | WRITE_REV_VERIFY);
    let mut rev_index_name = None;
    if rev_index {
        idx_opts.flags |= if verify { WRITE_REV_VERIFY } else { WRITE_REV };
        rev_index_name = index_name.as_ref().map(|index_name| derive_filename(index_name, "idx", "rev"));
    }

    if verify {
        let Some(index_name) = &index_name else { die!("--verify with no packfile name given") };
        read_idx_option(r, &mut idx_opts, index_name);
        idx_opts.flags |= WRITE_IDX_VERIFY | WRITE_IDX_STRICT;
    }
    if strict {
        idx_opts.flags |= WRITE_IDX_STRICT;
    }

    let opts = Options {
        from_stdin,
        verbose,
        progress_title,
        show_resolving_progress,
        show_stat,
        nr_threads: if nr_threads == 0 { default_threads() } else { nr_threads as usize },
    };

    // open_pack_file()
    let (input_fd, output_fd, curr_pack) = match &pack_name {
        Some(name) if from_stdin => (0, xopen(name, libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600), name.clone()),
        None => {
            let (fd, name) = r.objects().mkstemp("pack/tmp_pack_XXXXXX");
            (0, fd, name)
        }
        Some(name) => (xopen(name, libc::O_RDONLY, 0), -1, name.clone()),
    };
    let pack_fd = if from_stdin { output_fd } else { input_fd };
    let mut input = Input {
        buffer,
        offset: 0,
        len: input_len,
        consumed_bytes: 0,
        max_input_size,
        ctx: HashCtx::new(algo),
        crc32: 0,
        input_fd,
        output_fd,
        from_stdin,
        progress: None,
    };
    let checks = Mutex::new(Checks {
        repo: r,
        have_repository: have_repository(),
        big_file_threshold: r.big_file_threshold(),
        strict,
        do_fsck_object,
        record_outgoing_links: promisor_msg.is_some(),
        fsck_options,
        outgoing_links: OidSet::default(),
    });

    let (mut resolver, mut pack_hash) = parse_pack_objects(r, &mut input, pack_fd, &checks, &opts, &idx_opts);
    if report_end_of_input {
        let _ = write_in_full(2, b"\0");
    }
    resolve_deltas(r, &mut resolver, &curr_pack, &opts);
    conclude_pack(r, &mut resolver, &mut input, fix_thin_pack, &curr_pack, &mut pack_hash);
    let nr_deltas = resolver.nr_deltas();
    let work = resolver.work.into_inner().unwrap();
    let mut checks = checks.into_inner().unwrap();
    // zero is a "good" value, assume bad
    let foreign_nr = if strict { check_objects(r, verbose) } else { 1 };

    if show_stat {
        show_pack_info(&work, nr_deltas, stat_only);
    }

    let mut idx_objects: Vec<&ObjectEntry> = work.objects[..work.nr_objects()].iter().collect();
    let curr_index = write_idx_file(r, index_name.as_deref(), &mut idx_objects, &idx_opts, &pack_hash);
    let mut curr_rev_index = None;
    if rev_index {
        curr_rev_index = write_rev_file(r, rev_index_name.as_deref(), &idx_objects, &pack_hash, idx_opts.flags);
    }

    if !verify {
        finish(
            r,
            &input,
            Names { final_name: pack_name.as_deref(), curr_name: &curr_pack },
            Names { final_name: index_name.as_deref(), curr_name: &curr_index },
            curr_rev_index.as_ref().map(|curr_name| Names { final_name: rev_index_name.as_deref(), curr_name }),
            keep_msg,
            promisor_msg,
            &pack_hash,
            do_fsck_object,
        );
    } else {
        close(input_fd);
    }

    if do_fsck_object {
        // We cannot perform queued consistency checks when running
        // outside of a repository because those require us to read
        // from the object database, which is uninitialized.
        //
        // TODO: we may eventually set up an in-memory object database,
        // which would allow us to perform these queued checks.
        if !have_repository() && checks.fsck_options.has_queued_checks() {
            die!("cannot perform queued object checks outside of a repository");
        }
        if fsck_finish(&mut checks.fsck_options) != 0 {
            die!("fsck error in pack objects");
        }
    }

    repack_local_links(r, &checks.outgoing_links);

    // Let the caller know this pack is not self contained
    i32::from(check_self_contained_and_connected && foreign_nr != 0)
}
