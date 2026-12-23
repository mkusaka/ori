//! Archives in tar format. Ported from archive-tar.c, which is
//! Copyright (c) 2005, 2006 Rene Scharfe

use super::*;
use crate::config::{KeyValueInfo, config_error_nonbool, git_config_bool, git_config_int, parse_config_key};
use crate::git_zlib::{GitZstream, Z_BUF_ERROR, Z_FINISH, Z_NO_FLUSH, Z_OK, Z_STREAM_END};
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::wrapper::close;
use crate::write_or_die::write_or_die;

const RECORDSIZE: usize = 512;
const BLOCKSIZE: usize = RECORDSIZE * 20;

// `struct ustar_header` of tar.h.
const TYPEFLAG_REG: u8 = b'0';
const TYPEFLAG_LNK: u8 = b'2';
const TYPEFLAG_DIR: u8 = b'5';
const TYPEFLAG_GLOBAL_HEADER: u8 = b'g';
const TYPEFLAG_EXT_HEADER: u8 = b'x';
const HEADER_SIZE: usize = 500;
type Field = std::ops::Range<usize>;
const NAME: Field = 0..100;
const MODE: Field = 100..108;
const UID: Field = 108..116;
const GID: Field = 116..124;
const SIZE: Field = 124..136;
const MTIME: Field = 136..148;
const CHKSUM: Field = 148..156;
const TYPEFLAG: usize = 156;
const LINKNAME: Field = 157..257;
const MAGIC: Field = 257..263;
const VERSION: Field = 263..265;
const UNAME: Field = 265..297;
const GNAME: Field = 297..329;
const DEVMAJOR: Field = 329..337;
const DEVMINOR: Field = 337..345;
const PREFIX: Field = 345..500;

/// The max value that a ustar size header can specify, as it is fixed
/// at 11 octal digits. POSIX specifies that we switch to extended headers at
/// this size.
///
/// Likewise for the mtime (which happens to use a buffer of the same size).
const USTAR_MAX: u64 = 0o77777777777;

thread_local! {
    static TAR_UMASK: Cell<u32> = const { Cell::new(0o002) };
}

/// Compresses what is written.
struct Gzip {
    stream: GitZstream,
    outbuf: Vec<u8>,
    len: usize,
}

impl Gzip {
    fn deflate(&mut self, mut input: &[u8], flush: i32) {
        while !input.is_empty() || flush == Z_FINISH {
            let io = self.stream.deflate(input, &mut self.outbuf[self.len..], flush);
            input = &input[io.consumed..];
            self.len += io.produced;
            if self.len == self.outbuf.len() || io.status == Z_STREAM_END {
                write_or_die(1, &self.outbuf[..self.len]);
                self.len = 0;
                if io.status == Z_STREAM_END {
                    break;
                }
            }
            if io.status != Z_OK && io.status != Z_BUF_ERROR {
                die!("deflate error ({})", io.status);
            }
        }
    }
}

/// Queues up writes, so that all our write(2) calls write exactly one
/// full block.
struct Tar {
    /// Shorter than a block.
    block: Vec<u8>,
    gzip: Option<Gzip>,
}

struct Header([u8; HEADER_SIZE]);

impl Header {
    fn new(typeflag: u8) -> Header {
        let mut header = Header([0; HEADER_SIZE]);
        header.0[TYPEFLAG] = typeflag;
        header
    }

    /// Fills a field with a string that fits.
    fn set(&mut self, field: Field, value: impl AsRef<[u8]>) {
        let value = value.as_ref();
        self.0[field][..value.len()].copy_from_slice(value);
    }

    fn chksum(&self) -> u32 {
        self.0.iter().enumerate().map(|(i, &c)| u32::from(if CHKSUM.contains(&i) { b' ' } else { c })).sum()
    }

