//! A pack reader borrows no command buffers. The receiver must check finish
//! after resolution: a good trailer alone says nothing about the final status.
use super::{Channel, Session, line};
use crate::{
    invalid,
    packet::{self, Band, Packet, Reader},
    protocol::{self, Event, Round, Section},
    unsupported,
};
use fori_core::{HashKind, Id};
use std::{
    io::{self, Read},
    ops::Range,
};

fn response<'a, H: HashKind>(section: &mut Section, packet: Packet<'a>) -> io::Result<Event<'a, H>> {
    match section.accept(packet)? {
        Event::RemoteError(message) => Err(super::remote_error(message)),
        event => Ok(event),
    }
}

#[test]
fn remote_refusal_is_not_a_missing_pack() {
    let packet = Packet::Data(b"ERR filter 'blob:none' not supported\n");
    let Err(error) = response::<fori_core::Sha1>(&mut Section::Header, packet) else {
        panic!("accepted a remote refusal");
    };
    assert_eq!(error.to_string(), "remote error: filter 'blob:none' not supported");
}

fn legacy<H: HashKind>(wants: &[Id<H>], haves: &[Id<H>], thin: bool) -> io::Result<Vec<u8>> {
    if wants.is_empty() {
        return Err(invalid("fetch needs a want"));
    }
    let mut request = Vec::new();
    let mut buf = Vec::new();
    for (i, id) in wants.iter().enumerate() {
        buf.clear();
        buf.extend_from_slice(b"want ");
        buf.extend_from_slice(id.hex().as_bytes());
        if i == 0 {
            buf.extend_from_slice(b" side-band-64k");
            if thin {
                buf.extend_from_slice(b" thin-pack");
            }
        }
        buf.push(b'\n');
        Packet::Data(&buf).encode(&mut request)?;
    }
    Packet::Flush.encode(&mut request)?;
    for id in haves {
        buf.clear();
        buf.extend_from_slice(b"have ");
        buf.extend_from_slice(id.hex().as_bytes());
        buf.push(b'\n');
        Packet::Data(&buf).encode(&mut request)?;
    }
    Packet::Data(b"done\n").encode(&mut request)?;
    Ok(request)
}

/// A ready upload-pack has already started sending its pack. It must
/// never be asked for another round, including a final `done` request.
pub enum Progress<H: HashKind> {
    Continue(Session<H>),
    Ready(Pack),
}

impl<H: HashKind> Session<H> {
    /// Allow deltas against objects held by the receiver. Request this
    /// before negotiation, since a ready response may include the pack.
    pub fn request_thin(&mut self) {
        self.thin = !self.legacy || self.caps.thin;
    }

    pub fn supports_depth(&self) -> bool {
        !self.legacy && self.caps.depth
    }

    pub fn supports_filter(&self) -> bool {
        !self.legacy && self.caps.filter
    }

    pub fn fetch_with(
        mut self,
        wants: &[Id<H>],
        haves: &[Id<H>],
        shallow: &[Id<H>],
        depth: Option<protocol::Depth>,
        filter: Option<protocol::BlobFilter>,
        mut change: impl FnMut(Id<H>, bool) -> io::Result<()>,
    ) -> io::Result<Pack> {
        if filter.is_some() && !self.supports_filter() {
            return Err(unsupported("server lacks filter support"));
        }
        if (depth.is_some() || !shallow.is_empty()) && !self.supports_depth() {
            return Err(unsupported("server lacks v2 shallow support"));
        }
        let request = protocol::fetch_with(wants, haves, Round::Done, shallow, depth, filter, self.thin)?;
        self.upload.request(&request)?;
        let mut reader = Reader::new(&mut self.upload);
        let mut section = Section::Header;
        if matches!(response::<H>(&mut section, reader.read()?)?, Event::Section(Section::Shallow)) {
            // A shallow server can send this section even to a full
            // clone. The caller decides which boundaries it can accept.
            loop {
                match response::<H>(&mut section, reader.read()?)? {
                    Event::Shallow(id) => change(id, true)?,
                    Event::Unshallow(id) => change(id, false)?,
                    Event::Section(Section::Header) => break,
                    _ => return Err(invalid("malformed shallow-info")),
                }
            }
            response::<H>(&mut section, reader.read()?)?;
        }
        if section != Section::Pack {
            return Err(invalid("missing shallow packfile"));
        }
        Ok(Pack::new(self.upload))
    }

    pub fn supports_rounds(&self) -> bool {
        !self.legacy && self.caps.fetch && self.shallow.is_empty()
    }

