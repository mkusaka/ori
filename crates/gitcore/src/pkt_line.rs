//! The pkt-line protocol framing. Ported from pkt-line.c.
//!
//! Packets are returned with their exact length; upstream also relies on the
//! NUL that it puts after them, so callers that treat a packet as a C string
//! must apply [`c_str`] themselves.

use crate::copy::CopyError;
use crate::cstdlib::c_str;
use crate::hash::HashAlgo;
use crate::hex::hexval;
use crate::run_command::{check_pipe, in_async};
use crate::stdio::Stream;
use crate::strbuf::addf;
use crate::trace::TraceKey;
use crate::usage::{b, errno, strerror};
use crate::wrapper::{read_in_full, write_in_full, xread};
use crate::write_or_die::{fflush_or_die, fwrite_or_die, write_or_die};
use std::fmt;
use std::sync::Mutex;

pub const DEFAULT_PACKET_MAX: usize = 1000;
pub const LARGE_PACKET_MAX: usize = 65520;
pub const LARGE_PACKET_DATA_MAX: usize = LARGE_PACKET_MAX - 4;

/// Return an end of file, also in the middle of a packet, instead of dying.
pub const PACKET_READ_GENTLE_ON_EOF: u32 = 1 << 0;
/// Remove a trailing newline.
pub const PACKET_READ_CHOMP_NEWLINE: u32 = 1 << 1;
/// Die when an `ERR` packet is seen.
pub const PACKET_READ_DIE_ON_ERR_PACKET: u32 = 1 << 2;
/// Return read and protocol errors instead of dying.
pub const PACKET_READ_GENTLE_ON_READ_ERROR: u32 = 1 << 3;
/// Hide the path of packfile URIs in traces.
pub const PACKET_READ_REDACT_URI_PATH: u32 = 1 << 4;
/// The first byte of every packet names its band.
pub const PACKET_READ_USE_SIDEBAND: u32 = 1 << 5;

static PACKET_TRACE_PREFIX: Mutex<Option<Vec<u8>>> = Mutex::new(None);
static TRACE_PACKET: TraceKey = TraceKey::new("GIT_TRACE_PACKET");
static TRACE_PACK: TraceKey = TraceKey::new("GIT_TRACE_PACKFILE");

pub fn packet_trace_identity(prog: &[u8]) {
    *PACKET_TRACE_PREFIX.lock().unwrap() = Some(prog.to_vec());
}

fn get_trace_prefix() -> Vec<u8> {
    if in_async() {
        return b"sideband".to_vec();
    }
    PACKET_TRACE_PREFIX.lock().unwrap().clone().unwrap_or_else(|| b"git".to_vec())
}

fn packet_trace_pack(buf: &[u8], sideband: bool) -> bool {
    if !sideband {
        TRACE_PACK.verbatim(buf);
        true
    } else if let Some(data) = buf.strip_prefix(b"\x01") {
        TRACE_PACK.verbatim(data);
        true
    } else {
        // it's another non-pack sideband
        false
    }
}

fn packet_trace(mut buf: &[u8], write: bool) {
    /// Once pack data is being traced, whether it is in a sideband.
    static IN_PACK: Mutex<Option<bool>> = Mutex::new(None);

    if !TRACE_PACKET.want() && !TRACE_PACK.want() {
        return;
    }
    let in_pack = *IN_PACK.lock().unwrap();
    if let Some(sideband) = in_pack {
        if packet_trace_pack(buf, sideband) {
            return;
        }
    } else if buf.starts_with(b"PACK") || buf.starts_with(b"\x01PACK") {
        let sideband = buf[0] == 1;
        *IN_PACK.lock().unwrap() = Some(sideband);
        packet_trace_pack(buf, sideband);

        // Make a note in the human-readable trace that the pack data
        // started.
        buf = b"PACK ...";
    }

    if !TRACE_PACKET.want() {
        return;
    }
    let mut out = xstrfmt!("packet: {:>12}{} ", b(&get_trace_prefix()), if write { '>' } else { '<' });
    // XXX we should really handle printable utf8
    for &c in buf {
        match c {
            // suppress newlines
            b'\n' => {}
            0x20..=0x7e => out.push(c),
            // `char` is promoted, with its sign.
            _ => addf!(&mut out, "\\{:o}", i32::from(c as libc::c_char)),
        }
    }
    trace_printf_key!(&TRACE_PACKET, "{}", b(&out));
}

