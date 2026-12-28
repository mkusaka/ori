//! Canonical conflict images used by the recorded-resolution cache.
use fori_core::{Error, FileDigest, HashKind, Id, Result};

#[derive(Default)]
pub struct Normalizer {
    stack: Vec<Hunk>,
    scratch: Vec<u8>,
}
struct Hunk {
    start: usize,
    split: Option<usize>,
    ancestor: bool,
}

fn marker(line: &[u8], width: usize) -> Option<u8> {
    let (&kind, _) = line.split_first()?;
    let next = *line.get(width)?;
    let valid = match kind {
        b'<' | b'>' => next == b' ',
        b'|' | b'=' => next.is_ascii_whitespace(),
        _ => false,
    };
    (valid && line.get(..width)?.iter().all(|b| *b == kind)).then_some(kind)
}

fn fence(out: &mut Vec<u8>, byte: u8, width: usize) {
    out.extend(std::iter::repeat_n(byte, width));
    out.push(b'\n');
}

impl Normalizer {
    /// Only the outermost sides, separated and terminated by NUL, identify
    /// a conflict. The image also retains all surrounding context for the
    /// later three-way application of a recorded fix.
    pub fn image<H: HashKind>(&mut self, input: &[u8], size: u16, out: &mut Vec<u8>) -> Result<Option<Id<H>>> {
        let width = usize::from(size);
        if width == 0 {
            return Err(Error::invalid("zero marker size"));
        }
        self.stack.clear();
        out.clear();
        let mut digest = H::File::default();
        let mut found = false;
        for line in input.split_inclusive(|b| *b == b'\n') {
            let m = marker(line, width);
            if m == Some(b'<') {
                if self.stack.len() >= 128 {
                    return Err(Error::invalid("excessive conflict nesting"));
                }
                self.stack.push(Hunk { start: out.len(), split: None, ancestor: false });
                continue;
            }
            let Some(hunk) = self.stack.last_mut() else {
                out.extend_from_slice(line);
                continue;
            };
            match m {
                Some(b'|') if !hunk.ancestor && hunk.split.is_none() => hunk.ancestor = true,
                Some(b'=') if hunk.split.is_none() => {
                    hunk.ancestor = false;
                    hunk.split = Some(out.len());
                }
                Some(b'>') => {
                    let split = hunk.split.ok_or_else(malformed)?;
                    let start = hunk.start;
                    self.stack.pop();
                    self.scratch.clear();
                    self.scratch.extend_from_slice(out.get(start..).ok_or_else(malformed)?);
                    out.truncate(start);
                    let (a, b) = self.scratch.split_at_checked(split.saturating_sub(start)).ok_or_else(malformed)?;
                    let (a, b) = if a <= b { (a, b) } else { (b, a) };
                    if self.stack.is_empty() {
                        found = true;
                        for side in [a, b] {
                            digest.update(side);
                            digest.update(&[0]);
                        }
                    }
                    fence(out, b'<', width);
                    out.extend_from_slice(a);
                    fence(out, b'=', width);
                    out.extend_from_slice(b);
                    fence(out, b'>', width);
                }
                None if hunk.ancestor => {}
                None => out.extend_from_slice(line),
                _ => return Err(malformed()),
            }
        }
        if !self.stack.is_empty() {
            return Err(malformed());
        }
        Ok(found.then(|| digest.finish()))
    }
}
fn malformed() -> Error {
    Error::invalid("could not parse conflict hunks")
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_core::{Sha1, Sha256};
    fn check<H: HashKind>() -> Result<()> {
        let mut parser = Normalizer::default();
        let mut out = Vec::new();
        let first = parser.image::<H>(b"a\n<<< old\nz\n||| base\nignore\n===\nb\n>>> new\nend", 3, &mut out)?;
        assert_eq!(out, b"a\n<<<\nb\n===\nz\n>>>\nend");
        let other = parser.image::<H>(b"changed\n<<<<<<< left\nb\n=======\nz\n>>>>>>> right\n", 7, &mut out)?;
        assert!(first.is_some());
        assert_eq!(first, other);
        assert!(parser.image::<H>(b"<<< left\n", 3, &mut out).is_err());
        assert_eq!(parser.image::<H>(b"<<<\n===\n>>>\n", 3, &mut out)?, None);
        Ok(())
    }
    #[test]
    fn context_independent() -> Result<()> {
        check::<Sha1>()?;
        check::<Sha256>()
    }
}
