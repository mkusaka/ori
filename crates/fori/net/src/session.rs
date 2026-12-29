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

mod fetch;
mod object_info;
pub mod push;
pub use fetch::{Pack, Progress};

#[derive(Default)]
struct Capabilities {
    format: Option<Format>,
    list: bool,
    object_info: bool,
    fetch: bool,
    depth: bool,
    filter: bool,
    sideband: bool,
    thin: bool,
    report: bool,
    report_v2: bool,
    push_options: bool,
    quiet: bool,
    unadvertised: bool,
    atomic: bool,
    delete: bool,
    unborn: bool,
    head: Option<Vec<u8>>,
}

impl Capabilities {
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
            b"object-info" => self.object_info = true,
            b"fetch" => {
                self.fetch = true;
                self.depth = value.split(|&b| b == b' ').any(|feature| feature == b"shallow");
                self.filter = value.split(|&b| b == b' ').any(|feature| feature == b"filter");
            }
            b"report-status" => self.report = true,
            b"report-status-v2" => self.report_v2 = true,
            b"push-options" => self.push_options = true,
            b"quiet" => self.quiet = true,
            b"allow-tip-sha1-in-want" | b"allow-reachable-sha1-in-want" => self.unadvertised = true,
            b"atomic" => self.atomic = true,
            b"delete-refs" => self.delete = true,
            b"side-band-64k" => self.sideband = true,
            b"thin-pack" => self.thin = true,
            b"ls-refs" => {
                self.list = true;
                self.unborn = value.split(|&c| c == b' ').any(|feature| feature == b"unborn");
            }
            b"symref" => {
                if let Some(name) = value.strip_prefix(b"HEAD:") {
                    check_name(name)?;
                    self.head = Some(name.to_vec());
                }
            }
            _ => {}
        }
        Ok(())
    }
}

enum Greeting {
    V2,
    Legacy(Option<Vec<u8>>),
}

pub struct Negotiated {
    upload: Upload,
    caps: Capabilities,
    greeting: Greeting,
}

fn line<R: Read>(reader: &mut Reader<R>) -> io::Result<Option<&[u8]>> {
    match reader.read()? {
        Packet::Data(bytes) if bytes.starts_with(b"ERR ") => Err(invalid("remote service refused request")),
        Packet::Data(bytes) => Ok(Some(bytes.strip_suffix(b"\n").unwrap_or(bytes))),
        Packet::Flush => Ok(None),
        _ => Err(invalid("unexpected marker in advertisement")),
    }
}

fn discover<R: Read>(reader: &mut Reader<R>) -> io::Result<(Capabilities, Greeting)> {
    let mut caps = Capabilities::default();
    let first = match line(reader)? {
        Some(b"version 2") => {
            while let Some(bytes) = line(reader)? {
                caps.record(bytes)?;
            }
            if !caps.list {
                return Err(unsupported("server does not offer ls-refs"));
            }
            return Ok((caps, Greeting::V2));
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
    pub fn start(mut upload: Upload) -> io::Result<Self> {
        let (caps, greeting) = discover(&mut Reader::new(&mut upload.output))?;
        Ok(Self { upload, caps, greeting })
    }

    pub fn format(&self) -> Format {
        self.caps.format.unwrap_or(Format::Sha1)
    }

    pub fn list<H: HashKind>(
        mut self,
        mut emit: impl FnMut(Reference<'_, H>) -> io::Result<()>,
    ) -> io::Result<Session<H>> {
        if self.format() != H::FORMAT {
            return Err(invalid("remote uses a different object format"));
        }
        let mut reader = Reader::new(BufReader::new(&mut self.upload.output));
        let mut shallow = Vec::new();
        match self.greeting {
            Greeting::V2 => {
                self.upload.input.write_all(&protocol::ls_refs::<H>(self.caps.unborn)?)?;
                while let Some(bytes) = line(&mut reader)? {
                    let item = protocol::reference(bytes)?;
                    check_name(item.name)?;
                    if let Some(target) = item.symref {
                        check_name(target)?;
                    }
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
                                let symref = if name == b"HEAD" { self.caps.head.as_deref() } else { None };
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
        Ok(Session {
            upload: self.upload,
            caps: self.caps,
            legacy: !matches!(self.greeting, Greeting::V2),
            thin: false,
            shallow,
        })
    }
}

fn check_name(name: &[u8]) -> io::Result<()> {
    if name.is_empty() || name.iter().any(|b| b.is_ascii_control() || *b == b' ') {
        return Err(invalid("bad remote name"));
    }
    Ok(())
}

pub struct Session<H: HashKind> {
    upload: Upload,
    caps: Capabilities,
    legacy: bool,
    thin: bool,
    pub shallow: Vec<Id<H>>,
}

impl<H: HashKind> Session<H> {
    pub fn allows_unadvertised(&self) -> bool {
        !self.legacy || self.caps.unadvertised
    }

    pub fn finish(mut self) -> io::Result<()> {
        if self.legacy {
            self.upload.input.write_all(b"0000")?;
        }
        self.upload.finish()
    }
}
