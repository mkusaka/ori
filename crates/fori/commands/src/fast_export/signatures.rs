//! Commit signatures are folded headers, while a tag signature is part of
//! its message. In either case verbatim means no verification or signing.
use super::{Commit, Error, HashKind, Id, Result, Stream, Tag, invalid, output_error};
use std::io::Write;

#[derive(Default, Clone, Copy, PartialEq)]
pub(super) enum Mode {
    #[default]
    Abort,
    Keep,
    WarnKeep,
    Strip,
    WarnStrip,
}
impl Mode {
    pub(super) fn parse(value: &[u8]) -> Result<Self> {
        match value {
            b"abort" => Ok(Self::Abort),
            b"verbatim" | b"ignore" => Ok(Self::Keep),
            b"warn-verbatim" | b"warn" => Ok(Self::WarnKeep),
            b"strip" => Ok(Self::Strip),
            b"warn-strip" => Ok(Self::WarnStrip),
            _ => Err(Error::unsupported("fast-export signature policy")),
        }
    }
    pub(super) fn message<'a, H: HashKind>(self, tag: &Tag<'a, H>, id: Id<H>, raw: &[u8]) -> Result<&'a [u8]> {
        let msg = tag.message();
        let start = raw.len().checked_sub(msg.len()).ok_or_else(invalid)?;
        let Some(offset) = tag.signatures().find_map(|(_, range)| range.start.checked_sub(start)) else {
            return Ok(msg);
        };
        match self {
            Self::Abort => {
                return Err(Error::invalid(format!(
                    "encountered signed tag {id}; use --signed-tags=<mode> to handle it"
                )));
            }
            Self::WarnKeep => eprintln!("warning: exporting signed tag {id}"),
            Self::WarnStrip => eprintln!("warning: stripping signature from tag {id}"),
            _ => (),
        }
        if matches!(self, Self::Strip | Self::WarnStrip) { msg.get(..offset).ok_or_else(invalid) } else { Ok(msg) }
    }
}
fn armor(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"-----BEGIN PGP SIGNATURE-----") || bytes.starts_with(b"-----BEGIN PGP MESSAGE-----") {
        "openpgp"
    } else if bytes.starts_with(b"-----BEGIN SSH SIGNATURE-----") {
        "ssh"
    } else if bytes.starts_with(b"-----BEGIN SIGNED MESSAGE-----") {
        "x509"
    } else {
        "unknown"
    }
}
impl<H: HashKind> Stream<'_, H> {
    pub(super) fn signatures(&mut self, id: Id<H>, commit: &Commit<'_, H>) -> Result<()> {
        let mode = self.opts.commits;
        if mode == Mode::Strip {
            return Ok(());
        }
        let count = commit.signatures().count();
        if count == 0 {
            return Ok(());
        }
        match mode {
            Mode::Abort => {
                return Err(Error::invalid(format!(
                    "encountered signed commit {id}; use --signed-commits=<mode> to handle it"
                )));
            }
            Mode::WarnKeep => eprintln!("warning: exporting {count} signature(s) for commit {id}"),
            Mode::WarnStrip => {
                eprintln!("warning: stripping signature(s) from commit {id}");
                return Ok(());
            }
            _ => (),
        }
        for (key, hash) in [(b"gpgsig".as_slice(), "sha1"), (b"gpgsig-sha256", "sha256")] {
            for value in commit.headers().filter_map(|header| header.value(key)) {
                let lines = value.split_inclusive(|&b| b == b'\n');
                let len = value.len().checked_sub(lines.clone().skip(1).count()).ok_or_else(invalid)?;
                writeln!(self.out, "gpgsig {hash} {}\ndata {len}", armor(value)).map_err(output_error)?;
                for (i, line) in lines.enumerate() {
                    self.send(if i == 0 { line } else { line.strip_prefix(b" ").ok_or_else(invalid)? })?;
                }
                self.send(b"\n")?;
            }
        }
        Ok(())
    }
}
