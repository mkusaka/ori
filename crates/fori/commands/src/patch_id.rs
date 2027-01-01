mod trees;
use crate::{Context, ExitStatus, Standalone, output_error};
use fori_core::{Error, Format, HashKind, Id, ObjectDigest, Result, Sha1, Sha256};
use fori_repo::Config;
use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use std::os::unix::ffi::OsStrExt;
mod upstream;
pub(crate) use trees::Fingerprints;
pub(crate) use upstream::{Upstream, parent_tree, patch_trees};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Stable,
    Unstable,
    Verbatim,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.repo.config, ctx.repo.layout.format, ctx.out, args)
}
pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.config, Format::Sha1, ctx.out, args)
}
fn execute(config: &Config, format: Format, out: &mut dyn Write, args: &[OsString]) -> Result<ExitStatus> {
    let stable = config.boolean("patchid.stable", false)?;
    let verbatim = config.boolean("patchid.verbatim", false)?;
    let mut selected = None;
    for arg in args {
        let mode = match arg.as_bytes() {
            b"--stable" => Mode::Stable,
            b"--unstable" => Mode::Unstable,
            b"--verbatim" => Mode::Verbatim,
            _ => return Ok(ExitStatus::Usage),
        };
        if selected.replace(mode).is_some_and(|old| old != mode) {
            return Ok(ExitStatus::Usage);
        }
    }
    let mode = selected.unwrap_or(if verbatim {
        Mode::Verbatim
    } else if stable {
        Mode::Stable
    } else {
        Mode::Unstable
    });
    let input = io::stdin().lock();
    match format {
        Format::Sha1 => generate::<Sha1>(input, out, mode)?,
        Format::Sha256 => generate::<Sha256>(input, out, mode)?,
    }
    Ok(ExitStatus::Success)
}

#[derive(Default)]
enum Part {
    #[default]
    Header,
    Binary,
    Lines {
        old: u64,
        new: u64,
    },
}

fn count(range: &[u8]) -> Option<u64> {
    let mut fields = range.splitn(2, |&c| c == b',');
    let start = fields.next()?;
    if start.is_empty() || !start.iter().all(u8::is_ascii_digit) {
        return None;
    }
    match fields.next() {
        None => Some(1),
        Some(n) => std::str::from_utf8(n).ok()?.parse().ok(),
    }
}
fn hunk(header: &[u8]) -> Option<Part> {
    let mut fields = header.split(|c| *c == b' ');
    let old = count(fields.next()?)?;
    let new = count(fields.next()?.strip_prefix(b"+")?)?;
    Some(Part::Lines { old, new })
}