    pub fn negotiate(mut self, wants: &[Id<H>], haves: &[Id<H>], common: &mut Vec<Id<H>>) -> io::Result<Progress<H>> {
        if !self.supports_rounds() {
            return Err(unsupported("protocol v2 fetch round"));
        }
        self.upload.request(&protocol::fetch_with(wants, haves, Round::Negotiate, &[], None, None, self.thin)?)?;
        let mut reader = Reader::new(&mut self.upload);
        let mut section = Section::Header;
        if !matches!(response::<H>(&mut section, reader.read()?)?, Event::Section(Section::Acks)) {
            return Err(invalid("expected acknowledgments"));
        }
        common.clear();
        let mut nak = false;
        let mut ready = false;
        loop {
            match response::<H>(&mut section, reader.read()?)? {
                Event::Ack(id) if !ready && !nak && common.len() < haves.len() && haves.contains(&id) => {
                    common.push(id)
                }
                Event::Nak if !ready && !nak && common.is_empty() => nak = true,
                Event::Ready if !ready && !nak => ready = true,
                Event::Section(Section::End) if !ready && (nak || !common.is_empty()) => {
                    return Ok(Progress::Continue(self));
                }
                Event::Section(Section::Header) if ready => break,
                _ => return Err(invalid("unexpected acknowledgment")),
            }
        }
        if !matches!(response::<H>(&mut section, reader.read()?)?, Event::Section(Section::Pack)) {
            return Err(invalid("expected negotiated pack"));
        }
        Ok(Progress::Ready(Pack::new(self.upload)))
    }

    pub fn fetch(mut self, wants: &[Id<H>], haves: &[Id<H>]) -> io::Result<Pack> {
        if !self.shallow.is_empty() {
            return Err(unsupported("fetch from a shallow server"));
        }
        let request = if self.legacy {
            if !self.caps.sideband {
                return Err(unsupported("server lacks side-band-64k"));
            }
            legacy(wants, haves, self.thin)?
        } else {
            if !self.caps.fetch {
                return Err(unsupported("server lacks fetch"));
            }
            protocol::fetch_with(wants, haves, Round::Done, &[], None, None, self.thin)?
        };
        self.upload.request(&request)?;
        let mut reader = Reader::new(&mut self.upload);
        let response = line(&mut reader)?.ok_or_else(|| invalid("missing fetch response"))?;
        if self.legacy {
            if response != b"NAK"
                && !response.strip_prefix(b"ACK ").and_then(Id::<H>::from_hex).is_some_and(|id| haves.contains(&id))
            {
                return Err(invalid("unexpected upload-pack acknowledgment"));
            }
        } else if response == b"shallow-info" {
            return Err(unsupported("fetch from a shallow server"));
        } else if response != b"packfile" {
            return Err(invalid("missing packfile section"));
        }
        Ok(Pack::new(self.upload))
    }
}

pub struct Pack {
    upload: Channel,
    storage: Vec<u8>,
    pending: Range<usize>,
    finished: bool,
}

impl Pack {
    fn new(upload: Channel) -> Self {
        Self { upload, storage: vec![0; packet::MAX_DATA], pending: 0..0, finished: false }
    }

    fn advance(&mut self) -> io::Result<()> {
        while self.pending.is_empty() && !self.finished {
            let mut prefix = [0; 4];
            self.upload.read_exact(&mut prefix)?;
            let len = packet::header(&prefix)?;
            if len == 0 {
                self.finished = true;
                break;
            }
            let size = len.checked_sub(4).ok_or_else(|| invalid("unexpected marker in pack"))?;
            let buf = self.storage.get_mut(..size).ok_or_else(|| invalid("packet too large"))?;
            self.upload.read_exact(buf)?;
            match packet::sideband(buf)? {
                Band::Pack(_) => self.pending = 1..size,
                Band::Fatal(_) => return Err(invalid("remote failed while sending pack")),
                Band::Progress(_) => {}
            }
        }
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.advance()?;
        if !self.finished {
            return Err(invalid("unconsumed pack data"));
        }
        self.upload.finish()
    }
}

impl Read for Pack {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.pending.is_empty() {
            self.advance()?;
        }
        let mut bytes = self.storage.get(self.pending.clone()).ok_or_else(|| invalid("invalid sideband range"))?;
        let read = Read::read(&mut bytes, out)?;
        self.pending.start = self.pending.end.saturating_sub(bytes.len());
        Ok(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    fn fixture(tail: &str, code: u8) -> io::Result<Pack> {
        let mut helper = Command::new("/bin/sh");
        helper.arg("-c").arg(format!(r"printf '0009\001PACK0006\002.{tail}'; exit {code}"));
        Ok(Pack::new(Channel::Stream(crate::process::Upload::local(helper, Path::new("."))?)))
    }

    #[test]
    fn completion_requires_flush_and_success() -> io::Result<()> {
        for (tail, code, success) in [
            ("0000", 0, true),
            ("0000", 1, false),
            ("", 0, false),
            (r"0008\001x", 0, false),
            (r"0006\003!0000", 0, false),
            (r"0006\001x0000", 0, false),
        ] {
            let mut reader = fixture(tail, code)?;
            let mut bytes = [0; 4];
            for byte in &mut bytes {
                reader.read_exact(std::slice::from_mut(byte))?;
            }
            assert_eq!(&bytes, b"PACK");
            assert_eq!(reader.finish().is_ok(), success, "{tail} status {code}");
        }
        Ok(())
    }
}
