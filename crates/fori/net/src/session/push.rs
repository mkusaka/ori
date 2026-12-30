//! receive-pack v0: no replay, even if the final response is lost.
mod diagnostics;
pub(super) mod sideband;
use super::{Session, line};
use crate::{
    invalid,
    packet::{Packet, Reader},
    unsupported,
};
pub use diagnostics::{Controls, Diagnostics};

pub type PackWriter<'a> = Box<dyn FnOnce(&mut dyn Write) -> io::Result<()> + 'a>;
pub type Export =
    fn(&mut crate::process::Upload, Format, &[(&[u8], fori_core::Hex)], PackWriter<'_>) -> io::Result<Vec<Status>>;
use fori_core::{Format, HashKind, Id};
use std::{
    collections::HashMap,
    io::{self, BufReader, Read, Write},
};

pub struct Update<'a, H: HashKind> {
    pub old: Id<H>,
    pub new: Id<H>,
    pub name: &'a [u8],
}

#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    Accepted,
    Missing,
    Rejected(Vec<u8>),
    UnpackFailed(Vec<u8>),
}

/// A proc-receive hook can turn a single command into several updates.
/// Absent fields inherit the corresponding field of the submitted command.
pub struct Rewrite<H: HashKind> {
    pub name: Option<Vec<u8>>,
    pub old: Option<Id<H>>,
    pub new: Option<Id<H>>,
    pub forced: bool,
}

impl<H: HashKind> Rewrite<H> {
    fn option(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut fields = bytes.splitn(2, |&b| b == b' ');
        let key = fields.next().unwrap_or_default();
        let value = fields.next().unwrap_or_default();
        let oid = || Id::from_hex(value).ok_or_else(|| invalid("invalid reported object ID"));
        match key {
            b"refname" => {
                super::check_name(value)?;
                if !value.starts_with(b"refs/") {
                    return Err(invalid("invalid reported refname"));
                }
                self.name = Some(value.to_vec());
            }
            b"old-oid" => self.old = Some(oid()?),
            b"new-oid" => self.new = Some(oid()?),
            b"forced-update" => self.forced = true,
            _ => (),
        }
        Ok(())
    }
}

pub struct Reports<H: HashKind> {
    pub unpack_failed: bool,
    pub statuses: Vec<Status>,
    pub rewrites: HashMap<usize, Vec<Rewrite<H>>>,
}

#[derive(Debug)]
struct InvalidReportStatus;

impl std::fmt::Display for InvalidReportStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid push status")
    }
}

impl std::error::Error for InvalidReportStatus {}

/// An unknown status token named a still-pending command after `unpack ok`.
/// This is a failed parse, not a receipt. No part of the report can authorize
/// tracking updates or a retry, and the peer may already have applied the push.
pub fn invalid_report_status(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|cause| cause.is::<InvalidReportStatus>())
}

