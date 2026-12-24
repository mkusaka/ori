//! Archives in ZIP format. Ported from archive-zip.c, which is
//! Copyright (c) 2006 Rene Scharfe

use super::*;
use crate::date::{date_overflows, localtime};
use crate::git_zlib::{GitZstream, Z_FINISH, Z_NO_FLUSH, Z_OK, Z_STREAM_END, crc32};
use crate::odb::streaming::OdbStream;
use crate::userdiff::{userdiff_config, userdiff_find_by_name, userdiff_find_by_path};
use crate::utf8::is_utf8;
use crate::write_or_die::write_or_die;
use crate::xdiff_interface::buffer_is_binary;

const ZIP_STREAM: u16 = 1 << 3;
const ZIP_UTF8: u16 = 1 << 11;

const ZIP_METHOD_STORE: u16 = 0;
const ZIP_METHOD_DEFLATE: u16 = 8;

const MAX16: u64 = 0xffff;
const MAX32: u64 = 0xffffffff;

const STREAM_BUFFER_SIZE: usize = 1024 * 16;

#[derive(Default)]
struct Zip {
    date: u16,
    time: u16,
    /// The central directory, which comes at the end.
    dir: Vec<u8>,
    extra_mtime: Vec<u8>,
    offset: u64,
    dir_entries: u64,
    max_creator_version: u16,
}

/// A record of little-endian numbers.
#[derive(Default)]
struct Le(Vec<u8>);

impl Le {
    fn u16(mut self, n: u16) -> Le {
        self.0.extend_from_slice(&n.to_le_bytes());
        self
    }

    fn u32(mut self, n: u32) -> Le {
        self.0.extend_from_slice(&n.to_le_bytes());
        self
    }

    fn u64(mut self, n: u64) -> Le {
        self.0.extend_from_slice(&n.to_le_bytes());
        self
    }

    fn u32_if(self, use_64: bool, n: u64) -> Le {
        if use_64 { self.u64(n) } else { self.u32(n as u32) }
    }
}

fn clamp32(n: u64) -> u32 {
    n.min(MAX32) as u32
}

/// `None` on error.
fn zlib_deflate_raw(data: &[u8], compression_level: i32) -> Option<Vec<u8>> {
    let mut stream = GitZstream::deflate_init_raw(compression_level);
    let mut buffer = vec![0; stream.deflate_bound(data.len())];
    let (mut consumed, mut produced) = (0, 0);
    let status = loop {
        let io = stream.deflate(&data[consumed..], &mut buffer[produced..], Z_FINISH);
        consumed += io.consumed;
        produced += io.produced;
        if io.status != Z_OK {
            break io.status;
        }
    };
    if status != Z_STREAM_END {
        return None;
    }
    stream.deflate_end();
    buffer.truncate(produced);
    Some(buffer)
}

fn entry_is_binary(args: &ArchiverArgs, path: Option<&[u8]>, buffer: &[u8]) -> bool {
    let driver = path
        .and_then(|path| userdiff_find_by_path(Some(&args.repo.index()), path))
        .or_else(|| userdiff_find_by_name(b"default"));
    match driver.map_or(-1, |driver| driver.binary) {
        -1 => buffer_is_binary(buffer),
        binary => binary != 0,
    }
}

impl Zip {
    fn write(&mut self, data: &[u8]) {
        write_or_die(1, data);
        self.offset += data.len() as u64;
    }

    fn write_data_desc(&mut self, size: u64, compressed_size: u64, crc: u32) {
        let use_64 = size >= MAX32 || compressed_size >= MAX32;
        let trailer = Le::default().u32(0x08074b50).u32(crc).u32_if(use_64, compressed_size).u32_if(use_64, size);
        self.write(&trailer.0);
    }

    /// Copies a blob; `Err` holds the result of a failed read.
    fn write_stream(
        &mut self,
        mut stream: OdbStream,
        deflate_level: Option<i32>,
        crc: &mut u32,
        mut first_block: impl FnMut(&[u8]),
    ) -> Result<u64, i32> {
        let start = self.offset;
        let mut buf = vec![0; STREAM_BUFFER_SIZE];
        let mut compressed = vec![0; STREAM_BUFFER_SIZE * 2];
        let mut zstream = deflate_level.map(GitZstream::deflate_init_raw);
        let mut is_first = true;
        loop {
            let readlen = stream.read(&mut buf);
            if readlen < 0 {
                return Err(readlen as i32);
            }
            if readlen == 0 {
                break;
            }
            let data = &buf[..readlen as usize];
            *crc = crc32(*crc, data);
            if std::mem::take(&mut is_first) {
                first_block(data);
            }
            let Some(zstream) = &mut zstream else {
                self.write(data);
                continue;
            };
            let io = zstream.deflate(data, &mut compressed, Z_NO_FLUSH);
            if io.status != Z_OK {
                die!("deflate error ({})", io.status);
            }
            if io.produced > 0 {
                self.write(&compressed[..io.produced]);
            }
        }
        if let Some(zstream) = &mut zstream {
            loop {
                let io = zstream.deflate(b"", &mut compressed, Z_FINISH);
                if io.status != Z_OK && io.status != Z_STREAM_END {
                    die!(raw "deflate error ({})", io.status);
                }
                if io.produced > 0 {
                    self.write(&compressed[..io.produced]);
                }
                if io.status == Z_STREAM_END {
                    break;
                }
            }
            zstream.deflate_end();
        }
        Ok(self.offset - start)
    }

