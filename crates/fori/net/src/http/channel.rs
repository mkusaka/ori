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

/// A remote helper answers repeated list requests from the same discovery.
#[derive(Default)]
pub struct HttpRefs {
    format: Option<fori_core::Format>,
    lines: Vec<u8>,
    pending: Option<(Channel, Vec<u8>)>,
}

#[derive(Clone, Copy, PartialEq)]
enum ListingStage {
    First,
    Refs,
    Shallow,
}

impl HttpRefs {
    pub fn write(&self, out: &mut dyn Write, object_format: bool) -> io::Result<()> {
        if object_format && let Some(format) = self.format {
            writeln!(out, ":object-format {}", format.name())?;
        }
        out.write_all(&self.lines)?;
        out.write_all(b"\n")
    }

    pub fn legacy(&self) -> bool {
        self.format.is_some()
    }

    pub fn finish(self) -> io::Result<()> {
        if let Some((channel, _)) = self.pending {
            channel.finish()?;
        }
        Ok(())
    }

    /// The private service selector is separate from the caller's packet stream.
    pub fn connect(
        self,
        archive: bool,
        verbose: bool,
        family: crate::http_settings::IpFamily,
        input: &mut impl BufRead,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        let Some((mut channel, greeting)) = self.pending else {
            return Err(crate::invalid("expected protocol v2 discovery"));
        };
        out.write_all(if archive { b"\n" } else { &greeting })?;
        drop(greeting);
        out.flush()?;
        if !archive && input.fill_buf()?.is_empty() {
            return channel.finish();
        }
        let Channel::Stateless(response, _) = &mut channel else {
            return Err(crate::invalid("expected HTTP response"));
        };
        // Options can change after list. Select the family again before the first POST.
        let selector = (if archive { 3 } else { 0 }) | ((family as u8) << 4) | (u8::from(verbose) << 7);
        response.get_mut().inner_mut().input.write_all(&[selector])?;
        if archive {
            let mut channel = channel.streaming_pack();
            channel.send(|body| archive_packets(input.take(64 << 20), body, true))?;
            archive_packets(&mut channel, out, false)?;
            channel.finish()?;
            out.write_all(b"0002")?;
            return out.flush();
        }
        channel.relay_requests(input, out)
    }

    fn record<H: fori_core::HashKind>(
        &mut self,
        line: &[u8],
        caps: &mut super::Capabilities,
        stage: ListingStage,
        include: fn(&[u8]) -> bool,
    ) -> io::Result<ListingStage> {
        use crate::protocol::{Advertisement, advertise};
        let (id, name, capabilities) = match advertise::<H>(line)? {
            Advertisement::Reference { .. } if stage == ListingStage::Shallow => {
                return Err(crate::invalid("unexpected reference after advertisement"));
            }
            Advertisement::Reference { id, name, capabilities } => (id, name, capabilities),
            Advertisement::Shallow(_) => return Ok(ListingStage::Shallow),
            _ => return Err(crate::invalid("unexpected version in advertisement")),
        };
        super::check_name(name)?;
        if !capabilities.is_empty() {
            if stage != ListingStage::First {
                return Err(crate::invalid("misplaced capabilities"));
            }
            for word in capabilities.split(|&b| b == b' ') {
                if word.starts_with(b"symref=") || word.starts_with(b"object-format=") {
                    caps.record(word)?;
                }
            }
            if caps.format.is_some_and(|format| format != H::FORMAT) {
                return Err(crate::invalid("inconsistent object format"));
            }
        }
        if name == b"capabilities^{}" {
            if !id.is_null() || stage != ListingStage::First {
                return Err(crate::invalid("unexpected capabilities sentinel"));
            }
            return Ok(ListingStage::Shallow);
        }
        // A filtered first ref still carries the format and symbolic target capabilities.
        if !include(name) {
            return Ok(ListingStage::Refs);
        }
        let target = caps.symrefs.get(name);
        let hex = id.hex();
        let value = target.map_or(hex.as_bytes(), Vec::as_slice);
        // Repeated symbolic targets must not expand a bounded advertisement without limit.
        if self.lines.len() + value.len() + name.len() + 3 > 64 << 20 {
            return Err(crate::invalid("HTTP ref listing too large"));
        }
        if target.is_some() {
            self.lines.push(b'@');
        }
        self.lines.extend_from_slice(value);
        self.lines.push(b' ');
        self.lines.extend_from_slice(name);
        self.lines.push(b'\n');
        Ok(ListingStage::Refs)
    }
}

