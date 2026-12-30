//! A stateful service owns one byte stream. The HTTP worker instead
//! consumes complete requests and must finish each response before the next.
use crate::{
    http_frames::{Entity, Frames},
    packet::{Packet, Reader},
    process::{Upload, Version},
    unsupported,
};
use std::{
    env,
    io::{self, BufRead, Read, Write},
    path::Path,
    process::Command,
};

pub(super) enum Channel {
    Stream(Upload),
    // External stateless-connect uses raw v2 packets, not the HTTP worker's IPC frames.
    Rpc(io::Take<Upload>),
    Stateless(io::Take<Entity<Upload>>, Option<Box<dyn crate::http_settings::Credentials>>),
}

fn start_response(
    child: &mut Upload,
    login: &mut Option<Box<dyn crate::http_settings::Credentials>>,
) -> io::Result<()> {
    crate::http_frames::start_response(&mut child.output, &mut child.input, login)
}

#[derive(Default)]
struct Request {
    fetch: bool,
    banded: bool,
}

// Only the helper may emit the response-end packet between HTTP entities.
fn relay(mut reader: Reader<impl Read>, out: &mut dyn Write, advertisement: bool) -> io::Result<Request> {
    let mut buf = Vec::new();
    let mut request = Request::default();
    let mut arguments = false;
    if advertisement {
        let version = reader.read_untraced()?;
        if !matches!(version, Packet::Data(b"version 2\n" | b"version 2")) {
            return Err(unsupported("stateless-connect requires protocol v2"));
        }
        buf.push(b'\n');
        version.encode(&mut buf)?;
    }
    loop {
        // The caller owns packet tracing; opaque options and replies may contain private data.
        let packet = reader.read_untraced()?;
        match packet {
            Packet::ResponseEnd => return Err(crate::invalid("unexpected response-end packet")),
            Packet::Delimiter => arguments = true,
            Packet::Data(b"command=fetch" | b"command=fetch\n") if !arguments => request.fetch = true,
            Packet::Data(b"sideband-all" | b"sideband-all\n") if arguments => request.banded = true,
            _ => (),
        }
        packet.encode(&mut buf)?;
        out.write_all(&buf)?;
        if packet == Packet::Flush {
            return Ok(request);
        }
        buf.clear();
    }
}

// Charge metadata across all rounds. Only the final pack section bypasses the
// allowance, and only until this entity's flush. Reader does not read ahead.
fn reply(input: &mut io::Take<impl Read>, out: &mut dyn Write, request: Request) -> io::Result<()> {
    let mut reader = Reader::new(input);
    let mut header = true;
    let mut buf = Vec::new();
    loop {
        let packet = reader.read_untraced()?;
        let mut pack = false;
        match packet {
            Packet::ResponseEnd => return Err(crate::invalid("unexpected response-end packet")),
            Packet::Delimiter => header = true,
            Packet::Data(data) if header && request.fetch => {
                // Leave early ERR replies opaque. Progress may precede a section header.
                if !request.banded || !data.starts_with(&[2]) {
                    header = false;
                    pack = if request.banded {
                        matches!(data, b"\x01packfile" | b"\x01packfile\n")
                    } else {
                        matches!(data, b"packfile" | b"packfile\n")
                    };
                }
            }
            _ => (),
        }
        packet.encode(&mut buf)?;
        out.write_all(&buf)?;
        if pack {
            return pack_packets(Reader::new(reader.into_inner().get_mut()), out);
        }
        if packet == Packet::Flush {
            return Ok(());
        }
        buf.clear();
    }
}

fn pack_packets(mut reader: Reader<impl Read>, out: &mut dyn Write) -> io::Result<()> {
    let mut buf = Vec::new();
    loop {
        let packet = reader.read_untraced()?;
        match packet {
            Packet::Data(bytes) => {
                crate::packet::sideband(bytes)?;
            }
            Packet::Flush => return out.write_all(b"0000"),
            _ => return Err(crate::invalid("invalid pack packet")),
        }
        packet.encode(&mut buf)?;
        out.write_all(&buf)?;
        buf.clear();
    }
}

