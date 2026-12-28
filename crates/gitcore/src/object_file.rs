//! Loose object files, adding work tree files and object transactions. Ported
//! from object-file.c; reading and writing of single loose objects is in
//! [`crate::odb::source_loose`].
//!
//! Copyright (C) Linus Torvalds, 2005

use crate::bswap::get_be32;
use crate::convert::{
    CONV_EOL_RENORMALIZE, CONV_WRITE_OBJECT, convert_to_git, convert_to_git_filter_fd, would_convert_to_git,
    would_convert_to_git_filter_fd,
};
use crate::csum_file::{CSUM_CLOSE, CSUM_FSYNC, CSUM_HASH_IN_STREAM, Hashfile};
use crate::environment::{FSYNC_COMPONENT_LOOSE_OBJECT, FSYNC_COMPONENT_PACK, PACK_SIZE_LIMIT_CFG};
use crate::fsck::{FsckMsgId, FsckMsgType, FsckOptions, FsckOptionsType, FsckReport, fsck_buffer, fsck_finish};
use crate::git_zlib::{GitZstream, Z_BUF_ERROR, Z_FINISH, Z_OK, Z_STREAM_END};
use crate::hash::{HashAlgo, HashCtx, MAX_RAWSZ, ObjectId};
use crate::hex::hex_to_bytes;
use crate::mmap::Mmap;
use crate::object::{ObjectType, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};
use crate::odb::source::OdbSource;
use crate::odb::streaming::OdbStream;
use crate::odb::transaction::{
    ODB_TRANSACTION_RECEIVE, OdbTransaction, WritePackOpts, odb_transaction_commit_and_finalize_or_die,
};
use crate::odb::{
    ODB_HAS_OBJECT_FETCH_PROMISOR, ODB_HAS_OBJECT_RECHECK_PACKED, ODB_PREPARE_FLUSH_CACHES, obj_read_lock,
    obj_read_unlock,
};
use crate::pack_write::{
    PackIdxEntry, PackIdxOption, create_tmp_packfile, encode_in_pack_object_header, fixup_pack_header_footer,
    read_index_pack_report, rename_tmp_packfile_idx, stage_tmp_packfiles, write_pack_header,
};
use crate::packfile::pack_version_ok;
use crate::path::{adjust_shared_perm, safe_create_file_with_leading_directories};
use crate::read_cache::IndexState;
use crate::refs::repo_resolve_gitlink_ref;
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, finish_command, run_command, start_command};
use crate::strbuf;
use crate::tempfile::{Tempfile, register_tempfile, xmks_tempfile};
use crate::tmp_objdir::{self, TmpObjdir};
use crate::usage::{b, errno, set_errno};
use crate::wrapper::{
    Fd, FsyncAction, Stat, access, close, cstr, fstat, gethostname, git_fsync, link, open, read_in_full, rename, stat,
    unlink_or_warn, write_in_full, xmallocz,
};
use crate::write_or_die::{batch_fsync_enabled, fsync_or_die};
use std::cell::RefCell;
use std::rc::Rc;

mod decimal;
use decimal::{Overflow, append_decimal, parse_decimal};

/// The maximum size for an object header.
pub const MAX_HEADER_LEN: usize = 32;

/// `git_open()`: opens an object for reading.
pub fn git_open(path: &[u8]) -> i32 {
    open(path, libc::O_RDONLY | libc::O_CLOEXEC, 0)
}

/// The path of a loose object below the object directory.
pub fn loose_path(object_dir: &[u8], oid: &ObjectId) -> Vec<u8> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let raw = oid.raw();
    let mut buf = Vec::with_capacity(object_dir.len() + 2 + 2 * raw.len());
    buf.extend_from_slice(object_dir);
    buf.push(b'/');
    for (i, &val) in raw.iter().enumerate() {
        buf.push(HEX[usize::from(val >> 4)]);
        buf.push(HEX[usize::from(val & 15)]);
        if i == 0 {
            buf.push(b'/');
        }
    }
    buf
}

/// `utime()`: sets both times, to the current time if `None`.
pub fn set_file_times(path: &[u8], mtime: Option<i64>) -> bool {
    let times = mtime.map(|t| libc::utimbuf { actime: t, modtime: t });
    let times = times.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
    // SAFETY: the path is NUL-terminated and `times` is NULL or valid.
    unsafe { libc::utime(cstr(path).as_ptr(), times) == 0 }
}

/// Whether the file exists and was freshened (if freshening was requested). If
/// not, you should not assume that it is safe to skip a write of the object (it
/// either does not exist on disk, or has a stale mtime and may be subject to
/// pruning).
pub fn check_and_freshen_file(path: &[u8], freshen: bool, mtime: Option<i64>) -> bool {
    access(path, libc::F_OK) == 0 && (!freshen || set_file_times(path, mtime))
}

/// `format_object_header()`, including the final NUL.
pub fn format_object_header(ty: ObjectType, size: usize) -> Vec<u8> {
    let mut header = Vec::with_capacity(32);
    header.extend_from_slice(ty.name().as_bytes());
    header.push(b' ');
    append_decimal(&mut header, size as u64);
    header.push(0);
    header
}

/// `hash_object_file()`: the name of an object.
pub fn hash_object_file(algo: HashAlgo, buf: &[u8], ty: ObjectType) -> ObjectId {
    let mut c = HashCtx::new(algo);
    c.update(format_object_header(ty, buf.len()));
    c.update(buf);
    c.finish()
}

/// `check_object_signature()`: whether the object really has this name.
pub fn check_object_signature(_r: &'static Repository, oid: &ObjectId, buf: &[u8], ty: ObjectType) -> bool {
    hash_object_file(oid.algo(), buf, ty) == *oid
}