// The worker has already verified the smart HTTP preamble. A legacy server
// declines stateless-connect; malformed discovery is not a fallback signal.
fn discovery(reader: Reader<impl Read>, out: &mut dyn Write) -> io::Result<HttpRefs> {
    discover_refs(reader, out, |_| true)
}

fn discover_refs(
    mut reader: Reader<impl Read>,
    out: &mut dyn Write,
    include: fn(&[u8]) -> bool,
) -> io::Result<HttpRefs> {
    use fori_core::{Format, Sha1, Sha256};

    let first = reader.read_untraced()?;
    if matches!(first, Packet::Data(b"version 2\n" | b"version 2")) {
        let mut buf = vec![b'\n'];
        first.encode(&mut buf)?;
        loop {
            let packet = reader.read_untraced()?;
            match packet {
                Packet::Data(line) => {
                    crate::protocol::capability(line)?;
                }
                Packet::Flush => (),
                _ => return Err(crate::invalid("invalid capability packet")),
            }
            packet.encode(&mut buf)?;
            out.write_all(&buf)?;
            if packet == Packet::Flush {
                return Ok(HttpRefs::default());
            }
            buf.clear();
        }
    }
    let mut packet = match first {
        Packet::Data(b"version 1\n" | b"version 1") => reader.read_untraced()?,
        packet => packet,
    };
    let format = match packet {
        Packet::Data(line) if line.iter().position(|&b| b == b' ') == Some(64) => Format::Sha256,
        _ => Format::Sha1,
    };
    let mut refs = HttpRefs { format: Some(format), ..HttpRefs::default() };
    let mut caps = super::Capabilities::default();
    let mut stage = ListingStage::First;
    while let Packet::Data(line) = packet {
        stage = match format {
            Format::Sha256 => refs.record::<Sha256>(line, &mut caps, stage, include)?,
            Format::Sha1 => refs.record::<Sha1>(line, &mut caps, stage, include)?,
        };
        packet = reader.read_untraced()?;
    }
    if packet != Packet::Flush {
        return Err(crate::invalid("missing advertisement flush"));
    }
    Ok(refs)
}

// Only the helper may emit the response-end packet between HTTP entities.
fn relay(mut reader: Reader<impl Read>, out: &mut dyn Write) -> io::Result<Request> {
    let mut buf = Vec::new();
    let mut request = Request::default();
    let mut arguments = false;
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
    pub fn list_refs(self, cwd: &Path, url: &[u8], version: Version) -> io::Result<HttpRefs> {
        let service = if matches!(version, Version::V2) { 4 } else { 0 };
        let mut channel = Channel::start(cwd, url, version, service, self)?;
        let mut greeting = Vec::new();
        let mut refs = discovery(Reader::new(&mut channel), &mut greeting)?;
        if channel.read(&mut [0])? != 0 {
            return Err(crate::invalid("trailing HTTP response data"));
        }
        if refs.legacy() {
            channel.finish()?;
        } else if service == 4 {
            refs.pending = Some((channel, greeting));
        } else {
            return Err(crate::invalid("unexpected protocol version"));
        }
        Ok(refs)
    }

    /// Discover receive-pack refs only. No request body or update is sent.
    pub fn list_for_push(
        self,
        cwd: &Path,
        url: &[u8],
        version: Version,
        include: fn(&[u8]) -> bool,
    ) -> io::Result<HttpRefs> {
        let version = match version {
            Version::V2 => Version::V0,
            other => other,
        };
        let mut channel = Channel::http(cwd, url, version, true, self)?;
        let refs = discover_refs(Reader::new(&mut channel), &mut io::sink(), include)?;
        channel.finish()?;
        if !refs.legacy() {
            return Err(crate::invalid("unexpected receive-pack version"));
        }
        Ok(refs)
    }
}