/// If we buffered things up above (we don't, but we should),
/// we'd flush it here
pub fn packet_flush(fd: i32) {
    packet_trace(b"0000", true);
    if !write_in_full(fd, b"0000") {
        die_errno!("unable to write flush packet");
    }
}

pub fn packet_delim(fd: i32) {
    packet_trace(b"0001", true);
    if !write_in_full(fd, b"0001") {
        die_errno!("unable to write delim packet");
    }
}

pub fn packet_response_end(fd: i32) {
    packet_trace(b"0002", true);
    if !write_in_full(fd, b"0002") {
        die_errno!("unable to write response end packet");
    }
}

pub fn packet_flush_gently(fd: i32) -> i32 {
    packet_trace(b"0000", true);
    if write_in_full(fd, b"0000") { 0 } else { error!("flush packet write failed") }
}

pub fn packet_buf_flush(buf: &mut Vec<u8>) {
    packet_trace(b"0000", true);
    buf.extend_from_slice(b"0000");
}

pub fn packet_buf_delim(buf: &mut Vec<u8>) {
    packet_trace(b"0001", true);
    buf.extend_from_slice(b"0001");
}

/// `set_packet_header()`
pub fn packet_header(size: usize) -> [u8; 4] {
    [12, 8, 4, 0].map(|shift| b"0123456789abcdef"[size >> shift & 15])
}

fn format_packet(out: &mut Vec<u8>, prefix: &[u8], args: fmt::Arguments<'_>) {
    let orig_len = out.len();
    out.extend_from_slice(b"0000");
    out.extend_from_slice(prefix);
    addf(out, args);
    let n = out.len() - orig_len;
    if n > LARGE_PACKET_MAX {
        die!("protocol error: impossibly long line");
    }
    out[orig_len..orig_len + 4].copy_from_slice(&packet_header(n));
    packet_trace(&out[orig_len + 4..], true);
}

fn packet_write_fmt_1(fd: i32, gently: bool, prefix: &[u8], args: fmt::Arguments<'_>) -> i32 {
    let mut buf = Vec::new();
    format_packet(&mut buf, prefix, args);
    if !write_in_full(fd, &buf) {
        if !gently {
            check_pipe(errno());
            die_errno!("packet write with format failed");
        }
        return error!("packet write with format failed");
    }
    0
}

pub fn packet_write_fmt(fd: i32, args: fmt::Arguments<'_>) {
    packet_write_fmt_1(fd, false, b"", args);
}

pub fn packet_write_fmt_gently(fd: i32, args: fmt::Arguments<'_>) -> i32 {
    packet_write_fmt_1(fd, true, b"", args)
}

fn do_packet_write(fd_out: i32, buf: &[u8]) -> Result<(), Vec<u8>> {
    if buf.len() > LARGE_PACKET_DATA_MAX {
        return Err(b"packet write failed - data exceeds max packet size".to_vec());
    }
    packet_trace(buf, true);
    // Write the header and the buffer in 2 parts so that we do
    // not need to allocate a buffer or rely on a static buffer.
    if !write_in_full(fd_out, &packet_header(buf.len() + 4)) || !write_in_full(fd_out, buf) {
        return Err(xstrfmt!("packet write failed: {}", strerror(errno())));
    }
    Ok(())
}

fn packet_write_gently(fd_out: i32, buf: &[u8]) -> i32 {
    do_packet_write(fd_out, buf).map_or_else(|err| error!("{}", b(&err)), |()| 0)
}

