//! A complete source pack can move as a unit. Every OFS distance stays
//! unchanged and the source's maximum depth applies to the entire run.
use super::{Output, Source, invalid};
use fori_core::{Error, FileDigest, HashKind, Result};
use std::{io::Write, os::unix::fs::FileExt, sync::mpsc, thread};

pub(super) struct Complete {
    pub end: u64,
    pub deltas: usize,
}

impl<H: HashKind> Source<'_, H> {
    pub(super) fn complete_run(
        &self,
        out: &mut Output<H, impl Write>,
        buf: &mut Vec<u8>,
        run: &Complete,
        threads: usize,
    ) -> Result<()> {
        if run.end >= 8 << 20 && threads != 1 && fori_core::threads(2) > 1 {
            self.pipeline(out, buf, run.end)?;
        } else {
            self.blocks(out, buf, run.end, |_, _| Ok(()))?;
        }
        self.index.check_pinned(&self.file)?;
        self.index.repack_complete.get_or_init(|| ());
        out.stats.reused += self.index.count();
        out.stats.deltas += run.deltas;
        out.stats.reused_deltas += run.deltas;
        Ok(())
    }

    // The writer alone handles CRCs, index rows and output. Transfer a
    // consumed buffer to the digest worker, then take back the previous
    // one. No worker survives this run, including on I/O errors.
    fn pipeline(&self, out: &mut Output<H, impl Write>, buf: &mut Vec<u8>, end: u64) -> Result<()> {
        let mut digest = out.hash.take().ok_or_else(invalid)?;
        let mut spare = Some(vec![0; buf.len()]);
        let (send, chunks) = mpsc::sync_channel::<(Vec<u8>, usize)>(1);
        let (recycle, free) = mpsc::sync_channel(2);
        out.hash = Some(thread::scope(|scope| {
            let handle = thread::Builder::new()
                .spawn_scoped(scope, move || {
                    for (bytes, n) in chunks {
                        digest.update(bytes.get(..n).ok_or_else(invalid)?);
                        recycle.send(bytes).map_err(|_| invalid())?;
                    }
                    Ok::<_, Error>(digest)
                })
                .map_err(|e| Error::io("start digest", "pack", e))?;
            let result = self.blocks(out, buf, end, |buffer, n| {
                send.send((std::mem::take(buffer), n)).map_err(|_| invalid())?;
                *buffer = match spare.take() {
                    Some(bytes) => bytes,
                    None => free.recv().map_err(|_| invalid())?,
                };
                Ok(())
            });
            drop(send);
            let digest = handle.join().map_err(|_| invalid())??;
            result.map(|_| digest)
        })?);
        Ok(())
    }

    fn blocks(
        &self,
        out: &mut Output<H, impl Write>,
        buf: &mut Vec<u8>,
        end: u64,
        mut transfer: impl FnMut(&mut Vec<u8>, usize) -> Result<()>,
    ) -> Result<()> {
        let order = self.index.reverse()?;
        // The source digest starts with its own header. The new pack may
        // have a different count and fresh tips ahead of this run.
        let mut source = None;
        if self.index.repack_complete.get().is_none() {
            let mut header = [0; 12];
            self.file.read_exact_at(&mut header, 0).map_err(|e| Error::io("read pack", &self.index.path, e))?;
            let mut digest = H::File::default();
            digest.update(&header);
            source = Some(digest);
        }
        let shift = out.pos.checked_sub(12).ok_or_else(invalid)?;
        let mut filled = 0;
        let mut used = 0;
        for (rank, &(start, row)) in order.iter().enumerate() {
            let next = order.get(rank + 1).map_or(end, |r| r.0);
            let mut at = start;
            let mut crc = crc32fast::Hasher::new();
            while at < next {
                if used == filled {
                    if filled != 0 {
                        transfer(buf, filled)?;
                    }
                    filled = end.checked_sub(at).ok_or_else(invalid)?.min(buf.len() as u64) as usize;
                    let bytes = buf.get_mut(..filled).filter(|b| !b.is_empty()).ok_or_else(invalid)?;
                    self.file.read_exact_at(bytes, at).map_err(|e| Error::io("read pack", &self.index.path, e))?;
                    if let Some(hash) = &mut source {
                        hash.update(bytes);
                    }
                    out.send(bytes)?;
                    used = 0;
                }
                let n = (next - at).min((filled - used) as u64) as usize;
                crc.update(buf.get(used..used + n).ok_or_else(invalid)?);
                used += n;
                at += n as u64;
            }
            let crc = crc.finalize();
            if self.index.crc(row)? != Some(crc) {
                return Err(Error::corrupt("bad packed object CRC"));
            }
            out.row(self.index.id(row)?, shift.checked_add(start).ok_or_else(invalid)?, crc);
        }
        transfer(buf, filled)?;
        if source.is_some_and(|hash| hash.finish() != self.index.checksum()) {
            return Err(Error::corrupt("bad source pack checksum"));
        }
        Ok(())
    }
}
