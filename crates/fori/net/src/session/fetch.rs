//! A pack reader borrows no command buffers. The receiver must check finish
//! after resolution: a good trailer alone says nothing about the final status.
use super::{Session, line};
use crate::{
    invalid,
    packet::{self, Band, Packet, Reader},
    process::Upload,
    protocol::{self, Round},
    unsupported,
};
use fori_core::{HashKind, Id};
use smol::{
    block_on,
    io::{AsyncReadExt, AsyncWriteExt},
};
use std::{
    io::{self, Read},
    ops::Range,
};

fn legacy<H: HashKind>(wants: &[Id<H>], haves: &[Id<H>]) -> io::Result<Vec<u8>> {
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

impl<H: HashKind> Session<H> {
    pub async fn fetch(mut self, wants: &[Id<H>], haves: &[Id<H>]) -> io::Result<Pack> {
        if !self.shallow.is_empty() {
            return Err(unsupported("fetch from a shallow server"));
        }
        let request = if self.legacy {
            if !self.caps.sideband {
                return Err(unsupported("server lacks side-band-64k"));
            }
            legacy(wants, haves)?
        } else {
            if !self.caps.fetch {
                return Err(unsupported("server lacks fetch"));
            }
            protocol::fetch(wants, haves, Round::Done)?
        };
        self.upload.input.write_all(&request).await?;
        let mut reader = Reader::new(&mut self.upload.output);
        let response = line(&mut reader).await?.ok_or_else(|| invalid("missing fetch response"))?;
        if self.legacy {
            if response != b"NAK"
                && !response.strip_prefix(b"ACK ").and_then(Id::<H>::from_hex).is_some_and(|id| haves.contains(&id))
            {
                return Err(invalid("unexpected upload-pack acknowledgment"));
            }
        } else if response != b"packfile" {
            return Err(invalid("missing packfile section"));
        }
        Ok(Pack::new(self.upload))
    }
}

pub struct Pack {
    upload: Upload,
    storage: Vec<u8>,
    pending: Range<usize>,
    finished: bool,
}

impl Pack {
    fn new(upload: Upload) -> Self {
        Self { upload, storage: vec![0; packet::MAX_DATA], pending: 0..0, finished: false }
    }

    async fn advance(&mut self) -> io::Result<()> {
        while self.pending.is_empty() && !self.finished {
            let mut prefix = [0; 4];
            self.upload.output.read_exact(&mut prefix).await?;
            let len = packet::header(&prefix)?;
            if len == 0 {
                self.finished = true;
                break;
            }
            let size = len.checked_sub(4).ok_or_else(|| invalid("unexpected marker in pack"))?;
            let buf = self.storage.get_mut(..size).ok_or_else(|| invalid("packet too large"))?;
            self.upload.output.read_exact(buf).await?;
            match packet::sideband(buf)? {
                Band::Pack(_) => self.pending = 1..size,
                Band::Fatal(_) => return Err(invalid("remote failed while sending pack")),
                Band::Progress(_) => {}
            }
        }
        Ok(())
    }

    pub async fn finish(mut self) -> io::Result<()> {
        self.advance().await?;
        if !self.finished {
            return Err(invalid("unconsumed pack data"));
        }
        self.upload.finish().await
    }
}

impl Read for Pack {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.pending.is_empty() {
            block_on(self.advance())?;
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
    use smol::process::Command;
    use std::path::Path;

    fn fixture(tail: &str, code: u8) -> io::Result<Pack> {
        let mut helper = Command::new("/bin/sh");
        helper.arg("-c").arg(format!(r"printf '0009\001PACK0006\002.{tail}'; exit {code}"));
        Ok(Pack::new(Upload::local(helper, Path::new("."))?))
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
            assert_eq!(block_on(reader.finish()).is_ok(), success, "{tail} status {code}");
        }
        Ok(())
    }
}
