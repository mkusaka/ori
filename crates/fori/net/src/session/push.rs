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