pub fn packet_write(fd_out: i32, buf: &[u8]) {
    if let Err(err) = do_packet_write(fd_out, buf) {
        die!("{}", b(&err));
    }
}

pub fn packet_fwrite(f: &mut Stream, buf: &[u8]) {
    if buf.len() > LARGE_PACKET_DATA_MAX {
        die!("packet write failed - data exceeds max packet size");
    }
    packet_trace(buf, true);
    fwrite_or_die(f, &packet_header(buf.len() + 4));
    fwrite_or_die(f, buf);
}

pub fn packet_fwrite_fmt(fh: &mut Stream, args: fmt::Arguments<'_>) {
    let mut buf = Vec::new();
    format_packet(&mut buf, b"", args);
    fwrite_or_die(fh, &buf);
}

pub fn packet_fflush(f: &mut Stream) {
    packet_trace(b"0000", true);
    fwrite_or_die(f, b"0000");
    fflush_or_die(f);
}

pub fn packet_buf_write(buf: &mut Vec<u8>, args: fmt::Arguments<'_>) {
    format_packet(buf, b"", args);
}

/// On failure, `Err(Read)` means that reading failed without a message.
pub fn write_packetized_from_fd_no_flush(fd_in: i32, fd_out: i32) -> Result<(), CopyError> {
    let mut buf = vec![0; LARGE_PACKET_DATA_MAX];
    loop {
        match usize::try_from(xread(fd_in, &mut buf)) {
            Err(_) => return Err(CopyError::Read),
            Ok(0) => return Ok(()),
            Ok(n) if packet_write_gently(fd_out, &buf[..n]) != 0 => return Err(CopyError::Write),
            Ok(_) => {}
        }
    }
}

/// `write_packetized_from_buf_no_flush_count()`: counts packets if asked to.
pub fn write_packetized_from_buf_no_flush(src: &[u8], fd_out: i32, mut packet_counter: Option<&mut i32>) -> i32 {
    for chunk in src.chunks(LARGE_PACKET_DATA_MAX) {
        let err = packet_write_gently(fd_out, chunk);
        if let Some(n) = packet_counter.as_deref_mut() {
            *n += 1;
        }
        if err != 0 {
            return err;
        }
    }
    0
}

fn get_packet_data(fd: i32, src: &mut Option<&[u8]>, dst: &mut [u8], options: u32) -> i32 {
    if fd >= 0 && src.is_some() {
        BUG!("multiple sources given to packet_read");
    }
    // Read up to "size" bytes from our source, whatever it is.
    let bytes_read = if let Some(buf) = src {
        let n = dst.len().min(buf.len());
        dst[..n].copy_from_slice(&buf[..n]);
        *buf = &buf[n..];
        n
    } else {
        match usize::try_from(read_in_full(fd, dst)) {
            Ok(n) => n,
            Err(_) if options & PACKET_READ_GENTLE_ON_READ_ERROR != 0 => return error_errno!("read error"),
            Err(_) => die_errno!("read error"),
        }
    };

    // And complain if we didn't get enough bytes to satisfy the read.
    if bytes_read != dst.len() {
        if options & PACKET_READ_GENTLE_ON_EOF != 0 {
            return -1;
        }
        if options & PACKET_READ_GENTLE_ON_READ_ERROR != 0 {
            return error!("the remote end hung up unexpectedly");
        }
        die!("the remote end hung up unexpectedly");
    }
    0
}

/// Converts a four hex digit packet line length header into its numeric
/// representation; `None` if it contains non-hex characters.
pub fn packet_length(lenbuf_hex: &[u8; 4]) -> Option<usize> {
    lenbuf_hex.iter().try_fold(0, |len, &c| Some(len << 4 | usize::from(hexval(c)?)))
}

