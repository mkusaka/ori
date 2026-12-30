//! Choose the hash before decoding any remote IDs, even outside a repository.
use crate::{
    invalid,
    packet::{Packet, Reader},
    process::Upload,
    protocol::{self, Advertisement, Reference},
    unsupported,
};
use fori_core::{Format, HashKind, Id};
use std::io;
use std::io::{BufReader, Read, Write};

#[path = "http/channel.rs"]
mod channel;
use channel::Channel;
pub use channel::HttpRefs;
mod fetch;
mod object_info;
pub mod push;
pub use fetch::{Pack, Progress};

/// Required options shared by batch push and snapshot export helpers.
pub struct HelperPushOptions<'a> {
    pub force_if_includes: bool,
    pub values: &'a [&'a [u8]],
}

/// Negotiate values with an export helper before dispatching its stream.
pub type ExportOptions = fn(&mut Upload, bool, HelperPushOptions<'_>) -> fori_core::Result<()>;

#[derive(Default)]
struct Capabilities {
    format: Option<Format>,
    list: bool,
    object_info: bool,
    fetch: bool,
    wait_for_done: bool,
    ref_in_want: bool,
    diagnostics: push::Diagnostics,
    bundle_uri: bool,
    sideband_all: bool,
    packfile_uris: bool,
    uri_origin: Option<Box<[u8]>>,
    depth: bool,
    relative: bool,
    since: bool,
    exclude: bool,
    filter: bool,
    sideband: bool,
    small_sideband: bool,
    multi_ack: bool,
    detailed: bool,
    agent: bool,
    no_done: bool,
    no_progress: bool,
    progress: Option<bool>,
    local_progress: bool,
    thin: bool,
    ofs_delta: bool,
    include_tag: bool,
    export: Option<push::Export>,
    export_options: Option<(bool, ExportOptions)>,
    report: bool,
    report_v2: bool,
    push_options: bool,
    push_nonce: Option<Vec<u8>>,
    quiet: bool,
    unadvertised: bool,
    atomic: bool,
    delete: bool,
    unborn: bool,
    symrefs: std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
    client_sid: Option<&'static str>,
    server_option: bool,
    accepted_promisors: Box<[u8]>,
    options: Vec<u8>,
}

const AGENT: &[u8] = concat!("agent=fori/", env!("CARGO_PKG_VERSION")).as_bytes();

#[derive(Clone, Copy, PartialEq, Eq)]
enum Command {
    List,
    Fetch,
    ObjectInfo,
    BundleUri,
}

impl Capabilities {
    fn header(&self, command: Command) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        // Git connect.c sends bundle-uri after capabilities, unlike the other commands.
        match command {
            Command::List => Packet::Data(b"command=ls-refs\n").encode(&mut out)?,
            Command::Fetch => Packet::Data(b"command=fetch").encode(&mut out)?,
            Command::ObjectInfo => Packet::Data(b"command=object-info").encode(&mut out)?,
            Command::BundleUri => (),
        }
        if self.agent {
            Packet::Data(AGENT).encode(&mut out)?;
        }
        if matches!(command, Command::Fetch | Command::ObjectInfo) {
            if let Some(sid) = self.client_sid {
                Packet::Data(format!("session-id={sid}").as_bytes()).encode(&mut out)?;
            }
            out.extend_from_slice(&self.options);
        }
        if let Some(format) = self.format {
            Packet::Data(format!("object-format={}", format.name()).as_bytes()).encode(&mut out)?;
        }
        if matches!(command, Command::List | Command::Fetch) && !self.accepted_promisors.is_empty() {
            Packet::Data(&[b"promisor-remote=".as_slice(), &self.accepted_promisors].concat()).encode(&mut out)?;
        }
        match command {
            Command::List => out.extend_from_slice(&self.options),
            Command::BundleUri => Packet::Data(b"command=bundle-uri\n").encode(&mut out)?,
            _ => (),
        }
        Packet::Delimiter.encode(&mut out)?;
        Ok(out)
    }

    fn record(&mut self, line: &[u8]) -> io::Result<()> {
        let cap = protocol::capability(line)?;
        let value = cap.value.unwrap_or_default();
        match cap.key {
            b"object-format" => {
                let format = Format::from_name(value).ok_or_else(|| unsupported("remote object format"))?;
                if self.format.replace(format).is_some() {
                    return Err(invalid("duplicate object format"));
                }
            }
            b"session-id" => {
                self.client_sid = fori_core::trace::advertised_sid();
                if let Ok(id) = std::str::from_utf8(value) {
                    fori_core::trace::data("transfer", "server-sid", id);
                }
            }
            b"server-option" => self.server_option = true,
            b"object-info" => self.object_info = true,
            b"bundle-uri" => self.bundle_uri = true,
            b"fetch" => {
                self.fetch = true;
                let mut features = value.split(|&b| b == b' ');
                self.sideband_all = features.clone().any(|f| f == b"sideband-all");
                self.packfile_uris = self.sideband_all && features.any(|f| f == b"packfile-uris");
                self.ref_in_want = value.split(|&b| b == b' ').any(|feature| feature == b"ref-in-want");
                self.wait_for_done = value.split(|&b| b == b' ').any(|feature| feature == b"wait-for-done");
                self.depth = value.split(|&b| b == b' ').any(|feature| feature == b"shallow");
                self.filter = value.split(|&b| b == b' ').any(|feature| feature == b"filter");
            }
            b"shallow" => self.depth = true,
            b"deepen-relative" => self.relative = true,
            b"deepen-since" => self.since = true,
            b"deepen-not" => self.exclude = true,
            b"filter" => self.filter = true,
            b"report-status" => self.report = true,
            b"report-status-v2" => self.report_v2 = true,
            b"push-options" => self.push_options = true,
            b"push-cert" => {
                if self.push_nonce.replace(value.to_vec()).is_some() {
                    return Err(invalid("duplicate push certificate capability"));
                }
            }
            b"quiet" => self.quiet = true,
            b"allow-tip-sha1-in-want" | b"allow-reachable-sha1-in-want" => self.unadvertised = true,
            b"atomic" => self.atomic = true,
            b"delete-refs" => self.delete = true,
            b"side-band-64k" => self.sideband = true,
            b"side-band" => self.small_sideband = true,
            b"multi_ack" => self.multi_ack = true,
            b"multi_ack_detailed" => self.detailed = true,
            b"agent" => self.agent = true,
            b"no-done" => self.no_done = true,
            b"no-progress" => self.no_progress = true,
            b"thin-pack" => self.thin = true,
            b"ofs-delta" => self.ofs_delta = true,
            b"include-tag" => self.include_tag = true,
            b"ls-refs" => {
                self.list = true;
                self.unborn = value.split(|&c| c == b' ').any(|feature| feature == b"unborn");
            }
            b"symref" => {
                let mut fields = value.splitn(2, |&b| b == b':');
                if let (Some(name), Some(target)) = (fields.next(), fields.next()) {
                    check_name(name)?;
                    check_name(target)?;
                    self.symrefs.insert(name.to_vec(), target.to_vec());
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[test]
fn metadata_headers_use_only_negotiated_fields() -> io::Result<()> {
    let mut caps = Capabilities::default();
    assert_eq!(caps.header(Command::ObjectInfo)?, b"0017command=object-info0001");
    caps.record(b"agent=peer/1")?;
    caps.record(b"object-format=sha256")?;
    caps.client_sid = Some("local");
    caps.accepted_promisors = b"trusted".as_slice().into();
    Packet::Data(b"server-option=first").encode(&mut caps.options)?;
    for (command, fields) in [
        (
            Command::ObjectInfo,
            vec![
                b"command=object-info".as_slice(),
                AGENT,
                b"session-id=local",
                b"server-option=first",
                b"object-format=sha256",
            ],
        ),
        (Command::BundleUri, vec![AGENT, b"object-format=sha256", b"command=bundle-uri\n"]),
    ] {
        let mut expected = Vec::new();
        for field in fields {
            Packet::Data(field).encode(&mut expected)?;
        }
        Packet::Delimiter.encode(&mut expected)?;
        assert_eq!(caps.header(command)?, expected);
    }
    Ok(())
}

enum Greeting {
    V2 { prefixes: Vec<u8>, promisors: Vec<u8> },
    Legacy(Option<Vec<u8>>),
}

pub struct Negotiated {
    upload: Channel,
    caps: Capabilities,
    greeting: Greeting,
}

fn remote_error(bytes: &[u8]) -> io::Error {
    let text = String::from_utf8_lossy(bytes.strip_suffix(b"\n").unwrap_or(bytes));
    let text: String = text.chars().map(|c| if c.is_control() { '?' } else { c }).collect();
    io::Error::new(io::ErrorKind::InvalidData, fori_core::Error::invalid(format!("remote error: {text}")))
}

fn line<R: Read>(reader: &mut Reader<R>) -> io::Result<Option<&[u8]>> {
    match reader.read()? {
        Packet::Data(bytes) if let Some(message) = bytes.strip_prefix(b"ERR ") => Err(remote_error(message)),
        Packet::Data(bytes) => Ok(Some(bytes.strip_suffix(b"\n").unwrap_or(bytes))),
        Packet::Flush => Ok(None),
        _ => Err(invalid("unexpected marker in advertisement")),
    }
}

// Only stateless-connect adds 0002 after a response flush, never after discovery.
fn response_end(input: &mut impl Read) -> io::Result<()> {
    let mut marker = [0; 4];
    input.read_exact(&mut marker)?;
    if &marker != b"0002" {
        return Err(invalid("expected helper response-end packet"));
    }
    Ok(())
}

impl Channel {
    fn end_response(&mut self) -> io::Result<()> {
        if matches!(self, Self::Rpc(_)) {
            response_end(self)?;
        }
        Ok(())
    }

    // Read through the same buffer: the last row, flush and marker often arrive together.
    fn end_buffered(reader: Reader<BufReader<&mut Self>>) -> io::Result<()> {
        let mut input = reader.into_inner();
        if matches!(input.get_ref(), Self::Rpc(_)) {
            response_end(&mut input)?;
            if !input.buffer().is_empty() {
                return Err(invalid("trailing helper response data"));
            }
        }
        Ok(())
    }
}

fn discover<R: Read>(reader: &mut Reader<R>) -> io::Result<(Capabilities, Greeting)> {
    let mut caps = Capabilities::default();
    let greeting = line(reader)?;
    let version = match greeting {
        Some(b"version 2") => "2",
        Some(b"version 1") => "1",
        _ => "0",
    };
    fori_core::trace::data("transfer", "negotiated-version", version);
    let first = match greeting {
        Some(b"version 2") => {
            let mut promisors = Vec::new();
            while let Some(bytes) = line(reader).map_err(|err| {
                if err.kind() == io::ErrorKind::UnexpectedEof {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        fori_core::Error::invalid("expected flush after capabilities"),
                    )
                } else {
                    err
                }
            })? {
                if let Some(value) = bytes.strip_prefix(b"promisor-remote=") {
                    promisors = value.to_vec();
                } else {
                    caps.record(bytes)?;
                }
            }
            return Ok((caps, Greeting::V2 { prefixes: Vec::new(), promisors }));
        }
        Some(b"version 1") => line(reader)?,
        first => first,
    };
    if let Some(words) = first.and_then(|bytes| bytes.splitn(2, |&b| b == 0).nth(1)) {
        for word in words.split(|&b| b == b' ').filter(|w| !w.is_empty()) {
            caps.record(word)?;
        }
    }
    Ok((caps, Greeting::Legacy(first.map(<[u8]>::to_vec))))
}

impl Negotiated {
    /// A helper that advertised no destination refs. Keep native push planning and hooks.
    pub fn empty_export(upload: Upload, format: Format, export: push::Export) -> Self {
        Self {
            upload: Channel::Stream(upload),
            caps: Capabilities { format: Some(format), report: true, export: Some(export), ..Default::default() },
            greeting: Greeting::Legacy(None),
        }
    }

    pub fn with_export_options(mut self, quote_high: bool, send: ExportOptions) -> Self {
        if self.caps.export.is_some() {
            self.caps.export_options = Some((quote_high, send));
        }
        self
    }

    pub fn start(mut upload: Upload) -> io::Result<Self> {
        // Keep read-ahead with the stream when switching packet readers or entering the pack.
        upload.output = Box::new(BufReader::new(upload.output));
        Self::begin(Channel::Stream(upload))
    }

    /// A third-party helper that accepted stateless-connect git-upload-pack.
    pub fn stateless(upload: Upload) -> io::Result<Self> {
        let peer = Self::begin(Channel::Rpc(upload.take(64 << 20)))?;
        if !peer.is_v2() {
            return Err(invalid("stateless-connect requires protocol v2"));
        }
        Ok(peer)
    }

    pub fn http(
        cwd: &std::path::Path,
        url: &[u8],
        version: crate::process::Version,
        push: bool,
        settings: crate::http_settings::Settings,
    ) -> io::Result<Self> {
        let channel = Channel::http(cwd, url, version, push, settings)?;
        // The HTTP helper already reads the v2 upload preamble under
        // "git"; the command's own read retains its identity. For legacy
        // discovery the version line is parsed here, not in the helper.
        if !push && matches!(version, crate::process::Version::V2) {
            Self::begin(channel)
        } else {
            fori_core::trace::with_packet_identity("git", || Self::begin(channel))
        }
    }

    fn begin(mut upload: Channel) -> io::Result<Self> {
        let (caps, greeting) = discover(&mut Reader::new(&mut upload))?;
        Ok(Self { upload, caps, greeting })
    }

    pub fn enable_packfile_uris(&mut self, origin: &[u8]) {
        if self.is_v2() && self.caps.packfile_uris && matches!(self.upload, Channel::Stateless(..)) {
            self.caps.uri_origin = Some(origin.into());
        }
    }

    /// Forced server counters and quiet local indexing are independent in fetch-pack.
    pub fn set_progress(&mut self, progress: bool, quiet: bool) {
        self.caps.progress = Some(progress);
        self.caps.local_progress = progress && !quiet;
    }

    pub fn set_diagnostics(&mut self, style: push::Diagnostics) {
        self.caps.diagnostics = style;
    }

    pub fn http_v2(&self) -> bool {
        matches!(self.upload, Channel::Stateless(..)) && self.is_v2()
    }

    pub fn is_v2(&self) -> bool {
        matches!(self.greeting, Greeting::V2 { .. })
    }

    /// A v2 ls-refs filter. Legacy peers have already advertised their refs.
    pub fn ref_prefix(&mut self, prefix: &[u8]) -> io::Result<()> {
        if let Greeting::V2 { prefixes, .. } = &mut self.greeting {
            Packet::Data(&[b"ref-prefix ", prefix, b"\n"].concat()).encode(prefixes)?;
        }
        Ok(())
    }

    /// Only acknowledge simple names already trusted by the caller. Never echo URLs or tokens.
    pub fn accept_promisors(&mut self, mut trusted: impl FnMut(&str, &[u8], Option<&[u8]>) -> bool) -> io::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        let Greeting::V2 { promisors, .. } = &self.greeting else { return Ok(()) };
        let mut reply = Vec::new();
        for item in promisors.split(|&b| b == b';') {
            let mut fields = item.split(|&b| b == b',');
            let Some(name) = fields.next().and_then(|s| s.strip_prefix(b"name=")) else { continue };
            let Some(url) = fields.next().and_then(|s| s.strip_prefix(b"url=")) else { continue };
            if name.is_empty() || !name.iter().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(b)) {
                continue;
            }
            let Ok(url) = crate::endpoint::decode(url) else { continue };
            let filter = fields.find_map(|field| field.strip_prefix(b"partialCloneFilter="));
            let filter = filter.and_then(|s| crate::endpoint::decode(s).ok());
            if trusted(
                std::str::from_utf8(name).map_err(io::Error::other)?,
                url.as_bytes(),
                filter.as_deref().map(OsStrExt::as_bytes),
            ) {
                reply.push(name);
            }
        }
        self.caps.accepted_promisors = reply.join(&b';').into_boxed_slice();
        Ok(())
    }

    /// Encode the ordered options once for ls-refs and every fetch round.
    pub fn server_options(&mut self, values: &[&[u8]]) -> io::Result<()> {
        if !self.is_v2() || !self.caps.server_option {
            return Err(invalid("server doesn't support 'server-option'"));
        }
        let mut options = Vec::new();
        for value in values {
            Packet::Data(&[b"server-option=", *value].concat()).encode(&mut options)?;
        }
        self.caps.options.extend(options);
        Ok(())
    }

    pub fn format(&self) -> Format {
        self.caps.format.unwrap_or(Format::Sha1)
    }

    /// V2 has no pending ref advertisement. A client asking only for
    /// explicit object IDs need not issue an empty ls-refs round trip.
    pub fn by_id<H: HashKind>(self) -> io::Result<Session<H>> {
        if !self.is_v2() || self.format() != H::FORMAT {
            return Err(invalid("incompatible direct fetch session"));
        }
        Ok(self.into_session(Vec::new()))
    }

    pub fn list<H: HashKind>(
        mut self,
        mut emit: impl FnMut(Reference<'_, H>) -> io::Result<()>,
    ) -> io::Result<Session<H>> {
        if self.format() != H::FORMAT {
            return Err(invalid("remote uses a different object format"));
        }
        if let Greeting::V2 { prefixes, .. } = &self.greeting {
            // Direct negotiation and object-info do not issue ls-refs.
            if !self.caps.list {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    fori_core::Error::invalid("server doesn't support 'ls-refs'"),
                ));
            }
            let header = self.caps.header(Command::List)?;
            self.upload.request(&protocol::ls_refs_with(header, self.caps.unborn, prefixes)?)?;
        }
        let input = match &mut self.upload {
            Channel::Stream(_) => BufReader::with_capacity(0, &mut self.upload),
            _ => BufReader::new(&mut self.upload),
        };
        let mut reader = Reader::new(input);
        let mut shallow = Vec::new();
        let mut advertised = std::collections::HashSet::new();
        match self.greeting {
            Greeting::V2 { .. } => {
                while let Some(bytes) = line(&mut reader)? {
                    let item = protocol::reference(bytes)?;
                    check_name(item.name)?;
                    if let Some(target) = item.symref {
                        check_name(target)?;
                    }
                    advertised.extend(item.id);
                    emit(item)?;
                }
            }
            Greeting::Legacy(Some(ref first)) => {
                let mut next = Some(first.as_slice());
                while let Some(bytes) = next {
                    match protocol::advertise::<H>(bytes)? {
                        Advertisement::Reference { id, name, .. } => {
                            check_name(name)?;
                            if !(id.is_null() && name == b"capabilities^{}") {
                                advertised.insert(id);
                                let symref = self.caps.symrefs.get(name).map(Vec::as_slice);
                                emit(Reference { name, id: Some(id), symref, peeled: None })?;
                            }
                        }
                        Advertisement::Shallow(id) => shallow.push(id),
                        _ => return Err(invalid("misplaced protocol version")),
                    }
                    next = line(&mut reader)?;
                }
            }
            Greeting::Legacy(None) => {}
        }
        Channel::end_buffered(reader)?;
        let mut session = self.into_session(shallow);
        session.advertised = advertised;
        Ok(session)
    }

    fn into_session<H: HashKind>(mut self, shallow: Vec<Id<H>>) -> Session<H> {
        let uri_origin = self.caps.uri_origin.take().map(Vec::from);
        let sideband_all = self.caps.sideband_all;
        let progress = self.caps.progress;
        Session {
            certificate: None,
            upload: self.upload,
            caps: Box::new(self.caps),
            legacy: !matches!(self.greeting, Greeting::V2 { .. }),
            sent_haves: false,
            stateful_common: None,
            pack: protocol::PackOptions { progress, sideband_all, uri_origin, ..Default::default() },
            advertised: Default::default(),
            shallow,
        }
    }
}

fn check_name(name: &[u8]) -> io::Result<()> {
    if name.is_empty() || name.iter().any(|b| b.is_ascii_control() || *b == b' ') {
        return Err(invalid("bad remote name"));
    }
    Ok(())
}

pub struct Session<H: HashKind> {
    certificate: Option<Vec<u8>>,
    upload: Channel,
    caps: Box<Capabilities>,
    legacy: bool,
    sent_haves: bool,
    stateful_common: Option<std::collections::HashSet<Id<H>>>,
    pack: protocol::PackOptions,
    pub shallow: Vec<Id<H>>,
    advertised: std::collections::HashSet<Id<H>>,
}

impl<H: HashKind> Session<H> {
    /// A bundle list is metadata, never a pack stream. Return individual
    /// key=value lines, without interpreting URLs or opening resources.
    pub fn advertised_bundles(&mut self) -> io::Result<Vec<Vec<u8>>> {
        if self.legacy || !self.caps.bundle_uri {
            return Ok(Vec::new());
        }
        let mut request = self.caps.header(Command::BundleUri)?;
        Packet::Flush.encode(&mut request)?;
        self.upload.request(&request)?;
        let mut reader = Reader::new(&mut self.upload);
        let mut lines = Vec::new();
        let mut remaining = 1usize << 20;
        while let Some(bytes) = line(&mut reader)? {
            remaining = remaining.checked_sub(bytes.len()).ok_or_else(|| invalid("oversized bundle list"))?;
            if lines.len() >= 256 || bytes.iter().any(u8::is_ascii_control) {
                return Err(invalid("invalid bundle advertisement"));
            }
            lines.push(bytes.to_vec());
        }
        self.upload.end_response()?;
        Ok(lines)
    }

    pub fn is_helper_export(&self) -> bool {
        self.caps.export.is_some()
    }

    pub fn supports_export_options(&self) -> bool {
        self.caps.export_options.is_some()
    }

    /// These are helper commands, not receive-pack push-options packets.
    pub fn prepare_export_options(&mut self, options: HelperPushOptions<'_>) -> fori_core::Result<()> {
        let (Channel::Stream(upload), Some((quote_high, send))) = (&mut self.upload, self.caps.export_options.take())
        else {
            return Err(fori_core::Error::unsupported("helper export options"));
        };
        send(upload, quote_high, options)
    }

    pub fn http_legacy(&self) -> bool {
        self.legacy && matches!(self.upload, Channel::Stateless(..))
    }

    pub fn accepted_promisors(&self) -> &[u8] {
        &self.caps.accepted_promisors
    }

    pub fn allows_unadvertised(&self) -> bool {
        !self.legacy || self.caps.unadvertised
    }

    pub fn finish(mut self) -> io::Result<()> {
        if self.legacy
            && let Channel::Stream(child) = &mut self.upload
        {
            if self.caps.export.is_some() {
                child.end_helper()?;
                return self.upload.finish();
            }
            child.input.write_all(b"0000")?;
            crate::packet::sent(b"0000");
            child.drain_flush()?;
        }
        self.upload.finish()
    }
}
