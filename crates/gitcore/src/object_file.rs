//! Loose object files, hashing objects and object transactions. Ported from
//! object-file.c; adding work tree files (`index_fd()`, `index_path()`) and
//! packs written by transactions are pending.
//!
//! Copyright (C) Linus Torvalds, 2005

use crate::git_zlib::{GitZstream, Z_BUF_ERROR, Z_FINISH, Z_OK, Z_STREAM_END};
use crate::hash::{HashAlgo, HashCtx, MAX_RAWSZ, ObjectId};
use crate::hex::hex_to_bytes;
use crate::mmap::Mmap;
use crate::object::ObjectType;
use crate::odb::source::OdbSource;
use crate::odb::streaming::OdbStream;
use crate::odb::transaction::OdbTransaction;
use crate::odb::{obj_read_lock, obj_read_unlock};
use crate::path::adjust_shared_perm;
use crate::repository::Repository;
use crate::usage::{b, errno, set_errno};
use crate::wrapper::{access, close, cstr, fstat, link, open, read_in_full, rename, stat, unlink_or_warn};
use std::rc::Rc;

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
    xstrfmt!("{} {}\0", ty.name(), size)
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
    let size = digits.iter().fold(0usize, |size, c| {
        size.checked_mul(10)
            .and_then(|s| s.checked_add(usize::from(c - b'0')))
            .unwrap_or_else(|| die!("size_t overflow: {} * 10 + {}", size, c - b'0'))
    });

    // The format is valid, but the type may still be bogus.
    Some((ty, size))
}

/// `unpack_loose_rest()`: the contents of a loose object of the given size.
pub fn unpack_loose_rest(header: &mut LooseHeader, map: &[u8], size: usize, oid: &ObjectId) -> Option<Vec<u8>> {
    let mut buf = vec![0; size];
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
    struct Fd(i32);
    impl Drop for Fd {
        fn drop(&mut self) {
            if self.0 >= 0 {
                close(self.0);
            }
        }
    }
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
    let mut retries = 0;
    loop {
        let mut ret = 0;
        let use_rename = repo.cfg().object_creation_uses_renames.get();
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
    if adjust_shared_perm(repo, filename) != 0 {
        return error!("unable to set permission to '{}'", b(filename));
    }
    0
}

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

/// `repo_oid_to_algop()` of loose.c: the name in another hash algorithm.
pub fn repo_oid_to_algop(_r: &'static Repository, src: &ObjectId, to: HashAlgo) -> Option<ObjectId> {
    if src.algo() == to {
        return Some(*src);
    }
    die!("not ported: the {} name of {}", to.name(), src)
}

/// `convert_object_file()` of object-file-convert.c; `None` after an error if
/// `gentle`.
pub fn convert_object_file(
    _r: &'static Repository,
    _from: HashAlgo,
    to: HashAlgo,
    _buf: &[u8],
    ty: ObjectType,
    _gentle: bool,
) -> Option<Vec<u8>> {
    die!("not ported: converting a {} to {}", ty.name(), to.name())
}

/// `odb_transaction_files_begin()`
pub fn odb_transaction_files_begin(_source: &'static dyn OdbSource, _flags: u32) -> Option<Rc<dyn OdbTransaction>> {
    die!("not ported: object transactions")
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
