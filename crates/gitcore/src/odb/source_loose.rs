//! Loose objects, one file per object. Ported from odb/source-loose.c.

use super::source::{OdbSource, SourceBase};
use super::source_inmemory::extend_abbrev_len;
use super::streaming::{OdbStream, StreamReader};
use super::transaction::OdbTransaction;
use super::{
    ForEachObjectCb, ForEachObjectOptions, FsckOptions, OBJECT_INFO_QUICK, ODB_COUNT_OBJECTS_APPROXIMATE,
    ODB_FOR_EACH_OBJECT_PROMISOR_ONLY, ODB_FSCK_PROGRESS, ODB_FSCK_VERBOSE, ODB_PREPARE_FLUSH_CACHES,
    ODB_WRITE_OBJECT_SILENT, ObjectInfo, Odb, ReadError, SourceInfo, WANT_CONTENT, WANT_DELTA_BASE, WANT_DISK_SIZE,
    WANT_MTIME, WANT_SIZE, WANT_SOURCE, WANT_TYPE,
};
use crate::environment::{FSYNC_COMPONENT_LOOSE_OBJECT, FSYNC_OBJECT_FILES};
use crate::git_zlib::{GitZstream, Z_BUF_ERROR, Z_FINISH, Z_OK, Z_STREAM_END};
use crate::hash::{HashCtx, ObjectId};
use crate::loose::{LooseObjectMap, add_loose_object_map, loose_object_map_load};
use crate::mmap::Mmap;
use crate::object::ObjectType;
use crate::object_file::{
    FOF_SKIP_COLLISION_CHECK, LooseHeader, LooseHeaderError, MAX_HEADER_LEN, check_and_freshen_file,
    finalize_object_file, for_each_file_in_obj_subdir, for_each_loose_file_in_source, format_object_header, git_open,
    loose_path, read_loose_object, set_file_times, unpack_loose_header, unpack_loose_rest,
};
use crate::oidtree::{OidPrefix, OidTree};
use crate::path::{adjust_shared_perm, safe_create_dir_in_gitdir};
use crate::progress::start_progress;
use crate::repository::Repository;
use crate::usage::{b, errno};
use crate::wrapper::{close, fstat, git_mkstemps_mode, lstat, mkdir, unlink_or_warn, write_in_full};
use crate::write_or_die::{batch_fsync_enabled, fsync_component_or_die, fsync_or_die};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `struct odb_source_loose`
pub struct OdbSourceLoose {
    base: SourceBase,
    /// The names in the subdirectories that have been read. Inaccurate because of
    /// races, so only for `OBJECT_INFO_QUICK` and unique abbreviations.
    pub(crate) cache: RefCell<OidTree<()>>,
    subdir_seen: RefCell<[bool; 256]>,
    /// Map between object names for loose objects.
    pub map: RefCell<Option<LooseObjectMap>>,
    /// Whether this is a source that will never be committed to disk.
    pub will_destroy: Cell<bool>,
}

/// Size of directory component, including the ending '/'.
fn directory_size(filename: &[u8]) -> usize {
    filename.iter().rposition(|&c| c == b'/').map_or(0, |i| i + 1)
}

/// A loose object being written.
struct LooseWriter {
    fd: i32,
    tmp_file: Vec<u8>,
    stream: GitZstream,
    compressed: Vec<u8>,
    /// How much of `compressed` is filled.
    filled: usize,
    ctx: HashCtx,
    compat_ctx: Option<HashCtx>,
}