    fn write_entry(
        &mut self,
        args: &ArchiverArgs,
        oid: &ObjectId,
        path: &[u8],
        mode: u32,
        buffer: Option<&[u8]>,
        size: usize,
    ) -> i32 {
        let offset = self.offset;
        let mut size = size as u64;
        let mut flags = 0;
        let path_without_prefix = args.base.as_ref().map(|base| &path[base.len()..]);
        if !path.is_ascii() {
            if is_utf8(path) {
                flags |= ZIP_UTF8;
            } else {
                warning!("path is not valid UTF-8: {}", b(path));
            }
        }
        if path.len() as u64 > MAX16 {
            return error!(
                Q_(
                    path.len() as u64,
                    "path too long ({} char, SHA1: {}): {}",
                    "path too long ({} chars, SHA1: {}): {}"
                ),
                path.len(),
                oid,
                b(path)
            );
        }

        let mut method = ZIP_METHOD_STORE;
        let mut creator_version = 0;
        let mut crc = 0;
        let mut is_binary = None;
        let mut stream = None;
        let mut deflated = None;
        let mut compressed_size = 0;
        let attr2;
        if s_isdir(mode) || s_isgitlink(mode) {
            attr2 = 16;
        } else if s_isreg(mode) || s_islnk(mode) {
            attr2 = if s_islnk(mode) {
                (mode | 0o777) << 16
            } else if mode & 0o111 != 0 {
                mode << 16
            } else {
                0
            };
            if s_islnk(mode) || mode & 0o111 != 0 {
                creator_version = 0x0317;
            }
            if s_isreg(mode) && args.compression_level != 0 && size > 0 {
                method = ZIP_METHOD_DEFLATE;
            }
            if let Some(buffer) = buffer {
                crc = crc32(crc, buffer);
                is_binary = Some(entry_is_binary(args, path_without_prefix, buffer));
            } else {
                let Some(st) = args.repo.objects().stream_object(oid, None) else {
                    return error!("cannot stream blob {}", oid);
                };
                size = st.size as u64;
                stream = Some(st);
                flags |= ZIP_STREAM;
            }
            compressed_size = if method == ZIP_METHOD_STORE { size } else { 0 };
        } else {
            return error!("unsupported file mode: 0{:o} (SHA1: {})", mode, oid);
        }
        self.max_creator_version = self.max_creator_version.max(creator_version);

        if let (Some(buffer), ZIP_METHOD_DEFLATE) = (buffer, method) {
            deflated = zlib_deflate_raw(buffer, args.compression_level).filter(|out| (out.len() as u64) < size);
            compressed_size = match &deflated {
                Some(out) => out.len() as u64,
                None => {
                    method = ZIP_METHOD_STORE;
                    size
                }
            };
        }

        let need_zip64_extra = size > MAX32 || compressed_size > MAX32 || (stream.is_some() && size > 0x7fffffff);
        let version_needed = if need_zip64_extra { 45 } else { 10 };
        let extra64 = need_zip64_extra.then(|| Le::default().u16(0x0001).u16(16).u64(size).u64(compressed_size).0);
        let (header_size, header_compressed_size) =
            if need_zip64_extra { (u32::MAX, u32::MAX) } else { (size as u32, compressed_size as u32) };
        let header = Le::default()
            .u32(0x04034b50)
            .u16(version_needed)
            .u16(flags)
            .u16(method)
            .u16(self.time)
            .u16(self.date)
            .u32(crc)
            .u32(header_compressed_size)
            .u32(header_size)
            .u16(path.len() as u16)
            .u16((self.extra_mtime.len() + extra64.as_ref().map_or(0, Vec::len)) as u16);
        self.write(&header.0);
        self.write(path);
        write_or_die(1, &self.extra_mtime);
        self.offset += self.extra_mtime.len() as u64;
        if let Some(extra64) = extra64 {
            self.write(&extra64);
        }

        if let Some(stream) = stream {
            let level = (method == ZIP_METHOD_DEFLATE).then_some(args.compression_level);
            let first_block = |data: &[u8]| is_binary = Some(entry_is_binary(args, path_without_prefix, data));
            match self.write_stream(stream, level, &mut crc, first_block) {
                Ok(written) if level.is_some() => compressed_size = written,
                Ok(_) => compressed_size = size,
                Err(err) => return err,
            }
            self.write_data_desc(size, compressed_size, crc);
        } else if compressed_size > 0 {
            self.write(deflated.as_deref().or(buffer).unwrap_or_default());
        }

        let mut zip64_extra = Vec::new();
        if [compressed_size, size, offset].iter().any(|&n| n > MAX32) {
            for n in [size, compressed_size, offset] {
                if n >= MAX32 {
                    zip64_extra.extend(n.to_le_bytes());
                }
            }
        }
        let mut dir_extra = self.extra_mtime.clone();
        if !zip64_extra.is_empty() {
            dir_extra.extend(Le::default().u16(0x0001).u16(zip64_extra.len() as u16).0);
            dir_extra.extend(zip64_extra);
        }
        let entry = Le::default()
            .u32(0x02014b50) // magic
            .u16(creator_version)
            .u16(version_needed)
            .u16(flags)
            .u16(method)
            .u16(self.time)
            .u16(self.date)
            .u32(crc)
            .u32(clamp32(compressed_size))
            .u32(clamp32(size))
            .u16(path.len() as u16)
            .u16(dir_extra.len() as u16)
            .u16(0) // comment length
            .u16(0) // disk
            .u16(u16::from(is_binary == Some(false)))
            .u32(attr2)
            .u32(clamp32(offset));
        self.dir.extend(entry.0);
        self.dir.extend_from_slice(path);
        self.dir.extend(dir_extra);
        self.dir_entries += 1;
        0
    }

