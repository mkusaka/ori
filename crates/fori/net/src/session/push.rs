//! receive-pack v0: no replay, even if the final response is lost.
mod diagnostics;
mod sideband;
use super::{Session, line};
use crate::{
    invalid,
    packet::{Packet, Reader},
    unsupported,
};
pub use diagnostics::{Controls, Diagnostics};
use fori_core::{HashKind, Id};
use std::{
    collections::HashMap,
    io::{self, BufReader, Read, Write},
    process::ChildStdin,
};

pub struct Update<'a, H: HashKind> {
    pub old: Id<H>,
    pub new: Id<H>,
    pub name: &'a [u8],
}

#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    Accepted,
    Rejected(Vec<u8>),
    UnpackFailed(Vec<u8>),
}

fn report<H: HashKind>(input: impl Read, changes: &[Update<'_, H>]) -> io::Result<Vec<Status>> {
    let mut packets = Reader::new(input);
    let unpack = line(&mut packets)?
        .and_then(|v| v.strip_prefix(b"unpack "))
        .filter(|v| !v.is_empty() && !v.contains(&b'\n') && !v.contains(&b'\r'))
        .ok_or_else(|| invalid("remote did not confirm unpacking"))?;
    let failed = unpack != b"ok";
    if failed {
        eprintln!("error: remote unpack failed: {}", String::from_utf8_lossy(unpack));
    }
    let mut positions: HashMap<_, _> = changes.iter().enumerate().map(|(i, c)| (c.name, i)).collect();
    let mut results: Vec<Option<Status>> = (0..changes.len()).map(|_| None).collect();
    while let Some(reply) = line(&mut packets)? {
        if reply.contains(&b'\n') || reply.contains(&b'\r') {
            return Err(invalid("invalid push status line"));
        }
        let (name, status) = if let Some(name) = reply.strip_prefix(b"ok ") {
            if failed {
                return Err(invalid("remote accepted update after failed unpack"));
            }
            (name, Status::Accepted)
        } else if let Some(reason) = reply.strip_prefix(b"ng ") {
            let mut fields = reason.splitn(2, |&b| b == b' ');
            let name = fields.next().ok_or_else(|| invalid("missing rejected reference"))?;
            let text = fields.next().ok_or_else(|| invalid("missing refusal reason"))?;
            (name, if failed { Status::UnpackFailed(text.to_vec()) } else { Status::Rejected(text.to_vec()) })
        } else {
            return Err(invalid("invalid push status"));
        };
        let slot =
            positions.remove(name).and_then(|i| results.get_mut(i)).ok_or_else(|| invalid("unexpected push status"))?;
        *slot = Some(status);
    }
    results.into_iter().map(|s| s.ok_or_else(|| invalid("remote omitted a push status"))).collect()
}

impl<H: HashKind> Session<H> {
    /// Validate the peer before running a possibly effectful pre-push hook.
    pub fn check_push(&self, atomic: bool, deleting: bool) -> io::Result<()> {
        if !self.legacy || !self.caps.report {
            return Err(unsupported("receive-pack without report-status"));
        }
        if atomic && !self.caps.atomic {
            return Err(unsupported("server does not support atomic push"));
        }
        if !self.caps.delete && deleting {
            return Err(unsupported("server does not support deletion"));
        }
        if !self.shallow.is_empty() {
            return Err(unsupported("push into a shallow repository"));
        }
        Ok(())
    }

    /// Once writing begins the child owns the outcome. A failure here may
    /// mean that the peer committed, so callers must not retry this request.
    pub fn push(
        self,
        changes: &[Update<'_, H>],
        atomic: bool,
        write_pack: impl FnOnce(&mut ChildStdin) -> io::Result<()>,
    ) -> io::Result<Vec<Status>> {
        self.push_with(Diagnostics::default(), changes, atomic, write_pack)
    }

    pub fn push_with(
        mut self,
        diagnostics: Diagnostics,
        changes: &[Update<'_, H>],
        atomic: bool,
        write_pack: impl FnOnce(&mut ChildStdin) -> io::Result<()>,
    ) -> io::Result<Vec<Status>> {
        if changes.is_empty() {
            self.finish()?;
            return Ok(Vec::new());
        }
        self.check_push(atomic, changes.iter().any(|c| c.new.is_null()))?;
        let mut commands = Vec::new();
        let mut buf = Vec::new();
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
                buf.extend_from_slice(b"\0 report-status");
                if self.caps.sideband {
                    buf.extend_from_slice(b" side-band-64k");
                }
                if atomic {
                    buf.extend_from_slice(b" atomic");
                }
                if self.caps.format.is_some() {
                    buf.extend_from_slice(b" object-format=");
                    buf.extend_from_slice(H::FORMAT.name().as_bytes());
                }
            }
            Packet::Data(&buf).encode(&mut commands)?;
        }
        Packet::Flush.encode(&mut commands)?;
        self.upload.input.write_all(&commands)?;
        if changes.iter().any(|c| !c.new.is_null()) {
            write_pack(&mut self.upload.input)?;
        }
        let input = BufReader::new(&mut self.upload.output);
        let statuses = if self.caps.sideband {
            let mut stream = sideband::Sideband::new(input, io::stderr().lock(), diagnostics);
            let statuses = report(&mut stream, changes)?;
            stream.finish()?;
            statuses
        } else {
            report(input, changes)?
        };
        self.upload.finish()?;
        Ok(statuses)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_core::Sha1;
    #[test]
    fn all_statuses_required_in_command_order() -> io::Result<()> {
        let changes =
            [b"refs/heads/a", b"refs/heads/b"].map(|name| Update { old: Id::<Sha1>::null(), new: Id::null(), name });
        let mut wire = Vec::new();
        Packet::Data(b"unpack ok\n").encode(&mut wire)?;
        Packet::Data(b"ng refs/heads/b denied\n").encode(&mut wire)?;
        let mut missing = wire.clone();
        Packet::Flush.encode(&mut missing)?;
        assert!(report(missing.as_slice(), &changes).is_err());
        Packet::Data(b"ok refs/heads/a\n").encode(&mut wire)?;
        assert!(report(wire.as_slice(), &changes).is_err());
        Packet::Flush.encode(&mut wire)?;
        assert_eq!(report(wire.as_slice(), &changes)?, [Status::Accepted, Status::Rejected(b"denied".to_vec())]);
        Ok(())
    }
}
