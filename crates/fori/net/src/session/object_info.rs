use super::{Greeting, Negotiated, invalid, line, protocol};
use crate::packet::{Packet, Reader};
use fori_core::{HashKind, Id, ObjectKind};
use std::io::{self, BufReader};

impl Negotiated {
    /// A metadata query must never fetch the objects or trust a reordered reply.
    pub fn object_info<H: HashKind>(mut self, ids: &[Id<H>]) -> io::Result<Vec<Option<(ObjectKind, u64)>>> {
        if !matches!(self.greeting, Greeting::V2 { .. }) {
            return Err(invalid("object-info requires protocol v2"));
        }
        if !self.caps.object_info {
            return Err(invalid("object-info capability is not enabled on the server"));
        }
        if self.format() != H::FORMAT || ids.is_empty() || ids.len() > 10000 {
            return Err(invalid("invalid object-info request"));
        }
        let mut request = protocol::begin::<H>(b"command=object-info\n")?;
        Packet::Data(b"size\n").encode(&mut request)?;
        Packet::Data(b"type\n").encode(&mut request)?;
        let mut oid = Vec::with_capacity(70);
        for id in ids {
            oid.clear();
            oid.extend_from_slice(b"oid ");
            oid.extend_from_slice(id.hex().as_bytes());
            oid.push(b'\n');
            Packet::Data(&oid).encode(&mut request)?;
        }
        Packet::Flush.encode(&mut request)?;
        self.caps.request(&mut self.upload, request)?;
        let mut reader = Reader::new(BufReader::new(&mut self.upload));
        if line(&mut reader)? != Some(b"size") || line(&mut reader)? != Some(b"type") {
            return Err(invalid("unexpected object-info fields"));
        }
        let mut replies = Vec::with_capacity(ids.len());
        for id in ids {
            let row = line(&mut reader)?
                .and_then(|s| s.strip_prefix(id.hex().as_bytes()))
                .and_then(|s| s.strip_prefix(b" "))
                .ok_or_else(|| invalid("unexpected object-info row"))?;
            if row.is_empty() {
                replies.push(None);
            } else {
                let mut parts = row.splitn(2, |&c| c == b' ');
                let size = parts
                    .next()
                    .and_then(|s| std::str::from_utf8(s).ok())
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| invalid("invalid object-info size"))?;
                let kind =
                    parts.next().and_then(ObjectKind::from_name).ok_or_else(|| invalid("invalid object-info type"))?;
                replies.push(Some((kind, size)));
            }
        }
        if line(&mut reader)?.is_some() {
            return Err(invalid("extra object-info reply"));
        }
        super::Channel::end_buffered(reader)?;
        self.upload.finish()?;
        Ok(replies)
    }
}