    fn write_zip64_trailer(&self) {
        let trailer64 = Le::default()
            .u32(0x06064b50)
            .u64(56 - 12) // size of the rest of the record
            .u16(self.max_creator_version)
            .u16(45)
            .u32(0) // disk
            .u32(0) // disk of the start of the directory
            .u64(self.dir_entries) // on this disk
            .u64(self.dir_entries)
            .u64(self.dir.len() as u64)
            .u64(self.offset);
        let locator64 =
            Le::default().u32(0x07064b50).u32(0).u64(self.offset + self.dir.len() as u64).u32(1 /* disks */);
        write_or_die(1, &trailer64.0);
        write_or_die(1, &locator64.0);
    }

    fn write_trailer(&self, oid: Option<&ObjectId>) {
        let comment = oid.map(ObjectId::to_string).unwrap_or_default();
        let entries = self.dir_entries.min(MAX16) as u16;
        let trailer = Le::default()
            .u32(0x06054b50)
            .u16(0) // disk
            .u16(0) // disk of the start of the directory
            .u16(entries) // on this disk
            .u16(entries)
            .u32(self.dir.len() as u32)
            .u32(clamp32(self.offset))
            .u16(comment.len() as u16);
        write_or_die(1, &self.dir);
        if self.dir_entries > MAX16 || self.offset > MAX32 {
            self.write_zip64_trailer();
        }
        write_or_die(1, &trailer.0);
        if oid.is_some() {
            write_or_die(1, comment.as_bytes());
        }
    }

    fn set_dos_time(&mut self, timestamp: u64) {
        if date_overflows(timestamp) {
            die!("timestamp too large for this system: {}", timestamp);
        }
        // SAFETY: a zeroed `tm` is valid.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        localtime(timestamp as i64, &mut tm);
        // Years that do not fit are truncated.
        self.date = (tm.tm_mday + (tm.tm_mon + 1) * 32 + (tm.tm_year + 1900 - 1980) * 512) as u16;
        self.time = (tm.tm_sec / 2 + tm.tm_min * 32 + tm.tm_hour * 2048) as u16;
    }
}

fn write_zip_archive(_ar: &Archiver, args: &mut ArchiverArgs) -> i32 {
    repo_config(Some(the_repository()), &mut |var, value, _| userdiff_config(var, value));
    let mut zip = Zip::default();
    zip.set_dos_time(args.time);
    if args.time <= 0x7fffffff {
        // magic, payload size
        zip.extra_mtime = Le::default().u16(0x5455).u16(1 + 4).0;
        zip.extra_mtime.push(1); // flags; just mtime
        zip.extra_mtime.extend((args.time as u32).to_le_bytes());
    }
    let err = write_archive_entries(args, &mut |args, oid, path, mode, buffer, size| {
        zip.write_entry(args, oid, path, mode, buffer, size)
    });
    if err == 0 {
        zip.write_trailer(args.commit_oid.as_ref());
    }
    err
}

pub fn init_zip_archiver() {
    register_archiver(Archiver {
        name: b"zip".to_vec(),
        write_archive: write_zip_archive,
        flags: ARCHIVER_WANT_COMPRESSION_LEVELS | ARCHIVER_REMOTE,
        filter_command: None,
    });
}