/// `stream_object_signature()`: a streaming version of the above.
pub fn stream_object_signature(r: &'static Repository, st: &mut OdbStream, oid: &ObjectId) -> bool {
    let mut c = HashCtx::new(r.hash_algo());
    c.update(format_object_header(st.type_, st.size));
    let mut buf = [0; 1024 * 16];
    loop {
        match usize::try_from(st.read(&mut buf)) {
            Err(_) => return false,
            Ok(0) => return c.finish() == *oid,
            Ok(n) => c.update(&buf[..n]),
        }
    }
}

/// The inflated start of a loose object: `git_zstream` and `hdr` of upstream.
pub struct LooseHeader {
    pub stream: GitZstream,
    /// How much of the file has been inflated.
    pub consumed: usize,
    hdr: [u8; MAX_HEADER_LEN],
    /// The unread part of `hdr`, which follows the header.
    body: std::ops::Range<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LooseHeaderError {
    Bad,
    TooLong,
}

/// `unpack_loose_header()`: starts to inflate a loose object.
pub fn unpack_loose_header(map: &[u8]) -> Result<LooseHeader, LooseHeaderError> {
    let mut stream = GitZstream::inflate_init();
    let mut hdr = [0; MAX_HEADER_LEN];
    obj_read_unlock();
    let io = stream.inflate(map, &mut hdr, 0);
    obj_read_lock();
    if io.status != Z_OK && io.status != Z_STREAM_END {
        return Err(LooseHeaderError::Bad);
    }
    // Check if entire header is unpacked in the first iteration.
    let nul = hdr[..io.produced].iter().position(|&c| c == 0).ok_or(LooseHeaderError::TooLong)?;
    Ok(LooseHeader { stream, consumed: io.consumed, hdr, body: nul + 1..io.produced })
}

impl LooseHeader {
    /// Moves as much as possible of the already inflated contents to `buf`.
    pub fn take_body(&mut self, buf: &mut [u8]) -> usize {
        let n = self.body.len().min(buf.len());
        buf[..n].copy_from_slice(&self.hdr[self.body.start..self.body.start + n]);
        self.body.start += n;
        n
    }

    /// `parse_loose_header()`: the type, unless it is unknown, and the size.
    pub fn parse(&self) -> Option<(Option<ObjectType>, usize)> {
        let nul = self.hdr.iter().position(|&c| c == 0)?;
        parse_loose_header(&self.hdr[..nul])
    }

    fn text(&self) -> &[u8] {
        self.hdr.split(|&c| c == 0).next().unwrap_or_default()
    }
}

/// Parses `<type> <size>`. We used to just use "sscanf()", but that's actually
/// way too permissive for what we want to check.
pub fn parse_loose_header(hdr: &[u8]) -> Option<(Option<ObjectType>, usize)> {
    // The type can be of any size but is followed by a space.
    let space = hdr.iter().position(|&c| c == b' ')?;
    let ty = ObjectType::from_name(&hdr[..space]);

    // The length must follow immediately, and be in canonical
    // decimal format (ie "010" is not valid).
    let digits = &hdr[space + 1..];
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) || (digits[0] == b'0' && digits.len() > 1) {
        return None;
    }
    let size = match parse_decimal(digits) {
        Ok(size) => size,
        Err(Overflow::Mul(size)) => die!(raw "size_t overflow: {} * {}", size, 10),
        Err(Overflow::Add(size, digit)) => die!(raw "size_t overflow: {} + {}", size, digit),
    };

    // The format is valid, but the type may still be bogus.
    Some((ty, size))
}

/// `unpack_loose_rest()`: the contents of a loose object of the given size.
pub fn unpack_loose_rest(header: &mut LooseHeader, map: &[u8], size: usize, oid: &ObjectId) -> Option<Vec<u8>> {
    let mut buf = xmallocz(size);
    buf.resize(size, 0);
    let mut filled = header.take_body(&mut buf);
    // Even though we expect no more output once `buf` is full, the input zlib
    // stream may have bytes that express "this concludes the stream", and we
    // *do* want to eat that input. Otherwise we would not be able to test that
    // we consumed all the input to reach the expected size; we also want to
    // check that zlib tells us that all went well at the end.
    let mut status = Z_OK;
    while status == Z_OK {
        obj_read_unlock();
        let io = header.stream.inflate(&map[header.consumed..], &mut buf[filled..], Z_FINISH);
        obj_read_lock();
        header.consumed += io.consumed;
        filled += io.produced;
        status = io.status;
    }
    if status != Z_STREAM_END {
        error!("corrupt loose object '{}'", oid);
        return None;
    }
    if header.consumed != map.len() {
        error!("garbage at end of loose object '{}'", oid);
        return None;
    }
    Some(buf)
}

/// `check_stream_oid()`: checks a large object without keeping its contents.
fn check_stream_oid(
    header: &mut LooseHeader,
    map: &[u8],
    size: usize,
    path: &[u8],
    expected_oid: &ObjectId,
    algo: HashAlgo,
) -> bool {
    let mut c = HashCtx::new(algo);
    // We already read some bytes into hdr, but the ones up to the NUL
    // do not count against the object's content size.
    c.update(&header.hdr[..header.body.end]);
    let mut total_read = header.body.len();
    let mut buf = [0; 4096];
    let mut status = Z_OK;
    let mut out_full = false;
    // This size comparison must be "<=" to read the final zlib packets;
    // see the comment in unpack_loose_rest for details.
    while total_read <= size && (status == Z_OK || (status == Z_BUF_ERROR && out_full)) {
        let room = buf.len().min(size - total_read);
        let io = header.stream.inflate(&map[header.consumed..], &mut buf[..room], Z_FINISH);
        header.consumed += io.consumed;
        c.update(&buf[..io.produced]);
        total_read += io.produced;
        out_full = io.produced == room;
        status = io.status;
    }
    if status != Z_STREAM_END {
        error!("corrupt loose object '{}'", expected_oid);
        return false;
    }
    if header.consumed != map.len() {
        error!("garbage at end of loose object '{}'", expected_oid);
        return false;
    }
    if c.finish() != *expected_oid {
        error!("hash mismatch for {} (expected {})", b(path), expected_oid);
        return false;
    }
    true
}

