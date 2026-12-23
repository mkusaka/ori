//! Simple file write infrastructure for writing SHA1-summed files. Useful when
//! you write a file that you want to be able to verify hasn't been messed with
//! afterwards. Ported from csum-file.c.
//!
//! Copyright (C) 2005 Linus Torvalds

use crate::git_zlib::crc32;
use crate::hash::{HashAlgo, HashCtx, ObjectId};
use crate::usage::{b, errno, set_errno};
use crate::wrapper::{close, read_in_full, write_in_full, xopen};
use crate::write_or_die::fsync_component_or_die;

const DEFAULT_IO_BUFFER_SIZE: usize = 128 * 1024;

/// Close the descriptor.
pub const CSUM_CLOSE: u32 = 1;
pub const CSUM_FSYNC: u32 = 2;
/// Append the hash to the file.
pub const CSUM_HASH_IN_STREAM: u32 = 4;

/// `struct hashfile`: buffers and hashes what is written to a descriptor. Like
/// in C, dropping it neither flushes nor closes anything.
pub struct Hashfile {
    pub fd: i32,
    /// Instead of keeping the data, compare it with this file.
    check_fd: Option<i32>,
    ctx: HashCtx,
    total: u64,
    /// Called with the number of bytes hashed so far, for `display_throughput()`.
    throughput: Option<Box<dyn FnMut(u64)>>,
    name: Vec<u8>,
    crc32: Option<u32>,
    buffer_len: usize,
    buffer: Vec<u8>,
    algo: HashAlgo,
    /// Do not compute the hash; only use this for buffered writes. The hash is
    /// null then.
    pub skip_hash: bool,
}

/// `struct hashfd_options`
#[derive(Default)]
pub struct HashfdOptions {
    /// `progress`: called with the number of bytes that have been hashed.
    pub throughput: Option<Box<dyn FnMut(u64)>>,
    /// The length of the buffer that shall be used, or 0 for the default.
    pub buffer_len: usize,
}

/// `struct hashfile_checkpoint`
pub struct HashfileCheckpoint {
    pub offset: u64,
    ctx: HashCtx,
}

/// A failure of `flush()`. Upstream's die routine may use the file once more,
/// which needs the borrow of it to end first.
pub struct WriteError {
    name: Vec<u8>,
    errno: i32,
}

impl WriteError {
    pub fn die(&self) -> ! {
        if self.errno == libc::ENOSPC {
            die!("sha1 file '{}' write error. Out of diskspace", b(&self.name));
        }
        set_errno(self.errno);
        die_errno!("sha1 file '{}' write error", b(&self.name));
    }
}

impl Hashfile {
    /// `hashfd()`
    pub fn new(algo: HashAlgo, fd: i32, name: &[u8]) -> Hashfile {
        Hashfile::with_options(algo, fd, name, HashfdOptions::default())
    }

    /// `hashfd_ext()`
    pub fn with_options(algo: HashAlgo, fd: i32, name: &[u8], opts: HashfdOptions) -> Hashfile {
        let buffer_len = if opts.buffer_len != 0 { opts.buffer_len } else { DEFAULT_IO_BUFFER_SIZE };
        Hashfile {
            fd,
            check_fd: None,
            ctx: HashCtx::new(algo),
            total: 0,
            throughput: opts.throughput,
            name: name.to_vec(),
            crc32: None,
            buffer_len,
            buffer: Vec::with_capacity(buffer_len),
            algo,
            skip_hash: false,
        }
    }

    /// `hashfd_check()`: verifies that the file has exactly the written contents.
    pub fn check(algo: HashAlgo, name: &[u8]) -> Hashfile {
        let sink = xopen(b"/dev/null", libc::O_WRONLY, 0);
        let check = xopen(name, libc::O_RDONLY, 0);
        Hashfile { check_fd: Some(check), ..Hashfile::new(algo, sink, name) }
    }

    pub fn name(&self) -> &[u8] {
        &self.name
    }

    /// `hashfile_total()`: the number of bytes fed so far, including those that
    /// have not been written out to the descriptor yet.
    pub fn total(&self) -> u64 {
        self.total + self.buffer.len() as u64
    }

    /// `flush()`: writes out data that has been hashed.
    fn write_out(&mut self, buf: &[u8]) -> Result<(), WriteError> {
        if let Some(fd) = self.check_fd
            && !buf.is_empty()
        {
            let mut found = vec![0; buf.len()];
            let ret = read_in_full(fd, &mut found);
            if ret < 0 {
                die_errno!("{}: sha1 file read error", b(&self.name));
            }
            if ret as usize != buf.len() {
                die!("{}: sha1 file truncated", b(&self.name));
            }
            if found != buf {
                die!("sha1 file '{}' validation error", b(&self.name));
            }
        }
        if !write_in_full(self.fd, buf) {
            return Err(WriteError { errno: errno(), name: self.name.clone() });
        }
        self.total += buf.len() as u64;
        if let Some(display) = &mut self.throughput {
            display(self.total);
        }
        Ok(())
    }