impl OdbSourceLoose {
    /// `odb_source_loose_new()`
    pub fn new(odb: &'static Odb, path: &[u8]) -> &'static OdbSourceLoose {
        let loose: &'static OdbSourceLoose = Box::leak(Box::new(OdbSourceLoose {
            base: SourceBase::new(odb, path),
            cache: RefCell::default(),
            subdir_seen: RefCell::new([false; 256]),
            map: RefCell::default(),
            will_destroy: Cell::new(false),
        }));
        loose.base.track_path();
        loose_object_map_load(loose);
        loose
    }

    pub fn repo(&self) -> &'static Repository {
        self.base.odb.repo
    }

    pub fn path(&self) -> &'static [u8] {
        self.base.path()
    }

    /// `odb_loose_path()`
    pub fn object_path(&self, oid: &ObjectId) -> Vec<u8> {
        loose_path(self.base.path(), oid)
    }

    /// `odb_source_loose_cache()`: reads the subdirectory of the names that start
    /// with the byte `subdir`.
    fn load_cache(&self, subdir: u8) {
        if self.subdir_seen.borrow()[usize::from(subdir)] {
            return;
        }
        let mut cache = self.cache.borrow_mut();
        for_each_file_in_obj_subdir(
            subdir,
            self.base.path(),
            self.base.odb.repo.hash_algo(),
            Some(&mut |oid, _| {
                cache.insert(*oid, ());
                0
            }),
            None,
            None,
        );
        self.subdir_seen.borrow_mut()[usize::from(subdir)] = true;
    }

    /// Mark an object as seen in the loose cache. Note that we only do this in
    /// case the particular subdirectory was scanned already. If it wasn't, then
    /// the next read would populate it anyway.
    fn cache_mark_seen(&self, oid: &ObjectId) {
        if self.subdir_seen.borrow()[usize::from(oid.raw()[0])] {
            self.cache.borrow_mut().insert(*oid, ());
        }
    }

    fn clear_cache(&self) {
        self.cache.borrow_mut().clear();
        self.subdir_seen.borrow_mut().fill(false);
    }

    fn read_object_info_from_path(
        &'static self,
        path: &[u8],
        oid: &ObjectId,
        mut oi: Option<&mut ObjectInfo>,
        flags: u32,
        errmsg: Option<&mut Vec<u8>>,
    ) -> Result<(), ReadError> {
        let ret = self.do_read_object_info(path, oid, oi.as_deref_mut(), flags);
        if ret == Err(ReadError::Error)
            && let Some(errmsg) = errmsg
        {
            addf!(*errmsg, _("loose object {} (stored in {}) is corrupt"), oid, b(path));
        }
        if let Some(oi) = oi {
            if oi.wants(WANT_DELTA_BASE) {
                oi.delta_base_oid = Some(self.base.odb.repo.hash_algo().null_oid());
            }
            if oi.wants(WANT_SOURCE) && ret.is_ok() {
                oi.source = Some(SourceInfo { source: self, packed: None });
            }
        }
        ret
    }

    fn do_read_object_info(
        &self,
        path: &[u8],
        oid: &ObjectId,
        oi: Option<&mut ObjectInfo>,
        flags: u32,
    ) -> Result<(), ReadError> {
        let failure = || if errno() == libc::ENOENT { ReadError::NotFound } else { ReadError::Error };
        // If we don't care about type or size, then we don't
        // need to look inside the object at all. Note that we
        // do not optimize out the stat call, even if the
        // caller doesn't care about the disk-size, since our
        // return value implicitly indicates whether the
        // object even exists.
        let oi = match oi {
            Some(oi) if oi.wants(WANT_TYPE | WANT_SIZE | WANT_CONTENT) => oi,
            oi => {
                if flags & OBJECT_INFO_QUICK != 0 && oi.as_ref().is_none_or(|oi| !oi.wants(WANT_DISK_SIZE | WANT_MTIME))
                {
                    self.load_cache(oid.raw()[0]);
                    return if self.cache.borrow().contains(oid) { Ok(()) } else { Err(ReadError::NotFound) };
                }
                let st = lstat(path).ok_or_else(failure)?;
                if let Some(oi) = oi {
                    oi.disk_size = st.st_size;
                    oi.mtime = st.st_mtime;
                }
                return Ok(());
            }
        };

        let fd = git_open(path);
        if fd < 0 {
            let err = failure();
            if err == ReadError::Error {
                error_errno!("unable to open loose object {}", oid);
            }
            return Err(err);
        }
        let Some(st) = fstat(fd) else {
            close(fd);
            return Err(ReadError::Error);
        };
        let mapsize = usize::try_from(st.st_size).unwrap_or(0);
        if mapsize == 0 {
            close(fd);
            error!("object file {} is empty", b(path));
            return Err(ReadError::Error);
        }
        let map = Mmap::map_or_die(fd, 0, mapsize);
        close(fd);

        oi.disk_size = st.st_size;
        oi.mtime = st.st_mtime;
        let mut header = match unpack_loose_header(&map) {
            Ok(header) => header,
            Err(LooseHeaderError::Bad) => {
                error!("unable to unpack {} header", oid);
                return Err(ReadError::Error);
            }
            Err(LooseHeaderError::TooLong) => {
                error!("header for {} too long, exceeds {} bytes", oid, MAX_HEADER_LEN);
                return Err(ReadError::Error);
            }
        };
        let Some((ty, size)) = header.parse() else {
            error!("unable to parse {} header", oid);
            return Err(ReadError::Error);
        };
        let Some(ty) = ty else { die!("invalid object type") };
        oi.type_ = ty;
        oi.size = size;
        if oi.wants(WANT_CONTENT) {
            oi.content = Some(unpack_loose_rest(&mut header, &map, size, oid).ok_or(ReadError::Error)?);
        }
        Ok(())
    }

    /// This creates a temporary file in the same directory as the final
    /// `filename`: we want to avoid cross-directory filename renames, because
    /// those can have problems on various filesystems (FAT, NFS, Coda).
    fn create_tmpfile(&self, filename: &[u8]) -> (i32, Vec<u8>) {
        let dirlen = directory_size(filename);
        let template = [&filename[..dirlen], b"tmp_obj_XXXXXX"].concat();
        let mut tmp = template.clone();
        let mut fd = git_mkstemps_mode(&mut tmp, 0, 0o444);
        if fd < 0 && dirlen > 0 && errno() == libc::ENOENT {
            // Make sure the directory exists.
            let dir = &filename[..dirlen - 1];
            if mkdir(dir, 0o777) != 0 && errno() != libc::EEXIST {
                return (-1, tmp);
            }
            if adjust_shared_perm(self.base.odb.repo, dir) != 0 {
                return (-1, tmp);
            }
            // Try again
            tmp = template;
            fd = git_mkstemps_mode(&mut tmp, 0, 0o444);
        }
        (fd, tmp)
    }

    /// `start_loose_object_common()`: creates the temporary file and feeds the
    /// header to the compression.
    fn start_writing(&self, filename: &[u8], flags: u32, compat: bool, hdr: &[u8]) -> Option<LooseWriter> {
        let repo = self.base.odb.repo;
        let (fd, tmp_file) = self.create_tmpfile(filename);
        if fd < 0 {
            if flags & ODB_WRITE_OBJECT_SILENT != 0 {
            } else if errno() == libc::EACCES {
                error!("insufficient permission for adding an object to repository database {}", b(self.base.path()));
            } else {
                error_errno!("unable to create temporary file");
            }
            return None;
        }
        let mut w = LooseWriter {
            fd,
            tmp_file,
            stream: GitZstream::deflate_init(repo.cfg().zlib_compression_level.get()),
            compressed: vec![0; 4096],
            filled: 0,
            ctx: HashCtx::new(repo.hash_algo()),
            compat_ctx: repo.compat_hash_algo().filter(|_| compat).map(HashCtx::new),
        };
        let mut rest = hdr;
        loop {
            let io = w.stream.deflate(rest, &mut w.compressed[w.filled..], 0);
            rest = &rest[io.consumed..];
            w.filled += io.produced;
            if io.status != Z_OK {
                break;
            }
        }
        w.hash(hdr);
        Some(w)
    }

    /// Finalize a file on disk, and close it.
    fn close_loose_object(&self, fd: i32, filename: &[u8]) {
        if self.will_destroy.get() {
        } else if batch_fsync_enabled(FSYNC_COMPONENT_LOOSE_OBJECT) {
            match self.base.odb.pending_transaction() {
                Some(transaction) => transaction.fsync_loose_object(fd, filename),
                None => fsync_or_die(fd, filename),
            }
        } else if FSYNC_OBJECT_FILES.get() > 0 {
            fsync_or_die(fd, filename);
        } else {
            fsync_component_or_die(FSYNC_COMPONENT_LOOSE_OBJECT, fd, filename);
        }
        if close(fd) != 0 {
            die_errno!("error when closing loose object file");
        }
    }

    fn write_loose_object(&self, oid: &ObjectId, hdr: &[u8], buf: &[u8], mtime: Option<i64>, flags: u32) -> i32 {
        let filename = self.object_path(oid);
        let Some(mut w) = self.start_writing(&filename, flags, false, hdr) else { return -1 };

        // Then the data itself..
        let mut rest = buf;
        let status = loop {
            let status = w.write(&mut rest, true);
            if status != Z_OK {
                break status;
            }
        };
        if status != Z_STREAM_END {
            die!("unable to deflate new object {} ({})", oid, status);
        }
        let (fd, tmp_file) = (w.fd, std::mem::take(&mut w.tmp_file));
        let ret = publish_loose(
            || match w.end() {
                Err(status) => die!("deflateEnd on object {} failed ({})", oid, status),
                Ok((parano_oid, _)) if parano_oid != *oid => {
                    die!("confused by unstable object source data for {}", oid)
                }
                Ok(_) => {}
            },
            || self.close_loose_object(fd, &tmp_file),
            || {
                if let Some(mtime) = mtime
                    && !set_file_times(&tmp_file, Some(mtime))
                    && flags & ODB_WRITE_OBJECT_SILENT == 0
                {
                    warning_errno!("failed utime() on {}", b(&tmp_file));
                }
            },
            |()| finalize_object_file(self.base.odb.repo, &tmp_file, &filename, FOF_SKIP_COLLISION_CHECK),
        );
        if ret < 0 {
            return ret;
        }
        self.cache_mark_seen(oid);
        0
    }
}