    fn prepare(&mut self, args: &ArchiverArgs, mode: u32, size: u64) {
        self.set(MODE, format!("{:07o}", mode & 0o7777));
        self.set(SIZE, format!("{:011o}", if s_isreg(mode) { size } else { 0 }));
        self.set(MTIME, format!("{:011o}", args.time));
        self.set(UID, "0000000");
        self.set(GID, "0000000");
        self.set(UNAME, "root");
        self.set(GNAME, "root");
        self.set(DEVMAJOR, "0000000");
        self.set(DEVMINOR, "0000000");
        self.set(MAGIC, "ustar");
        self.set(VERSION, "00");
        self.set(CHKSUM, format!("{:07o}", self.chksum()));
    }
}

/// pax extended header records have the format "%u %s=%s\n".  %u contains
/// the size of the whole string (including the %u), the first %s is the
/// keyword, the second one is the value.  This function constructs such a
/// string and appends it.
fn append_ext_header(sb: &mut Vec<u8>, keyword: &str, value: &[u8]) {
    let orig_len = sb.len();
    // "%u %s=%s\n"
    let mut len = 1 + 1 + keyword.len() + 1 + value.len() + 1;
    let mut tmp = 1;
    while len / 10 >= tmp {
        len += 1;
        tmp *= 10;
    }
    strbuf::addf(sb, format_args!("{len} {keyword}={}\n", b(value)));
    if len != sb.len() - orig_len {
        BUG!("pax extended header length miscalculated as {}, should be {}", len, sb.len() - orig_len);
    }
}

fn get_path_prefix(path: &[u8], maxlen: usize) -> usize {
    let mut i = path.len();
    if i > 1 && path[i - 1] == b'/' {
        i -= 1;
    }
    path[..i.min(maxlen)].iter().rposition(|&c| c == b'/').unwrap_or(0)
}

impl Tar {
    fn write_block(&mut self, block: &[u8]) {
        match &mut self.gzip {
            Some(gzip) => gzip.deflate(block, Z_NO_FLUSH),
            None => write_or_die(1, block),
        }
    }

    fn do_write_blocked(&mut self, mut data: &[u8]) {
        if !self.block.is_empty() {
            let chunk = data.len().min(BLOCKSIZE - self.block.len());
            self.block.extend_from_slice(&data[..chunk]);
            data = &data[chunk..];
            self.write_if_needed();
        }
        let (blocks, rest) = data.as_chunks::<BLOCKSIZE>();
        for block in blocks {
            self.write_block(block);
        }
        self.block.extend_from_slice(rest);
    }

    /// Writes out the whole block, but only if it is full.
    fn write_if_needed(&mut self) {
        if self.block.len() == BLOCKSIZE {
            let mut block = std::mem::take(&mut self.block);
            self.write_block(&block);
            block.clear();
            self.block = block;
        }
    }

    fn finish_record(&mut self) {
        self.block.resize(self.block.len().next_multiple_of(RECORDSIZE), 0);
        self.write_if_needed();
    }

    /// Pads writes to RECORDSIZE.
    fn write_blocked(&mut self, data: &[u8]) {
        self.do_write_blocked(data);
        self.finish_record();
    }

    /// The end of tar archives is marked by 2*512 nul bytes and after that
    /// follows the rest of the block (if any).
    fn write_trailer(&mut self) {
        let tail = BLOCKSIZE - self.block.len();
        self.block.resize(BLOCKSIZE, 0);
        self.write_if_needed();
        if tail < 2 * RECORDSIZE {
            self.write_block(&[0; BLOCKSIZE]);
        }
    }

    fn stream_blocked(&mut self, r: &'static Repository, oid: &ObjectId) -> i32 {
        let Some(mut st) = r.objects().stream_object(oid, None) else {
            return error!("cannot stream blob {}", oid);
        };
        let mut buf = vec![0; BLOCKSIZE];
        loop {
            match st.read(&mut buf) {
                0 => break,
                n if n < 0 => return n as i32,
                n => self.do_write_blocked(&buf[..n as usize]),
            }
        }
        self.finish_record();
        0
    }

    fn write_extended_header(&mut self, args: &ArchiverArgs, oid: &ObjectId, buffer: &[u8]) {
        let mut header = Header::new(TYPEFLAG_EXT_HEADER);
        header.set(NAME, format!("{oid}.paxheader"));
        header.prepare(args, 0o100666, buffer.len() as u64);
        self.write_blocked(&header.0);
        self.write_blocked(buffer);
    }