/// The offset of the path of a packfile URI in the packet.
fn find_packfile_uri_path(packet: &[u8]) -> Option<usize> {
    const URI_MARK: &[u8] = b"://";
    // First char is sideband mark
    let buffer = c_str(packet).get(1..)?;
    let len = buffer.iter().take_while(|c| c.is_ascii_hexdigit()).count();
    // size of SHA1 and SHA256 hash
    if !(len == 40 || len == 64) || buffer.get(len) != Some(&b' ') {
        return None; // required "<hash>SP" not seen
    }
    let host = len + 1 + buffer[len + 1..].windows(3).position(|w| w == URI_MARK)? + URI_MARK.len();
    let path = host + buffer[host..].iter().position(|&c| c == b'/')? + 1;
    // position after '/'
    (path < buffer.len()).then_some(path + 1)
}

/// `enum packet_read_status`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PacketReadStatus {
    /// A protocol error that has been reported, which upstream returns as -1.
    Error,
    Eof,
    Normal,
    Flush,
    Delim,
    ResponseEnd,
}

/// Reads one packet from `src` if given, which is advanced, or else from `fd`.
/// `buffer` receives the content of a `Normal` packet, which is shorter than
/// `size`, and is empty otherwise.
pub fn packet_read_with_status(
    fd: i32,
    src: &mut Option<&[u8]>,
    buffer: &mut Vec<u8>,
    size: usize,
    options: u32,
) -> PacketReadStatus {
    let gentle = options & PACKET_READ_GENTLE_ON_READ_ERROR != 0;
    buffer.clear();
    let mut linelen = [0; 4];
    if get_packet_data(fd, src, &mut linelen, options) < 0 {
        return PacketReadStatus::Eof;
    }

    let Some(len) = packet_length(&linelen) else {
        if gentle {
            error!("protocol error: bad line length character: {}", b(c_str(&linelen)));
            return PacketReadStatus::Error;
        }
        die!("protocol error: bad line length character: {}", b(c_str(&linelen)));
    };
    let status = match len {
        0 => PacketReadStatus::Flush,
        1 => PacketReadStatus::Delim,
        2 => PacketReadStatus::ResponseEnd,
        _ => PacketReadStatus::Normal,
    };
    if status != PacketReadStatus::Normal {
        packet_trace(&packet_header(len), false);
        return status;
    }
    let bad_length = |len: usize| {
        if gentle {
            error!("protocol error: bad line length {}", len);
            return PacketReadStatus::Error;
        }
        die!("protocol error: bad line length {}", len);
    };
    if len < 4 {
        return bad_length(len);
    }
    let len = len - 4;
    if len >= size {
        return bad_length(len);
    }

    buffer.resize(len, 0);
    if get_packet_data(fd, src, buffer, options) < 0 {
        buffer.clear();
        return PacketReadStatus::Eof;
    }

    if options & PACKET_READ_CHOMP_NEWLINE != 0
        && buffer.last() == Some(&b'\n')
        // Do not chomp newline for progress and error message, and leave a
        // bad sideband to demultiplex_sideband().
        && (options & PACKET_READ_USE_SIDEBAND == 0 || buffer[0] == 1)
    {
        buffer.pop();
    }

    if options & PACKET_READ_REDACT_URI_PATH != 0
        && let Some(start) = find_packfile_uri_path(buffer)
    {
        let end = c_str(buffer).len();
        packet_trace(&[&buffer[..start], b"<redacted>", &buffer[end..]].concat(), false);
    } else {
        packet_trace(buffer, false);
    }

    if options & PACKET_READ_DIE_ON_ERR_PACKET != 0
        && let Some(msg) = buffer.strip_prefix(b"ERR ")
    {
        die!("remote error: {}", b(c_str(msg)));
    }
    PacketReadStatus::Normal
}

/// Reads one packet into `buffer`. Returns `None` on (gentle) failure, which
/// upstream reports as -1; all packets without content look alike.
pub fn packet_read(fd: i32, buffer: &mut Vec<u8>, size: usize, options: u32) -> Option<usize> {
    match packet_read_with_status(fd, &mut None, buffer, size, options) {
        PacketReadStatus::Error | PacketReadStatus::Eof => None,
        _ => Some(buffer.len()),
    }
}

