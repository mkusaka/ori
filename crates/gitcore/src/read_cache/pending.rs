//! `index_fd()` and `index_path()` of object-file.c, to be moved to
//! object_file.rs. Large files that are written to a pack wait for object
//! transactions, and INDEX_FORMAT_CHECK for fsck.c.

use crate::convert::*;
use crate::hash::{HashCtx, ObjectId};
use crate::mmap::Mmap;
use crate::object::ObjectType;
use crate::object_file::{format_object_header, hash_object_file};
use crate::odb::streaming::OdbStream;
use crate::odb::transaction::odb_transaction_commit_and_finalize_or_die;
use crate::read_cache::{IndexState, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};
use crate::refs::repo_resolve_gitlink_ref;
use crate::repository::the_repository;
use crate::strbuf;
use crate::usage::b;
use crate::wrapper::{Stat, close, open, read_in_full};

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

fn index_mem(istate: &IndexState, buf: &[u8], type_: ObjectType, path: Option<&[u8]>, flags: u32) -> Option<ObjectId> {
    // Convert blobs to git internal format
    let converted = path.filter(|_| type_ == ObjectType::Blob);
    let converted = converted.and_then(|path| convert_to_git(Some(istate), path, buf, get_conv_flags(flags)));
    if flags & INDEX_FORMAT_CHECK != 0 {
        die!("not ported: checking the format of an object");
    }
    write_or_hash(istate, converted.as_deref().unwrap_or(buf), type_, flags)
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
