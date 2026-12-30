//! A pack reader borrows no command buffers. The receiver must check finish
//! after resolution: a good trailer alone says nothing about the final status.
mod metadata;
use super::{Channel, Session, line};
use crate::{
    invalid,
    packet::{self, Band, Packet, Reader},
    protocol::{self, Event, Round, Section},
    unsupported,
};
use fori_core::{HashKind, Id};
use metadata::Metadata;
use std::{
    collections::HashSet,
    io::{self, Read},
    ops::Range,
};

fn response<'a, H: HashKind>(section: &mut Section, packet: Packet<'a>) -> io::Result<Event<'a, H>> {
    match section.accept(packet)? {
        Event::RemoteError(message) => Err(super::remote_error(message)),
        event => Ok(event),
    }
}

// Git fetch-pack.c:process_section_header. Only report recognized protocol names, never raw peer data.
fn section_header<H: HashKind>(reader: &mut Metadata<'_, impl Read>, expected: &str) -> io::Result<Section> {
    let packet = reader.read()?;
    if !matches!(packet, Packet::Data(_)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            fori_core::Error::invalid(format!("expected '{expected}'")),
        ));
    }
    let mut section = Section::Header;
    response::<H>(&mut section, packet)?;
    Ok(section)
}

fn wrong_section(expected: &str, received: Section) -> io::Error {
    let name = match received {
        Section::Acks => "acknowledgments",
        Section::Shallow => "shallow-info",
        Section::Wanted => "wanted-refs",
        Section::Uris => "packfile-uris",
        Section::Pack => "packfile",
        Section::Header | Section::End => return invalid("unexpected fetch marker"),
    };
    io::Error::new(
        io::ErrorKind::InvalidData,
        fori_core::Error::invalid(format!("expected '{expected}', received '{name}'")),
    )
}

#[test]
fn remote_refusal_is_not_a_missing_pack() {
    let packet = Packet::Data(b"ERR filter 'blob:none' not supported\n");
    let Err(error) = response::<fori_core::Sha1>(&mut Section::Header, packet) else {
        panic!("accepted a remote refusal");
    };
    assert_eq!(error.to_string(), "remote error: filter 'blob:none' not supported");
}