#[derive(Default)]
struct Patch<H: HashKind> {
    hash: H::Object,
    sum: H::Bytes,
    part: Part,
    started: bool,
    binary_ids: Vec<u8>,
}
impl<H: HashKind> Patch<H> {
    // Git diff.c:flush_one_hunk adds digests as little-endian integers.
    fn flush(&mut self) -> Result<()> {
        let id = std::mem::take(&mut self.hash).finish()?;
        let mut carry = 0u16;
        for (dst, &src) in self.sum.as_mut().iter_mut().zip(id.as_bytes()) {
            carry += u16::from(*dst) + u16::from(src);
            *dst = carry as u8;
            carry >>= 8;
        }
        Ok(())
    }
    fn finish(&mut self, out: &mut dyn Write, commit: Id<H>) -> Result<()> {
        if self.started {
            self.flush()?;
            let id = Id::<H>::from_bytes(self.sum.as_ref()).ok_or_else(|| Error::invalid("patch digest width"))?;
            writeln!(out, "{id} {commit}").map_err(output_error)?;
        }
        *self = Self::default();
        Ok(())
    }
    fn consume(&mut self, line: &mut Vec<u8>, mode: Mode) -> Result<bool> {
        if line.starts_with(b"\\ ") && line.len() > 12 {
            if mode == Mode::Verbatim {
                self.hash.update(line);
            }
            return Ok(true);
        }
        let diff = line.starts_with(b"diff ");
        if !self.started && !diff {
            return Ok(true);
        }
        match self.part {
            Part::Header => {
                if let Some(ids) = line.strip_prefix(b"index ") {
                    self.binary_ids.clear();
                    let field = ids.split(|c| c.is_ascii_whitespace()).next().unwrap_or_default();
                    if let Some(pos) = field.windows(2).position(|w| w == b"..") {
                        let (a, b) = field.split_at(pos);
                        self.binary_ids.extend(a.iter().take(64));
                        self.binary_ids.extend(b.iter().skip(2).take(64));
                    }
                    return Ok(true);
                }
                if line.starts_with(b"GIT binary patch") || line.starts_with(b"Binary files") {
                    self.hash.update(&self.binary_ids);
                    if mode != Mode::Unstable {
                        self.flush()?;
                    }
                    self.part = Part::Binary;
                    return Ok(true);
                }
                if line.starts_with(b"--- ") {
                    self.part = Part::Lines { old: 1, new: 1 };
                } else if !line.first().is_some_and(u8::is_ascii_alphabetic) {
                    return Ok(false);
                }
            }
            Part::Binary => {
                if diff {
                    self.part = Part::Header;
                    self.binary_ids.clear();
                }
                return Ok(true);
            }
            Part::Lines { old: 0, new: 0 } => {
                if let Some(header) = line.strip_prefix(b"@@ -") {
                    if let Some(part) = hunk(header) {
                        self.part = part;
                    }
                    return Ok(true);
                }
                if !diff {
                    return Ok(false);
                }
                if mode != Mode::Unstable {
                    self.flush()?;
                }
                self.binary_ids.clear();
                self.part = Part::Header;
            }
            Part::Lines { .. } => (),
        }
        if let Part::Lines { old, new } = &mut self.part {
            if matches!(line.first(), Some(b'-' | b' ')) {
                *old = old.saturating_sub(1);
            }
            if matches!(line.first(), Some(b'+' | b' ')) {
                *new = new.saturating_sub(1);
            }
        }
        if mode != Mode::Verbatim {
            line.retain(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'));
        }
        self.hash.update(line);
        self.started = true;
        Ok(true)
    }
}
fn generate<H: HashKind>(mut input: impl BufRead, out: &mut dyn Write, mode: Mode) -> Result<()> {
    let mut patch = Patch::<H>::default();
    let mut line = Vec::new();
    let mut commit = Id::null();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line).map_err(|e| Error::io("read", "stdin", e))? == 0 {
            return patch.finish(out, commit);
        }
        if let Some(n) = line.iter().position(|b| *b == 0) {
            line.truncate(n);
        }
        let lead = line.strip_prefix(b"commit ").or_else(|| line.strip_prefix(b"From ")).unwrap_or(&line);
        if let Some(id) = lead.get(..2 * H::LEN).and_then(Id::<H>::from_hex) {
            patch.finish(out, commit)?;
            commit = id;
        } else if !patch.consume(&mut line, mode)? {
            patch.finish(out, commit)?;
            commit = Id::null();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_lines() -> Result<()> {
        let sample = b"diff --git a/a b/a\nindex 1..2\n--- a/a\n+++ b/a\n@@ -2,3 +1,3 @@\n x\n-b\n+d\n z\n";
        let mut seed = 19u32;
        for n in 0..3072 {
            let mut data = sample.to_vec();
            for _ in 0..=n % 4 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                if let Some(b) = data.get_mut(seed as usize % sample.len()) {
                    *b = (seed >> 24) as u8;
                }
            }
            let mode = match n % 3 {
                0 => Mode::Stable,
                1 => Mode::Unstable,
                _ => Mode::Verbatim,
            };
            generate::<Sha1>(data.as_slice(), &mut io::sink(), mode)?;
            generate::<Sha256>(data.as_slice(), &mut io::sink(), mode)?;
        }
        Ok(())
    }
}
