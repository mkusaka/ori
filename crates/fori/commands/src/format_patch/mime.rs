//! Multipart patches keep the message and diffstat in the text part.
use super::{Error, Result, output_error};
use std::io::Write;

#[derive(Clone, Copy)]
pub(super) enum Disposition {
    Attachment,
    Inline,
}

pub(super) struct Multipart<'a> {
    pub(super) disposition: Disposition,
    pub(super) boundary: &'a [u8],
}

impl Multipart<'_> {
    pub(super) fn validate(&self) -> Result<()> {
        if self.boundary.is_empty()
            || self.boundary.len() > 128
            || !self.boundary.iter().all(|c| c.is_ascii_graphic() && !matches!(c, b'"' | b'\\'))
        {
            return Err(Error::unsupported("quoted or empty MIME boundary"));
        }
        Ok(())
    }

    pub(super) fn write(&self, out: &mut dyn Write, name: &[u8], text: &[u8], patch: &[u8]) -> Result<()> {
        let disposition = match self.disposition {
            Disposition::Attachment => b"attachment".as_slice(),
            Disposition::Inline => b"inline".as_slice(),
        };
        // Multipart framing from Git log-tree.c and builtin/log.c.
        let preamble: &[&[u8]] = &[
            b"MIME-Version: 1.0\nContent-Type: multipart/mixed; boundary=\"------------",
            self.boundary,
            b"\"\n\nThis is a multi-part message in MIME format.\n--------------",
            self.boundary,
            b"\nContent-Type: text/plain; charset=UTF-8; format=fixed\nContent-Transfer-Encoding: 8bit\n\n",
            text,
        ];
        let separator: &[&[u8]] = &[
            b"\n--------------",
            self.boundary,
            b"\nContent-Type: text/x-patch; name=\"",
            name,
            b"\"\nContent-Transfer-Encoding: 8bit\nContent-Disposition: ",
            disposition,
            b"; filename=\"",
            name,
            b"\"\n\n",
        ];
        let ending: &[&[u8]] = &[patch, b"\n--------------", self.boundary, b"--\n\n\n"];
        // Without a diffstat Git keeps the patch in the first part.
        let middle = if name.is_empty() { &[] } else { separator };
        for part in preamble.iter().chain(middle).chain(ending) {
            out.write_all(part).map_err(output_error)?;
        }
        Ok(())
    }
}