fn report<H: HashKind>(input: impl Read, changes: &[Update<'_, H>], v2: bool) -> io::Result<Reports<H>> {
    let mut packets = Reader::new(input);
    let unpack = line(&mut packets)?
        .and_then(|v| v.strip_prefix(b"unpack "))
        .filter(|v| !v.is_empty() && !v.contains(&b'\n') && !v.contains(&b'\r'))
        .ok_or_else(|| invalid("remote did not confirm unpacking"))?;
    let failed = unpack != b"ok";
    if failed {
        eprintln!("error: remote unpack failed: {}", String::from_utf8_lossy(unpack));
    }
    let positions: HashMap<_, _> = changes.iter().enumerate().map(|(i, c)| (c.name, i)).collect();
    let mut rewrites: HashMap<usize, Vec<Rewrite<H>>> = HashMap::new();
    let mut current = None;
    let mut start = true;
    let mut results: Vec<Option<Status>> = (0..changes.len()).map(|_| None).collect();
    while let Some(reply) = line(&mut packets)? {
        if reply.contains(&b'\n') || reply.contains(&b'\r') {
            return Err(invalid("invalid push status line"));
        }
        if v2 && let Some(option) = reply.strip_prefix(b"option ") {
            let index = current.ok_or_else(|| invalid("push option without accepted command"))?;
            let list = rewrites.entry(index).or_default();
            if start {
                list.push(Rewrite { name: None, old: None, new: None, forced: false });
                start = false;
            }
            list.last_mut().ok_or_else(|| invalid("missing push report"))?.option(option)?;
            continue;
        }
        let (name, status) = if let Some(name) = reply.strip_prefix(b"ok ") {
            // receive-report can change the unpack result independently of each ref.
            (name, Status::Accepted)
        } else if let Some(reason) = reply.strip_prefix(b"ng ") {
            let mut fields = reason.splitn(2, |&b| b == b' ');
            let name = fields.next().ok_or_else(|| invalid("missing rejected reference"))?;
            let text = fields.next().unwrap_or(b"failed");
            (name, if failed { Status::UnpackFailed(text.to_vec()) } else { Status::Rejected(text.to_vec()) })
        } else {
            // Do not classify unrelated refs, broken option rows or missing fields as a bad verdict.
            let mut fields = reply.splitn(2, |&b| b == b' ');
            if !failed
                && let (Some(token), Some(name)) = (fields.next(), fields.next())
                && !token.is_empty()
                && token != b"option"
                && token.iter().all(u8::is_ascii_graphic)
                && let Some(&index) = positions.get(name)
                && results[index].is_none()
            {
                return Err(io::Error::new(io::ErrorKind::InvalidData, InvalidReportStatus));
            }
            return Err(invalid("invalid push status"));
        };
        let index = *positions.get(name).ok_or_else(|| invalid("unexpected push status"))?;
        let slot = results.get_mut(index).ok_or_else(|| invalid("unexpected push status"))?;
        current = (status == Status::Accepted).then_some(index);
        start = true;
        // A rejection wins in either order. Still parse subsequent v2 options
        // and the rest of the response before returning any acceptances.
        if status == Status::Accepted && slot.is_some() {
            if !v2 && *slot == Some(Status::Accepted) {
                return Err(invalid("duplicate push status"));
            }
            continue;
        }
        *slot = Some(status);
    }
    rewrites.retain(|&index, _| results.get(index) == Some(&Some(Status::Accepted)));
    let statuses = results.into_iter().map(|s| s.unwrap_or(Status::Missing)).collect();
    Ok(Reports { unpack_failed: failed, statuses, rewrites })
}

impl<H: HashKind> Session<H> {
    /// Close a direct receive connection before the command list, without a flush packet.
    pub fn abort_push(self) -> io::Result<()> {
        self.upload.finish()
    }

    /// Validate the peer before running a possibly effectful pre-push hook.
    pub fn check_push(&self, atomic: bool, deleting: bool) -> io::Result<()> {
        if !self.legacy || !(self.caps.report || self.caps.report_v2) {
            return Err(unsupported("receive-pack without report-status"));
        }
        if atomic && !self.caps.atomic {
            // The peer explicitly declined the requested guarantee. Retrying
            // through a different client cannot make this transaction atomic.
            return Err(io::Error::other(fori_core::Error::invalid(
                "the receiving end does not support --atomic push",
            )));
        }
        if !self.caps.delete && deleting {
            return Err(unsupported("server does not support deletion"));
        }
        Ok(())
    }

    /// Once writing begins the child owns the outcome. A failure here may
    /// mean that the peer committed, so callers must not retry this request.
    pub fn push(
        self,
        changes: &[Update<'_, H>],
        atomic: bool,
        write_pack: impl FnOnce(&mut dyn Write) -> io::Result<()>,
    ) -> io::Result<Vec<Status>> {
        self.push_with(Diagnostics::default(), changes, atomic, write_pack)
    }

    pub fn push_with(
        self,
        diagnostics: Diagnostics,
        changes: &[Update<'_, H>],
        atomic: bool,
        write_pack: impl FnOnce(&mut dyn Write) -> io::Result<()>,
    ) -> io::Result<Vec<Status>> {
        let reports = self.push_reports(diagnostics, changes, atomic, write_pack)?;
        if reports.unpack_failed && reports.statuses.iter().all(|s| *s == Status::Accepted) {
            return Err(io::Error::other("remote unpack failed"));
        }
        Ok(reports.statuses)
    }

    pub fn push_reports(
        self,
        diagnostics: Diagnostics,
        changes: &[Update<'_, H>],
        atomic: bool,
        write_pack: impl FnOnce(&mut dyn Write) -> io::Result<()>,
    ) -> io::Result<Reports<H>> {
        self.push_options(diagnostics, changes, atomic, &[], write_pack)
    }

    pub fn push_nonce(&self) -> Option<&[u8]> {
        self.caps.push_nonce.as_deref()
    }

    pub fn with_certificate(mut self, certificate: Option<Vec<u8>>) -> Self {
        self.certificate = certificate;
        self
    }

    pub fn supports_push_options(&self) -> bool {
        self.caps.push_options
    }

    pub fn push_options(
        self,
        diagnostics: Diagnostics,
        changes: &[Update<'_, H>],
        atomic: bool,
        options: &[&[u8]],
        write_pack: impl FnOnce(&mut dyn Write) -> io::Result<()>,
    ) -> io::Result<Reports<H>> {
        let (reports, exit) = self.push_outcome(diagnostics, changes, atomic, options, &[], write_pack)?;
        exit?;
        Ok(reports)
    }

    /// A complete status stream can be followed by a failing transport exit.
    /// An incomplete stream never yields reports, even for earlier commands.
    pub fn push_outcome(
        mut self,
        diagnostics: Diagnostics,
        changes: &[Update<'_, H>],
        atomic: bool,
        options: &[&[u8]],
        shallow: &[Id<H>],
        write_pack: impl FnOnce(&mut dyn Write) -> io::Result<()>,
    ) -> io::Result<(Reports<H>, io::Result<()>)> {
        if !options.is_empty() && !self.supports_push_options() {
            return Err(invalid("the receiving end does not support push options"));
        }
        if changes.is_empty() {
            return Ok((
                Reports { unpack_failed: false, statuses: Vec::new(), rewrites: HashMap::new() },
                self.finish(),
            ));
        }
        self.check_push(atomic, changes.iter().any(|c| c.new.is_null()))?;
        if self.certificate.is_some() && (self.push_nonce().is_none() || self.caps.export.is_some()) {
            return Err(invalid("the receiving end does not support --signed push"));
        }
        if let Some(export) = self.caps.export {
            if !shallow.is_empty() || changes.len() > 256 {
                return Err(unsupported("helper export requires complete history and at most 256 branches"));
            }
            let mut tips = std::collections::HashSet::new();
            let mut branches = Vec::with_capacity(changes.len());
            for change in changes {
                if !change.old.is_null() || change.new.is_null() || !change.name.starts_with(b"refs/heads/") {
                    return Err(unsupported("helper export requires new branches"));
                }
                if !tips.insert(change.new) {
                    return Err(unsupported("helper export with shared tips"));
                }
                super::check_name(change.name)?;
                branches.push((change.name, change.new.hex()));
            }
            let super::Channel::Stream(helper) = &mut self.upload else {
                return Err(invalid("invalid export channel"));
            };
            let statuses = export(helper, H::FORMAT, &branches, Box::new(write_pack))?;
            if statuses.len() != changes.len() || statuses.contains(&Status::Missing) {
                return Err(invalid("incomplete helper export report"));
            }
            return Ok((Reports { unpack_failed: false, statuses, rewrites: HashMap::new() }, self.upload.finish()));
        }
        let mut commands = Vec::new();
        let mut buf = Vec::new();
        // receive-pack decides which new refs need new shallow roots and
        // whether receive.shallowUpdate permits them (send-pack.c).
        for root in shallow {
            buf.clear();
            buf.extend_from_slice(b"shallow ");
            buf.extend_from_slice(root.hex().as_bytes());
            buf.push(b'\n');
            Packet::Data(&buf).encode(&mut commands)?;
        }
        let mut names = std::collections::HashSet::new();
        for (i, change) in changes.iter().enumerate() {
            super::check_name(change.name)?;
            if !change.name.starts_with(b"refs/") || !names.insert(change.name) {
                return Err(invalid("invalid or repeated push destination"));
            }
            buf.clear();
            buf.extend_from_slice(change.old.hex().as_bytes());
            buf.push(b' ');
            buf.extend_from_slice(change.new.hex().as_bytes());
            buf.push(b' ');
            buf.extend_from_slice(change.name);
            if i == 0 {
                if self.certificate.is_some() {
                    buf.clear();
                    buf.extend_from_slice(b"push-cert");
                }
                buf.extend_from_slice(if self.caps.report_v2 { b"\0 report-status-v2" } else { b"\0 report-status" });
                if self.caps.sideband {
                    buf.extend_from_slice(b" side-band-64k");
                }
                // Like send-pack without progress, suppress server progress,
                // not hook diagnostics on the same sideband.
                if self.caps.quiet {
                    buf.extend_from_slice(b" quiet");
                }
                if atomic {
                    buf.extend_from_slice(b" atomic");
                }
                if !options.is_empty() {
                    buf.extend_from_slice(b" push-options");
                }
                if let Some(sid) = self.caps.client_sid {
                    buf.extend_from_slice(b" session-id=");
                    buf.extend_from_slice(sid.as_bytes());
                }
                if self.caps.format.is_some() {
                    buf.extend_from_slice(b" object-format=");
                    buf.extend_from_slice(H::FORMAT.name().as_bytes());
                }
            }
            if i == 0 || self.certificate.is_none() {
                Packet::Data(&buf).encode(&mut commands)?;
            }
        }
        if let Some(cert) = &self.certificate {
            for line in cert.split_inclusive(|&b| b == b'\n') {
                if line == b"push-cert-end\n" || line.contains(&0) {
                    return Err(invalid("invalid push certificate line"));
                }
                Packet::Data(line).encode(&mut commands)?;
            }
            Packet::Data(b"push-cert-end\n").encode(&mut commands)?;
        }
        Packet::Flush.encode(&mut commands)?;
        if !options.is_empty() {
            for option in options {
                if option.contains(&0) || option.contains(&b'\n') {
                    return Err(invalid("invalid push option"));
                }
                Packet::Data(option).encode(&mut commands)?;
            }
            Packet::Flush.encode(&mut commands)?;
        }
        let sent = self.upload.send(|out| {
            out.write_all(&commands)?;
            crate::packet::sent(&commands);
            if changes.iter().any(|c| !c.new.is_null()) {
                write_pack(out)?;
            }
            Ok(())
        });
        // receive-pack can report an unpack failure and close its input
        // before the sender flushes. Read that report, but never infer
        // success from a broken stream or replay the request.
        let interrupted = match sent {
            Ok(()) => None,
            Err(e)
                if matches!(self.upload, super::Channel::Stream(_))
                    && matches!(e.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset) =>
            {
                Some(e)
            }
            Err(e) => return Err(e),
        };
        let input = BufReader::new(&mut self.upload);
        let statuses = if self.caps.sideband {
            let mut stream = sideband::Sideband::new(input, io::stderr().lock(), diagnostics);
            let statuses = report(&mut stream, changes, self.caps.report_v2)?;
            stream.finish()?;
            statuses
        } else {
            report(input, changes, self.caps.report_v2)?
        };
        if let Some(error) = interrupted
            && !statuses.unpack_failed
        {
            return Err(io::Error::other(error));
        }
        Ok((statuses, self.upload.finish()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_core::Sha1;

    fn packets(rows: &[&[u8]]) -> io::Result<Vec<u8>> {
        let mut wire = Vec::new();
        for row in rows {
            Packet::Data(row).encode(&mut wire)?;
        }
        Packet::Flush.encode(&mut wire)?;
        Ok(wire)
    }

    #[test]
    fn bad_verdict_is_an_outer_error_without_peer_text() -> io::Result<()> {
        let changes =
            [b"refs/heads/a", b"refs/heads/b"].map(|name| Update { old: Id::<Sha1>::null(), new: Id::null(), name });
        for v2 in [false, true] {
            for bad in [b"xx refs/heads/b\n".as_slice(), b"no refs/heads/b", b"private-token refs/heads/b\n"] {
                for first in [b"ok refs/heads/a\n".as_slice(), b"ng refs/heads/a denied\n"] {
                    let wire = packets(&[b"unpack ok\n", first, bad, b"ok refs/heads/b\n"])?;
                    let Err(error) = report(wire.as_slice(), &changes, v2) else {
                        panic!("bad verdict released a partial report")
                    };
                    assert!(invalid_report_status(&error));
                    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                    assert_eq!(error.to_string(), "invalid push status");
                    assert!(!format!("{error:?}").contains("private-token"));
                    assert!(crate::process::remote_status(&error).is_none());
                    assert!(!invalid_report_status(&invalid("invalid push status")));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn other_report_errors_do_not_impersonate_a_bad_verdict() -> io::Result<()> {
        let changes = [Update { old: Id::<Sha1>::null(), new: Id::null(), name: b"refs/heads/a" }];
        for v2 in [false, true] {
            for row in [
                b"xx".as_slice(),
                b" refs/heads/a",
                b"xx ",
                b"xx  refs/heads/a",
                b"xx refs/heads/a extra",
                b"xx refs/heads/b",
                b"xx refs/heads/a\r\n",
                b"x\nx refs/heads/a",
                b"x\0x refs/heads/a",
                b"x\tx refs/heads/a",
                b"\xff refs/heads/a",
                b"ok refs/heads/b",
                b"ng refs/heads/b denied",
                b"option refs/heads/a",
                b"ERR refs/heads/a",
            ] {
                let wire = packets(&[b"unpack ok", row])?;
                let Err(error) = report(wire.as_slice(), &changes, v2) else { panic!("accepted {row:?}") };
                assert!(!invalid_report_status(&error), "{row:?}");
            }
            let bad = b"xx refs/heads/a".as_slice();
            for rows in [
                vec![bad],
                vec![b"unpack failed", bad],
                vec![b"unpack ok", b"ok refs/heads/a", bad],
                vec![b"unpack ok", b"ng refs/heads/a denied", bad],
            ] {
                let wire = packets(&rows)?;
                let Err(error) = report(wire.as_slice(), &changes, v2) else { panic!("accepted {rows:?}") };
                assert!(!invalid_report_status(&error));
            }
            let wire = packets(&[b"unpack ok", bad])?;
            for end in 0..wire.len() - 4 {
                let Err(error) = report(&wire[..end], &changes, v2) else { panic!("accepted prefix {end}") };
                assert!(!invalid_report_status(&error), "prefix {end}");
            }
        }
        Ok(())
    }

    #[test]
    fn rejected_and_missing_are_still_reported_by_the_peer() -> io::Result<()> {
        let changes =
            [b"refs/heads/a", b"refs/heads/b"].map(|name| Update { old: Id::<Sha1>::null(), new: Id::null(), name });
        let wire = packets(&[b"unpack ok", b"ng refs/heads/a invalid push status"])?;
        for v2 in [false, true] {
            let result = report(wire.as_slice(), &changes, v2)?;
            assert_eq!(result.statuses, [Status::Rejected(b"invalid push status".to_vec()), Status::Missing]);
            assert!(!result.unpack_failed);
            assert!(result.rewrites.is_empty());
        }
        Ok(())
    }

    #[test]
    fn opaque_pending_names_match_exactly() -> io::Result<()> {
        let changes = [Update { old: Id::<Sha1>::null(), new: Id::null(), name: b"refs/heads/\xff" }];
        for (row, expected) in [(b"xx refs/heads/\xff", true), (b"xx refs/heads/\xfe", false)] {
            let wire = packets(&[b"unpack ok", row])?;
            let Err(error) = report(wire.as_slice(), &changes, true) else { panic!("accepted bad verdict") };
            assert_eq!(invalid_report_status(&error), expected);
        }
        Ok(())
    }

    fn outcome<H: HashKind>(banded: bool, v2: bool, verdict: &[u8]) -> io::Result<()> {
        use crate::{process::Upload, session::Negotiated};
        use std::{
            path::Path,
            process::Command,
            sync::{Arc, Mutex},
        };

        #[derive(Clone, Default)]
        struct Sent(Arc<Mutex<Vec<u8>>>);
        impl Write for Sent {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(data);
                Ok(data.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let tip = Id::<H>::from_hex(&vec![b'1'; H::LEN * 2]).unwrap();
        let report = if v2 { "report-status-v2" } else { "report-status" };
        let sideband = if banded { " side-band-64k" } else { "" };
        let greeting = format!("{tip} refs/heads/main\0{report}{sideband} object-format={}\n", H::FORMAT.name());
        let mut wire = packets(&[greeting.as_bytes()])?;
        let response = packets(&[b"unpack ok\n", verdict])?;
        if banded {
            // Split the nested packet header and status token across channel-one packets.
            for chunk in response.chunks(2) {
                Packet::Data(&[b"\x01".as_slice(), chunk].concat()).encode(&mut wire)?;
            }
            Packet::Flush.encode(&mut wire)?;
        } else {
            wire.extend(response);
        }
        let mut wrapper = Command::new("/bin/sh");
        wrapper.arg("-c").arg("exit 42");
        let mut upload = Upload::local(wrapper, Path::new("."))?;
        let sent = Sent::default();
        upload.input = Box::new(sent.clone());
        upload.output = Box::new(io::Cursor::new(wire));
        let session = Negotiated::start(upload)?.list::<H>(|_| Ok(()))?;
        let name = b"refs/heads/new";
        let change = Update { old: Id::null(), new: tip, name };
        let result =
            session.push_outcome(Diagnostics::default(), &[change], false, &[], &[], |out| out.write_all(b"PACK"));
        let bytes = sent.0.lock().unwrap();
        let (command, rest) = crate::packet::parse(&bytes)?;
        assert!(matches!(command, Packet::Data(data) if data.windows(name.len()).any(|s| s == name)));
        assert_eq!(rest, b"0000PACK");
        if verdict.starts_with(b"ok ") {
            let (reports, exit) = result?;
            assert_eq!(reports.statuses, [Status::Accepted]);
            let error = exit.unwrap_err();
            assert!(!invalid_report_status(&error));
            assert_eq!(crate::process::remote_status(&error).unwrap().code(), Some(42));
        } else {
            let Err(error) = result else { panic!("bad verdict returned reports") };
            assert!(invalid_report_status(&error));
            assert!(crate::process::remote_status(&error).is_none());
        }
        Ok(())
    }

    #[test]
    fn bad_verdict_is_distinct_from_a_late_wrapper_exit() -> io::Result<()> {
        for banded in [false, true] {
            for v2 in [false, true] {
                for verdict in [b"xx refs/heads/new\n", b"ok refs/heads/new\n"] {
                    outcome::<Sha1>(banded, v2, verdict)?;
                    outcome::<fori_core::Sha256>(banded, v2, verdict)?;
                }
            }
        }
        Ok(())
    }

    #[test]
    fn multiple_reports_for_one_command() -> io::Result<()> {
        let changes = [Update { old: Id::<Sha1>::null(), new: Id::null(), name: b"refs/for/main" }];
        let mut wire = Vec::new();
        for packet in [
            b"unpack ok\n".as_slice(),
            b"ok refs/for/main\n",
            b"option refname refs/heads/first\n",
            b"option forced-update\n",
            b"ok refs/for/main\n",
            b"option new-oid 1111111111111111111111111111111111111111\n",
        ] {
            Packet::Data(packet).encode(&mut wire)?;
        }
        Packet::Flush.encode(&mut wire)?;
        assert!(report(wire.as_slice(), &changes, false).is_err());
        let replies = report(wire.as_slice(), &changes, true)?;
        assert_eq!(replies.statuses, [Status::Accepted]);
        let Some([first, second]) = replies.rewrites.get(&0).map(Vec::as_slice) else {
            return Err(invalid("expected two reports"));
        };
        assert!(first.forced && first.name.as_deref() == Some(b"refs/heads/first"));
        assert!(second.name.is_none() && second.new.is_some() && !second.forced);
        Ok(())
    }

    #[test]
    fn receive_report_rejections_and_unpack_result() -> io::Result<()> {
        let changes = [Update { old: Id::<Sha1>::null(), new: Id::null(), name: b"refs/heads/a" }];
        for (lines, status, failed) in [
            ("unpack ok\nng refs/heads/a\n", Status::Rejected(b"failed".to_vec()), false),
            ("unpack ok\nng refs/heads/a first\nng refs/heads/a second\n", Status::Rejected(b"second".to_vec()), false),
            ("unpack error\nok refs/heads/a\n", Status::Accepted, true),
        ] {
            let mut wire = Vec::new();
            for line in lines.split_inclusive('\n') {
                Packet::Data(line.as_bytes()).encode(&mut wire)?;
            }
            Packet::Flush.encode(&mut wire)?;
            let result = report(wire.as_slice(), &changes, true)?;
            assert_eq!(result.statuses, [status]);
            assert_eq!(result.unpack_failed, failed);
        }
        Ok(())
    }

    #[test]
    fn conflicting_ref_does_not_discard_other_acceptances() -> io::Result<()> {
        let changes =
            [b"refs/heads/a", b"refs/heads/b"].map(|name| Update { old: Id::<Sha1>::null(), new: Id::null(), name });
        for conflict in [
            "ok refs/heads/b\noption refname refs/heads/c\nng refs/heads/b conflict\n",
            "ng refs/heads/b conflict\nok refs/heads/b\noption refname refs/heads/c\n",
        ] {
            let mut wire = Vec::new();
            let lines = format!("unpack ok\nok refs/heads/a\noption refname refs/heads/d\n{conflict}");
            for line in lines.split_inclusive('\n') {
                Packet::Data(line.as_bytes()).encode(&mut wire)?;
            }
            Packet::Flush.encode(&mut wire)?;
            let result = report(wire.as_slice(), &changes, true)?;
            assert_eq!(result.statuses, [Status::Accepted, Status::Rejected(b"conflict".to_vec())]);
            assert!(result.rewrites.contains_key(&0));
            assert!(!result.rewrites.contains_key(&1));
        }
        Ok(())
    }

    #[test]
    fn all_statuses_required_in_command_order() -> io::Result<()> {
        let changes =
            [b"refs/heads/a", b"refs/heads/b"].map(|name| Update { old: Id::<Sha1>::null(), new: Id::null(), name });
        let mut wire = Vec::new();
        Packet::Data(b"unpack ok\n").encode(&mut wire)?;
        Packet::Data(b"ng refs/heads/b denied\n").encode(&mut wire)?;
        let mut missing = wire.clone();
        Packet::Flush.encode(&mut missing)?;
        assert_eq!(
            report(missing.as_slice(), &changes, false)?.statuses,
            [Status::Missing, Status::Rejected(b"denied".to_vec())]
        );
        Packet::Data(b"ok refs/heads/a\n").encode(&mut wire)?;
        assert!(report(wire.as_slice(), &changes, false).is_err());
        Packet::Flush.encode(&mut wire)?;
        assert_eq!(
            report(wire.as_slice(), &changes, false)?.statuses,
            [Status::Accepted, Status::Rejected(b"denied".to_vec())]
        );
        Ok(())
    }
}