/// Reads a line, dying on errors; `None` for a flush packet.
pub fn packet_read_line(fd: i32) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    packet_read(fd, &mut line, LARGE_PACKET_MAX, PACKET_READ_CHOMP_NEWLINE);
    (!line.is_empty()).then_some(line)
}

/// Like [`packet_read_line`], but the outer `None` reports truncated input.
pub fn packet_read_line_gently(fd: i32) -> Option<Option<Vec<u8>>> {
    let mut line = Vec::new();
    packet_read(fd, &mut line, LARGE_PACKET_MAX, PACKET_READ_CHOMP_NEWLINE | PACKET_READ_GENTLE_ON_EOF)?;
    Some((!line.is_empty()).then_some(line))
}

/// Reads a stream of variable sized packets until a flush packet is detected.
/// On failure `sb_out` is left as it was.
pub fn read_packetized_to_strbuf(fd_in: i32, sb_out: &mut Vec<u8>, options: u32) -> Option<usize> {
    let orig_len = sb_out.len();
    let mut packet = Vec::new();
    loop {
        match packet_read(fd_in, &mut packet, LARGE_PACKET_DATA_MAX + 1, options) {
            None => {
                sb_out.truncate(orig_len);
                return None;
            }
            Some(0) => return Some(sb_out.len() - orig_len),
            Some(_) => sb_out.extend_from_slice(&packet),
        }
    }
}

/// `enum sideband_type`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SidebandType {
    ProtocolError = -2,
    RemoteError = -1,
    Flush = 0,
    Primary = 1,
}

/// Placeholder until sideband.c is ported.
fn demultiplex_sideband(
    _me: &str,
    _status: PacketReadStatus,
    _buf: &[u8],
    _die_on_error: bool,
    _scratch: &mut Vec<u8>,
) -> Option<SidebandType> {
    die!("not ported: demultiplex_sideband()");
}

/// Receives a multiplexed stream over the git native protocol, writing the
/// primary band to `out`.
pub fn recv_sideband(me: &str, in_stream: i32, out: i32) -> SidebandType {
    let mut buf = Vec::new();
    let mut scratch = Vec::new();
    loop {
        let status =
            packet_read_with_status(in_stream, &mut None, &mut buf, LARGE_PACKET_MAX, PACKET_READ_GENTLE_ON_EOF);
        match demultiplex_sideband(me, status, &buf, false, &mut scratch) {
            None => {}
            Some(SidebandType::Primary) => write_or_die(out, &buf[1..]),
            // errors: message already written
            Some(other) => {
                if !scratch.is_empty() {
                    BUG!("unhandled incomplete sideband: '{}'", b(&scratch));
                }
                return other;
            }
        }
    }
}

/// `struct packet_reader`
pub struct PacketReader<'a> {
    pub fd: i32,
    /// The remaining input, if it does not come from `fd`.
    pub src_buffer: Option<&'a [u8]>,
    pub buffer_size: usize,
    pub options: u32,
    /// Status of the last read.
    pub status: PacketReadStatus,
    buffer: Vec<u8>,
    line_peeked: bool,
    pub use_sideband: bool,
    pub me: &'static str,
    /// Hash algorithm in use.
    pub hash_algo: HashAlgo,
    /// Holds temporary sideband messages.
    scratch: Vec<u8>,
}

