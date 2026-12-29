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
    Since(u64),
    Exclude(Vec<u8>),
}

impl Depth {
    pub(crate) fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        let line = match self {
            Self::Absolute(n) | Self::Relative(n) => format!("deepen {n}\n"),
            Self::Unshallow => format!("deepen {}\n", i32::MAX),
            Self::Since(time) => format!("deepen-since {time}\n"),
            Self::Exclude(name) => {
                if name.is_empty() || name.iter().any(u8::is_ascii_control) {
                    return Err(invalid("invalid shallow exclusion"));
                }
                return Packet::Data(&[b"deepen-not ".as_slice(), name, b"\n"].concat()).encode(out);
            }
        };
        Packet::Data(line.as_bytes()).encode(out)
    }
}

/// Blob-only filters retain complete commit and tree connectivity.
#[derive(Clone, Copy, Debug)]
pub enum BlobFilter {
    Omit,
    Limit(u64),
}

impl std::fmt::Display for BlobFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Omit => f.write_str("blob:none"),
            Self::Limit(n) => write!(f, "blob:limit={n}"),
        }
    }
}

#[derive(Default)]
pub(crate) struct PackOptions {
    pub wanted: std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
    pub thin: bool,
    pub include_tag: bool,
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
    if options.thin {
        Packet::Data(b"thin-pack\n").encode(&mut out)?;
    }
    if options.include_tag {
        Packet::Data(b"include-tag\n").encode(&mut out)?;
    }
    Packet::Data(b"ofs-delta\n").encode(&mut out)?;
    if !std::io::IsTerminal::is_terminal(&std::io::stderr()) {
        Packet::Data(b"no-progress\n").encode(&mut out)?;
    }
    if let Some(filter) = filter {
        Packet::Data(format!("filter {filter}\n").as_bytes()).encode(&mut out)?;
    }
    if let Some(depth) = depth {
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