fn publish_loose<T, R>(
    end: impl FnOnce() -> T,
    sync_close: impl FnOnce(),
    touch: impl FnOnce(),
    publish: impl FnOnce(T) -> R,
) -> R {
    let completed = end();
    sync_close();
    touch();
    publish(completed)
}

#[cfg(kani)]
#[kani::proof]
fn s13_loose() {
    let trace = std::cell::Cell::new(0);
    let result: i32 = kani::any();
    let token: u32 = kani::any();
    let ret = publish_loose(
        || {
            trace.set(1);
            token
        },
        || {
            assert!(trace.get() == 1, "complete before sync");
            trace.set(2);
        },
        || {
            assert!(trace.get() == 2, "closed before touch");
            trace.set(3);
        },
        |completed| {
            assert!(trace.get() == 3 && completed == token, "closed before publication");
            trace.set(4);
            result
        },
    );
    assert!(trace.get() == 4 && ret == result);
    kani::cover!(true, "the end is reached");
}

impl LooseWriter {
    fn hash(&mut self, data: &[u8]) {
        self.ctx.update(data);
        if let Some(c) = &mut self.compat_ctx {
            c.update(data);
        }
    }

    /// `write_loose_object_common()`: one step of the compression, which advances
    /// `input`; returns the zlib status.
    fn write(&mut self, input: &mut &[u8], flush: bool) -> i32 {
        let io = self.stream.deflate(input, &mut self.compressed[self.filled..], if flush { Z_FINISH } else { 0 });
        let (done, rest) = input.split_at(io.consumed);
        self.hash(done);
        *input = rest;
        if !write_in_full(self.fd, &self.compressed[..self.filled + io.produced]) {
            die_errno!("unable to write loose object file");
        }
        self.filled = 0;
        io.status
    }

