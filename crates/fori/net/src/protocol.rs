use crate::{
    invalid,
    packet::{Band, Packet, sideband},
    unsupported,
};
use fori_core::{HashKind, Id};
use std::io;

fn line(b: &[u8]) -> &[u8] {
    b.strip_suffix(b"\n").unwrap_or(b)
}
fn split(b: &[u8], sep: u8) -> (&[u8], &[u8]) {
    let mut parts = b.splitn(2, |&c| c == sep);
    (parts.next().unwrap_or_default(), parts.next().unwrap_or_default())
}
fn oid<H: HashKind>(b: &[u8]) -> io::Result<Id<H>> {
    Id::from_hex(b).ok_or_else(|| invalid("bad remote object id"))
}

#[derive(Debug, PartialEq, Eq)]
pub struct Capability<'a> {
    pub key: &'a [u8],
    pub value: Option<&'a [u8]>,
}
pub fn capability(b: &[u8]) -> io::Result<Capability<'_>> {
    let b = line(b);
    let (key, value) = split(b, b'=');
    if key.is_empty()
        || !key.iter().all(|c| c.is_ascii_alphanumeric() || b"-_".contains(c))
        || b.iter().any(u8::is_ascii_control)
    {
        return Err(invalid("invalid capability"));
    }
    Ok(Capability { key, value: (key.len() != b.len()).then_some(value) })
}

#[derive(Debug)]
pub enum Advertisement<'a, H: HashKind> {
    Version1,
    Version2,
    Shallow(Id<H>),
    Reference { id: Id<H>, name: &'a [u8], capabilities: &'a [u8] },
}
/// In v0/v1 only the first ref carries a NUL-separated capability list.
pub fn advertise<H: HashKind>(bytes: &[u8]) -> io::Result<Advertisement<'_, H>> {
    match line(bytes) {
        b"version 1" => Ok(Advertisement::Version1),
        b"version 2" => Ok(Advertisement::Version2),
        b => {
            let (left, capabilities) = split(b, 0);
            let (id, name) = split(left, b' ');
            if id == b"shallow" {
                return Ok(Advertisement::Shallow(oid(name)?));
            }
            if name.is_empty() || name.contains(&b' ') {
                return Err(invalid("bad advertisement"));
            }
            for word in capabilities.split(|&c| c == b' ').filter(|w| !w.is_empty()) {
                capability(word)?;
            }
            Ok(Advertisement::Reference { id: oid(id)?, name, capabilities })
        }
    }
}

pub(crate) fn begin<H: HashKind>(command: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    Packet::Data(command).encode(&mut out)?;
    Packet::Data(format!("object-format={}\n", H::FORMAT.name()).as_bytes()).encode(&mut out)?;
    Packet::Delimiter.encode(&mut out)?;
    Ok(out)
}
pub fn ls_refs<H: HashKind>(unborn: bool) -> io::Result<Vec<u8>> {
    ls_refs_with::<H>(unborn, &[])
}

pub(crate) fn ls_refs_with<H: HashKind>(unborn: bool, prefixes: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = begin::<H>(b"command=ls-refs\n")?;
    Packet::Data(b"peel\n").encode(&mut out)?;
    Packet::Data(b"symrefs\n").encode(&mut out)?;
    if unborn {
        Packet::Data(b"unborn\n").encode(&mut out)?;
    }
    out.extend_from_slice(prefixes);
    Packet::Flush.encode(&mut out)?;
    Ok(out)
}
#[derive(Debug)]
pub struct Reference<'a, H: HashKind> {
    pub id: Option<Id<H>>,
    pub name: &'a [u8],
    pub symref: Option<&'a [u8]>,
    pub peeled: Option<Id<H>>,
}
pub fn reference<H: HashKind>(bytes: &[u8]) -> io::Result<Reference<'_, H>> {
    let (id, rest) = split(line(bytes), b' ');
    let (name, attrs) = split(rest, b' ');
    if name.is_empty() || name.iter().any(u8::is_ascii_control) {
        return Err(invalid("bad remote ref"));
    }
    let mut r = Reference { id: if id == b"unborn" { None } else { Some(oid(id)?) }, name, symref: None, peeled: None };
    for attr in attrs.split(|&b| b == b' ') {
        if let Some(target) = attr.strip_prefix(b"symref-target:") {
            r.symref = Some(target);
        }
        if let Some(id) = attr.strip_prefix(b"peeled:") {
            r.peeled = Some(oid(id)?);
        }
    }
    Ok(r)
}