impl Channel {
    fn relay_requests(mut self, input: &mut impl BufRead, out: &mut dyn Write) -> io::Result<()> {
        while !input.fill_buf()?.is_empty() {
            let mut request = Request::default();
            self.send(|body| {
                request = relay(Reader::new(input.by_ref().take(64 << 20)), body)?;
                Ok(())
            })?;
            let Channel::Stateless(response, _) = &mut self else {
                return Err(crate::invalid("expected HTTP response"));
            };
            reply(response, out, request)?;
            if self.read(&mut [0])? != 0 {
                return Err(crate::invalid("trailing HTTP response data"));
            }
            out.write_all(b"0002")?;
            out.flush()?;
        }
        self.finish()
    }
}

impl crate::http_settings::Settings {
    pub fn archive<T>(
        self,
        cwd: &Path,
        url: &[u8],
        request: &[u8],
        receive: impl FnOnce(&mut dyn Read) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut channel = Channel::start(cwd, url, Version::V2, 3, self)?;
        let refs = discovery(Reader::new(&mut channel), &mut io::sink())?;
        if channel.read(&mut [0])? != 0 {
            return Err(crate::invalid("trailing HTTP response data"));
        }
        if refs.legacy() {
            channel.finish()?;
            return Err(unsupported("stateless-connect requires protocol v2"));
        }
        let mut channel = channel.streaming_pack();
        channel.send(|body| body.write_all(request))?;
        let result = receive(&mut channel)?;
        channel.finish()?;
        Ok(result)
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
        let fetch = relay(Reader::new(request.as_slice()), &mut io::sink())?;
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
fn helper_list_keeps_only_refs() -> io::Result<()> {
    let oid = "1".repeat(40);
    let mut wire = Vec::new();
    for line in [
        format!("{oid} HEAD\0symref=HEAD:refs/heads/main\n"),
        format!("{oid} refs/heads/main\n"),
        format!("shallow {oid}\n"),
    ] {
        Packet::Data(line.as_bytes()).encode(&mut wire)?;
    }
    Packet::Flush.encode(&mut wire)?;
    let mut out = Vec::new();
    let listing = discovery(Reader::new(wire.as_slice()), &mut out)?;
    assert!(out.is_empty());
    listing.write(&mut out, true)?;
    assert_eq!(out, format!(":object-format sha1\n@refs/heads/main HEAD\n{oid} refs/heads/main\n\n").as_bytes());
    let sentinel = format!("{} capabilities^{{}}\0object-format=sha256\n", "0".repeat(64));
    wire.clear();
    Packet::Data(sentinel.as_bytes()).encode(&mut wire)?;
    Packet::Flush.encode(&mut wire)?;
    out.clear();
    discovery(Reader::new(wire.as_slice()), &mut out)?.write(&mut out, true)?;
    assert_eq!(out, b":object-format sha256\n\n");
    Ok(())
}

#[test]
fn stateless_packets() -> io::Result<()> {
    let mut out = Vec::new();
    let mut input = b"000eversion 2\n00000001".as_slice();
    assert!(!discovery(Reader::new(&mut input), &mut out)?.legacy());
    assert_eq!(out, b"\n000eversion 2\n0000");
    assert_eq!(input, b"0001");
    for bad in [b"0002".as_slice(), b"0005x", b"0006x"] {
        assert!(relay(Reader::new(bad), &mut io::sink()).is_err());
    }
    out.clear();
    assert!(discovery(Reader::new(b"0000".as_slice()), &mut out)?.legacy());
    assert!(out.is_empty());
    for bad in [b"0001".as_slice(), b"0002", b"000eversion 1\n", b"000eversion 2\n0001", b"000eversion 3\n0000"] {
        assert!(discovery(Reader::new(bad), &mut out).is_err());
        assert!(out.is_empty());
    }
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
        for (key, value) in crate::http_settings::keepalive::KEYS.into_iter().zip(settings.keep_alive) {
            if value >= 0 {
                command.env(key, value.to_string());
            } else {
                command.env_remove(key);
            }
        }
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