    /// `hashflush()`
    pub fn flush(&mut self) {
        self.try_flush().unwrap_or_else(|e| e.die());
    }

    /// As upstream, the buffer stays filled when it cannot be written.
    pub fn try_flush(&mut self) -> Result<(), WriteError> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let mut buffer = std::mem::take(&mut self.buffer);
        if !self.skip_hash {
            self.ctx.update(&buffer);
        }
        let result = self.write_out(&buffer);
        if result.is_ok() {
            buffer.clear();
        }
        self.buffer = buffer;
        result
    }

    /// `hashwrite()`
    pub fn write(&mut self, buf: &[u8]) {
        self.try_write(buf).unwrap_or_else(|e| e.die());
    }

    pub fn try_write(&mut self, mut buf: &[u8]) -> Result<(), WriteError> {
        if let Some(crc) = &mut self.crc32 {
            *crc = crc32(*crc, buf);
        }
        while !buf.is_empty() {
            let left = self.buffer_len - self.buffer.len();
            let (now, rest) = buf.split_at(buf.len().min(left));
            if now.len() == self.buffer_len {
                // Flush a full batch worth of data directly from the input,
                // skipping the copy to the buffer, which is empty.
                if !self.skip_hash {
                    self.ctx.update(now);
                }
                self.write_out(now)?;
            } else {
                self.buffer.extend_from_slice(now);
                if self.buffer.len() == self.buffer_len {
                    self.try_flush()?;
                }
            }
            buf = rest;
        }
        Ok(())
    }

    /// `hashwrite_u8()`
    pub fn write_u8(&mut self, data: u8) {
        self.write(&[data]);
    }

    /// `hashwrite_be32()`
    pub fn write_be32(&mut self, data: u32) {
        self.write(&data.to_be_bytes());
    }

    /// `hashwrite_be64()`
    pub fn write_be64(&mut self, data: u64) {
        self.write(&data.to_be_bytes());
    }

    /// `finalize_hashfile()`: returns the hash, and the descriptor or 0 if it has
    /// been closed.
    pub fn finalize(mut self, component: u32, flags: u32) -> (ObjectId, i32) {
        self.flush();
        let hash = if self.skip_hash {
            self.algo.null_oid()
        } else {
            std::mem::replace(&mut self.ctx, HashCtx::new(self.algo)).finish()
        };
        if flags & CSUM_HASH_IN_STREAM != 0 {
            self.write_out(hash.raw()).unwrap_or_else(|e| e.die());
        }
        if flags & CSUM_FSYNC != 0 {
            fsync_component_or_die(component, self.fd, &self.name);
        }
        let fd = if flags & CSUM_CLOSE != 0 {
            if close(self.fd) != 0 {
                die_errno!("{}: sha1 file error on close", b(&self.name));
            }
            0
        } else {
            self.fd
        };
        if let Some(check_fd) = self.check_fd {
            let cnt = read_in_full(check_fd, &mut [0]);
            if cnt < 0 {
                die_errno!("{}: error when reading the tail of sha1 file", b(&self.name));
            }
            if cnt != 0 {
                die!("{}: sha1 file has trailing garbage", b(&self.name));
            }
            if close(check_fd) != 0 {
                die_errno!("{}: sha1 file error on close", b(&self.name));
            }
        }
        (hash, fd)
    }

    /// `close(f->fd); free_hashfile(f)`: gives the file up.
    pub fn discard(self) {
        close(self.fd);
    }

    /// `hashfile_checkpoint()`
    pub fn checkpoint(&mut self) -> HashfileCheckpoint {
        self.flush();
        HashfileCheckpoint { offset: self.total, ctx: self.ctx.clone() }
    }

    /// `hashfile_truncate()`: returns to a checkpoint. False with errno set on
    /// failure.
    pub fn truncate(&mut self, checkpoint: &HashfileCheckpoint) -> bool {
        let offset = checkpoint.offset as libc::off_t;
        // SAFETY: plain system calls.
        if unsafe { libc::ftruncate(self.fd, offset) != 0 || libc::lseek(self.fd, offset, libc::SEEK_SET) != offset } {
            return false;
        }
        self.total = checkpoint.offset;
        self.ctx = checkpoint.ctx.clone();
        self.buffer.clear(); // flush() was called in checkpoint()
        true
    }

    /// `crc32_begin()`
    pub fn crc32_begin(&mut self) {
        self.crc32 = Some(0);
    }

    /// `crc32_end()`: the checksum of what was written since the beginning.
    pub fn crc32_end(&mut self) -> u32 {
        self.crc32.take().unwrap_or(0)
    }
}

/// `hashfile_checksum_valid()`: verifies the hash at the end of a file.
pub fn hashfile_checksum_valid(algo: HashAlgo, data: &[u8]) -> bool {
    let Some(len) = data.len().checked_sub(algo.rawsz()) else {
        return false; // say "too short"?
    };
    let mut ctx = HashCtx::new(algo);
    ctx.update(&data[..len]);
    ctx.finish().raw() == &data[len..]
}
