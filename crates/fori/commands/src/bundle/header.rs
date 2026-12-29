use crate::{ExitStatus, output_error};
use fori_core::{Error, Format, Result};
use std::{
    ffi::OsString,
    io::{BufRead, Write},
    os::unix::ffi::OsStrExt,
};

pub(crate) struct Header {
    pub(crate) format: Format,
    pub(crate) refs: Vec<(Vec<u8>, Vec<u8>)>,
    pub(crate) prerequisites: Vec<Vec<u8>>,
    pub(super) filter: Option<Vec<u8>>,
}
fn bad() -> Error {
    Error::invalid("invalid bundle header")
}
impl Header {
    pub(crate) fn read(input: &mut impl BufRead) -> Result<Self> {
        let mut line = Vec::new();
        let mut next = |line: &mut Vec<u8>| -> Result<()> {
            line.clear();
            input.read_until(b'\n', line).map_err(|e| Error::io("read bundle", "input", e))?;
            if line.pop() != Some(b'\n') {
                return Err(bad());
            }
            Ok(())
        };
        next(&mut line)?;
        let v3 = match line.as_slice() {
            b"# v2 git bundle" => false,
            b"# v3 git bundle" => true,
            _ => return Err(bad()),
        };
        let mut header = Self { format: Format::Sha1, refs: Vec::new(), prerequisites: Vec::new(), filter: None };
        let mut declarations = true;
        loop {
            next(&mut line)?;
            if line.is_empty() {
                break;
            }
            let line = line.trim_ascii_end();
            if v3 && declarations && line.starts_with(b"@") {
                header.format = match line {
                    b"@object-format=sha1" => Format::Sha1,
                    b"@object-format=sha256" => Format::Sha256,
                    _ if let Some(value) = line.strip_prefix(b"@filter=") => {
                        for part in fori_net::protocol::BlobFilter::parts(value) {
                            part?;
                        }
                        if header.filter.replace(value.to_vec()).is_some() {
                            return Err(bad());
                        }
                        continue;
                    }
                    [b'@', value @ ..] => {
                        return Err(Error::invalid(format!("unknown capability '{}'", String::from_utf8_lossy(value))));
                    }
                    _ => return Err(bad()),
                };
                continue;
            }
            declarations = false;
            let prereq = line.strip_prefix(b"-");
            let digits = match header.format {
                Format::Sha1 => 40,
                Format::Sha256 => 64,
            };
            let (hex, tail) = prereq.unwrap_or(line).split_at_checked(digits).ok_or_else(bad)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) || tail.first().is_some_and(|b| !b.is_ascii_whitespace()) {
                return Err(bad());
            }
            if prereq.is_some() {
                header.prerequisites.push(hex.to_ascii_lowercase());
            } else {
                let (_, name) = tail.split_first().ok_or_else(bad)?;
                if name.is_empty() || name.contains(&0) {
                    return Err(bad());
                }
                header.refs.push((name.to_vec(), hex.to_ascii_lowercase()));
            }
        }
        Ok(header)
    }
    pub(super) fn list(&self, out: &mut dyn Write, names: &[OsString]) -> Result<ExitStatus> {
        for (name, id) in &self.refs {
            if names.is_empty() || names.iter().any(|s| s.as_bytes() == name) {
                out.write_all(id)
                    .and_then(|_| out.write_all(b" "))
                    .and_then(|_| out.write_all(name))
                    .and_then(|_| out.write_all(b"\n"))
                    .map_err(output_error)?;
            }
        }
        Ok(ExitStatus::Success)
    }
    pub(super) fn report(&self, out: &mut dyn Write) -> Result<()> {
        let count = |out: &mut dyn Write, verb: &str, n: usize| {
            if n == 1 {
                writeln!(out, "The bundle {verb} this ref:")
            } else {
                writeln!(out, "The bundle {verb} these {n} refs:")
            }
        };
        count(out, "contains", self.refs.len()).map_err(output_error)?;
        self.list(out, &[])?;
        if self.prerequisites.is_empty() {
            writeln!(out, "The bundle records a complete history.").map_err(output_error)?;
        } else {
            count(out, "requires", self.prerequisites.len()).map_err(output_error)?;
            for id in &self.prerequisites {
                out.write_all(id).and_then(|_| out.write_all(b" \n")).map_err(output_error)?;
            }
        }
        writeln!(out, "The bundle uses this hash algorithm: {}", self.format.name()).map_err(output_error)?;
        if let Some(filter) = &self.filter {
            writeln!(out, "The bundle uses this filter: {}", String::from_utf8_lossy(filter)).map_err(output_error)?;
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mutated_headers() -> Result<()> {
        let sample=b"# v3 git bundle\n@object-format=sha1\n-0123456789012345678901234567890123456789 base\n1123456789012345678901234567890123456789 refs/heads/new\n\nPACK";
        let mut input = sample.as_slice();
        let header = Header::read(&mut input)?;
        assert_eq!(input, b"PACK");
        assert_eq!(header.refs.len(), 1);
        assert_eq!(header.prerequisites.len(), 1);
        let mut seed = 886u32;
        for i in 0..4096 {
            let mut data = sample.to_vec();
            for _ in 0..=i % 5 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                if let Some(byte) = data.get_mut(seed as usize % sample.len()) {
                    *byte = (seed >> 24) as u8;
                }
            }
            let _ = Header::read(&mut data.as_slice());
        }
        Ok(())
    }
}