impl<'a> PacketReader<'a> {
    /// `packet_reader_init()`
    pub fn new(fd: i32, src_buffer: Option<&'a [u8]>, options: u32) -> PacketReader<'a> {
        PacketReader {
            fd,
            src_buffer,
            buffer_size: LARGE_PACKET_MAX,
            options,
            status: PacketReadStatus::Eof,
            buffer: Vec::new(),
            line_peeked: false,
            use_sideband: false,
            me: "git",
            hash_algo: HashAlgo::Sha1,
            scratch: Vec::new(),
        }
    }

    /// The content of the last `Normal` packet, without the band.
    pub fn line(&self) -> Option<&[u8]> {
        (self.status == PacketReadStatus::Normal).then(|| &self.buffer[usize::from(self.use_sideband)..])
    }

    /// `packet_reader_read()`
    pub fn read(&mut self) -> PacketReadStatus {
        if std::mem::take(&mut self.line_peeked) {
            return self.status;
        }
        if self.use_sideband {
            self.options |= PACKET_READ_USE_SIDEBAND;
        }
        // Consume all progress packets until a primary payload packet is
        // received
        loop {
            self.status = packet_read_with_status(
                self.fd,
                &mut self.src_buffer,
                &mut self.buffer,
                self.buffer_size,
                self.options,
            );
            if !self.use_sideband
                || demultiplex_sideband(self.me, self.status, &self.buffer, true, &mut self.scratch).is_some()
            {
                return self.status;
            }
        }
    }

    /// `packet_reader_peek()`: the next read returns the same packet.
    pub fn peek(&mut self) -> PacketReadStatus {
        if !self.line_peeked {
            self.read();
            self.line_peeked = true;
        }
        self.status
    }
}

/// `struct packet_writer`; the methods die upon failure.
#[derive(Clone, Copy, Debug)]
pub struct PacketWriter {
    pub dest_fd: i32,
    pub use_sideband: bool,
}

impl PacketWriter {
    /// `packet_writer_init()`
    pub fn new(dest_fd: i32) -> PacketWriter {
        PacketWriter { dest_fd, use_sideband: false }
    }

    pub fn write(&self, args: fmt::Arguments<'_>) {
        packet_write_fmt_1(self.dest_fd, false, if self.use_sideband { b"\x01" } else { b"" }, args);
    }

    pub fn error(&self, args: fmt::Arguments<'_>) {
        packet_write_fmt_1(self.dest_fd, false, if self.use_sideband { b"\x03" } else { b"ERR " }, args);
    }

    pub fn delim(&self) {
        packet_delim(self.dest_fd);
    }

    pub fn flush(&self) {
        packet_flush(self.dest_fd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PacketReadStatus::*;

    #[test]
    fn reads_packets_from_a_buffer() {
        let mut out = Vec::new();
        packet_buf_write(&mut out, format_args!("hello\n"));
        packet_buf_delim(&mut out);
        packet_buf_write(&mut out, format_args!(""));
        packet_buf_flush(&mut out);
        out.extend_from_slice(b"0002000aabc");
        assert!(out.starts_with(b"000ahello\n000100040000"));
        let mut r = PacketReader::new(-1, Some(&out), PACKET_READ_CHOMP_NEWLINE | PACKET_READ_GENTLE_ON_EOF);
        assert_eq!(r.peek(), Normal);
        assert_eq!(r.read(), Normal);
        assert_eq!(r.line(), Some(&b"hello"[..]));
        assert_eq!(r.read(), Delim);
        assert_eq!(r.line(), None);
        assert_eq!(r.read(), Normal);
        assert_eq!(r.line(), Some(&b""[..]));
        assert_eq!([r.read(), r.read(), r.read()], [Flush, ResponseEnd, Eof]);
    }

    #[test]
    fn rejects_bad_lengths_gently() {
        for bad in [&b"zzzz"[..], b"0003", b"fff5"] {
            let mut buffer = Vec::new();
            let status = packet_read_with_status(
                -1,
                &mut Some(bad),
                &mut buffer,
                LARGE_PACKET_MAX,
                PACKET_READ_GENTLE_ON_READ_ERROR,
            );
            assert_eq!(status, Error, "{}", b(bad));
        }
    }

    #[test]
    fn redacts_only_uri_paths() {
        let hash = "a".repeat(40);
        let packet = format!("\x01{hash} https://host/secret");
        assert_eq!(find_packfile_uri_path(packet.as_bytes()), Some(packet.len() - 6));
        assert_eq!(find_packfile_uri_path(format!("\x01{hash} https://host/").as_bytes()), None);
        assert_eq!(find_packfile_uri_path(b"\x01abc https://host/secret"), None);
    }
}
