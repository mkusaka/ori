use super::{PackOptions, PackStats, invalid};
use crate::receive::Row;
use fori_core::{Error, FileDigest, HashKind, Id, ObjectKind, Result};
use std::io::Write;

pub(super) struct Finished<H: HashKind> {
    pub(super) bytes: u64,
    pub(super) checksum: Id<H>,
    pub(super) stats: PackStats<H>,
    pub(super) rows: Option<Vec<Row<H>>>,
}

pub(super) struct Output<H: HashKind, W> {
    pub(super) rows: Option<Vec<Row<H>>>,
    pub(super) sink: W,
    pub(super) hash: Option<H::File>,
    header: Vec<u8>,
    pub(super) pos: u64,
    pub(super) stats: PackStats<H>,
}
fn io(e: std::io::Error) -> Error {
    Error::io("write pack", "output", e)
}
impl<H: HashKind> Output<H, Vec<u8>> {
    pub(super) fn segment(indexed: bool) -> Self {
        Self {
            rows: indexed.then(Vec::new),
            sink: Vec::new(),
            hash: None,
            header: Vec::with_capacity(12 + H::LEN),
            pos: 0,
            stats: PackStats::default(),
        }
    }
}
impl<H: HashKind, W: Write> Output<H, W> {
    pub(super) fn join(&mut self, segment: Output<H, Vec<u8>>) -> Result<()> {
        if let Some(rows) = segment.rows {
            for row in rows {
                self.row(row.id, self.pos.checked_add(row.offset).ok_or_else(invalid)?, row.crc);
            }
        }
        self.stats.deltas += segment.stats.deltas;
        self.stats.reused += segment.stats.reused;
        self.stats.reused_deltas += segment.stats.reused_deltas;
        self.send(&segment.sink)
    }
    pub(super) fn start(sink: W, count: usize, version_three: bool) -> Result<Self> {
        let count = u32::try_from(count).map_err(|_| Error::unsupported("too many objects for one pack"))?;
        let mut output = Self {
            rows: None,
            sink,
            hash: Some(Default::default()),
            header: Vec::with_capacity(12 + H::LEN),
            pos: 0,
            stats: super::PackStats { objects: count as usize, ..Default::default() },
        };
        output.send(if version_three { b"PACK\0\0\0\x03" } else { b"PACK\0\0\0\x02" })?;
        output.send(&count.to_be_bytes())?;
        Ok(output)
    }
    pub(super) fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.pos = self.pos.checked_add(bytes.len() as u64).ok_or_else(invalid)?;
        self.sink.write_all(bytes).map_err(io)?;
        if let Some(hash) = &mut self.hash {
            hash.update(bytes);
        }
        Ok(())
    }
    pub(super) fn entry(
        &mut self,
        kind: ObjectKind,
        base: Option<(Id<H>, Option<u64>)>,
        size: usize,
        compressed: &[u8],
        options: &PackOptions,
    ) -> Result<()> {
        if let Some((id, pos)) = base {
            self.delta_header(id, pos.filter(|_| options.delta_base_offset), size)?;
        } else {
            self.header.clear();
            header_bytes(type_code(kind), size, &mut self.header);
            self.flush_header()?;
        }
        self.send(compressed)
    }
    pub(super) fn delta_header(&mut self, id: Id<H>, pos: Option<u64>, size: usize) -> Result<()> {
        self.header.clear();
        if let Some(pos) = pos {
            header_bytes(6, size, &mut self.header);
            let distance = self.pos.checked_sub(pos).filter(|n| *n > 0).ok_or_else(invalid)?;
            offset(distance, &mut self.header);
        } else {
            header_bytes(7, size, &mut self.header);
            self.header.extend_from_slice(id.as_bytes());
        }
        self.flush_header()
    }
    fn flush_header(&mut self) -> Result<()> {
        let header = std::mem::take(&mut self.header);
        self.send(&header)?;
        self.header = header;
        Ok(())
    }
    pub(super) fn row(&mut self, id: Id<H>, offset: u64, crc: u32) {
        if let Some(rows) = &mut self.rows {
            rows.push(Row { id, offset, crc, order: rows.len(), redundant: false });
        }
    }
    // Only rewritten and fresh entries need a new checksum. The header
    // buffer still holds exactly the bytes sent, including the base.
    pub(super) fn header_crc(&self) -> Option<crc32fast::Hasher> {
        self.rows.as_ref().map(|_| {
            let mut crc = crc32fast::Hasher::new();
            crc.update(&self.header);
            crc
        })
    }
    pub(super) fn encoded_row(&mut self, id: Id<H>, offset: u64, payload: &[u8]) {
        if let Some(mut crc) = self.header_crc() {
            crc.update(payload);
            self.row(id, offset, crc.finalize());
        }
    }
    pub(super) fn stream_entry(
        &mut self,
        reader: &mut crate::Reader<'_, H>,
        req: super::Request<'_, H>,
        options: &PackOptions,
        z: &mut zlib_rs::Deflate,
    ) -> Result<()> {
        struct Payload<'a, H: HashKind, W> {
            out: &'a mut Output<H, W>,
            crc: Option<crc32fast::Hasher>,
            error: Option<Error>,
        }
        impl<H: HashKind, W: Write> Write for Payload<'_, H, W> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if let Err(e) = self.out.send(bytes) {
                    self.error = Some(e);
                    return Err(std::io::Error::other("write pack payload"));
                }
                if let Some(crc) = &mut self.crc {
                    crc.update(bytes);
                }
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        struct Body<'a, 'z, H: HashKind, W> {
            payload: Payload<'a, H, W>,
            z: &'z mut zlib_rs::Deflate,
        }
        impl<H: HashKind, W: Write> Write for Body<'_, '_, H, W> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if !bytes.is_empty() {
                    crate::write::compress(self.z, bytes, &mut self.payload).map_err(std::io::Error::other)?;
                }
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let offset = self.pos;
        z.reset();
        let mut body = Body { payload: Payload { out: self, crc: None, error: None }, z };
        let read = reader.get::<true, _>(&req.id, Some(&mut body), |body, kind, size| {
            if (kind, size) != (req.kind, req.size) {
                return Err(invalid());
            }
            body.payload.out.entry(kind, None, usize::try_from(size).map_err(|_| invalid())?, &[], options)?;
            body.payload.crc = body.payload.out.header_crc();
            Ok(())
        });
        let result = read.and_then(|_| crate::write::compress(body.z, &[], &mut body.payload));
        if let Some(error) = body.payload.error {
            return Err(error);
        }
        result?;
        if let Some(crc) = body.payload.crc {
            self.row(req.id, offset, crc.finalize());
        }
        Ok(())
    }
    pub(super) fn finish(mut self) -> Result<Finished<H>> {
        let id = self.hash.ok_or_else(invalid)?.finish();
        self.sink.write_all(id.as_bytes()).map_err(io)?;
        self.sink.flush().map_err(io)?;
        let bytes = self.pos.checked_add(H::LEN as u64).ok_or_else(invalid)?;
        Ok(Finished { bytes, checksum: id, stats: self.stats, rows: self.rows })
    }
}
fn offset(mut distance: u64, out: &mut Vec<u8>) {
    let start = out.len();
    out.push((distance & 127) as u8);
    while distance >= 128 {
        distance = (distance >> 7) - 1;
        out.push(distance as u8 | 128);
    }
    out[start..].reverse();
}
pub(crate) fn type_code(kind: ObjectKind) -> u8 {
    match kind {
        ObjectKind::Commit => 1,
        ObjectKind::Tree => 2,
        ObjectKind::Blob => 3,
        ObjectKind::Tag => 4,
    }
}
pub(crate) fn header_bytes(kind: u8, mut size: usize, out: &mut Vec<u8>) {
    let mut b = (kind << 4) | (size & 15) as u8;
    size >>= 4;
    while size != 0 {
        out.push(b | 128);
        b = (size & 127) as u8;
        size >>= 7;
    }
    out.push(b);
}