pub enum Round {
    Negotiate,
    Done,
}
pub fn fetch<H: HashKind>(wants: &[Id<H>], haves: &[Id<H>], round: Round) -> io::Result<Vec<u8>> {
    fetch_with(wants, haves, round, &[], None, None, &PackOptions::default())
}

#[derive(Clone, Debug)]
pub enum Depth {
    Absolute(std::num::NonZeroU32),
    Relative(std::num::NonZeroU32),
    Unshallow,
    Revisions { since: Option<u64>, exclude: Vec<Vec<u8>> },
}

impl Depth {
    pub fn valid_exclusion(name: &[u8]) -> bool {
        !name.is_empty()
            && name.len() <= crate::packet::MAX_DATA - b"deepen-not ".len()
            && !name.iter().any(u8::is_ascii_control)
    }

    pub(crate) fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        let line = match self {
            Self::Absolute(n) | Self::Relative(n) => format!("deepen {n}\n"),
            Self::Unshallow => format!("deepen {}\n", i32::MAX),
            Self::Revisions { since, exclude } => {
                if since.is_none() && exclude.is_empty() {
                    return Err(invalid("missing shallow revision"));
                }
                if let Some(time) = since {
                    Packet::Data(format!("deepen-since {time}").as_bytes()).encode(out)?;
                }
                for name in exclude {
                    if !Self::valid_exclusion(name) {
                        return Err(invalid("invalid shallow exclusion"));
                    }
                    Packet::Data(&[b"deepen-not ".as_slice(), name].concat()).encode(out)?;
                }
                return Ok(());
            }
        };
        Packet::Data(line.as_bytes()).encode(out)
    }
}

/// One predicate in a list-objects filter. Sparse references are resolved by the sender.
pub enum FilterPart<'a> {
    Tree(usize),
    BlobLimit(u64),
    Sparse(&'a [u8]),
    Type(fori_core::ObjectKind),
}

/// A single validated packet argument, also used for partialclonefilter.
#[derive(Clone, Copy, Debug)]
pub struct BlobFilter {
    // Keep the existing copyable fetch, clone and submodule options bounded.
    wire: [u8; 120],
    trees: bool,
}

impl BlobFilter {
    pub const OMIT: Self = {
        let mut wire = [0; 120];
        wire.split_at_mut(9).0.copy_from_slice(b"blob:none");
        Self { wire, trees: false }
    };

    pub fn parse(raw: &[u8]) -> fori_core::Result<Self> {
        let invalid = || fori_core::Error::invalid("invalid filter-spec");
        let mut result = Self { wire: [0; 120], trees: false };
        if !raw.iter().all(u8::is_ascii_graphic) {
            return Err(invalid());
        }
        result
            .wire
            .get_mut(..raw.len())
            .ok_or_else(|| fori_core::Error::unsupported("long filter specification"))?
            .copy_from_slice(raw);
        for part in Self::parts(raw) {
            result.trees |= match part? {
                FilterPart::Tree(_) => true,
                FilterPart::Type(kind) => kind != fori_core::ObjectKind::Tree,
                _ => false,
            };
        }
        Ok(result)
    }

    fn bytes(&self) -> &[u8] {
        self.wire.split(|&b| b == 0).next().unwrap_or_default()
    }

