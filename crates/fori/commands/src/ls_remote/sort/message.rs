//! Local ref-filter message values. This inspects armor, never verifies it.
use crate::{
    for_each_ref::object::message_lines,
    pretty::{filename, trailers},
};
use fori_core::{Error, Result};
use memchr::memmem::find;

#[derive(PartialEq)]
pub(super) enum Part {
    Subject,
    Sanitized,
    Empty,
    Body,
    UnsignedBody,
    Signature,
    Contents,
    Lines(usize),
    Trailers(Vec<u8>),
}

impl Part {
    pub(super) fn parse(atom: &[u8], arg: &[u8]) -> Result<Self> {
        Ok(match (atom, arg) {
            (b"subject", b"") | (b"contents", b"subject") => Self::Subject,
            (b"subject", b"sanitize") => Self::Sanitized,
            (b"body", b"") => Self::Body,
            (b"body", _) => return Err(Error::invalid("%(body) does not take arguments")),
            (b"contents", b"") => Self::Contents,
            (b"contents", b"body") => Self::UnsignedBody,
            (b"contents", b"signature") => Self::Signature,
            (b"contents", tail) if let Some(n) = tail.strip_prefix(b"lines=") => {
                let count = std::str::from_utf8(n.trim_ascii_start())
                    .ok()
                    .and_then(|s| s.parse::<u32>().ok())
                    .ok_or_else(|| {
                        Error::invalid(format!("positive value expected contents:lines={}", String::from_utf8_lossy(n)))
                    })?;
                // append_lines takes a signed int after the unsigned option parser.
                Self::Lines(usize::try_from(count as i32).unwrap_or(0))
            }
            (b"trailers", options) => Self::trailers(options)?,
            (b"contents", b"trailers") => Self::Trailers(Vec::new()),
            (b"contents", tail) if let Some(options) = tail.strip_prefix(b"trailers:") => Self::trailers(options)?,
            _ => {
                return Err(Error::invalid(format!(
                    "unrecognized %({}) argument: {}",
                    String::from_utf8_lossy(atom),
                    String::from_utf8_lossy(arg)
                )));
            }
        })
    }

    fn trailers(options: &[u8]) -> Result<Self> {
        let mut normalized = Vec::new();
        let mut args = options.split(|&b| b == b',').peekable();
        while let Some(arg) = args.next() {
            if arg.is_empty() && args.peek().is_none() {
                break;
            }
            if arg == b"key" {
                return Err(Error::invalid("expected %(trailers:key=<value>)"));
            }
            let separator = matches!(arg, b"separator" | b"key_value_separator");
            if arg.is_empty() || !separator && trailers::Settings::parse(arg).is_none() {
                // pretty.c consumes a failed boolean before trying later flags.
                let flags = [b"only".as_slice(), b"unfold", b"keyonly", b"valueonly"];
                let flag = |s: &[u8]| flags.iter().position(|&f| s.split(|&b| b == b'=').next() == Some(f));
                let bad = if let Some(index) = flag(arg) {
                    let next = args.peek().copied().unwrap_or_default();
                    if flag(next).is_some_and(|i| i > index) {
                        continue;
                    }
                    next
                } else {
                    arg
                };
                return Err(Error::invalid(format!("unknown %(trailers) argument: {}", String::from_utf8_lossy(bad))));
            }
            if !normalized.is_empty() {
                normalized.push(b',');
            }
            normalized.extend_from_slice(arg);
            if separator {
                normalized.push(b'=');
            }
        }
        Ok(Self::Trailers(normalized))
    }
}

#[derive(Default)]
pub(super) struct Cache {
    pub(super) raw: Option<Box<[u8]>>,
    pub(super) size: Option<u64>,
    pub(super) parts: [Box<[Vec<u8>]>; 2],
}

impl Cache {
    pub(super) fn populate(&mut self, view: usize, fields: &[&Part], raw: &[u8]) {
        let message = Message::parse(self.raw.as_deref().unwrap_or(raw));
        self.size = Some(message.contents.len() as u64);
        self.parts[view] = fields.iter().map(|part| message.render(part)).collect();
    }
}

struct Message<'a> {
    contents: &'a [u8],
    subject: &'a [u8],
    body: &'a [u8],
    unsigned: &'a [u8],
    signature: &'a [u8],
}

impl<'a> Message<'a> {
    fn parse(raw: &'a [u8]) -> Self {
        // find_subpos uses a C string, unlike the length-delimited raw atom.
        let raw = raw.split(|&b| b == 0).next().unwrap_or_default();
        let mut contents = find(raw, b"\n\n").map_or(&[][..], |at| &raw[at + 2..]);
        while let Some(rest) = contents.strip_prefix(b"\n") {
            contents = rest;
        }
        let mut end = contents.len();
        let mut start = 0;
        for line in contents.split_inclusive(|&b| b == b'\n') {
            if [
                b"-----BEGIN PGP SIGNATURE-----".as_slice(),
                b"-----BEGIN PGP MESSAGE-----",
                b"-----BEGIN SIGNED MESSAGE-----",
                b"-----BEGIN SSH SIGNATURE-----",
            ]
            .iter()
            .any(|prefix| line.starts_with(prefix))
            {
                end = start;
            }
            start += line.len();
        }
        let (unsigned, signature) = contents.split_at(end);
        let split = find(contents, b"\n\n").or_else(|| find(contents, b"\r\n\r\n")).unwrap_or(end).min(end);
        let mut subject = &contents[..split];
        while matches!(subject.last(), Some(b'\r' | b'\n')) {
            subject = &subject[..subject.len() - 1];
        }
        let mut body = &contents[split..];
        while matches!(body.first(), Some(b'\r' | b'\n')) {
            body = &body[1..];
        }
        Self { contents, subject, body, unsigned, signature }
    }

    fn render(&self, part: &Part) -> Vec<u8> {
        let mut out = Vec::new();
        match part {
            Part::Subject | Part::Sanitized => {
                for (i, line) in self.subject.split(|&b| b == b'\n').enumerate() {
                    if i != 0 {
                        out.push(b' ');
                    }
                    out.extend_from_slice(line.strip_suffix(b"\r").unwrap_or(line));
                }
                if *part == Part::Sanitized {
                    let subject = std::mem::take(&mut out);
                    filename(&subject, &mut out);
                }
            }
            Part::Contents => out.extend_from_slice(self.contents),
            Part::Empty => (),
            Part::Body => out.extend_from_slice(self.body),
            Part::UnsignedBody => out.extend_from_slice(self.body.strip_suffix(self.signature).unwrap_or(self.body)),
            Part::Signature => out.extend_from_slice(self.signature),
            Part::Lines(n) => message_lines(self.unsigned, *n, &mut out),
            Part::Trailers(args) => {
                trailers::render(self.unsigned, args, &mut out);
                // Escaped separators can contain NUL; only raw sorts are length-delimited.
                if let Some(end) = memchr::memchr(0, &out) {
                    out.truncate(end);
                }
            }
        }
        out
    }
}
