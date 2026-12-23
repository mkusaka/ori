//! `git unpack-objects`. Ported from builtin/unpack-objects.c.

use crate::alloc::ObjectRef;
use crate::blob::lookup_blob;
use crate::config::repo_config;
use crate::environment::git_default_config;
use crate::fsck::{FsckOptions, FsckOptionsType, fsck_finish, fsck_object, fsck_walk};
use crate::git_zlib::*;
use crate::hash::{HashAlgo, HashCtx, ObjectId};
use crate::object::ObjectType;
use crate::object_file::hash_object_file;
use crate::odb::streaming::{OdbStream, StreamReader};
use crate::odb::transaction::odb_transaction_commit_and_finalize_or_die;
use crate::odb::{ODB_HAS_OBJECT_FETCH_PROMISOR, ODB_HAS_OBJECT_RECHECK_PACKED};
use crate::packfile::{
    OBJ_BLOB, OBJ_OFS_DELTA, OBJ_REF_DELTA, PACK_SIGNATURE, full_object_type, pack_version_ok, parse_pack_header_option,
};
use crate::pager::isatty;
use crate::parse::strtoumax;
use crate::patch_delta::patch_delta;
use crate::progress::{Progress, start_progress};
use crate::replace_object::disable_replace_refs;
use crate::repository::{Repository, the_repository};
use crate::stdio::exit;
use crate::usage::{b, show_usage_if_asked};
use crate::wrapper::{write_in_full, xread};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

const USAGE: &str = "git unpack-objects [-n] [-q] [-r] [--strict]";

const DEFAULT_IO_BUFFER_SIZE: usize = 128 * 1024;
const PACK_HEADER_SIZE: usize = 12;

const FLAG_OPEN: u32 = 1 << 20;
const FLAG_WRITTEN: u32 = 1 << 21;

/// The pack on the standard input.
struct Input {
    buffer: Vec<u8>,
    offset: usize,
    len: usize,
    consumed_bytes: i64,
    max_input_size: i64,
    ctx: HashCtx,
    progress: Option<Progress>,
}