    /// Local walks resolve sparse names themselves and have no packet size bound.
    pub fn parts(raw: &[u8]) -> impl Iterator<Item = fori_core::Result<FilterPart<'_>>> {
        let parts = raw.strip_prefix(b"combine:");
        parts.unwrap_or(raw).split(move |&b| parts.is_some() && b == b'+').map(move |part| {
            let invalid =
                || fori_core::Error::invalid(format!("invalid filter-spec '{}'", String::from_utf8_lossy(part)));
            if parts.is_some() && (part.contains(&b'%') || part.starts_with(b"combine:")) {
                return Err(fori_core::Error::unsupported("escaped or nested combined filter"));
            }
            if let Some(depth) = part.strip_prefix(b"tree:") {
                let n = std::str::from_utf8(depth).ok().and_then(|s| s.parse().ok()).ok_or_else(invalid)?;
                Ok(FilterPart::Tree(n))
            } else if part == b"blob:none" {
                Ok(FilterPart::BlobLimit(0))
            } else if let Some(size) = part.strip_prefix(b"blob:limit=") {
                let (digits, shift) = match size {
                    [n @ .., b'k' | b'K'] => (n, 10),
                    [n @ .., b'm' | b'M'] => (n, 20),
                    [n @ .., b'g' | b'G'] => (n, 30),
                    _ => (size, 0),
                };
                let n = std::str::from_utf8(digits)
                    .ok()
                    .and_then(|s| s.parse::<u64>().ok())
                    .and_then(|n| n.checked_mul(1 << shift))
                    .ok_or_else(invalid)?;
                Ok(FilterPart::BlobLimit(n))
            } else if let Some(oid) = part.strip_prefix(b"sparse:oid=").filter(|s| !s.is_empty()) {
                Ok(FilterPart::Sparse(oid))
            } else if let Some(kind) = part.strip_prefix(b"object:type=") {
                Ok(FilterPart::Type(fori_core::ObjectKind::from_name(kind).ok_or_else(invalid)?))
            } else {
                Err(invalid())
            }
        })
    }

    pub fn combine(self, next: Self) -> fori_core::Result<Self> {
        let mut wire = b"combine:".to_vec();
        for filter in [self, next] {
            let raw = filter.bytes();
            if let Some(parts) = raw.strip_prefix(b"combine:") {
                wire.extend_from_slice(parts);
            } else if raw.contains(&b'+') || raw.contains(&b'%') {
                return Err(fori_core::Error::unsupported("escaped combined filter"));
            } else {
                wire.extend_from_slice(raw);
            }
            wire.push(b'+');
        }
        wire.pop();
        Self::parse(&wire)
    }

    pub fn omits_trees(&self) -> bool {
        self.trees
    }
}

impl std::fmt::Display for BlobFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Git expands standalone limits for transport and registration, not combined components.
        if self.bytes().starts_with(b"blob:limit=")
            && let Some(Ok(FilterPart::BlobLimit(size))) = Self::parts(self.bytes()).next()
        {
            return write!(f, "blob:limit={size}");
        }
        f.write_str(std::str::from_utf8(self.bytes()).map_err(|_| std::fmt::Error)?)
    }
}

#[derive(Default)]
pub(crate) struct PackOptions {
    pub progress: Option<bool>,
    pub uri_origin: Option<Vec<u8>>,
    pub uris: Vec<(Vec<u8>, Vec<u8>)>,
    pub wanted: std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
    pub thin: bool,
    pub include_tag: bool,
}

impl PackOptions {
    pub(crate) fn show_progress(&self) -> bool {
        self.progress.unwrap_or_else(|| std::io::IsTerminal::is_terminal(&std::io::stderr()))
    }
}

pub(crate) fn fetch_with<H: HashKind>(
    wants: &[Id<H>],
    haves: &[Id<H>],
    round: Round,
    shallow: &[Id<H>],
    depth: Option<Depth>,
    filter: Option<BlobFilter>,
    options: &PackOptions,
) -> io::Result<Vec<u8>> {
    if wants.is_empty() && options.wanted.is_empty() {
        return Err(invalid("fetch needs a want"));
    }
    let mut out = begin::<H>(b"command=fetch\n")?;
    if let Some(origin) = &options.uri_origin {
        Packet::Data(b"sideband-all\n").encode(&mut out)?;
        let request =
            if origin.starts_with(b"https://") { b"packfile-uris https\n".as_slice() } else { b"packfile-uris http\n" };
        Packet::Data(request).encode(&mut out)?;
    }
    if options.thin {
        Packet::Data(b"thin-pack\n").encode(&mut out)?;
    }
    if options.include_tag {
        Packet::Data(b"include-tag\n").encode(&mut out)?;
    }
    Packet::Data(b"ofs-delta\n").encode(&mut out)?;
    if !options.show_progress() {
        Packet::Data(b"no-progress\n").encode(&mut out)?;
    }
    if let Some(filter) = filter {
        Packet::Data(format!("filter {filter}\n").as_bytes()).encode(&mut out)?;
    }
    if let Some(depth) = &depth {
        depth.encode(&mut out)?;
        if matches!(depth, Depth::Relative(_)) {
            Packet::Data(b"deepen-relative\n").encode(&mut out)?;
        }
    }
    for (prefix, ids) in [(b"shallow ".as_slice(), shallow), (b"want ", wants), (b"have ", haves)] {
        if prefix == b"want " {
            for name in options.wanted.keys() {
                Packet::Data(&[b"want-ref ".as_slice(), name, b"\n"].concat()).encode(&mut out)?;
            }
        }
        let mut buf = Vec::with_capacity(70);
        for id in ids {
            buf.clear();
            buf.extend_from_slice(prefix);
            buf.extend_from_slice(id.hex().as_bytes());
            buf.push(b'\n');
            Packet::Data(&buf).encode(&mut out)?;
        }
    }
    if matches!(round, Round::Done) {
        Packet::Data(b"done\n").encode(&mut out)?;
    }
    Packet::Flush.encode(&mut out)?;
    if fori_core::trace::wants_metrics() {
        let depth = match depth {
            Some(Depth::Absolute(n) | Depth::Relative(n)) => u64::from(n.get()),
            Some(Depth::Unshallow) => i32::MAX as u64,
            _ => 0,
        };
        fori_core::trace::metrics(
            "fetch-pack",
            "fetch-info",
            &[
                ("haves", haves.len() as u64),
                ("wants", wants.len() as u64),
                ("want-refs", options.wanted.len() as u64),
                ("shallows", shallow.len() as u64),
                ("depth", depth),
            ],
        );
    }
    Ok(out)
}