/// The result of [`read_loose_object`].
pub struct LooseObject {
    pub type_: ObjectType,
    pub size: usize,
    /// `None` for a large blob.
    pub content: Option<Vec<u8>>,
}

/// `read_loose_object()`: opens the loose object at `path` and checks its hash.
/// If only the name is wrong, the error carries the right one.
pub fn read_loose_object(
    repo: &'static Repository,
    path: &[u8],
    expected_oid: &ObjectId,
) -> Result<LooseObject, Option<ObjectId>> {
    let fd = git_open(path);
    let map = if fd >= 0 { map_fd(fd, path) } else { None };
    let Some(map) = map else {
        error_errno!("unable to mmap {}", b(path));
        return Err(None);
    };
    let Ok(mut header) = unpack_loose_header(&map) else {
        error!("unable to unpack header of {}", b(path));
        return Err(None);
    };
    let Some((ty, size)) = header.parse() else {
        error!("unable to parse header of {}", b(path));
        return Err(None);
    };
    let Some(ty) = ty else {
        error!("unable to parse type from header '{}' of {}", b(header.text()), b(path));
        return Err(None);
    };
    if ty == ObjectType::Blob && size as u64 > repo.big_file_threshold() {
        if !check_stream_oid(&mut header, &map, size, path, expected_oid, repo.hash_algo()) {
            return Err(None);
        }
        return Ok(LooseObject { type_: ty, size, content: None });
    }
    let Some(content) = unpack_loose_rest(&mut header, &map, size, expected_oid) else {
        error!("unable to unpack contents of {}", b(path));
        return Err(None);
    };
    let real_oid = hash_object_file(repo.hash_algo(), &content, ty);
    if real_oid != *expected_oid {
        return Err(Some(real_oid));
    }
    Ok(LooseObject { type_: ty, size, content: Some(content) })
}

/// `map_fd()`: maps and closes the file.
fn map_fd(fd: i32, path: &[u8]) -> Option<Mmap> {
    let map = match fstat(fd) {
        None => None,
        Some(st) if st.st_size == 0 => {
            // mmap() is forbidden on empty files
            error!("object file {} is empty", b(path));
            None
        }
        Some(st) => Some(Mmap::map_or_die(fd, 0, st.st_size as usize)),
    };
    close(fd);
    map
}

enum Collision {
    Same,
    DestVanished,
    Error,
}

fn check_collision(source: &[u8], dest: &[u8]) -> Collision {
    let fd_source = Fd(open(source, libc::O_RDONLY, 0));
    if fd_source.0 < 0 {
        error_errno!("unable to open {}", b(source));
        return Collision::Error;
    }
    let fd_dest = Fd(open(dest, libc::O_RDONLY, 0));
    if fd_dest.0 < 0 {
        if errno() == libc::ENOENT {
            return Collision::DestVanished;
        }
        error_errno!("unable to open {}", b(dest));
        return Collision::Error;
    }
    let (mut buf_source, mut buf_dest) = ([0; 4096], [0; 4096]);
    loop {
        let Ok(a) = usize::try_from(read_in_full(fd_source.0, &mut buf_source)) else {
            error_errno!("unable to read {}", b(source));
            return Collision::Error;
        };
        let Ok(z) = usize::try_from(read_in_full(fd_dest.0, &mut buf_dest)) else {
            error_errno!("unable to read {}", b(dest));
            return Collision::Error;
        };
        if buf_source[..a] != buf_dest[..z] {
            error!("files '{}' and '{}' differ in contents", b(source), b(dest));
            return Collision::Error;
        }
        if a < buf_source.len() {
            return Collision::Same;
        }
    }
}

pub const FOF_SKIP_COLLISION_CHECK: u32 = 1;

/// `finalize_object_file_flags()`: moves the just written object into its final
/// resting place.
pub fn finalize_object_file(repo: &'static Repository, tmpfile: &[u8], filename: &[u8], flags: u32) -> i32 {
    place_object(
        tmpfile,
        filename,
        flags,
        || repo.cfg().object_creation_uses_renames.get(),
        |name| adjust_shared_perm(repo, name),
    )
}

fn place_object(
    tmpfile: &[u8],
    filename: &[u8],
    flags: u32,
    uses_renames: impl Fn() -> bool,
    chmod: impl FnOnce(&[u8]) -> i32,
) -> i32 {
    let mut retries = 0;
    loop {
        let mut ret = 0;
        let use_rename = uses_renames();
        if !use_rename {
            if link(tmpfile, filename) != 0 {
                ret = errno();
            } else {
                unlink_or_warn(tmpfile);
            }
        }

        // Coda hack - coda doesn't like cross-directory links,
        // so we fall back to a rename, which will mean that it
        // won't be able to check collisions, but that's not a
        // big deal.
        //
        // The same holds for FAT formatted media.
        //
        // When this succeeds, we just return.  We have nothing
        // left to unlink.
        if use_rename || (ret != 0 && ret != libc::EEXIST) {
            if stat(filename).is_some() {
                ret = libc::EEXIST;
            } else if rename(tmpfile, filename) == 0 {
                break;
            } else {
                ret = errno();
            }
        }
        if ret != 0 {
            if ret != libc::EEXIST {
                let saved_errno = errno();
                unlink_or_warn(tmpfile);
                set_errno(saved_errno);
                return error_errno!("unable to write file {}", b(filename));
            }
            if flags & FOF_SKIP_COLLISION_CHECK == 0 {
                match check_collision(tmpfile, filename) {
                    Collision::Same => {}
                    Collision::DestVanished => {
                        if retries > 5 {
                            return error!("unable to write repeatedly vanishing file {}", b(filename));
                        }
                        retries += 1;
                        continue;
                    }
                    Collision::Error => return -1,
                }
            }
            unlink_or_warn(tmpfile);
        }
        break;
    }
    if chmod(filename) != 0 {
        return error!("unable to set permission to '{}'", b(filename));
    }
    0
}