impl crate::http_settings::Settings {
    /// Remote-helper protocol v2 (Git remote-curl.c:stateless_connect).
    pub fn stateless_connect(
        self,
        cwd: &Path,
        url: &[u8],
        input: &mut impl BufRead,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        let mut channel = Channel::http(cwd, url, Version::V2, false, self)?;
        relay(Reader::new(&mut channel), out, true)?;
        if channel.read(&mut [0])? != 0 {
            return Err(crate::invalid("trailing HTTP response data"));
        }
        out.flush()?;
        while !input.fill_buf()?.is_empty() {
            let mut request = Request::default();
            channel.send(|body| {
                request = relay(Reader::new(input.by_ref().take(64 << 20)), body, false)?;
                Ok(())
            })?;
            let Channel::Stateless(response, _) = &mut channel else {
                return Err(crate::invalid("expected HTTP response"));
            };
            reply(response, out, request)?;
            if channel.read(&mut [0])? != 0 {
                return Err(crate::invalid("trailing HTTP response data"));
            }
            out.write_all(b"0002")?;
            out.flush()?;
        }
        channel.finish()
    }

    /// The v2 capability listing belongs to upload-pack, not to the archive client.
    fn archive_channel(self, cwd: &Path, url: &[u8]) -> io::Result<Channel> {
        let mut channel = Channel::start(cwd, url, Version::V2, 3, self)?;
        relay(Reader::new(&mut channel), &mut io::sink(), true)?;
        if channel.read(&mut [0])? != 0 {
            return Err(crate::invalid("trailing archive discovery data"));
        }
        Ok(channel.streaming_pack())
    }

    pub fn archive<T>(
        self,
        cwd: &Path,
        url: &[u8],
        request: &[u8],
        receive: impl FnOnce(&mut dyn Read) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut channel = self.archive_channel(cwd, url)?;
        channel.send(|body| body.write_all(request))?;
        let result = receive(&mut channel)?;
        channel.finish()?;
        Ok(result)
    }

    /// Unlike upload-pack there is one request, then ACK/flush and sidebands/flush.
    pub fn stateless_archive(
        self,
        cwd: &Path,
        url: &[u8],
        input: &mut impl BufRead,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        let mut channel = self.archive_channel(cwd, url)?;
        out.write_all(b"\n")?;
        out.flush()?;
        channel.send(|body| archive_packets(input.take(64 << 20), body, true))?;
        archive_packets(&mut channel, out, false)?;
        channel.finish()?;
        out.write_all(b"0002")?;
        out.flush()
    }

    /// Download a single resource without service discovery or a Git preamble.
    pub fn download(self, cwd: &Path, url: &[u8], out: &mut impl Write) -> io::Result<()> {
        let mut input = Channel::start(cwd, url, Version::V0, 2, self)?.streaming_pack();
        // Limit decoded disk use, including resources sent with gzip.
        copy_resource(input.by_ref().take(1 << 30), out)?;
        input.finish()
    }
}

fn archive_packets(input: impl Read, out: &mut dyn Write, request: bool) -> io::Result<()> {
    let mut reader = Reader::new(input);
    let mut buf = Vec::new();
    if !request {
        let ack = reader.read_untraced()?;
        if !matches!(ack, Packet::Data(b"ACK\n" | b"ACK")) {
            return Err(crate::invalid("missing archive ACK"));
        }
        ack.encode(&mut buf)?;
        if reader.read_untraced()? != Packet::Flush {
            return Err(crate::invalid("missing archive flush"));
        }
        Packet::Flush.encode(&mut buf)?;
        out.write_all(&buf)?;
        return pack_packets(reader, out);
    }
    loop {
        let packet = reader.read_untraced()?;
        match packet {
            Packet::Data(data) if data.starts_with(b"argument ") => (),
            Packet::Flush => (),
            _ => return Err(crate::invalid("invalid archive packet")),
        }
        packet.encode(&mut buf)?;
        out.write_all(&buf)?;
        if packet == Packet::Flush {
            return Ok(());
        }
        buf.clear();
    }
}