#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
pub enum Section {
    #[default]
    Header,
    Acks,
    Shallow,
    Wanted,
    Uris,
    Pack,
    End,
}
#[derive(Debug)]
pub enum Event<'a, H: HashKind> {
    Section(Section),
    Ack(Id<H>),
    Nak,
    Ready,
    Shallow(Id<H>),
    Unshallow(Id<H>),
    Wanted(Id<H>, &'a [u8]),
    Uri(Id<H>, &'a [u8]),
    Band(Band<'a>),
    RemoteError(&'a [u8]),
    ResponseEnd,
}
impl Section {
    pub fn accept<'a, H: HashKind>(&mut self, p: Packet<'a>) -> io::Result<Event<'a, H>> {
        let bytes = match p {
            Packet::Data(b) => b,
            Packet::Delimiter if matches!(self, Self::Acks | Self::Wanted | Self::Shallow | Self::Uris) => {
                *self = Self::Header;
                return Ok(Event::Section(*self));
            }
            Packet::Flush if matches!(self, Self::Acks | Self::Pack) => {
                *self = Self::End;
                return Ok(Event::Section(*self));
            }
            Packet::ResponseEnd if *self == Self::End => return Ok(Event::ResponseEnd),
            _ => return Err(invalid("unexpected fetch marker")),
        };
        if let Some(err) = bytes.strip_prefix(b"ERR ") {
            return Ok(Event::RemoteError(err));
        }
        if *self == Self::Pack {
            return Ok(Event::Band(sideband(bytes)?));
        }
        let text = line(bytes);
        let (a, b) = split(text, b' ');
        Ok(match self {
            Self::Header => {
                *self = match text {
                    b"acknowledgments" => Self::Acks,
                    b"shallow-info" => Self::Shallow,
                    b"wanted-refs" => Self::Wanted,
                    b"packfile-uris" => Self::Uris,
                    b"packfile" => Self::Pack,
                    _ => return Err(unsupported("unknown fetch section")),
                };
                Event::Section(*self)
            }
            Self::Acks if text == b"NAK" => Event::Nak,
            Self::Acks if text == b"ready" => Event::Ready,
            Self::Acks if a == b"ACK" => Event::Ack(oid(b)?),
            Self::Shallow if a == b"shallow" => Event::Shallow(oid(b)?),
            Self::Shallow if a == b"unshallow" => Event::Unshallow(oid(b)?),
            Self::Wanted if !b.is_empty() => Event::Wanted(oid(a)?, b),
            Self::Uris if !b.is_empty() => Event::Uri(oid(a)?, b),
            _ => return Err(invalid("unexpected fetch data")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::parse;
    use fori_core::{Sha1, Sha256};
    #[test]
    fn shallow_exclusions_are_individual_bounded_packets() -> io::Result<()> {
        let limit = crate::packet::MAX_DATA - b"deepen-not ".len();
        let mut request = Vec::new();
        Depth::Revisions { since: None, exclude: vec![vec![b'a'; limit], b"second".to_vec()] }.encode(&mut request)?;
        assert!(request.starts_with(b"fff0deepen-not "));
        assert!(request.ends_with(b"0015deepen-not second"));
        for bad in [Vec::new(), vec![b'a'; limit + 1], b"a\ndeepen 2".to_vec(), b"bad\0ref".to_vec()] {
            let depth = Depth::Revisions { since: Some(123), exclude: vec![b"good".to_vec(), bad] };
            assert!(depth.encode(&mut Vec::new()).is_err());
        }
        assert!(Depth::Revisions { since: None, exclude: vec![] }.encode(&mut Vec::new()).is_err());
        Ok(())
    }

    #[test]
    fn named_and_literal_wants_can_coexist() -> io::Result<()> {
        let mut options = PackOptions::default();
        options.wanted.insert(b"refs/heads/main".to_vec(), Vec::new());
        let id = Id::<Sha1>::from_hex(&[b'1'; 40]).unwrap();
        let request = fetch_with(&[id], &[], Round::Done, &[], None, None, &options)?;
        let text = std::str::from_utf8(&request).unwrap();
        assert!(text.contains("want-ref refs/heads/main\n"));
        assert!(text.contains(&format!("want {id}\n")));
        Ok(())
    }

    #[test]
    fn legacy_and_negotiation() -> io::Result<()> {
        assert!(matches!(advertise::<Sha1>(b"version 1\n")?, Advertisement::Version1));
        let first=b"1111111111111111111111111111111111111111 HEAD\0multi_ack symref=HEAD:refs/heads/main object-format=sha1\n";
        let Advertisement::Reference { id, name, capabilities } = advertise::<Sha1>(first)? else {
            panic!("not a ref")
        };
        assert_eq!(name, b"HEAD");
        assert_eq!(capabilities.split(|&b| b == b' ').count(), 3);
        assert!(advertise::<Sha256>(first).is_err());
        assert!(
            matches!(advertise::<Sha1>(b"shallow 1111111111111111111111111111111111111111\n")?,Advertisement::Shallow(value) if value==id)
        );
        let mut section = Section::default();
        for data in [b"acknowledgments\n".as_slice(), b"ACK 1111111111111111111111111111111111111111\n", b"ready\n"] {
            section.accept::<Sha1>(Packet::Data(data))?;
        }
        section.accept::<Sha1>(Packet::Delimiter)?;
        section.accept::<Sha1>(Packet::Data(b"packfile\n"))?;
        assert!(matches!(section.accept::<Sha1>(Packet::Data(b"\x01PACK\n"))?, Event::Band(Band::Pack(b"PACK\n"))));
        assert!(matches!(section.accept::<Sha1>(Packet::Data(b"\x03error"))?, Event::Band(Band::Fatal(b"error"))));
        assert!(section.accept::<Sha1>(Packet::Data(b"\x04")).is_err());
        Ok(())
    }
    #[test]
    fn six_thousand_packet_and_answer_mutations() -> io::Result<()> {
        let samples: &[&[u8]] = &[
            b"1111111111111111111111111111111111111111 HEAD\0multi_ack object-format=sha1\n",
            b"2222222222222222222222222222222222222222222222222222222222222222 HEAD symref-target:refs/heads/main\n",
            b"ACK 1111111111111111111111111111111111111111\n",
            b"shallow 1111111111111111111111111111111111111111\n",
            b"fetch=shallow wait-for-done filter\n",
            b"\x01PACK\0\0\0\x02\0\0\0\x01\xff\n",
        ];
        let mut tested = 0;
        for sample in samples {
            let mut wire = Vec::new();
            Packet::Data(sample).encode(&mut wire)?;
            assert_eq!(parse(&wire)?.0, Packet::Data(sample));
            for i in 0..1000 {
                // Change one header or payload byte, then exercise both complete and cut-off frames.
                let at = i % wire.len();
                let mask = (1 + i / wire.len()) as u8;
                wire[at] ^= mask;
                let _ = parse(&wire);
                let _ = parse(&wire[..at]);
                let bytes = &wire[4..];
                let _ = advertise::<Sha1>(bytes);
                let _ = reference::<Sha256>(bytes);
                let _ = capability(bytes);
                for mut section in
                    [Section::Header, Section::Acks, Section::Shallow, Section::Wanted, Section::Uris, Section::Pack]
                {
                    let _ = section.accept::<Sha1>(Packet::Data(bytes));
                }
                wire[at] ^= mask;
                tested += 1;
            }
        }
        assert_eq!(tested, 6000);
        eprintln!("{tested} packet/answer mutations and {tested} truncations completed");
        Ok(())
    }
}