    /// `end_loose_object_common()`: the names of the object.
    fn end(mut self) -> Result<(ObjectId, Option<ObjectId>), i32> {
        let status = self.stream.deflate_end_gently();
        if status != Z_OK {
            return Err(status);
        }
        Ok((self.ctx.finish(), self.compat_ctx.map(HashCtx::finish)))
    }
}

/// `struct odb_loose_read_stream`
struct LooseReader {
    map: Mmap,
    header: LooseHeader,
    state: ReaderState,
}

#[derive(PartialEq)]
enum ReaderState {
    InUse,
    Done,
    Error,
}

impl StreamReader for LooseReader {
    fn read(&mut self, buf: &mut [u8]) -> isize {
        match self.state {
            ReaderState::Done => return 0,
            ReaderState::Error => return -1,
            ReaderState::InUse => {}
        }
        let mut total_read = self.header.take_body(buf);
        while total_read < buf.len() {
            let input = &self.map[self.header.consumed..];
            let io = self.header.stream.inflate(input, &mut buf[total_read..], Z_FINISH);
            self.header.consumed += io.consumed;
            total_read += io.produced;
            if io.status == Z_STREAM_END {
                self.state = ReaderState::Done;
                break;
            }
            if io.status != Z_OK && (io.status != Z_BUF_ERROR || total_read < buf.len()) {
                self.state = ReaderState::Error;
                return -1;
            }
        }
        total_read as isize
    }
}

impl OdbSource for OdbSourceLoose {
    fn base(&self) -> &SourceBase {
        &self.base
    }