#[cfg(kani)]
mod proofs;

/// Called with the name and path of a loose object.
pub type LooseObjectCb<'a> = &'a mut dyn FnMut(&ObjectId, &[u8]) -> i32;
/// Called with the base name and path of a file that is not a loose object.
pub type LooseCruftCb<'a> = &'a mut dyn FnMut(&[u8], &[u8]) -> i32;
/// Called with the number and path of a subdirectory after its files.
pub type LooseSubdirCb<'a> = &'a mut dyn FnMut(u8, &[u8]) -> i32;

/// `for_each_file_in_obj_subdir()`
pub fn for_each_file_in_obj_subdir(
    subdir_nr: u8,
    object_dir: &[u8],
    algo: HashAlgo,
    mut obj_cb: Option<LooseObjectCb<'_>>,
    mut cruft_cb: Option<LooseCruftCb<'_>>,
    subdir_cb: Option<LooseSubdirCb<'_>>,
) -> i32 {
    let mut path = object_dir.to_vec();
    crate::strbuf::complete(&mut path, b'/');
    addf!(path, "{:02x}", subdir_nr);
    let Some(dir) = crate::dir::read_dir(&path) else {
        if errno() != libc::ENOENT {
            return error_errno!("unable to open {}", b(&path));
        }
        return 0;
    };
    path.push(b'/');
    let baselen = path.len();
    let mut raw = [0; MAX_RAWSZ];
    raw[0] = subdir_nr;
    let mut r = 0;
    for de in dir {
        path.truncate(baselen);
        path.extend_from_slice(&de.name);
        if de.name.len() == algo.hexsz() - 2 && hex_to_bytes(&mut raw[1..algo.rawsz()], &de.name) {
            if let Some(cb) = &mut obj_cb {
                r = cb(&ObjectId::from_raw(&raw, algo), &path);
            }
        } else if let Some(cb) = &mut cruft_cb {
            r = cb(&de.name, &path);
        }
        if r != 0 {
            break;
        }
    }
    path.truncate(baselen - 1);
    if r == 0
        && let Some(cb) = subdir_cb
    {
        r = cb(subdir_nr, &path);
    }
    r
}