    fn write_entry(
        &mut self,
        args: &ArchiverArgs,
        oid: &ObjectId,
        path: &[u8],
        mut mode: u32,
        buffer: Option<&[u8]>,
        size: usize,
    ) -> i32 {
        let umask = TAR_UMASK.get();
        let typeflag = if s_isdir(mode) || s_isgitlink(mode) {
            mode = (mode | 0o777) & !umask;
            TYPEFLAG_DIR
        } else if s_islnk(mode) {
            mode |= 0o777;
            TYPEFLAG_LNK
        } else if s_isreg(mode) {
            mode = (mode | if mode & 0o100 != 0 { 0o777 } else { 0o666 }) & !umask;
            TYPEFLAG_REG
        } else {
            return error!("unsupported file mode: 0{:o} (SHA1: {})", mode, oid);
        };
        let mut header = Header::new(typeflag);
        let mut ext_header = Vec::new();
        if path.len() > NAME.len() {
            let plen = get_path_prefix(path, PREFIX.len());
            let rest = &path[plen + 1..];
            if plen > 0 && rest.len() <= NAME.len() {
                header.set(PREFIX, &path[..plen]);
                header.set(NAME, rest);
            } else {
                header.set(NAME, format!("{oid}.data"));
                append_ext_header(&mut ext_header, "path", path);
            }
        } else {
            header.set(NAME, path);
        }
        if s_islnk(mode) {
            let target = buffer.unwrap_or_default();
            if target.len() > LINKNAME.len() {
                header.set(LINKNAME, format!("see {oid}.paxheader"));
                append_ext_header(&mut ext_header, "linkpath", target);
            } else {
                header.set(LINKNAME, target);
            }
        }
        let mut size_in_header = size as u64;
        if s_isreg(mode) && size_in_header > USTAR_MAX {
            size_in_header = 0;
            append_ext_header(&mut ext_header, "size", size.to_string().as_bytes());
        }
        header.prepare(args, mode, size_in_header);
        if !ext_header.is_empty() {
            self.write_extended_header(args, oid, &ext_header);
        }
        self.write_blocked(&header.0);
        if s_isreg(mode) && size > 0 {
            match buffer {
                Some(buffer) => self.write_blocked(buffer),
                None => return self.stream_blocked(args.repo, oid),
            }
        }
        0
    }

    fn write_global_extended_header(&mut self, args: &mut ArchiverArgs) {
        let mut ext_header = Vec::new();
        if let Some(oid) = &args.commit_oid {
            append_ext_header(&mut ext_header, "comment", oid.to_string().as_bytes());
        }
        if args.time > USTAR_MAX {
            append_ext_header(&mut ext_header, "mtime", args.time.to_string().as_bytes());
            args.time = USTAR_MAX;
        }
        if ext_header.is_empty() {
            return;
        }
        let mut header = Header::new(TYPEFLAG_GLOBAL_HEADER);
        header.set(NAME, "pax_global_header");
        header.prepare(args, 0o100666, ext_header.len() as u64);
        self.write_blocked(&header.0);
        self.write_blocked(&ext_header);
    }

    fn write_archive(&mut self, args: &mut ArchiverArgs) -> i32 {
        self.write_global_extended_header(args);
        let err = write_archive_entries(args, &mut |args, oid, path, mode, buffer, size| {
            self.write_entry(args, oid, path, mode, buffer, size)
        });
        if err == 0 {
            self.write_trailer();
        }
        err
    }
}