    fn type_name(&self) -> &'static str {
        "loose"
    }

    fn as_loose(&'static self) -> Option<&'static OdbSourceLoose> {
        Some(self)
    }

    fn close(&'static self) {}

    fn prepare(&'static self, flags: u32) {
        if flags & ODB_PREPARE_FLUSH_CACHES != 0 {
            self.clear_cache();
        }
    }

    fn read_object_info(
        &'static self,
        oid: &ObjectId,
        oi: Option<&mut ObjectInfo>,
        flags: u32,
        errmsg: Option<&mut Vec<u8>>,
    ) -> Result<(), ReadError> {
        self.read_object_info_from_path(&self.object_path(oid), oid, oi, flags, errmsg)
    }

    fn read_object_stream(&'static self, oid: &ObjectId) -> Option<OdbStream> {
        let path = self.object_path(oid);
        let fd = git_open(&path);
        if fd < 0 {
            return None;
        }
        let map = match fstat(fd) {
            None => None,
            Some(st) if st.st_size == 0 => {
                // mmap() is forbidden on empty files
                error!("object file {} is empty", b(&path));
                None
            }
            Some(st) => Some(Mmap::map_or_die(fd, 0, st.st_size as usize)),
        };
        close(fd);
        let map = map?;
        let header = unpack_loose_header(&map).ok()?;
        let (ty, size) = header.parse()?;
        Some(OdbStream::new(ty?, size, Box::new(LooseReader { map, header, state: ReaderState::InUse })))
    }

    fn for_each_object(
        &'static self,
        request: Option<&ObjectInfo>,
        cb: &mut ForEachObjectCb<'_>,
        opts: &ForEachObjectOptions<'_>,
    ) -> i32 {
        // There are no loose promisor objects, so we can return immediately.
        if opts.flags & ODB_FOR_EACH_OBJECT_PROMISOR_ONLY != 0 {
            return 0;
        }
        let mut visit = |oid: &ObjectId, path: Option<&[u8]>| {
            let Some(request) = request else { return cb(oid, None) };
            let mut oi = request.fresh();
            let ret = match path {
                Some(path) => self.read_object_info_from_path(path, oid, Some(&mut oi), 0, None),
                None => self.read_object_info(oid, Some(&mut oi), 0, None),
            };
            if ret.is_err() { -1 } else { cb(oid, Some(&mut oi)) }
        };
        if let Some(prefix) = opts.prefix {
            self.load_cache(prefix.hash[0]);
            let found: Vec<_> = self.cache.borrow().each(prefix).map(|(oid, _)| *oid).collect();
            return found.iter().map(|oid| visit(oid, None)).find(|&r| r != 0).unwrap_or(0);
        }
        for_each_loose_file_in_source(self, Some(&mut |oid, path| visit(oid, Some(path))), None, None)
    }

    fn count_objects(&'static self, flags: u32) -> Option<u64> {
        if flags & ODB_COUNT_OBJECTS_APPROXIMATE == 0 {
            let mut count = 0;
            let ret = self.for_each_object(
                None,
                &mut |_, _| {
                    count += 1;
                    0
                },
                &ForEachObjectOptions::default(),
            );
            return (ret >= 0).then_some(count);
        }
        let hexsz = self.base.odb.repo.hash_algo().hexsz() - 2;
        let path = xstrfmt!("{}/17", b(self.base.path()));
        let Some(dir) = crate::dir::read_dir(&path) else {
            if errno() == libc::ENOENT {
                return Some(0);
            }
            error_errno!("cannot open object shard '{}'", b(&path));
            return None;
        };
        let is_object =
            |name: &[u8]| name.len() == hexsz && name.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));
        Some(dir.filter(|e| is_object(&e.name)).count() as u64 * 256)
    }

    fn find_abbrev_len(&'static self, oid: &ObjectId, min_len: u32) -> Option<u32> {
        self.load_cache(oid.raw()[0]);
        let cache = self.cache.borrow();
        Some(
            cache
                .each(OidPrefix::new(oid, min_len as usize))
                .fold(min_len, |len, (o, _)| extend_abbrev_len(oid, o, len)),
        )
    }

    fn freshen_object(&'static self, oid: &ObjectId, mtime: Option<i64>) -> bool {
        check_and_freshen_file(&self.object_path(oid), true, mtime)
    }

    fn write_object(
        &'static self,
        buf: &[u8],
        ty: ObjectType,
        oid: &ObjectId,
        compat_oid: Option<&ObjectId>,
        mtime: Option<i64>,
        flags: u32,
    ) -> i32 {
        let hdr = format_object_header(ty, buf.len());
        if self.write_loose_object(oid, &hdr, buf, mtime, flags) != 0 {
            return -1;
        }
        compat_oid.map_or(0, |compat_oid| add_loose_object_map(self, oid, compat_oid))
    }

    fn write_object_stream(&'static self, in_stream: &mut OdbStream) -> Option<ObjectId> {
        let repo = self.base.odb.repo;
        // Since oid is not determined, save tmp file to odb path.
        let hdr = format_object_header(in_stream.type_, in_stream.size);
        let mut w = self.start_writing(&xstrfmt!("{}/", b(self.base.path())), 0, true, &hdr)?;

        // Then the data itself..
        let mut buf = [0; 8192];
        let mut range = 0..0;
        let mut flush = false;
        let status = loop {
            if range.is_empty() && !flush {
                let Ok(n) = usize::try_from(in_stream.read(&mut buf)) else {
                    close(w.fd);
                    return None;
                };
                // All data has been read.
                flush = n == 0;
                range = 0..n;
            }
            let mut input = &buf[range.clone()];
            let status = w.write(&mut input, flush);
            range.start = range.end - input.len();
            // Unlike write_loose_object(), we do not have the entire
            // buffer. If we get Z_BUF_ERROR due to too few input bytes,
            // then we'll replenish them in the next read() call when we loop.
            if status != Z_OK && status != Z_BUF_ERROR {
                break status;
            }
        };

        let expected = in_stream.size + hdr.len();
        if w.stream.total_in() != expected {
            die!("write stream object {} != {}", w.stream.total_in(), expected);
        }
        if status != Z_STREAM_END {
            die!("unable to stream deflate new object ({})", status);
        }
        let (fd, tmp_file) = (w.fd, std::mem::take(&mut w.tmp_file));
        publish_loose(
            || w.end().unwrap_or_else(|s| die!("deflateEnd on stream object failed ({})", s)),
            || self.close_loose_object(fd, &tmp_file),
            || {},
            |(oid, compat_oid)| {
                if self.base.odb.freshen_object(&oid) {
                    unlink_or_warn(&tmp_file);
                    return Some(oid);
                }
                let filename = self.object_path(&oid);

                // We finally know the object path, and create the missing dir.
                let dir = &filename[..directory_size(&filename)];
                if !dir.is_empty() && safe_create_dir_in_gitdir(repo, dir) != 0 && errno() != libc::EEXIST {
                    error_errno!("unable to create directory {}", b(dir));
                    return None;
                }
                if finalize_object_file(repo, &tmp_file, &filename, FOF_SKIP_COLLISION_CHECK) < 0 {
                    return None;
                }
                self.cache_mark_seen(&oid);
                if let Some(compat_oid) = compat_oid
                    && add_loose_object_map(self, &oid, &compat_oid) != 0
                {
                    return None;
                }
                Some(oid)
            },
        )
    }

    fn begin_transaction(&'static self, _flags: u32) -> Option<Rc<dyn OdbTransaction>> {
        error!("loose source does not support transactions");
        None
    }

    fn fsck(&'static self, opts: &mut FsckOptions<'_>) -> i32 {
        let repo = self.base.odb.repo;
        if opts.flags & ODB_FSCK_VERBOSE != 0 {
            eprintf!("{}\n", tr!("Checking object directory"));
        }
        let mut progress = (opts.flags & ODB_FSCK_PROGRESS != 0)
            .then(|| start_progress(repo, tr!("Checking object directories"), 256));
        let mut error_found = false;
        for_each_loose_file_in_source(
            self,
            Some(&mut |oid, path| {
                match read_loose_object(repo, path, oid) {
                    Err(Some(real_oid)) => {
                        error!("{}: hash-path mismatch, found at: {}", real_oid, b(path));
                        error_found = true;
                    }
                    Err(None) => {
                        error!("{}: object corrupt or missing: {}", oid, b(path));
                        error_found = true;
                    }
                    Ok(o) => {
                        if o.content.is_none() && o.type_ != ObjectType::Blob {
                            BUG!("read_loose_object streamed a non-blob");
                        }
                        error_found |= (opts.object_cb)(oid, o.type_, o.size, o.content) != 0;
                    }
                }
                0 // keep checking other objects, even if we saw an error
            }),
            Some(&mut |basename, path| {
                if !basename.starts_with(b"tmp_obj_") {
                    eprintf!("{}\n", tr!("bad sha1 file: {}", b(path)));
                }
                0
            }),
            Some(&mut |nr, _| {
                if let Some(p) = &mut progress {
                    p.display(u64::from(nr) + 1);
                }
                0
            }),
        );
        if let Some(mut p) = progress {
            p.display(256);
            p.stop();
        }
        if error_found { -1 } else { 0 }
    }
}