/// `for_each_loose_file_in_source()`: visits the files in the subdirectories
/// `[0-9a-f]{2}/`. A nonzero result of a callback ends the iteration.
pub fn for_each_loose_file_in_source(
    source: &dyn OdbSource,
    mut obj_cb: Option<LooseObjectCb<'_>>,
    mut cruft_cb: Option<LooseCruftCb<'_>>,
    mut subdir_cb: Option<LooseSubdirCb<'_>>,
) -> i32 {
    let algo = source.base().odb.repo.hash_algo();
    let path = source.base().path().to_vec();
    for i in 0..=255 {
        let r = for_each_file_in_obj_subdir(
            i,
            &path,
            algo,
            // Reborrow, as each callback is used many times.
            obj_cb.as_mut().map(|cb| &mut **cb as LooseObjectCb<'_>),
            cruft_cb.as_mut().map(|cb| &mut **cb as LooseCruftCb<'_>),
            subdir_cb.as_mut().map(|cb| &mut **cb as LooseSubdirCb<'_>),
        );
        if r != 0 {
            return r;
        }
    }
    0
}

pub const INDEX_WRITE_OBJECT: u32 = 1 << 0;
pub const INDEX_FORMAT_CHECK: u32 = 1 << 1;
pub const INDEX_RENORMALIZE: u32 = 1 << 2;

fn get_conv_flags(flags: u32) -> u32 {
    if flags & INDEX_RENORMALIZE != 0 {
        CONV_EOL_RENORMALIZE
    } else if flags & INDEX_WRITE_OBJECT != 0 {
        crate::environment::GLOBAL_CONV_FLAGS_EOL.get() | CONV_WRITE_OBJECT
    } else {
        0
    }
}

fn write_or_hash(istate: &IndexState, buf: &[u8], type_: ObjectType, flags: u32) -> Option<ObjectId> {
    if flags & INDEX_WRITE_OBJECT != 0 {
        istate.repo.objects().write_object(buf, type_)
    } else {
        Some(hash_object_file(istate.repo.hash_algo(), buf, type_))
    }
}

/// We can't use the normal `fsck_objects_error_function()` for [`index_mem`],
/// because we don't yet have a valid oid for it to report. Instead,
/// report the minimal fsck error here, and rely on the caller to
/// give more context.
fn hash_format_check_report(
    _opts: &FsckOptions,
    _report: &FsckReport<'_>,
    _type: FsckMsgType,
    _id: FsckMsgId,
    message: &[u8],
) -> i32 {
    error!("object fails fsck: {}", b(message));
    1
}

fn index_mem(istate: &IndexState, buf: &[u8], type_: ObjectType, path: Option<&[u8]>, flags: u32) -> Option<ObjectId> {
    // Convert blobs to git internal format
    let converted = path.filter(|_| type_ == ObjectType::Blob);
    let converted = converted.and_then(|path| convert_to_git(Some(istate), path, buf, get_conv_flags(flags)));
    let buf = converted.as_deref().unwrap_or(buf);
    if flags & INDEX_FORMAT_CHECK != 0 {
        let mut opts = FsckOptions::new(the_repository(), FsckOptionsType::Default);
        opts.strict = true;
        opts.error_func = hash_format_check_report;
        if fsck_buffer(&istate.repo.hash_algo().null_oid(), type_, Some(buf), &mut opts) != 0 {
            die!("refusing to create malformed object");
        }
        fsck_finish(&mut opts);
    }
    write_or_hash(istate, buf, type_, flags)
}

const SMALL_FILE_SIZE: usize = 32 * 1024;

fn index_core(
    istate: &IndexState,
    fd: i32,
    size: usize,
    type_: ObjectType,
    path: Option<&[u8]>,
    flags: u32,
) -> Option<ObjectId> {
    if size > SMALL_FILE_SIZE {
        return index_mem(istate, &Mmap::map_or_die(fd, 0, size), type_, path, flags);
    }
    let mut buf = vec![0; size];
    let read_result = read_in_full(fd, &mut buf);
    if read_result < 0 {
        error_errno!("read error while indexing {}", b(path.unwrap_or(b"<unknown>")));
        None
    } else if read_result as usize != size {
        error!("short read while indexing {}", b(path.unwrap_or(b"<unknown>")));
        None
    } else {
        index_mem(istate, &buf, type_, path, flags)
    }
}

fn hash_stream(stream: &mut OdbStream) -> Option<ObjectId> {
    let mut ctx = HashCtx::new(the_repository().hash_algo());
    ctx.update(format_object_header(stream.type_, stream.size));
    let mut buf = [0; 16384];
    let mut bytes_hashed = 0;
    loop {
        match usize::try_from(stream.read(&mut buf)).ok()? {
            0 => break,
            n => {
                ctx.update(&buf[..n]);
                bytes_hashed += n;
            }
        }
    }
    (bytes_hashed == stream.size).then(|| ctx.finish())
}

/// Hashes, and with INDEX_WRITE_OBJECT writes, the contents of a file. Closes the
/// descriptor.
pub fn index_fd(
    istate: &IndexState,
    fd: i32,
    st: &Stat,
    type_: ObjectType,
    path: Option<&[u8]>,
    flags: u32,
) -> Option<ObjectId> {
    let blob_path = path.filter(|_| type_ == ObjectType::Blob);
    let size = || usize::try_from(st.st_size).unwrap_or_else(|_| die!("Cannot handle files this big"));
    let res = if let Some(path) = blob_path.filter(|path| would_convert_to_git_filter_fd(Some(istate), path)) {
        let buf = convert_to_git_filter_fd(Some(istate), path, fd, get_conv_flags(flags));
        write_or_hash(istate, &buf, ObjectType::Blob, flags)
    } else if u32::from(st.st_mode) & S_IFMT != S_IFREG {
        let mut buf = Vec::new();
        let ok = strbuf::read(&mut buf, fd, 4096) >= 0;
        ok.then(|| index_mem(istate, &buf, type_, path, flags)).flatten()
    } else if u64::try_from(st.st_size).is_ok_and(|size| size <= istate.repo.big_file_threshold())
        || type_ != ObjectType::Blob
        || path.is_some_and(|path| would_convert_to_git(Some(istate), path))
    {
        index_core(istate, fd, size(), type_, path, flags)
    } else {
        let mut stream = OdbStream::from_fd(fd, size(), ObjectType::Blob);
        if flags & INDEX_WRITE_OBJECT != 0 {
            let odb = the_repository().objects();
            match odb.pending_transaction() {
                Some(transaction) => transaction.write_object_stream(&mut stream),
                None => {
                    let transaction = odb.transaction_begin_or_die(0);
                    let oid = transaction.write_object_stream(&mut stream);
                    odb_transaction_commit_and_finalize_or_die(Some(transaction));
                    oid
                }
            }
        } else {
            hash_stream(&mut stream)
        }
    };
    close(fd);
    res
}

pub fn index_path(istate: &IndexState, path: &[u8], st: &Stat, flags: u32) -> Option<ObjectId> {
    let repo = istate.repo;
    let failed = || error!("{}: failed to insert into database", b(path));
    match u32::from(st.st_mode) & S_IFMT {
        S_IFREG => {
            let fd = open(path, libc::O_RDONLY, 0);
            if fd < 0 {
                error_errno!("open(\"{}\")", b(path));
                return None;
            }
            let oid = index_fd(istate, fd, st, ObjectType::Blob, Some(path), flags);
            if oid.is_none() {
                failed();
            }
            oid
        }
        S_IFLNK => {
            let Some(target) = strbuf::readlink(path) else {
                error_errno!("readlink(\"{}\")", b(path));
                return None;
            };
            let oid = write_or_hash(istate, &target, ObjectType::Blob, flags);
            if oid.is_none() {
                failed();
            }
            oid
        }
        S_IFDIR => {
            let Some(oid) = repo_resolve_gitlink_ref(repo, path, b"HEAD") else {
                error!("'{}' does not have a commit checked out", b(path));
                return None;
            };
            if oid.algo() != repo.hash_algo() {
                error!("cannot add a submodule of a different hash algorithm");
                return None;
            }
            Some(oid)
        }
        _ => {
            error!("{}: unsupported file type", b(path));
            None
        }
    }
}

/// The pack that large objects of a transaction are written to.
#[derive(Default)]
struct TransactionPackfile {
    /// The file and its temporary name, once there is an object to write.
    file: Option<(Hashfile, Vec<u8>)>,
    offset: i64,
    pack_idx_opts: PackIdxOption,
    written: Vec<PackIdxEntry>,
}

/// `struct odb_transaction_files`
struct OdbTransactionFiles {
    source: &'static dyn OdbSource,
    flags: u32,
    objdir: RefCell<Option<TmpObjdir>>,
    /// Taken out while an object is being written.
    packfile: RefCell<TransactionPackfile>,
    pack_names: RefCell<Vec<Vec<u8>>>,
    pack_lockfiles: RefCell<Vec<Tempfile>>,
}

impl OdbTransactionFiles {
    fn repo(&self) -> &'static Repository {
        self.source.base().odb.repo
    }

    fn already_written(&self, state: &TransactionPackfile, oid: &ObjectId) -> bool {
        // The object may already exist in the repository
        self.source.base().odb.has_object(oid, ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR)
            // Might want to keep the list sorted
            || state.written.iter().any(|e| e.oid == *oid)
    }

    /// `flush_packfile_transaction()`
    fn flush_packfile(&self, state: TransactionPackfile) {
        let repo = self.repo();
        let Some((f, pack_tmp_name)) = state.file else { return };
        let hash = match state.written.len() {
            0 => {
                f.discard();
                unlink_or_warn(&pack_tmp_name);
                return;
            }
            1 => f.finalize(FSYNC_COMPONENT_PACK, CSUM_HASH_IN_STREAM | CSUM_FSYNC | CSUM_CLOSE).0,
            nr_written => {
                let (hash, fd) = f.finalize(FSYNC_COMPONENT_PACK, 0);
                let partial = Some((&hash, state.offset));
                let (hash, _) =
                    fixup_pack_header_footer(repo.hash_algo(), fd, &pack_tmp_name, nr_written as u32, partial);
                close(fd);
                hash
            }
        };
        let packname = xstrfmt!("{}/pack/pack-{}.", b(repo.objects().source_path()), hash);
        let mut written: Vec<&PackIdxEntry> = state.written.iter().collect();
        publish_pack(
            || stage_tmp_packfiles(repo, &packname, &pack_tmp_name, &mut written, None, &state.pack_idx_opts, &hash),
            |idx| rename_tmp_packfile_idx(repo, &packname, &idx),
        );
    }

    fn write_pack_lockfile(&self, pack_name: &[u8], keep_msg: &[u8]) -> Option<Tempfile> {
        let lock_path = xstrfmt!("{}/pack/pack-{}.keep", b(self.source.base().path()), b(pack_name));
        let fd = safe_create_file_with_leading_directories(self.repo(), &lock_path);
        if fd < 0 {
            error_errno!("unable to create '{}'", b(&lock_path));
            return None;
        }
        if !write_in_full(fd, &xstrfmt!("{}\n", b(keep_msg))) {
            error_errno!("unable to write '{}'", b(&lock_path));
            close(fd);
            unlink_or_warn(&lock_path);
            return None;
        }
        if close(fd) < 0 {
            error_errno!("unable to close '{}'", b(&lock_path));
            unlink_or_warn(&lock_path);
            return None;
        }
        Some(register_tempfile(&lock_path))
    }

    /// Protects the packs from being removed before references to their objects
    /// exist.
    fn write_pack_lockfiles(&self) -> bool {
        let pack_names = self.pack_names.borrow();
        if pack_names.is_empty() {
            return true;
        }
        let hostname = gethostname().unwrap_or_else(|| b"localhost".to_vec());
        let keep_msg = xstrfmt!("receive-pack {} on {}", std::process::id(), b(&hostname));
        pack_names.iter().all(|name| {
            let lock = self.write_pack_lockfile(name, &keep_msg);
            lock.map(|lock| self.pack_lockfiles.borrow_mut().push(lock)).is_some()
        })
    }

    fn unpack_limit(&self) -> u32 {
        if self.flags & ODB_TRANSACTION_RECEIVE == 0 {
            return 0;
        }
        let repo = self.repo();
        let transfer = repo.config_get_uint("transfer.unpacklimit");
        repo.config_get_uint("receive.unpacklimit").or(transfer).unwrap_or(100)
    }
}

/// Reads the contents from the stream provided, streaming it to the
/// packfile in state while updating the hash in ctx.
fn stream_to_pack(state: &mut TransactionPackfile, ctx: &mut HashCtx, stream: &mut OdbStream) {
    let TransactionPackfile { file: Some((f, _)), offset, .. } = state else { BUG!("no packfile to write to") };
    let mut s = GitZstream::deflate_init(the_repository().cfg().pack_compression_level.get());
    let mut ibuf = [0; 16384];
    let mut obuf = [0; 16384];
    let mut filled = encode_in_pack_object_header(&mut obuf, stream.type_ as i32, stream.size as u64);
    let mut input = 0..0;
    let mut is_finished = false;
    let mut bytes_read = 0;
    loop {
        if !is_finished && input.is_empty() {
            let Ok(rsize) = usize::try_from(stream.read(&mut ibuf)) else { die!("failed to read object data") };
            is_finished = rsize == 0;
            ctx.update(&ibuf[..rsize]);
            input = 0..rsize;
            bytes_read += rsize;
        }
        let io = s.deflate(&ibuf[input.clone()], &mut obuf[filled..], if is_finished { Z_FINISH } else { 0 });
        input.start += io.consumed;
        filled += io.produced;
        if filled == obuf.len() || io.status == Z_STREAM_END {
            f.write(&obuf[..filled]);
            *offset += filled as i64;
            filled = 0;
        }
        match io.status {
            Z_OK | Z_BUF_ERROR => {}
            Z_STREAM_END => break,
            status => die!(raw "unexpected deflate failure: {}", status),
        }
    }
    if bytes_read != stream.size {
        die!("read {} bytes of object data, but expected {} bytes", bytes_read, stream.size);
    }
    s.deflate_end();
}

/// Issues a full hardware flush against a temporary file to ensure that all
/// objects are durable before any renames occur. The code in
/// `fsync_loose_object()` has already issued a writeout request, but it has
/// not flushed any writeback cache in the storage hardware or any filesystem
/// logs. This fsync call acts as a barrier to ensure that the data in each new
/// object file is durable before the final name is visible.
fn flush_batched_fsync(repo: &'static Repository) {
    let mut temp = xmks_tempfile(&xstrfmt!("{}/bulk_fsync_XXXXXX", b(repo.objects().source_path())));
    fsync_or_die(temp.fd(), temp.path());
    temp.delete();
}

impl OdbTransaction for OdbTransactionFiles {
    fn source(&self) -> &'static dyn OdbSource {
        self.source
    }

    fn commit(&self) -> i32 {
        let packfile = self.packfile.take();
        let have_packfile = packfile.file.is_some();
        self.flush_packfile(packfile);

        if self.objdir.borrow().is_some() {
            if batch_fsync_enabled(FSYNC_COMPONENT_LOOSE_OBJECT) {
                flush_batched_fsync(self.repo());
            }
            if !self.write_pack_lockfiles() {
                return error!("unable to lock packfiles");
            }
            // Make the object files visible in the primary ODB after their data is
            // fully durable.
            let objdir = self.objdir.take();
            if objdir.is_some_and(|objdir| objdir.migrate() != 0) {
                return error!("unable to migrate temporary objects");
            }
        }
        if have_packfile {
            self.source.base().odb.reprepare();
        }
        0
    }

    fn finalize(&self) -> i32 {
        let mut ok = true;
        for mut lock in self.pack_lockfiles.take() {
            ok &= lock.delete();
        }
        self.pack_names.take();
        if ok { 0 } else { -1 }
    }

    fn fsync_loose_object(&self, fd: i32, filename: &[u8]) {
        if self.objdir.borrow().is_none() {
            fsync_or_die(fd, filename);
            return;
        }
        // If we have an active ODB transaction, we issue a call that
        // cleans the filesystem page cache but avoids a hardware flush
        // command. Later on we will issue a single hardware flush
        // before renaming the objects to their final names as part of
        // flush_batched_fsync().
        if git_fsync(fd, FsyncAction::WriteoutOnly) < 0 {
            if errno() == libc::ENOSYS {
                warning!("core.fsyncMethod = batch is unsupported on this platform");
            }
            fsync_or_die(fd, filename);
        }
    }

    /// This writes the specified object to a packfile. Objects written here
    /// during the same transaction are written to the same packfile. The
    /// packfile is not flushed until the transaction is flushed.
    ///
    /// This also bypasses the usual "convert-to-git" dance, and that is on
    /// purpose. We could write a streaming version of the converting
    /// functions and insert that before feeding the data to fast-import
    /// (or equivalent in-core API described above). However, that is
    /// somewhat complicated, as we do not know the size of the filter
    /// result, which we need to know beforehand when writing a git object.
    /// Since the primary motivation for trying to stream from the working
    /// tree file and to avoid mmaping it in core is to deal with large
    /// objects, they generally do not want to get any conversion, and
    /// callers should avoid this code path when filters are requested.
    fn write_object_stream(&self, stream: &mut OdbStream) -> Option<ObjectId> {
        let odb = self.source.base().odb;
        let mut ctx = HashCtx::new(odb.repo.hash_algo());
        ctx.update(format_object_header(stream.type_, stream.size));

        // If writing another object to the packfile could result in it
        // exceeding the configured size limit, flush the current packfile
        // transaction.
        //
        // Note that this uses the inflated object size as an approximation.
        // Blob objects written in this manner are not delta-compressed, so
        // the difference between the inflated and on-disk size is limited
        // to zlib compression and is sufficient for this check.
        let limit = PACK_SIZE_LIMIT_CFG.get();
        let mut state = self.packfile.take();
        if !state.written.is_empty() && limit != 0 && limit < state.offset as u64 + stream.size as u64 {
            self.flush_packfile(std::mem::take(&mut state));
            odb.reprepare();
        }

        // Lazily create the backing packfile, and pretend that we are going to
        // write only one object.
        if state.file.is_none() {
            let (mut f, name) = create_tmp_packfile(odb.repo);
            state.offset = write_pack_header(&mut f, 1);
            state.file = Some((f, name));
        }
        let Some((f, _)) = &mut state.file else { BUG!("the packfile was just created") };
        let checkpoint = f.checkpoint();
        let offset = state.offset;
        f.crc32_begin();
        stream_to_pack(&mut state, &mut ctx, stream);
        let oid = ctx.finish();
        let written = self.already_written(&state, &oid);
        let Some((f, _)) = &mut state.file else { BUG!("the packfile is still open") };
        let crc32 = f.crc32_end();
        if written {
            f.truncate(&checkpoint);
            state.offset = checkpoint.offset as i64;
        } else {
            state.written.push(PackIdxEntry { oid, crc32, offset });
        }
        *self.packfile.borrow_mut() = state;
        Some(oid)
    }

    fn write_pack(&self, pack_fd: i32, opts: &WritePackOpts) -> Result<(), Vec<u8>> {
        let hdr = match read_pack_header(pack_fd) {
            Ok(hdr) => hdr,
            Err(err) => {
                if opts.err_fd > 0 {
                    close(opts.err_fd);
                }
                return Err(err.message().into());
            }
        };
        let mut child = ChildProcess::new();
        if let Some(file) = &opts.shallow_file {
            child.arg("--shallow-file").arg(file);
        }
        child.env = self.env();
        child.in_ = pack_fd;
        child.err = opts.err_fd;
        child.git_cmd = true;
        let header_arg = format!("--pack_header={},{}", hdr.version, hdr.entries);
        let strict = opts.fsck_objects.then(|| [b"--strict", &opts.fsck_msg_types[..]].concat());
        let max_input_size =
            (opts.max_input_size != 0).then(|| format!("--max-input-size={}", opts.max_input_size as u64));

        if hdr.entries < self.unpack_limit() {
            child.arg("unpack-objects").arg(header_arg);
            if opts.quiet {
                child.arg("-q");
            }
            child.args(strict).args(max_input_size);
            child.no_stdout = true;
            return if run_command(&mut child) == 0 { Ok(()) } else { Err(b"unpack-objects abnormal exit".into()) };
        }

        child.args(["index-pack", "--stdin"]).arg(header_arg);
        if !opts.quiet && opts.err_fd != 0 {
            child.arg("--show-resolving-progress");
        }
        if opts.err_fd != 0 {
            child.arg("--report-end-of-input");
        }
        child.args(strict);
        if !opts.reject_thin {
            child.arg("--fix-thin");
        }
        child.args(max_input_size);
        child.out = -1;
        if start_command(&mut child) != 0 {
            return Err(b"index-pack fork failed".into());
        }
        let report = read_index_pack_report(self.repo(), child.out);
        close(child.out);
        if finish_command(&mut child) != 0 {
            return Err(b"index-pack abnormal exit".into());
        }
        let Some((pack_name, _)) = report else {
            return Err(b"index-pack failed to report pack name".into());
        };
        self.pack_names.borrow_mut().push(pack_name);
        self.source.prepare(ODB_PREPARE_FLUSH_CACHES);
        Ok(())
    }

    fn env(&self) -> Vec<Vec<u8>> {
        self.objdir.borrow().as_ref().map(|objdir| objdir.env().to_vec()).unwrap_or_default()
    }
}

/// `struct pack_header` without the signature, in host byte order.
#[derive(Clone, Copy, Debug)]
pub struct PackHeader {
    pub version: u32,
    pub entries: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PackHeaderError {
    Eof,
    PackSignature,
    Protocol,
}

impl PackHeaderError {
    pub fn message(self) -> &'static str {
        match self {
            PackHeaderError::Eof => "eof before pack header was fully read",
            PackHeaderError::PackSignature => "protocol error (pack signature mismatch detected)",
            PackHeaderError::Protocol => "protocol error (pack version unsupported)",
        }
    }
}

pub fn read_pack_header(fd: i32) -> Result<PackHeader, PackHeaderError> {
    let mut hdr = [0; 12];
    if read_in_full(fd, &mut hdr) != hdr.len() as isize {
        return Err(PackHeaderError::Eof);
    }
    if !hdr.starts_with(b"PACK") {
        return Err(PackHeaderError::PackSignature);
    }
    let hdr = PackHeader { version: get_be32(&hdr, 4), entries: get_be32(&hdr, 8) };
    if pack_version_ok(hdr.version) { Ok(hdr) } else { Err(PackHeaderError::Protocol) }
}

/// `odb_transaction_files_begin()`: collects objects in a temporary directory
/// that is migrated when the transaction is committed.
pub fn odb_transaction_files_begin(source: &'static dyn OdbSource, flags: u32) -> Option<Rc<dyn OdbTransaction>> {
    let prefix = if flags & ODB_TRANSACTION_RECEIVE != 0 { "incoming" } else { "transaction" };
    let Some(objdir) = tmp_objdir::create(source.base().odb.repo, prefix, false) else {
        error_errno!("unable to create temporary object directory in {}", b(source.base().path()));
        return None;
    };
    Some(Rc::new(OdbTransactionFiles {
        source,
        flags,
        objdir: RefCell::new(Some(objdir)),
        packfile: RefCell::default(),
        pack_names: RefCell::default(),
        pack_lockfiles: RefCell::default(),
    }))
}

pub(crate) fn publish_pack<T>(stage: impl FnOnce() -> T, rename_idx: impl FnOnce(T)) {
    let index = stage();
    rename_idx(index);
}

#[cfg(kani)]
#[kani::proof]
fn s13_pack() {
    let staged = std::cell::Cell::new(false);
    let token: u32 = kani::any();
    let mut published = false;
    publish_pack(
        || {
            staged.set(true);
            token
        },
        |idx| {
            assert!(staged.get() && idx == token, "pack before index");
            published = true;
        },
    );
    assert!(published, "index published last");
    kani::cover!(true, "the end is reached");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers() {
        assert_eq!(parse_loose_header(b"blob 12"), Some((Some(ObjectType::Blob), 12)));
        assert_eq!(parse_loose_header(b"blob 0"), Some((Some(ObjectType::Blob), 0)));
        assert_eq!(parse_loose_header(b"bogus 1"), Some((None, 1)));
        for bad in ["blob", "blob ", "blob 012", "blob 1x", "blob  1", "blob -1"] {
            assert_eq!(parse_loose_header(bad.as_bytes()), None, "{bad}");
        }
    }

    #[test]
    fn unpacks_and_detects_garbage() {
        let content: Vec<u8> = (0..10_000u32).map(|i| (i / 7) as u8).collect();
        let mut plain = format_object_header(ObjectType::Blob, content.len());
        plain.extend_from_slice(&content);
        let mut z = GitZstream::deflate_init(1);
        let mut file = vec![0; 20_000];
        let io = z.deflate(&plain, &mut file, Z_FINISH);
        assert_eq!(io.status, Z_STREAM_END);
        file.truncate(io.produced);
        let oid = hash_object_file(HashAlgo::Sha1, &content, ObjectType::Blob);
        let unpack = |file: &[u8], size| {
            let mut h = unpack_loose_header(file).ok()?;
            assert_eq!(h.parse(), Some((Some(ObjectType::Blob), content.len())));
            unpack_loose_rest(&mut h, file, size, &oid)
        };
        assert_eq!(unpack(&file, content.len()).as_ref(), Some(&content));
        assert_eq!(unpack(&file, content.len() - 1), None);
        // As upstream, leave it to the check of the object name to notice this.
        assert_eq!(unpack(&file, content.len() + 1).as_ref(), Some(&[&content[..], &[0]].concat()));
        assert_eq!(unpack(&[&file[..], b"x"].concat(), content.len()), None);
        assert_eq!(unpack(&file[..file.len() - 1], content.len()), None);
        let mut h = unpack_loose_header(&file).unwrap();
        assert!(check_stream_oid(&mut h, &file, content.len(), b"p", &oid, HashAlgo::Sha1));
    }
}