fn tar_filter_config(filters: &mut Vec<Archiver>, var: &[u8], value: Option<&[u8]>) -> i32 {
    let Some((Some(name), type_)) = parse_config_key(var, b"tar") else { return 0 };
    let i = filters.iter().position(|ar| ar.name == name).unwrap_or_else(|| {
        filters.push(Archiver {
            name: name.to_vec(),
            write_archive: write_tar_filter_archive,
            flags: ARCHIVER_WANT_COMPRESSION_LEVELS | ARCHIVER_HIGH_COMPRESSION_LEVELS,
            filter_command: None,
        });
        filters.len() - 1
    });
    let ar = &mut filters[i];
    match type_ {
        b"command" => {
            let Some(value) = value else { return config_error_nonbool(var) };
            ar.filter_command = Some(value.to_vec());
        }
        b"remote" if git_config_bool(var, value) => ar.flags |= ARCHIVER_REMOTE,
        b"remote" => ar.flags &= !ARCHIVER_REMOTE,
        _ => (),
    }
    0
}

fn git_tar_config(filters: &mut Vec<Archiver>, var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
    if var != b"tar.umask" {
        return tar_filter_config(filters, var, value);
    }
    TAR_UMASK.set(if value == Some(b"user") {
        // SAFETY: takes no pointers.
        unsafe {
            let umask = libc::umask(0);
            libc::umask(umask);
            umask.into()
        }
    } else {
        git_config_int(var, value, kvi) as u32
    });
    0
}

fn write_tar_archive(_ar: &Archiver, args: &mut ArchiverArgs) -> i32 {
    Tar { block: Vec::with_capacity(BLOCKSIZE), gzip: None }.write_archive(args)
}

const INTERNAL_GZIP_COMMAND: &[u8] = b"git archive gzip";

fn write_tar_filter_archive(ar: &Archiver, args: &mut ArchiverArgs) -> i32 {
    let Some(filter_command) = &ar.filter_command else {
        BUG!("tar-filter archiver called with no filter defined");
    };
    if filter_command == INTERNAL_GZIP_COMMAND {
        let mut stream = GitZstream::deflate_init_gzip(args.compression_level);
        stream.set_gzip_header_os(3); // Unix, for reproducibility
        let gzip = Gzip { stream, outbuf: vec![0; 16384], len: 0 };
        let mut tar = Tar { block: Vec::with_capacity(BLOCKSIZE), gzip: Some(gzip) };
        let r = tar.write_archive(args);
        if let Some(gzip) = &mut tar.gzip {
            gzip.deflate(b"", Z_FINISH);
            gzip.stream.deflate_end();
        }
        return r;
    }

    let mut cmd = filter_command.clone();
    if args.compression_level >= 0 {
        strbuf::addf(&mut cmd, format_args!(" -{}", args.compression_level));
    }
    let mut filter = ChildProcess::new();
    filter.arg(&cmd);
    filter.use_shell = true;
    filter.in_ = -1;
    filter.silent_exec_failure = true;
    if start_command(&mut filter) < 0 {
        die_errno!("unable to start '{}' filter", b(&cmd));
    }
    close(1);
    // SAFETY: takes no pointers.
    if unsafe { libc::dup2(filter.in_, 1) } < 0 {
        die_errno!("unable to redirect descriptor");
    }
    close(filter.in_);

    let r = write_tar_archive(ar, args);

    close(1);
    if finish_command(&mut filter) != 0 {
        die!("'{}' filter reported error", b(&cmd));
    }
    r
}

pub fn init_tar_archiver() {
    register_archiver(Archiver {
        name: b"tar".to_vec(),
        write_archive: write_tar_archive,
        flags: ARCHIVER_REMOTE,
        filter_command: None,
    });
    let mut filters = Vec::new();
    tar_filter_config(&mut filters, b"tar.tgz.command", Some(INTERNAL_GZIP_COMMAND));
    tar_filter_config(&mut filters, b"tar.tgz.remote", Some(b"true"));
    tar_filter_config(&mut filters, b"tar.tar.gz.command", Some(INTERNAL_GZIP_COMMAND));
    tar_filter_config(&mut filters, b"tar.tar.gz.remote", Some(b"true"));
    repo_config(Some(the_repository()), &mut |var, value, kvi| git_tar_config(&mut filters, var, value, kvi));
    // omit any filters that never had a command configured
    filters.into_iter().filter(|ar| ar.filter_command.is_some()).for_each(register_archiver);
}