impl Input {
    /// Makes sure at least `min` bytes are available in the buffer, and
    /// returns what is there.
    fn fill(&mut self, min: usize) -> &[u8] {
        if min > self.len {
            if min > self.buffer.len() {
                die!("cannot fill {} bytes", min);
            }
            if self.offset != 0 {
                self.ctx.update(&self.buffer[..self.offset]);
                self.buffer.copy_within(self.offset..self.offset + self.len, 0);
                self.offset = 0;
            }
            while self.len < min {
                match xread(0, &mut self.buffer[self.len..]) {
                    0 => die!("early EOF"),
                    n if n < 0 => die_errno!("read error on input"),
                    n => self.len += n as usize,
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
        self.len -= bytes;
        self.offset += bytes;

        // make sure off_t is sufficiently large not to wrap
        let Some(consumed_bytes) = self.consumed_bytes.checked_add(bytes as i64) else {
            die!("pack too large for current definition of off_t");
        };
        self.consumed_bytes = consumed_bytes;
        if self.max_input_size != 0 && consumed_bytes > self.max_input_size {
            die!("pack exceeds maximum allowed size");
        }
        if let Some(progress) = &mut self.progress {
            progress.throughput(consumed_bytes as u64);
        }
    }

    fn byte(&mut self) -> u8 {
        let c = self.fill(1)[0];
        self.consume(1);
        c
    }

    fn inflate(&mut self, stream: &mut GitZstream, output: &mut [u8]) -> ZIo {
        let io = stream.inflate(self.fill(1), output, 0);
        self.consume(io.consumed);
        io
    }
}

/// `struct delta_info`: a delta whose base is not known yet.
struct DeltaInfo {
    base_oid: ObjectId,
    nr: usize,
    base_offset: i64,
    delta: Vec<u8>,
}

/// `struct obj_info`
struct ObjInfo {
    offset: i64,
    oid: ObjectId,
    obj: Option<ObjectRef>,
}

struct Unpacker {
    r: &'static Repository,
    algo: HashAlgo,
    dry_run: bool,
    recover: bool,
    has_errors: bool,
    strict: bool,
    /// Shared with the stream of a large blob.
    input: Rc<RefCell<Input>>,
    /// When running under --strict mode, objects whose reachability are
    /// suspect are kept in core without getting written in the object
    /// store.
    obj_buffers: HashMap<ObjectRef, Vec<u8>>,
    /// The latest comes last.
    delta_list: Vec<DeltaInfo>,
    obj_list: Vec<ObjInfo>,
}

/// `struct zlib_stream`
struct ZlibStream {
    input: Rc<RefCell<Input>>,
    zstream: GitZstream,
    status: Rc<Cell<i32>>,
}

impl StreamReader for ZlibStream {
    fn read(&mut self, buf: &mut [u8]) -> isize {
        let mut produced = 0;
        while self.status.get() == Z_OK && produced == 0 && !buf.is_empty() {
            let io = self.input.borrow_mut().inflate(&mut self.zstream, buf);
            self.status.set(io.status);
            produced = io.produced;
        }
        produced as isize
    }
}

impl Unpacker {
    /// Reports an error, which is only survived in recovery mode.
    fn failed(&mut self) {
        if !self.recover {
            exit(1);
        }
        self.has_errors = true;
    }

    /// Decompress zstream from the standard input into a newly
    /// allocated buffer of specified size and return the buffer.
    ///
    /// But for dry_run mode, this is only used to check the integrity of data,
    /// which goes through a small buffer, and nothing is returned.
    fn get_data(&mut self, size: usize) -> Option<Vec<u8>> {
        const EAGER_ALLOC: usize = 1 << 20;
        let mut buf = Vec::new();
        if self.dry_run {
            buf.resize(size.min(8192), 0);
        } else {
            if buf.try_reserve_exact(size).is_err() {
                die!("Out of memory, malloc failed (tried to allocate {} bytes)", size.saturating_add(1));
            }
            buf.resize(size.min(EAGER_ALLOC), 0);
        }

        let mut stream = GitZstream::inflate_init();
        let mut filled = 0;
        let mut ok = true;
        loop {
            let output = if self.dry_run {
                // reuse the buffer in dry_run mode
                let left = size - stream.total_out();
                let len = buf.len().min(left);
                &mut buf[..len]
            } else {
                // Do not touch more memory than the data needs.
                if filled == buf.len() && filled < size {
                    buf.resize(size.min(2 * filled), 0);
                }
                &mut buf[filled..]
            };
            let io = self.input.borrow_mut().inflate(&mut stream, output);
            filled += io.produced;
            if stream.total_out() == size && io.status == Z_STREAM_END {
                break;
            }
            if io.status != Z_OK {
                error!("inflate returned {}", io.status);
                self.failed();
                ok = false;
                break;
            }
        }
        stream.inflate_end();
        (ok && !self.dry_run).then_some(buf)
    }

    /// At the very end of the processing, write_rest() scans the objects
    /// that have reachability requirements and calls this function.
    /// Verify its reachability and validity recursively and write it out.
    fn check_object(&self, obj: Option<ObjectRef>, ty: ObjectType, options: &mut FsckOptions) -> i32 {
        let Some(obj) = obj else { return 1 };
        if obj.has(FLAG_WRITTEN) {
            return 0;
        }
        if ty != ObjectType::Any && obj.type_() != ty {
            die!("object type mismatch");
        }
        if !obj.has(FLAG_OPEN) {
            if self.r.objects().object_info(&obj.oid).is_none_or(|(ty, _)| ty != obj.type_()) {
                die!("object of unexpected type");
            }
            obj.set_flags(FLAG_WRITTEN);
            return 0;
        }

        let Some(buffer) = self.obj_buffers.get(&obj) else { die!("Whoops! Cannot find object '{}'", obj.oid) };
        if fsck_object(obj, Some(buffer), options) != 0 {
            die!("fsck error in packed object");
        }
        if fsck_walk(Some(obj), options, &mut |obj, ty, options| self.check_object(obj, ty, options)) != 0 {
            die!("Error on reachable objects of {}", obj.oid);
        }
        if self.r.objects().write_object(buffer, obj.type_()).is_none() {
            die!("failed to write object {}", obj.oid);
        }
        obj.set_flags(FLAG_WRITTEN);
        0
    }

    fn write_rest(&self, options: &mut FsckOptions) {
        for obj in self.obj_list.iter().filter_map(|info| info.obj) {
            self.check_object(Some(obj), ObjectType::Any, options);
        }
    }

    /// Write out nr-th object from the list, now we know the contents
    /// of it.  Under --strict, this buffers structured objects in-core,
    /// to be checked at the end.
    fn write_object(&mut self, nr: usize, ty: ObjectType, buf: Vec<u8>) {
        if !self.strict || ty == ObjectType::Blob {
            let Some(oid) = self.r.objects().write_object(&buf, ty) else { die!("failed to write object") };
            self.obj_list[nr].oid = oid;
            self.added_object(nr, ty, &buf);
            if self.strict {
                self.mark_blob(&oid, "invalid blob object");
            }
            return;
        }
        let oid = hash_object_file(self.algo, &buf, ty);
        self.obj_list[nr].oid = oid;
        self.added_object(nr, ty, &buf);
        let Some(obj) = self.r.parse_object_buffer(&oid, ty, buf.clone()) else { die!("invalid {}", ty.name()) };
        if self.obj_buffers.insert(obj, buf).is_some() {
            die!("object {} tried to add buffer twice!", oid);
        }
        obj.set_flags(FLAG_OPEN);
        self.obj_list[nr].obj = Some(obj);
    }

    fn mark_blob(&self, oid: &ObjectId, message: &str) {
        match lookup_blob(self.r, oid) {
            Some(blob) => blob.object.set_flags(FLAG_WRITTEN),
            None => die!("{}", message),
        }
    }

    fn resolve_delta(&mut self, nr: usize, ty: ObjectType, base: &[u8], delta: Vec<u8>) {
        let Some(result) = patch_delta(base, &delta) else { die!("failed to apply delta") };
        drop(delta);
        self.write_object(nr, ty, result);
    }

    /// We now know the contents of an object (which is nr-th in the pack);
    /// resolve all the deltified objects that are based on it.
    fn added_object(&mut self, nr: usize, ty: ObjectType, data: &[u8]) {
        let ObjInfo { oid, offset, .. } = self.obj_list[nr];
        while let Some(i) = self.delta_list.iter().rposition(|info| info.base_oid == oid || info.base_offset == offset)
        {
            let info = self.delta_list.remove(i);
            self.resolve_delta(info.nr, ty, data, info.delta);
        }
    }

    fn unpack_non_delta_entry(&mut self, ty: ObjectType, size: usize, nr: usize) {
        if let Some(buf) = self.get_data(size) {
            self.write_object(nr, ty, buf);
        }
    }

    fn stream_blob(&mut self, size: usize, nr: usize) {
        let status = Rc::new(Cell::new(Z_OK));
        let reader = ZlibStream {
            input: Rc::clone(&self.input),
            zstream: GitZstream::inflate_init(),
            status: Rc::clone(&status),
        };
        let mut in_stream = OdbStream::new(ObjectType::Blob, size, Box::new(reader));
        let Some(oid) = self.r.objects().write_object_stream(&mut in_stream) else {
            die!("failed to write object in stream");
        };
        if status.get() != Z_STREAM_END {
            die!("inflate returned ({})", status.get());
        }
        self.obj_list[nr].oid = oid;
        if self.strict {
            self.mark_blob(&oid, "invalid blob object from stream");
        }
    }

    /// Resolves the delta if its base is only in core, and otherwise returns it.
    fn resolve_against_held(&mut self, nr: usize, base: &ObjectId, delta_data: Vec<u8>) -> Option<Vec<u8>> {
        let Some(obj) = self.r.lookup_object(base) else { return Some(delta_data) };
        let Some(buffer) = self.obj_buffers.get(&obj) else { return Some(delta_data) };
        let buffer = buffer.clone();
        self.resolve_delta(nr, obj.type_(), &buffer, delta_data);
        None
    }

    fn unpack_delta_entry(&mut self, ty: i32, delta_size: usize, nr: usize) {
        let null_oid = self.algo.null_oid();
        let mut input = self.input.borrow_mut();
        let (base_oid, mut delta_data);
        if ty == OBJ_REF_DELTA {
            let rawsz = self.algo.rawsz();
            base_oid = ObjectId::from_raw(&input.fill(rawsz)[..rawsz], self.algo);
            input.consume(rawsz);
            drop(input);
            let Some(data) = self.get_data(delta_size) else { return };
            delta_data = data;
            let flags = ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR;
            if !self.r.objects().has_object(&base_oid, flags) {
                if let Some(delta) = self.resolve_against_held(nr, &base_oid, delta_data) {
                    // cannot resolve yet --- queue it
                    self.obj_list[nr].oid = null_oid;
                    self.delta_list.push(DeltaInfo { base_oid, nr, base_offset: 0, delta });
                }
                return;
            }
        } else {
            let mut c = input.byte();
            let mut base_offset = u64::from(c & 127);
            while c & 128 != 0 {
                base_offset += 1;
                if base_offset >> 57 != 0 {
                    die!("offset value overflow for delta base object");
                }
                c = input.byte();
                base_offset = (base_offset << 7) + u64::from(c & 127);
            }
            drop(input);
            let offset = self.obj_list[nr].offset;
            let base_offset = offset.wrapping_sub(base_offset as i64);
            if base_offset <= 0 || base_offset >= offset {
                die!("offset value out of bound for delta base object");
            }

            let Some(data) = self.get_data(delta_size) else { return };
            delta_data = data;
            let base = self.obj_list[..nr].binary_search_by_key(&base_offset, |info| info.offset);
            base_oid = base.map_or(null_oid, |i| self.obj_list[i].oid);
            if base_oid.is_null() {
                // The delta base object is itself a delta that
                // has not been resolved yet.
                self.obj_list[nr].oid = null_oid;
                self.delta_list.push(DeltaInfo { base_oid, nr, base_offset, delta: delta_data });
                return;
            }
        }

        match self.resolve_against_held(nr, &base_oid, delta_data) {
            Some(data) => delta_data = data,
            None => return,
        }

        let Some((ty, base)) = self.r.objects().read_object(&base_oid) else {
            error!("failed to read delta-pack base object {}", base_oid);
            return self.failed();
        };
        self.resolve_delta(nr, ty, &base, delta_data);
    }

    fn unpack_one(&mut self, nr: usize) {
        let mut input = self.input.borrow_mut();
        self.obj_list.push(ObjInfo { offset: input.consumed_bytes, oid: self.algo.null_oid(), obj: None });

        let mut c = input.byte();
        let ty = i32::from((c >> 4) & 7);
        let mut size = usize::from(c & 15);
        let mut shift = 4;
        while c & 0x80 != 0 {
            if usize::BITS - 7 < shift {
                die!("object size too large for this platform");
            }
            c = input.byte();
            size = size.wrapping_add(usize::from(c & 0x7f) << shift);
            shift += 7;
        }
        drop(input);

        if ty == OBJ_BLOB && !self.dry_run && size as u64 > self.r.big_file_threshold() {
            self.stream_blob(size, nr);
        } else if let Some(ty) = full_object_type(ty) {
            self.unpack_non_delta_entry(ty, size, nr);
        } else if ty == OBJ_REF_DELTA || ty == OBJ_OFS_DELTA {
            self.unpack_delta_entry(ty, size, nr);
        } else {
            error!("bad object type {}", ty);
            self.failed();
        }
    }

    fn unpack_all(&mut self, quiet: bool) {
        let mut input = self.input.borrow_mut();
        let hdr = input.fill(PACK_HEADER_SIZE);
        let word = |i: usize| u32::from_be_bytes(*hdr[i..].first_chunk().expect("filled"));
        if word(0) != PACK_SIGNATURE {
            die!("bad pack file");
        }
        if !pack_version_ok(word(4)) {
            die!("unknown pack file version {}", word(4));
        }
        let nr_objects = word(8);
        input.consume(PACK_HEADER_SIZE);

        if !quiet {
            input.progress = Some(start_progress(self.r, "Unpacking objects", u64::from(nr_objects)));
        }
        drop(input);
        let transaction = self.r.objects().transaction_begin_or_die(0);
        for i in 0..nr_objects {
            self.unpack_one(i as usize);
            if let Some(progress) = &mut self.input.borrow_mut().progress {
                progress.display(u64::from(i) + 1);
            }
        }
        odb_transaction_commit_and_finalize_or_die(Some(transaction));
        if let Some(progress) = self.input.borrow_mut().progress.take() {
            progress.stop();
        }

        if !self.delta_list.is_empty() {
            die!("unresolved deltas left after unpacking");
        }
    }
}

pub fn cmd_unpack_objects(
    args: Vec<Vec<u8>>,
    _prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let r = the_repository();
    disable_replace_refs();
    repo_config(Some(r), &mut git_default_config);

    let mut quiet = !isatty(2);
    show_usage_if_asked(&args, USAGE);

    let mut fsck_options = FsckOptions::new(r, FsckOptionsType::Strict);
    let (mut dry_run, mut recover, mut strict) = (false, false, false);
    let mut max_input_size = 0;
    let mut buffer = vec![0; DEFAULT_IO_BUFFER_SIZE];
    let mut len = 0;
    for arg in &args[1..] {
        match arg.as_slice() {
            b"-n" => dry_run = true,
            b"-q" => quiet = true,
            b"-r" => recover = true,
            b"--strict" => strict = true,
            arg => {
                if let Some(msg_types) = arg.strip_prefix(b"--strict=") {
                    strict = true;
                    fsck_options.set_msg_types(msg_types);
                } else if let Some(arg) = arg.strip_prefix(b"--pack_header=") {
                    let Some(hdr) = parse_pack_header_option(arg) else { die!("bad --pack_header: {}", b(arg)) };
                    buffer[..PACK_HEADER_SIZE].copy_from_slice(&hdr);
                    len = PACK_HEADER_SIZE;
                } else if let Some(arg) = arg.strip_prefix(b"--max-input-size=") {
                    max_input_size = strtoumax(arg, 10).0 as i64;
                } else {
                    // We don't take any non-flag arguments now.. Maybe some day
                    usagef!("{}", USAGE);
                }
            }
        }
    }

    let algo = r.hash_algo();
    let input =
        Input { buffer, offset: 0, len, consumed_bytes: 0, max_input_size, ctx: HashCtx::new(algo), progress: None };
    let mut unpacker = Unpacker {
        r,
        algo,
        dry_run,
        recover,
        has_errors: false,
        strict,
        input: Rc::new(RefCell::new(input)),
        obj_buffers: HashMap::new(),
        delta_list: Vec::new(),
        obj_list: Vec::new(),
    };
    unpacker.unpack_all(quiet);

    let oid = {
        let input = unpacker.input.borrow();
        let mut ctx = input.ctx.clone();
        ctx.update(&input.buffer[..input.offset]);
        ctx.finish()
    };
    if strict {
        unpacker.write_rest(&mut fsck_options);
        if fsck_finish(&mut fsck_options) != 0 {
            die!("fsck error in pack objects");
        }
    }
    let mut input = unpacker.input.borrow_mut();
    if input.fill(algo.rawsz())[..algo.rawsz()] != *oid.raw() {
        die!("final sha1 did not match");
    }
    input.consume(algo.rawsz());

    // Write the last part of the buffer to stdout
    let _ = write_in_full(1, &input.buffer[input.offset..input.offset + input.len]);

    // All done
    i32::from(unpacker.has_errors)
}