#[test]
fn archive_packet_boundaries() -> io::Result<()> {
    let request = b"0012argument HEAD\n0000";
    let response = b"0008ACK\n00000009\x01data0000";
    for (bytes, sending) in [(request.as_slice(), true), (response.as_slice(), false)] {
        let mut copied = Vec::new();
        archive_packets(bytes, &mut copied, sending)?;
        assert_eq!(copied, bytes);
        for end in 0..bytes.len() {
            assert!(archive_packets(&bytes[..end], &mut io::sink(), sending).is_err());
        }
    }
    for malformed in
        [b"0009NACK\n00000000".as_slice(), b"0008ACK\n00010000", b"0008ACK\n00000002", b"0008ACK\n00000006\x04x0000"]
    {
        assert!(archive_packets(malformed, &mut io::sink(), false).is_err());
    }
    assert!(archive_packets(b"0002".as_slice(), &mut io::sink(), true).is_err());
    Ok(())
}

// A short pipe read is not a disk write boundary. Coalesce decoded chunks so
// the same resource reaches the same staging writes regardless of HTTP framing.
fn copy_resource(mut input: impl Read, out: &mut impl Write) -> io::Result<()> {
    const BLOCK: usize = 64 << 10;
    let mut bytes = Vec::with_capacity(BLOCK);
    loop {
        bytes.clear();
        input.by_ref().take(BLOCK as u64).read_to_end(&mut bytes)?;
        out.write_all(&bytes)?;
        if bytes.len() < BLOCK {
            return out.flush();
        }
    }
}

#[test]
fn fragmented_resource_retries_the_same_writes() -> io::Result<()> {
    #[derive(Default)]
    struct Stage {
        writes: Vec<usize>,
        fail: usize,
        bytes: Vec<u8>,
    }
    impl Write for Stage {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.writes.push(buf.len());
            if self.writes.len() == self.fail {
                return Err(io::ErrorKind::Other.into());
            }
            self.bytes.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            if self.fail == 4 { Err(io::ErrorKind::Other.into()) } else { Ok(()) }
        }
    }
    let data = vec![42; 131_075];
    for split in [1, 8191, 65_536, data.len()] {
        let (a, b) = data.split_at(split);
        for fail in 1..=3 {
            let mut stage = Stage { fail, ..Default::default() };
            assert!(copy_resource(a.chain(b), &mut stage).is_err());
            assert_eq!(stage.writes, [65_536, 65_536, 3][..fail]);
        }
        let mut delayed = Stage { fail: 4, ..Default::default() };
        assert!(copy_resource(a.chain(b), &mut delayed).is_err());
        let mut retry = Stage::default();
        copy_resource(a.chain(b), &mut retry)?;
        assert_eq!(retry.writes, [65_536, 65_536, 3]);
        assert_eq!(retry.bytes, data);
    }
    Ok(())
}

#[test]
fn stateless_metadata_budget() -> io::Result<()> {
    let pack = b"0006\x01P0008\x01ACK0000";
    for (arguments, section) in
        [(b"0001".as_slice(), b"000dpackfile\n".as_slice()), (b"00010011sideband-all\n", b"0005\x02000e\x01packfile\n")]
    {
        let request = [b"0011command=fetch".as_slice(), arguments, b"0000"].concat();
        let fetch = relay(Reader::new(request.as_slice()), &mut io::sink(), false)?;
        let response = [section, pack, b"0000"].concat();
        let mut wire = response.as_slice().take(section.len() as u64 + 3);
        let mut copied = Vec::new();
        reply(&mut wire, &mut copied, fetch)?;
        assert_eq!(copied, [section, pack].concat());
        assert_eq!(wire.limit(), 3);
        assert!(reply(&mut wire, &mut copied, Request::default()).is_err());
    }
    // Neither a different command nor a data line inside a section starts a pack.
    for (fetch, prefix) in [(false, b"".as_slice()), (true, b"0008NAK\n")] {
        let data = [prefix, b"000cpackfile", pack].concat();
        let mut wire = data.as_slice().take(prefix.len() as u64 + 12);
        assert!(reply(&mut wire, &mut io::sink(), Request { fetch, banded: false }).is_err());
    }
    Ok(())
}