#[test]
fn packfile_uri_origin_and_sideband() -> io::Result<()> {
    for (uri, allowed) in [
        ("https://example.test/p", true),
        ("http://example.test/p", false),
        ("https://example.test.evil/p", false),
        ("https://example.test/p?x", false),
    ] {
        let mut input = Vec::new();
        Packet::Data(b"\x01packfile-uris\n").encode(&mut input)?;
        Packet::Data(format!("\x01{} {uri}\n", "a".repeat(40)).as_bytes()).encode(&mut input)?;
        Packet::Delimiter.encode(&mut input)?;
        Packet::Data(b"\x01packfile\n").encode(&mut input)?;
        let mut options = protocol::PackOptions {
            sideband_all: true,
            uri_origin: Some(b"https://example.test/".to_vec()),
            ..Default::default()
        };
        let result =
            Session::<fori_core::Sha1>::pack_section(&mut Metadata::new(&input[..], None), &mut options, |_, _| Ok(()));
        assert_eq!(result.is_ok(), allowed);
        assert_eq!(options.uris.len(), usize::from(allowed));
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Framing {
    Raw,
    Sideband,
    Sideband64k,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AckMode {
    Single,
    Multi,
    Detailed,
}

fn legacy<H: HashKind>(
    wants: &[Id<H>],
    haves: &[Id<H>],
    session: &Session<H>,
    round: Round,
    shallow: &[Id<H>],
    depth: Option<&protocol::Depth>,
    filter: Option<protocol::BlobFilter>,
) -> io::Result<(Vec<u8>, AckMode)> {
    if depth.is_some_and(|d| !session.supports_depth_request(d)) {
        return Err(unsupported("server lacks required legacy fetch capabilities"));
    }
    let caps = &session.caps;
    // Duplex peers can reply to each have before we finish writing. Keep large
    // unbatched requests in single-ACK mode until they can be drained concurrently.
    let mode = if matches!(round, Round::Done) && haves.len() > 16 {
        AckMode::Single
    } else if caps.detailed {
        AckMode::Detailed
    } else if caps.multi_ack && !session.http_legacy() {
        AckMode::Multi
    } else {
        AckMode::Single
    };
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
            match mode {
                AckMode::Detailed => {
                    buf.extend_from_slice(b" multi_ack_detailed");
                    if session.http_legacy() && caps.no_done {
                        buf.extend_from_slice(b" no-done");
                    }
                }
                AckMode::Multi => buf.extend_from_slice(b" multi_ack"),
                AckMode::Single => (),
            }
            match session.framing() {
                Framing::Sideband64k => buf.extend_from_slice(b" side-band-64k"),
                Framing::Sideband => buf.extend_from_slice(b" side-band"),
                Framing::Raw => (),
            }
            if matches!(depth, Some(protocol::Depth::Relative(_))) {
                buf.extend_from_slice(b" deepen-relative");
            }
            if session.pack.thin {
                buf.extend_from_slice(b" thin-pack");
            }
            if caps.no_progress && !session.pack.show_progress() {
                buf.extend_from_slice(b" no-progress");
            }
            if session.pack.include_tag {
                buf.extend_from_slice(b" include-tag");
            }
            if caps.ofs_delta {
                buf.extend_from_slice(b" ofs-delta");
            }
            if caps.since {
                buf.extend_from_slice(b" deepen-since");
            }
            if caps.exclude {
                buf.extend_from_slice(b" deepen-not");
            }
            if caps.agent {
                buf.push(b' ');
                buf.extend_from_slice(super::AGENT);
            }
            if let Some(sid) = caps.client_sid {
                buf.extend_from_slice(b" session-id=");
                buf.extend_from_slice(sid.as_bytes());
            }
            if filter.is_some() {
                buf.extend_from_slice(b" filter");
            }
        }
        buf.push(b'\n');
        Packet::Data(&buf).encode(&mut request)?;
    }
    for id in shallow {
        buf.clear();
        buf.extend_from_slice(b"shallow ");
        buf.extend_from_slice(id.hex().as_bytes());
        Packet::Data(&buf).encode(&mut request)?;
    }
    if let Some(depth) = depth {
        depth.encode(&mut request)?;
    }
    if let Some(filter) = filter {
        Packet::Data(format!("filter {filter}").as_bytes()).encode(&mut request)?;
    }
    Packet::Flush.encode(&mut request)?;
    // On a duplex stream the server writes shallow boundaries before it
    // reads any haves. Sending both batches together can block both ends.
    if depth.is_none() || session.http_legacy() {
        legacy_haves(&mut request, haves, round)?;
    }
    Ok((request, mode))
}

fn legacy_haves<H: HashKind>(request: &mut Vec<u8>, haves: &[Id<H>], round: Round) -> io::Result<()> {
    let mut buf = Vec::new();
    for id in haves {
        buf.clear();
        buf.extend_from_slice(b"have ");
        buf.extend_from_slice(id.hex().as_bytes());
        buf.push(b'\n');
        Packet::Data(&buf).encode(request)?;
    }
    match round {
        Round::Negotiate => Packet::Flush,
        Round::Done => Packet::Data(b"done\n"),
    }
    .encode(request)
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
    pub fn supports_want_ref(&self) -> bool {
        !self.legacy && self.caps.ref_in_want
    }

    pub fn want_ref(&mut self, name: &[u8]) -> io::Result<()> {
        super::check_name(name)?;
        if !self.supports_want_ref() || (name != b"HEAD" && !name.starts_with(b"refs/")) {
            return Err(invalid("invalid want-ref"));
        }
        self.pack.wanted.entry(name.to_vec()).or_default();
        Ok(())
    }

    fn framing(&self) -> Framing {
        if !self.legacy || self.caps.sideband {
            Framing::Sideband64k
        } else if self.caps.small_sideband {
            Framing::Sideband
        } else {
            Framing::Raw
        }
    }

    fn into_pack(self) -> io::Result<Pack> {
        let framing = self.framing();
        let mut pack = Pack::new(self.upload, framing)?;
        pack.local_progress = self.caps.local_progress;
        pack.wanted = self.pack.wanted;
        pack.uris = self.pack.uris;
        pack.diagnostics = self.caps.diagnostics;
        Ok(pack)
    }

    pub fn request_thin(&mut self) {
        self.pack.thin = !self.legacy || self.caps.thin;
    }

    /// Ask for annotated tags pointing at objects in this pack.
    pub fn request_tags(&mut self) {
        self.pack.include_tag = !self.legacy || self.caps.include_tag;
    }

    pub fn supports_depth(&self) -> bool {
        self.caps.depth && (!self.legacy || self.http_legacy() || self.shallow.is_empty())
    }

    pub fn supports_depth_request(&self, depth: &protocol::Depth) -> bool {
        if !self.supports_depth() {
            return false;
        }
        if !self.legacy {
            return true;
        }
        match depth {
            protocol::Depth::Relative(_) => self.caps.relative,
            protocol::Depth::Revisions { since, exclude } => {
                (since.is_none() || self.caps.since) && (exclude.is_empty() || self.caps.exclude)
            }
            _ => true,
        }
    }

    pub fn supports_filter(&self) -> bool {
        self.caps.filter && (!self.legacy || self.shallow.is_empty() || self.http_legacy())
    }

    fn check_options(&self, shallow: bool, filter: Option<protocol::BlobFilter>) -> io::Result<()> {
        if filter.is_some() && !self.supports_filter() {
            return Err(unsupported("server lacks filter support"));
        }
        if shallow && !self.supports_depth() {
            return Err(unsupported("server lacks v2 shallow support"));
        }
        Ok(())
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
        if !self.legacy && !self.caps.fetch {
            return Err(unsupported("server lacks fetch"));
        }
        self.check_options(depth.is_some() || !shallow.is_empty(), filter)?;
        if self.legacy {
            // A full initial batch can start the pack in the same HTTP
            // response. A NAK without ready needs a fresh, final request.
            if self.http_legacy() && self.caps.no_done && self.caps.detailed && haves.len() >= 16 {
                let batch = haves.get(..16).ok_or_else(|| invalid("incomplete initial have batch"))?;
                let (request, _) = legacy(wants, batch, &self, Round::Negotiate, shallow, depth.as_ref(), filter)?;
                let ready = fori_core::trace::with_packet_identity("fetch-pack", || {
                    self.upload.request(&request)?;
                    ready_pack(&mut self.upload, batch, depth.is_some(), &mut change)
                })?;
                if ready {
                    return self.into_pack();
                }
            }
            // Limit duplex offers to one small batch, or one base for single-ACK peers.
            let haves = if (depth.is_some() || filter.is_some()) && !self.http_legacy() {
                let limit = if self.caps.detailed || self.caps.multi_ack { 16 } else { 1 };
                &haves[..haves.len().min(limit)]
            } else {
                haves
            };
            let (request, mode) = legacy(wants, haves, &self, Round::Done, shallow, depth.as_ref(), filter)?;
            self.upload.request(&request)?;
            if depth.is_some() {
                shallow_lines(&mut Reader::new(&mut self.upload), change)?;
                if !self.http_legacy() {
                    self.send_haves(haves, Round::Done)?;
                }
            }
            return self.legacy_pack(haves, &[], mode);
        }
        let header = self.caps.header(super::Command::Fetch)?;
        let request = protocol::fetch_with(header, wants, haves, Round::Done, (shallow, depth), filter, &self.pack)?;
        self.upload.request(&request)?;
        let mut reader = Metadata::new(&mut self.upload, Some(&self.caps.diagnostics));
        Self::pack_section(&mut reader, &mut self.pack, change)?;
        self.into_pack()
    }

    fn pack_section(
        reader: &mut Metadata<'_, impl Read>,
        options: &mut protocol::PackOptions,
        mut change: impl FnMut(Id<H>, bool) -> io::Result<()>,
    ) -> io::Result<()> {
        reader.banded = options.sideband_all;
        let mut section = section_header::<H>(reader, "packfile")?;
        if section == Section::Shallow {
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
            section = section_header::<H>(reader, "packfile")?;
        }
        if section == Section::Wanted {
            loop {
                match response::<H>(&mut section, reader.read()?)? {
                    Event::Wanted(id, name) => {
                        let value = options.wanted.get_mut(name).ok_or_else(|| invalid("unexpected wanted ref"))?;
                        if !value.is_empty() || id.is_null() {
                            return Err(invalid("invalid wanted ref"));
                        }
                        value.extend_from_slice(id.hex().as_bytes());
                    }
                    Event::Section(Section::Header) => break,
                    _ => return Err(invalid("malformed wanted-refs")),
                }
            }
            section = section_header::<H>(reader, "packfile")?;
        }
        if section == Section::Uris {
            let origin = options.uri_origin.as_deref().ok_or_else(|| invalid("unexpected packfile URIs"))?;
            let _region = fori_core::trace::region("fetch-pack", "packfile-uris");
            let mut remaining = 1usize << 20;
            loop {
                match response::<H>(&mut section, reader.read()?)? {
                    Event::Uri(id, url) if options.uris.len() < 64 => {
                        remaining =
                            remaining.checked_sub(url.len()).ok_or_else(|| invalid("oversized packfile URI list"))?;
                        if !url.starts_with(origin)
                            || url.iter().any(|b| b.is_ascii_control() || matches!(b, b'\\' | b'?' | b'#' | b' '))
                        {
                            return Err(invalid("invalid or cross-origin packfile URI"));
                        }
                        let hash = id.hex().as_bytes().to_vec();
                        if let Some(send) = fori_core::trace::packet_sink() {
                            send(false, &[b"\x01".as_slice(), &hash, b" ", origin, b"<redacted>"].concat());
                        }
                        options.uris.push((hash, url.to_owned()));
                    }
                    Event::Section(Section::Header) => break,
                    _ => return Err(invalid("malformed packfile URI list")),
                }
            }
            fori_core::trace::number("fetch-pack", "packfile-uris/count", options.uris.len());
            section = section_header::<H>(reader, "packfile")?;
        }
        if options.wanted.values().any(Vec::is_empty) {
            return Err(invalid("missing wanted ref"));
        }
        if section != Section::Pack {
            return Err(wrong_section("packfile", section));
        }
        Ok(())
    }

    fn send_haves(&mut self, haves: &[Id<H>], round: Round) -> io::Result<()> {
        let mut request = Vec::new();
        legacy_haves(&mut request, haves, round)?;
        self.upload.request(&request)
    }

    pub fn stateful_rounds(&self) -> bool {
        self.legacy && !self.http_legacy() && self.caps.detailed && self.shallow.is_empty()
    }

    pub fn advertised(&self, id: &Id<H>) -> bool {
        self.advertised.contains(id)
    }

    /// Complete the legacy depth handshake before walking history against the proposed roots.
    /// Continue with empty wants or finish directly. Discard proposals and session on error.
    pub fn stateful_begin(
        &mut self,
        wants: &[Id<H>],
        shallow: &[Id<H>],
        depth: protocol::Depth,
        filter: Option<protocol::BlobFilter>,
        change: impl FnMut(Id<H>, bool) -> io::Result<()>,
    ) -> io::Result<()> {
        if !self.stateful_rounds() || self.stateful_common.is_some() {
            return Err(invalid("invalid stateful negotiation"));
        }
        self.check_options(true, filter)?;
        let (request, _) = legacy(wants, &[], self, Round::Negotiate, shallow, Some(&depth), filter)?;
        self.upload.request(&request)?;
        shallow_lines(&mut Reader::new(&mut self.upload), change)?;
        self.stateful_common = Some(HashSet::new());
        Ok(())
    }

    /// Stateful upload-pack remembers earlier offers. Only the first batch carries wants.
    /// Start with an empty common vector and retain it unchanged between calls.
    pub fn stateful_batch(&mut self, wants: &[Id<H>], haves: &[Id<H>], common: &mut Vec<Id<H>>) -> io::Result<bool> {
        self.stateful_batch_with(wants, haves, common, (&[], None), None, |_, _| Ok(()))
    }

    /// Send shallow roots, depth and filter only with the first wants. Continue with
    /// `stateful_batch(&[], ...)`. Discard the session and proposed boundaries on error.
    pub fn stateful_batch_with(
        &mut self,
        wants: &[Id<H>],
        haves: &[Id<H>],
        common: &mut Vec<Id<H>>,
        (shallow, depth): (&[Id<H>], Option<protocol::Depth>),
        filter: Option<protocol::BlobFilter>,
        change: impl FnMut(Id<H>, bool) -> io::Result<()>,
    ) -> io::Result<bool> {
        if !self.stateful_rounds()
            || haves.is_empty()
            || self.stateful_common.is_some() != wants.is_empty()
            || common.len() != self.stateful_common.as_ref().map_or(0, HashSet::len)
        {
            return Err(invalid("invalid stateful negotiation"));
        }
        if wants.is_empty() {
            if !shallow.is_empty() || depth.is_some() || filter.is_some() {
                return Err(invalid("unexpected options after initial wants"));
            }
            self.send_haves(haves, Round::Negotiate)?;
        } else if let Some(depth) = depth {
            self.stateful_begin(wants, shallow, depth, filter, change)?;
            self.send_haves(haves, Round::Negotiate)?;
        } else {
            self.check_options(!shallow.is_empty(), filter)?;
            let (request, _) = legacy(wants, haves, self, Round::Negotiate, shallow, None, filter)?;
            self.upload.request(&request)?;
            self.stateful_common = Some(HashSet::new());
        }
        let previous = common.len();
        self.stateful_reply(haves, common).inspect_err(|_| {
            if let Some(ids) = &mut self.stateful_common {
                for id in common.drain(previous..) {
                    ids.remove(&id);
                }
            }
        })
    }

    fn stateful_reply(&mut self, haves: &[Id<H>], common: &mut Vec<Id<H>>) -> io::Result<bool> {
        let confirmed = self.stateful_common.as_mut().ok_or_else(|| invalid("missing stateful wants"))?;
        let mut reader = Reader::new(&mut self.upload);
        let mut ready = false;
        let mut offered = None;
        for _ in 0..haves.len() + 2 {
            let row = line(&mut reader)?.ok_or_else(|| invalid("missing negotiation reply"))?;
            if row == b"NAK" {
                self.sent_haves = true;
                return Ok(ready);
            }
            let (id, status) = detailed_ack::<H>(row)?;
            ready |= status == b"ready";
            if confirmed.contains(&id) {
                continue;
            }
            let known = if haves.len() <= 32 {
                haves.contains(&id)
            } else {
                offered.get_or_insert_with(|| haves.iter().collect::<HashSet<_>>()).contains(&id)
            };
            if !known {
                return Err(invalid("acknowledgment of unknown offer"));
            }
            confirmed.insert(id);
            common.push(id);
        }
        Err(invalid("too many acknowledgments"))
    }

    pub fn stateful_done(self, common: &[Id<H>]) -> io::Result<Pack> {
        self.stateful_finish(&[], common)
    }

    /// Finish after `stateful_begin` or `stateful_batch` with fewer than 32 offers and no intervening flush.
    /// Pass the common IDs accumulated by previous batches, not all earlier offers.
    pub fn stateful_finish(mut self, haves: &[Id<H>], common: &[Id<H>]) -> io::Result<Pack> {
        // Git's PIPESAFE_FLUSH: a full batch needs its own reply before done.
        let valid_common = self
            .stateful_common
            .take()
            .is_some_and(|mut ids| ids.len() == common.len() && common.iter().all(|id| ids.remove(id)));
        if !self.stateful_rounds() || haves.len() >= 32 || !valid_common {
            return Err(invalid("invalid stateful negotiation tail"));
        }
        if haves.is_empty() {
            self.upload.request(b"0009done\n")?;
        } else {
            self.send_haves(haves, Round::Done)?;
        }
        self.legacy_pack(haves, common, AckMode::Detailed)
    }

    fn legacy_pack(mut self, haves: &[Id<H>], common: &[Id<H>], mode: AckMode) -> io::Result<Pack> {
        let nak = final_ack(&mut Reader::new(&mut self.upload), haves, common, mode)?;
        let no_common = nak && (self.sent_haves || !haves.is_empty());
        let mut pack = self.into_pack()?;
        pack.no_common = no_common;
        Ok(pack)
    }

    pub fn supports_rounds(&self) -> bool {
        !self.legacy && self.caps.fetch && self.shallow.is_empty()
    }

    pub fn supports_probe(&self) -> bool {
        self.supports_rounds() && self.caps.wait_for_done
    }

    /// A want-less v2 round. The server must never start a pack here.
    pub fn probe(&mut self, haves: &[Id<H>], common: &mut Vec<Id<H>>) -> io::Result<()> {
        if !self.supports_probe() {
            // Git transport.c: server capability diagnostic.
            return Err(invalid("server does not support wait-for-done"));
        }
        let mut request = self.caps.header(super::Command::Fetch)?;
        Packet::Data(b"wait-for-done").encode(&mut request)?;
        let mut buf = Vec::with_capacity(70);
        for id in haves {
            buf.clear();
            buf.extend_from_slice(b"have ");
            buf.extend_from_slice(id.hex().as_bytes());
            buf.push(b'\n');
            Packet::Data(&buf).encode(&mut request)?;
        }
        Packet::Flush.encode(&mut request)?;
        self.upload.request(&request)?;
        let mut reader = Metadata::new(&mut self.upload, None);
        if Self::acknowledgments(&mut reader, haves, common)? {
            common.clear();
            return Err(invalid("unexpected ready in negotiation-only response"));
        }
        self.end_round(common)
    }

    pub fn negotiate(self, wants: &[Id<H>], haves: &[Id<H>], common: &mut Vec<Id<H>>) -> io::Result<Progress<H>> {
        self.negotiate_with(wants, haves, common, |_, _| Err(unsupported("fetch from a shallow server")))
    }

    pub fn negotiate_with(
        self,
        wants: &[Id<H>],
        haves: &[Id<H>],
        common: &mut Vec<Id<H>>,
        change: impl FnMut(Id<H>, bool) -> io::Result<()>,
    ) -> io::Result<Progress<H>> {
        self.negotiate_filtered_with(wants, haves, common, None, change)
    }

    /// Repeat the filter on every round: a ready response already contains the pack.
    pub fn negotiate_filtered_with(
        self,
        wants: &[Id<H>],
        haves: &[Id<H>],
        common: &mut Vec<Id<H>>,
        filter: Option<protocol::BlobFilter>,
        change: impl FnMut(Id<H>, bool) -> io::Result<()>,
    ) -> io::Result<Progress<H>> {
        self.negotiate_shallow_with(wants, haves, common, &[], filter, change)
    }

    /// Repeat the client's original boundaries without requesting a depth change.
    pub fn negotiate_shallow_with(
        self,
        wants: &[Id<H>],
        haves: &[Id<H>],
        common: &mut Vec<Id<H>>,
        shallow: &[Id<H>],
        filter: Option<protocol::BlobFilter>,
        change: impl FnMut(Id<H>, bool) -> io::Result<()>,
    ) -> io::Result<Progress<H>> {
        self.negotiate_depth_with(wants, haves, common, (shallow, None), filter, change)
    }

    /// Repeat the original boundaries and depth on every round, including the one returning a pack.
    pub fn negotiate_depth_with(
        mut self,
        wants: &[Id<H>],
        haves: &[Id<H>],
        common: &mut Vec<Id<H>>,
        (shallow, depth): (&[Id<H>], Option<protocol::Depth>),
        filter: Option<protocol::BlobFilter>,
        change: impl FnMut(Id<H>, bool) -> io::Result<()>,
    ) -> io::Result<Progress<H>> {
        if !self.supports_rounds() {
            return Err(unsupported("protocol v2 fetch round"));
        }
        self.check_options(depth.is_some() || !shallow.is_empty(), filter)?;
        let header = self.caps.header(super::Command::Fetch)?;
        let request =
            protocol::fetch_with(header, wants, haves, Round::Negotiate, (shallow, depth), filter, &self.pack)?;
        self.upload.request(&request)?;
        let mut reader = Metadata::new(&mut self.upload, Some(&self.caps.diagnostics));
        reader.banded = self.pack.sideband_all;
        if !Self::acknowledgments(&mut reader, haves, common)? {
            self.end_round(common)?;
            return Ok(Progress::Continue(self));
        }
        Self::pack_section(&mut reader, &mut self.pack, change)?;
        Ok(Progress::Ready(self.into_pack()?))
    }

    fn end_round(&mut self, common: &mut Vec<Id<H>>) -> io::Result<()> {
        self.upload.end_response().inspect_err(|_| common.clear())
    }

    fn acknowledgments(
        reader: &mut Metadata<'_, impl Read>,
        haves: &[Id<H>],
        common: &mut Vec<Id<H>>,
    ) -> io::Result<bool> {
        // Reuse the previous round's buffer, but never expose a partial or stale ACK list on failure.
        let mut confirmed = std::mem::take(common);
        confirmed.clear();
        let mut section = section_header::<H>(reader, "acknowledgments")?;
        if section != Section::Acks {
            return Err(wrong_section("acknowledgments", section));
        }
        let mut offered = None;
        let mut nak = false;
        let mut ready = false;
        loop {
            match response::<H>(&mut section, reader.read()?)? {
                Event::Ack(id) if !ready && !nak && confirmed.len() < haves.len() => {
                    // Most rounds have no ACK or only one. Index larger offers only on repeated lookups.
                    let known = if confirmed.is_empty() || haves.len() <= 32 {
                        haves.contains(&id)
                    } else {
                        offered.get_or_insert_with(|| haves.iter().collect::<HashSet<_>>()).contains(&id)
                    };
                    if !known {
                        return Err(invalid("unexpected acknowledgment"));
                    }
                    confirmed.push(id);
                }
                Event::Nak if !ready && !nak && confirmed.is_empty() => nak = true,
                Event::Ready if !ready && !nak => ready = true,
                Event::Section(Section::End) if !ready && (nak || !confirmed.is_empty()) => break,
                Event::Section(Section::Header) if ready => break,
                Event::Section(Section::Header) => {
                    return Err(invalid("expected no other sections to be sent after no 'ready'"));
                }
                Event::Section(Section::End) if ready => {
                    return Err(invalid("expected packfile to be sent after 'ready'"));
                }
                _ => return Err(invalid("unexpected acknowledgment")),
            }
        }
        *common = confirmed;
        Ok(ready)
    }

    pub fn fetch(self, wants: &[Id<H>], haves: &[Id<H>]) -> io::Result<Pack> {
        if !self.shallow.is_empty() {
            return Err(unsupported("fetch from a shallow server"));
        }
        self.fetch_with(wants, haves, &[], None, None, |_, _| Err(unsupported("fetch from a shallow server")))
    }
}

fn shallow_lines<H: HashKind>(
    reader: &mut Reader<impl Read>,
    mut change: impl FnMut(Id<H>, bool) -> io::Result<()>,
) -> io::Result<()> {
    let mut remaining = 1_000_000usize;
    while let Some(row) = line(reader)? {
        remaining = remaining.checked_sub(1).ok_or_else(|| invalid("too many shallow boundaries"))?;
        let (raw, add) = if let Some(raw) = row.strip_prefix(b"shallow ") {
            (raw, true)
        } else if let Some(raw) = row.strip_prefix(b"unshallow ") {
            (raw, false)
        } else {
            return Err(invalid("invalid shallow boundary"));
        };
        change(Id::from_hex(raw).ok_or_else(|| invalid("invalid shallow id"))?, add)?;
    }
    Ok(())
}

fn ready_pack<H: HashKind>(
    input: impl Read,
    haves: &[Id<H>],
    deepen: bool,
    mut change: impl FnMut(Id<H>, bool) -> io::Result<()>,
) -> io::Result<bool> {
    let mut reader = Reader::new(input);
    let mut boundary = Vec::new();
    if deepen {
        // The final RPC repeats these lines if the first did not reach ready.
        shallow_lines(&mut reader, |id, add| {
            boundary.push((id, add));
            Ok(())
        })?;
    }
    let mut ready = false;
    for _ in 0..haves.len().saturating_add(2) {
        let row = line(&mut reader)?.ok_or_else(|| invalid("missing negotiation reply"))?;
        if row == b"NAK" {
            if !ready {
                return Ok(false);
            }
            let last = line(&mut reader)?.ok_or_else(|| invalid("missing final ACK"))?;
            if last == b"NAK" {
                return Err(invalid("expected final ACK"));
            }
            ack(last, haves, &[])?;
            for (id, add) in boundary {
                change(id, add)?;
            }
            return Ok(true);
        }
        let (id, status) = detailed_ack::<H>(row)?;
        if !haves.contains(&id) {
            return Err(invalid("unexpected detailed acknowledgment"));
        }
        ready |= status == b"ready";
    }
    Err(invalid("too many acknowledgments"))
}

#[test]
fn detailed_ack_distinguishes_common_from_ready() {
    use fori_core::Sha1;
    let row = b"ACK 1111111111111111111111111111111111111111 common";
    assert_eq!(detailed_ack::<Sha1>(row).unwrap().1, b"common");
    assert!(detailed_ack::<Sha1>(b"ACK 1111111111111111111111111111111111111111 unknown").is_err());
}

fn detailed_ack<H: HashKind>(row: &[u8]) -> io::Result<(Id<H>, &[u8])> {
    let mut parts = row.strip_prefix(b"ACK ").unwrap_or_default().splitn(2, |&c| c == b' ');
    match (parts.next().and_then(Id::from_hex), parts.next()) {
        (Some(id), Some(status @ (b"ready" | b"common"))) => Ok((id, status)),
        _ => Err(invalid("invalid negotiation reply")),
    }
}

// A `done` request has no have-flush: at most one status per offer,
// then a bare ACK (or NAK without common history), then the pack. Return true only for a terminal NAK.
fn final_ack<H: HashKind>(
    reader: &mut Reader<impl Read>,
    haves: &[Id<H>],
    common: &[Id<H>],
    mode: AckMode,
) -> io::Result<bool> {
    for count in 0..=haves.len() {
        let row = line(reader)?.ok_or_else(|| invalid("missing fetch response"))?;
        if mode == AckMode::Single || row == b"NAK" || row.len() == 4 + H::LEN * 2 {
            if (count != 0 || !common.is_empty()) && row == b"NAK" {
                return Err(invalid("expected final ACK"));
            }
            ack(row, haves, common)?;
            return Ok(row == b"NAK");
        }
        let id = if mode == AckMode::Multi {
            row.strip_prefix(b"ACK ")
                .and_then(|r| r.strip_suffix(b" continue"))
                .and_then(Id::from_hex)
                .ok_or_else(|| invalid("invalid multi-ack reply"))?
        } else {
            detailed_ack::<H>(row)?.0
        };
        if !haves.contains(&id) && !common.contains(&id) {
            return Err(invalid("acknowledgment of unknown offer"));
        }
    }
    Err(invalid("too many acknowledgments"))
}

fn ack<H: HashKind>(response: &[u8], haves: &[Id<H>], common: &[Id<H>]) -> io::Result<()> {
    if response != b"NAK"
        && !response
            .strip_prefix(b"ACK ")
            .and_then(Id::<H>::from_hex)
            .is_some_and(|id| haves.contains(&id) || common.contains(&id))
    {
        return Err(invalid("unexpected upload-pack acknowledgment"));
    }
    Ok(())
}

pub struct Pack {
    no_common: bool,
    pub local_progress: bool,
    pub uris: Vec<(Vec<u8>, Vec<u8>)>,
    upload: Channel,
    diagnostics: super::push::Diagnostics,
    wanted: std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
    storage: Vec<u8>,
    raw: bool,
    pending: Range<usize>,
    progress: metadata::Line,
    trace_prefix: &'static [u8],
    finished: bool,
}

impl Pack {
    /// True only when a legacy peer ended negotiation with NAK after at least one have.
    pub fn no_common(&self) -> bool {
        self.no_common
    }

    pub fn wanted(&self, name: &[u8]) -> Option<&[u8]> {
        self.wanted.get(name).map(Vec::as_slice)
    }

    fn new(upload: Channel, framing: Framing) -> io::Result<Self> {
        // Git send_sideband counts the four header bytes in DEFAULT_PACKET_MAX.
        let capacity = if framing == Framing::Sideband { 1000 - 4 } else { packet::MAX_DATA };
        let mut pack = Self {
            diagnostics: Default::default(),
            local_progress: false,
            no_common: false,
            wanted: Default::default(),
            uris: Vec::new(),
            upload: upload.streaming_pack(),
            storage: vec![0; capacity],
            raw: framing == Framing::Raw,
            pending: 0..0,
            progress: Default::default(),
            trace_prefix: b"PACK",
            finished: false,
        };
        if pack.raw {
            // Raw upload-pack ends at EOF, not a pkt-line flush. No more requests
            // follow done; a duplex service may wait for stdin to close before exit.
            if let Channel::Stream(child) = &mut pack.upload {
                child.input = Box::new(io::sink());
            }
            let signature = &mut pack.storage[..4];
            pack.upload.read_exact(signature)?;
            if signature != b"PACK" {
                return Err(invalid("expected raw pack"));
            }
            fori_core::trace::pack(signature);
            pack.pending = 0..4;
        }
        Ok(pack)
    }

    fn advance(&mut self) -> io::Result<()> {
        while self.pending.is_empty() && !self.finished {
            if self.raw {
                let n = self.upload.read(&mut self.storage)?;
                self.finished = n == 0;
                self.pending = 0..n;
                fori_core::trace::pack(&self.storage[..n]);
                break;
            }
            let mut prefix = [0; 4];
            self.upload.read_exact(&mut prefix)?;
            let len = packet::header(&prefix)?;
            if len == 0 {
                if let Some(send) = fori_core::trace::packet_sink() {
                    send(false, b"0000");
                }
                self.progress.finish(&self.diagnostics, &mut io::stderr().lock());
                self.finished = true;
                break;
            }
            let size = len.checked_sub(4).ok_or_else(|| invalid("unexpected marker in pack"))?;
            let buf = self.storage.get_mut(..size).ok_or_else(|| invalid("packet too large"))?;
            self.upload.read_exact(buf)?;
            match packet::sideband(buf)? {
                Band::Pack(bytes) => {
                    if trace_signature(&mut self.trace_prefix, bytes)
                        && let Some(send) = fori_core::trace::packet_sink()
                    {
                        send(false, b"\x01PACK");
                    }
                    fori_core::trace::pack(bytes);
                    self.pending = 1..size;
                }
                Band::Fatal(_) => {
                    self.progress.finish(&self.diagnostics, &mut io::stderr().lock());
                    return Err(invalid("remote failed while sending pack"));
                }
                Band::Progress(bytes) => {
                    self.progress.receive(&self.diagnostics, &mut io::stderr().lock(), bytes);
                }
            }
        }
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.advance()?;
        if !self.finished {
            return Err(invalid("unconsumed pack data"));
        }
        self.upload.end_response()?;
        self.upload.finish()
    }
}

// Packet traces get one marker, never binary data, even if the signature spans packets.
fn trace_signature(remaining: &mut &'static [u8], bytes: &[u8]) -> bool {
    if remaining.is_empty() {
        return false;
    }
    if bytes.starts_with(remaining) {
        *remaining = &[];
        return true;
    }
    *remaining = remaining.strip_prefix(bytes).unwrap_or_default();
    false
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
mod stateful;

#[cfg(test)]
mod tests {
    use super::*;
    use fori_core::{Sha1, Sha256};
    use std::path::Path;
    use std::process::Command;

    #[test]
    fn legacy_final_ack_stops_before_the_pack() -> io::Result<()> {
        use AckMode::{Detailed, Multi, Single};
        let tip = Id::<Sha1>::from_hex(&[b'1'; 40]).unwrap();
        let base = Id::<Sha1>::from_hex(&[b'2'; 40]).unwrap();
        let ack = format!("ACK {tip}");
        let common = format!("{ack} common");
        let ready = format!("ACK {base} ready");
        let more = format!("{ack} continue");
        let unknown = format!("ACK {} common", "3".repeat(40));
        for (mode, rows, valid) in [
            (Single, vec![ack.as_str()], true),
            (Single, vec![&common, &ack], false),
            (Detailed, vec!["NAK"], true),
            (Detailed, vec![&common, &ready, &ack], true),
            (Detailed, vec![&common, &common, &common, &ack], false),
            (Detailed, vec![&common, "NAK"], false),
            (Detailed, vec![&common], false),
            (Detailed, vec![&unknown, &ack], false),
            (Detailed, vec![&more, &ack], false),
            (Multi, vec![&more, &ack], true),
            (Multi, vec![&common, &ack], false),
            (Multi, vec![&more, "NAK"], false),
            (Multi, vec![&more, "ACK bad"], false),
        ] {
            let mut input = Vec::new();
            for row in &rows {
                Packet::Data(row.as_bytes()).encode(&mut input)?;
            }
            let pack = Packet::Data(b"\x01PACK");
            pack.encode(&mut input)?;
            let mut reader = Reader::new(input.as_slice());
            assert_eq!(final_ack(&mut reader, &[tip, base], &[], mode).is_ok(), valid, "{mode:?} {rows:?}");
            if valid {
                assert_eq!(reader.read()?, pack);
            }
        }
        Ok(())
    }

    #[test]
    fn legacy_capabilities_follow_the_offer_and_batch_size() -> io::Result<()> {
        for (extra, expected, mode) in [
            ("", " side-band-64k", AckMode::Single),
            (" multi_ack", " multi_ack side-band-64k", AckMode::Multi),
            (" multi_ack multi_ack_detailed no-done", " multi_ack_detailed side-band-64k", AckMode::Detailed),
        ] {
            let id = Id::<Sha256>::from_hex(&[b'1'; 64]).unwrap();
            let line = format!("{id} HEAD\0side-band-64k object-format=sha256{extra}\n");
            let mut helper = Command::new("/bin/sh");
            let body = line.replace('\0', "\\000");
            helper.arg("-c").arg(format!("printf '{:04x}{body}0000'", line.len() + 4));
            let peer = crate::session::Negotiated::start(crate::process::Upload::local(helper, Path::new("."))?)?;
            let session = peer.list::<Sha256>(|_| Ok(()))?;
            for n in [0, 1, 16, 17] {
                let (request, selected) = legacy(&[id, id], &vec![id; n], &session, Round::Done, &[], None, None)?;
                assert_eq!(selected, if n > 16 { AckMode::Single } else { mode });
                let suffix = if n > 16 { " side-band-64k" } else { expected };
                let mut reader = Reader::new(request.as_slice());
                assert_eq!(super::line(&mut reader)?, Some(format!("want {id}{suffix}").as_bytes()));
                assert_eq!(super::line(&mut reader)?, Some(format!("want {id}").as_bytes()));
            }
        }
        Ok(())
    }

    #[test]
    fn legacy_depth_requires_every_requested_capability() -> io::Result<()> {
        for (extra, since, exclude) in [
            ("", false, false),
            (" deepen-since", true, false),
            (" deepen-not", false, true),
            (" deepen-since deepen-not", true, true),
        ] {
            let id = "1".repeat(40);
            let line = format!("{id} HEAD\0shallow side-band-64k{extra}\n");
            let mut helper = Command::new("/bin/sh");
            let body = line.replace('\0', "\\000");
            helper.arg("-c").arg(format!("printf '{:04x}{body}0000'", line.len() + 4));
            let peer = crate::session::Negotiated::start(crate::process::Upload::local(helper, Path::new("."))?)?;
            let session = peer.list::<Sha1>(|_| Ok(()))?;
            for (date, names, supported) in
                [(true, false, since), (false, true, exclude), (true, true, since && exclude)]
            {
                let depth = protocol::Depth::Revisions {
                    since: date.then_some(123),
                    exclude: if names { vec![b"a".to_vec(), b"b".to_vec()] } else { Vec::new() },
                };
                assert_eq!(session.supports_depth_request(&depth), supported, "{extra} {depth:?}");
            }
        }
        Ok(())
    }

    #[test]
    fn shallow_round_requires_advertised_support() -> io::Result<()> {
        let open = || {
            let mut helper = Command::new("/bin/sh");
            helper.arg("-c").arg(r"printf '000eversion 2\n0011fetch=filter\n0000'");
            crate::session::Negotiated::start(crate::process::Upload::local(helper, Path::new("."))?)?.by_id::<Sha1>()
        };
        let session = open()?;
        let tip = Id::from_hex(&[b'1'; 40]).unwrap();
        let result = session.negotiate_depth_with(
            &[tip],
            &[tip],
            &mut Vec::new(),
            (&[], Some(protocol::Depth::Unshallow)),
            None,
            |_, _| Ok(()),
        );
        assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::Unsupported
            && e.to_string().contains("server lacks v2 shallow support")));
        let result = open()?.negotiate_shallow_with(
            &[tip],
            &[tip],
            &mut Vec::new(),
            &[tip],
            Some(protocol::BlobFilter::OMIT),
            |_, _| Ok(()),
        );
        assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::Unsupported
            && e.to_string().contains("server lacks v2 shallow support")));
        Ok(())
    }

    #[test]
    fn direct_fetch_still_requires_fetch_capability() -> io::Result<()> {
        let mut helper = Command::new("/bin/sh");
        helper.arg("-c").arg(r"printf '000eversion 2\n0000'");
        let peer = crate::session::Negotiated::start(crate::process::Upload::local(helper, Path::new("."))?)?;
        let session = peer.by_id::<Sha1>()?;
        let tip = Id::from_hex(&[b'1'; 40]).unwrap();
        let Err(err) = session.fetch_with(&[tip], &[], &[], None, None, |_, _| Ok(())) else {
            panic!("sent fetch without capability");
        };
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
        assert!(err.to_string().contains("server lacks fetch"));
        Ok(())
    }

    #[test]
    fn want_ref_accepts_only_head_outside_refs() -> io::Result<()> {
        let mut helper = Command::new("/bin/sh");
        helper.arg("-c").arg(r"printf '000eversion 2\n0016fetch=ref-in-want\n0000'");
        let peer = crate::session::Negotiated::start(crate::process::Upload::local(helper, Path::new("."))?)?;
        let mut session = peer.by_id::<Sha1>()?;
        for name in ["head", "HEAD/child", "HEAD ", "HEAD\n", "ORIG_HEAD", "main", "refs/heads/a\nb"] {
            assert!(session.want_ref(name.as_bytes()).is_err(), "{name:?}");
        }
        session.want_ref(b"HEAD")?;
        session.want_ref(b"HEAD")?;
        session.want_ref(b"refs/heads/main")?;
        let header = session.caps.header(crate::session::Command::Fetch)?;
        let request = protocol::fetch_with::<Sha1>(header, &[], &[], Round::Done, (&[], None), None, &session.pack)?;
        let request = String::from_utf8(request).unwrap();
        assert_eq!(request.matches("want-ref ").count(), 2);
        assert!(request.contains("want-ref HEAD\n"));
        assert!(request.contains("want-ref refs/heads/main\n"));
        Ok(())
    }

    #[test]
    fn wanted_head_requires_one_exact_non_null_reply() -> io::Result<()> {
        let id = "1".repeat(64);
        let head = format!("{id} HEAD");
        let branch = format!("{id} refs/heads/main");
        for (lines, valid) in [
            (vec![head.clone(), branch.clone()], true),
            (vec![branch.clone()], false),
            (vec![head.clone()], false),
            (vec![head.clone(), head, branch.clone()], false),
            (vec![format!("{id} head"), branch.clone()], false),
            (vec![format!("{id} HEAD/child"), branch.clone()], false),
            (vec![format!("{} HEAD", "0".repeat(64)), branch.clone()], false),
            (vec![format!("{} HEAD", "1".repeat(40)), branch], false),
        ] {
            let mut options = protocol::PackOptions::default();
            options.wanted.insert(b"HEAD".to_vec(), Vec::new());
            options.wanted.insert(b"refs/heads/main".to_vec(), Vec::new());
            let mut input = Vec::new();
            Packet::Data(b"wanted-refs\n").encode(&mut input)?;
            for line in &lines {
                Packet::Data(line.as_bytes()).encode(&mut input)?;
            }
            Packet::Delimiter.encode(&mut input)?;
            Packet::Data(b"packfile\n").encode(&mut input)?;
            let result = Session::<Sha256>::pack_section(
                &mut Metadata::new(input.as_slice(), None),
                &mut options,
                |_, _| Ok(()),
            );
            assert_eq!(result.is_ok(), valid, "{lines:?}");
            if valid {
                assert_eq!(options.wanted[b"HEAD".as_slice()], id.as_bytes());
            }
        }
        Ok(())
    }

    #[test]
    fn wrong_ack_section_reports_only_known_headers() -> io::Result<()> {
        for name in ["packfile", "packfile-uris", "wanted-refs", "shallow-info"] {
            for banded in [false, true] {
                let mut input = Vec::new();
                let prefix = if banded { "\x01" } else { "" };
                Packet::Data(format!("{prefix}{name}\n").as_bytes()).encode(&mut input)?;
                let mut reader = Metadata::new(input.as_slice(), None);
                reader.banded = banded;
                let mut common = vec![Id::null()];
                let err = Session::<Sha1>::acknowledgments(&mut reader, &[], &mut common).unwrap_err();
                assert!(common.is_empty());
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                let diagnostic = err.downcast::<fori_core::Error>()?;
                assert_eq!(diagnostic.to_string(), format!("expected 'acknowledgments', received '{name}'"));
            }
        }
        let mut input = Vec::new();
        Packet::Data(b"unknown private-value\n").encode(&mut input)?;
        let err = Session::<Sha1>::acknowledgments(&mut Metadata::new(input.as_slice(), None), &[], &mut Vec::new())
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
        assert!(!err.to_string().contains("private-value"));
        Ok(())
    }

    #[test]
    fn wrong_pack_section_after_optional_headers() -> io::Result<()> {
        for (first, wrong) in [("shallow-info", "acknowledgments"), ("wanted-refs", "shallow-info")] {
            let mut input = Vec::new();
            Packet::Data(first.as_bytes()).encode(&mut input)?;
            Packet::Delimiter.encode(&mut input)?;
            Packet::Data(wrong.as_bytes()).encode(&mut input)?;
            let err = Session::<Sha256>::pack_section(
                &mut Metadata::new(input.as_slice(), None),
                &mut protocol::PackOptions::default(),
                |_, _| Ok(()),
            )
            .unwrap_err();
            assert_eq!(err.to_string(), format!("expected 'packfile', received '{wrong}'"));
        }
        Ok(())
    }

    #[test]
    fn large_ack_round_preserves_order_and_checks_every_offer() -> io::Result<()> {
        let haves: Vec<_> = (1..=64).map(|n| Id::<Sha256>::from_hex(format!("{n:064x}").as_bytes()).unwrap()).collect();
        let mut input = Vec::new();
        Packet::Data(b"acknowledgments\n").encode(&mut input)?;
        for id in haves.iter().rev() {
            Packet::Data(format!("ACK {id}\n").as_bytes()).encode(&mut input)?;
        }
        Packet::Flush.encode(&mut input)?;
        let mut common = Vec::new();
        assert!(!Session::acknowledgments(&mut Metadata::new(input.as_slice(), None), &haves, &mut common)?);
        assert!(common.iter().eq(haves.iter().rev()));
        let mut changed = haves;
        changed[0] = Id::null();
        let err =
            Session::acknowledgments(&mut Metadata::new(input.as_slice(), None), &changed, &mut common).unwrap_err();
        assert_eq!(err.to_string(), "unexpected acknowledgment");
        assert!(common.is_empty());
        Ok(())
    }

    #[test]
    fn banded_acknowledgments_clear_partial_results_on_failure() -> io::Result<()> {
        let tip = Id::<Sha1>::from_hex(&[b'1'; 40]).unwrap();
        for (tail, valid) in [
            (b"\x01ready".as_slice(), true),
            (b"ready", false),
            (b"\x03failure", false),
            (b"\x04unknown", false),
            (b"\x01", false),
            (b"", false),
        ] {
            let mut bytes = Vec::new();
            for line in [
                b"\x02".as_slice(),
                b"\x01acknowledgments\n",
                format!("\x01ACK {tip}\n").as_bytes(),
                b"\x02progress\n",
                tail,
            ] {
                Packet::Data(line).encode(&mut bytes)?;
            }
            Packet::Delimiter.encode(&mut bytes)?;
            Packet::Data(b"\x02").encode(&mut bytes)?;
            Packet::Data(b"\x01packfile\n").encode(&mut bytes)?;
            Packet::Data(b"\x01PACK").encode(&mut bytes)?;
            let mut reader = Metadata::new(bytes.as_slice(), None);
            reader.banded = true;
            let mut common = vec![Id::null()];
            let result = Session::acknowledgments(&mut reader, &[tip], &mut common);
            if valid {
                assert!(result?);
                assert_eq!(common, [tip]);
                let mut options = protocol::PackOptions { sideband_all: true, ..Default::default() };
                Session::<Sha1>::pack_section(&mut reader, &mut options, |_, _| Ok(()))?;
                assert_eq!(reader.packets.into_inner(), b"0009\x01PACK");
            } else {
                assert!(result.is_err(), "{tail:?}");
                assert!(common.is_empty());
            }
        }
        Ok(())
    }

    #[test]
    fn ack_round_requires_the_correct_terminator() -> io::Result<()> {
        let tip = Id::<Sha1>::from_hex(&[b'1'; 40]).unwrap();
        let ack = format!("ACK {tip}");
        let ack = ack.as_bytes();
        for (rows, marker, expected) in [
            (vec![ack], Packet::Flush, Some(false)),
            (vec![ack, b"ready"], Packet::Delimiter, Some(true)),
            (vec![b"NAK".as_slice()], Packet::Flush, Some(false)),
            (vec![ack, b"ready"], Packet::Flush, None),
            (vec![ack], Packet::Delimiter, None),
            (vec![ack, ack], Packet::Flush, None),
            (vec![ack, b"NAK"], Packet::Flush, None),
            (vec![ack], Packet::ResponseEnd, None),
            (vec![], Packet::Flush, None),
        ] {
            let mut input = Vec::new();
            Packet::Data(b"acknowledgments").encode(&mut input)?;
            for row in &rows {
                Packet::Data(row).encode(&mut input)?;
            }
            marker.encode(&mut input)?;
            let mut common = vec![Id::null()];
            let result = Session::acknowledgments(&mut Metadata::new(input.as_slice(), None), &[tip], &mut common);
            assert_eq!(result.ok(), expected, "{rows:?} {marker:?}");
            if expected.is_some() && rows.contains(&ack) {
                assert_eq!(common, [tip]);
            } else {
                assert!(common.is_empty());
            }
        }
        Ok(())
    }

    fn fixture(tail: &str, code: u8) -> io::Result<Pack> {
        let mut helper = Command::new("/bin/sh");
        helper.arg("-c").arg(format!(r"printf '0009\001PACK0006\002.{tail}'; exit {code}"));
        Pack::new(Channel::Stream(crate::process::Upload::local(helper, Path::new("."))?), Framing::Sideband64k)
    }

    #[test]
    fn trace_marker_requires_one_complete_leading_signature() {
        for split in 0..=4 {
            let mut remaining: &'static [u8] = b"PACK";
            let bytes = b"PACKbody";
            assert_eq!(trace_signature(&mut remaining, &bytes[..split]), split == 4);
            assert!(!trace_signature(&mut remaining, b""));
            assert_eq!(trace_signature(&mut remaining, &bytes[split..]), split != 4);
            assert!(!trace_signature(&mut remaining, b"PACK"));
        }
        for first in [b"bad".as_slice(), b"PAC"] {
            let mut remaining: &'static [u8] = b"PACK";
            assert!(!trace_signature(&mut remaining, first));
            assert!(!trace_signature(&mut remaining, b"X"));
            assert!(!trace_signature(&mut remaining, b"PACK"));
        }
    }

    #[test]
    fn raw_completion_requires_eof_and_success() -> io::Result<()> {
        for (tail, code, success) in [("", 0, true), ("0000", 0, false), ("", 1, false), ("0000", 7, false)] {
            let mut helper = Command::new("/bin/sh");
            helper.arg("-c").arg(format!("printf 'PACK{tail}'; exit {code}"));
            let child = crate::process::Upload::local(helper, Path::new("."))?;
            let mut pack = Pack::new(Channel::Stream(child), Framing::Raw)?;
            let mut signature = [0; 4];
            pack.read_exact(&mut signature)?;
            assert_eq!(&signature, b"PACK");
            let result = pack.finish();
            assert_eq!(result.is_ok(), success);
            if let Err(error) = result {
                let exit = crate::process::remote_status(&error).and_then(|status| status.code());
                assert_eq!(exit, tail.is_empty().then_some(code));
            }
        }
        Ok(())
    }

    #[test]
    fn completion_requires_flush_and_success() -> io::Result<()> {
        for (tail, code, success) in [
            ("0000", 0, true),
            ("0000", 1, false),
            ("", 0, false),
            (r"0008\001x", 0, false),
            (r"0006\003!0000", 0, false),
            (r"0006\003!0000", 7, false),
            (r"0006\001x0000", 0, false),
        ] {
            let mut reader = fixture(tail, code)?;
            let mut bytes = [0; 4];
            for byte in &mut bytes {
                reader.read_exact(std::slice::from_mut(byte))?;
            }
            assert_eq!(&bytes, b"PACK");
            let result = reader.finish();
            assert_eq!(result.is_ok(), success, "{tail} status {code}");
            if let Err(error) = result {
                let exit = crate::process::remote_status(&error).and_then(|status| status.code());
                assert_eq!(exit, (tail == "0000").then_some(i32::from(code)));
            }
        }
        Ok(())
    }
}