#[test]
fn stateless_packets() -> io::Result<()> {
    let mut out = Vec::new();
    let mut input = b"000eversion 2\n00000001".as_slice();
    relay(Reader::new(&mut input), &mut out, true)?;
    assert_eq!(out, b"\n000eversion 2\n0000");
    assert_eq!(input, b"0001");
    for bad in [b"0002".as_slice(), b"0005x", b"0006x"] {
        assert!(relay(Reader::new(bad), &mut io::sink(), false).is_err());
    }
    assert!(relay(Reader::new(b"0000".as_slice()), &mut io::sink(), true).is_err());
    Ok(())
}

impl Read for Upload {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.output.read(out)
    }
}
impl Read for Channel {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Stream(child) => child.read(out),
            Self::Rpc(input) if input.limit() == 0 => Err(crate::invalid("helper metadata too large")),
            Self::Rpc(input) => input.read(out),
            Self::Stateless(response, _) if response.limit() == 0 => Err(crate::invalid("HTTP metadata too large")),
            Self::Stateless(response, _) => response.read(out),
        }
    }
}
impl Channel {
    pub(super) fn http(
        cwd: &Path,
        url: &[u8],
        version: Version,
        push: bool,
        settings: crate::http_settings::Settings,
    ) -> io::Result<Self> {
        Self::start(cwd, url, version, u8::from(push), settings)
    }

    fn start(
        cwd: &Path,
        url: &[u8],
        version: Version,
        service: u8,
        settings: crate::http_settings::Settings,
    ) -> io::Result<Self> {
        let helper = env::current_exe()?.canonicalize()?.with_file_name("fori-http");
        if !helper.is_file() {
            return Err(unsupported("HTTP transport helper is not installed"));
        }
        let mut command = Command::new(helper);
        command.current_dir(cwd);
        let mut child = Upload::spawn(command)?;
        let protocol = match version {
            Version::V0 => 0,
            Version::V1 => 1,
            Version::V2 => 2,
        };
        child.input.write_all(&[service, protocol])?;
        settings.send(&mut child.input)?;
        let mut frame = Frames(&mut child.input);
        frame.write_all(url)?;
        frame.end()?;
        let mut login = settings.credentials;
        start_response(&mut child, &mut login)?;
        // Bound aggregate advertisements, negotiation, shallow IDs and
        // push reports. Replaying a request does not reset this allowance.
        Ok(Self::Stateless(Entity::new(child).take(64 << 20), login))
    }

    pub(super) fn streaming_pack(mut self) -> Self {
        match &mut self {
            Self::Stateless(input, _) => input.set_limit(u64::MAX),
            Self::Rpc(input) => input.set_limit(u64::MAX),
            Self::Stream(_) => (),
        }
        self
    }

    pub(super) fn request(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.send(|out| out.write_all(bytes))?;
        crate::packet::sent(bytes);
        Ok(())
    }

    pub(super) fn send(&mut self, write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> io::Result<()> {
        match self {
            Self::Stream(child) => write(&mut child.input),
            Self::Rpc(input) => write(&mut input.get_mut().input),
            Self::Stateless(response, login) => {
                let response = response.get_mut();
                response.next_response()?;
                let mut body = Frames(&mut response.inner_mut().input);
                write(&mut body)?;
                body.end()?;
                start_response(response.inner_mut(), login)
            }
        }
    }

    pub(super) fn finish(self) -> io::Result<()> {
        match self {
            Self::Stream(child) => child.finish(),
            Self::Rpc(input) => input.into_inner().finish(),
            Self::Stateless(response, _) => {
                let mut response = response.into_inner();
                response.next_response()?;
                response.into_inner().finish()
            }
        }
    }
}
