use crate::{ExitStatus, output_error};
use fori_core::{Error, Result};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};

pub(crate) fn messages(input: &[u8], cr: bool, rd: bool, maildir: bool) -> impl Iterator<Item = Vec<u8>> {
    let rules = Rules { cr, rd, bare: true };
    let input = if maildir { input } else { input.trim_ascii_start() };
    let mut lines = input.split_inclusive(|&c| c == b'\n').peekable();
    std::iter::from_fn(move || {
        let mut message = Vec::new();
        while let Some(line) = lines.next_if(|line| maildir || message.is_empty() || !envelope(line)) {
            let line = rules.line(line);
            if !rules.cr
                && let Some(body) = line.strip_suffix(b"\r\n")
            {
                message.extend_from_slice(body);
                message.push(b'\n');
            } else {
                message.extend_from_slice(line);
            }
        }
        (!message.is_empty()).then_some(message)
    })
}
fn envelope(line: &[u8]) -> bool {
    if line.len() < 20 || !line.starts_with(b"From ") {
        return false;
    }
    let Some(pos) = line.get(..line.len().saturating_sub(2)).and_then(|s| s.iter().rposition(|&c| c == b':')) else {
        return false;
    };
    let Some([h, _, m, n, _, s, t]) = line.get(pos.saturating_sub(4)..pos + 3) else { return false };
    if ![h, m, n, s, t].into_iter().all(u8::is_ascii_digit) {
        return false;
    }
    let tail = line.get(pos + 3..).unwrap_or_default().trim_ascii_start();
    tail.strip_prefix(b"+")
        .unwrap_or(tail)
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .fold(0u8, |v, b| v.saturating_mul(10).saturating_add(b - b'0'))
        > 90
}
#[derive(Default)]
struct Rules {
    bare: bool,
    cr: bool,
    rd: bool,
}
impl Rules {
    fn line<'a>(&self, line: &'a [u8]) -> &'a [u8] {
        if self.rd
            && let Some(rest) = line.strip_prefix(b">")
        {
            let n = rest.iter().take_while(|&&b| b == b'>').count();
            if rest.get(n..).is_some_and(|v| v.starts_with(b"From ")) {
                return rest;
            }
        }
        line
    }
    fn read<W: Write>(
        &self,
        input: impl BufRead,
        path: &Path,
        maildir: bool,
        mut create: impl FnMut() -> Result<W>,
        close: impl Fn(W) -> io::Result<()>,
    ) -> Result<bool> {
        let mut input = input;
        let mut buf = Vec::new();
        let mut current: Option<BufWriter<W>> = None;
        let finish = |dest: BufWriter<W>| {
            close(dest.into_inner().map_err(|e| output_error(e.into_error()))?).map_err(output_error)
        };
        let mut bare = false;
        loop {
            buf.clear();
            if input.read_until(b'\n', &mut buf).map_err(|e| Error::io("read mailbox", path, e))? == 0 {
                break;
            }
            let mut line = buf.as_slice();
            if current.is_none() {
                if !maildir {
                    line = line.trim_ascii_start();
                    if line.is_empty() {
                        continue;
                    }
                }
                bare = !envelope(line);
                if bare && !self.bare && !maildir {
                    eprintln!("corrupt mailbox");
                    return Ok(false);
                }
                current = Some(BufWriter::new(create()?));
            } else if !bare && envelope(line) {
                if let Some(prev) = current.take() {
                    finish(prev)?;
                }
                if maildir {
                    return Ok(true);
                }
                current = Some(BufWriter::new(create()?));
            }
            let dest = current.as_mut().ok_or_else(|| Error::corrupt("missing mail destination"))?;
            let line = self.line(line);
            if !self.cr
                && let Some(content) = line.strip_suffix(b"\r\n")
            {
                dest.write_all(content).and_then(|_| dest.write_all(b"\n")).map_err(output_error)?;
            } else {
                dest.write_all(line).map_err(output_error)?;
            }
        }
        if let Some(dest) = current {
            finish(dest)?;
        } else if path != Path::new("-") {
            eprintln!("error: empty mbox: '{}'", path.display());
            return Ok(false);
        }
        Ok(true)
    }
}
fn natural(mut a: &[u8], mut b: &[u8]) -> std::cmp::Ordering {
    fn number<'a>(bytes: &mut &'a [u8]) -> &'a [u8] {
        let n = bytes.iter().take_while(|v| v.is_ascii_digit()).count();
        let (digits, rest) = bytes.split_at(n);
        *bytes = rest;
        let z = digits.iter().take_while(|&&v| v == b'0').count();
        digits.get(z..).unwrap_or_default()
    }
    while let (Some((&x, xs)), Some((&y, ys))) = (a.split_first(), b.split_first()) {
        let order = if x.is_ascii_digit() && y.is_ascii_digit() {
            let lhs = number(&mut a);
            let rhs = number(&mut b);
            lhs.len().cmp(&rhs.len()).then_with(|| lhs.cmp(rhs))
        } else {
            a = xs;
            b = ys;
            x.cmp(&y)
        };
        if !order.is_eq() {
            return order;
        }
    }
    a.len().cmp(&b.len())
}
pub(crate) fn maildir_paths(path: &Path) -> Result<Vec<std::path::PathBuf>> {
    let mut paths = Vec::new();
    for sub in ["cur", "new"] {
        let sub = path.join(sub);
        let entries = match fs::read_dir(&sub) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            other => other.map_err(|e| Error::io("read maildir", &sub, e))?,
        };
        for item in entries {
            let item = item.map_err(|e| Error::io("read maildir", &sub, e))?;
            if !item.file_name().as_bytes().starts_with(b".") {
                if paths.len() >= 65_536 {
                    return Err(Error::invalid("too many maildir entries"));
                }
                paths.push(item.path());
            }
        }
    }
    paths.sort_by(|a, b| natural(a.as_os_str().as_bytes(), b.as_os_str().as_bytes()));
    Ok(paths)
}
fn bad() -> Error {
    Error::invalid("invalid mailsplit arguments")
}
pub(super) fn run(cwd: &Path, out: &mut dyn Write, args: &[OsString]) -> Result<ExitStatus> {
    let mut rules = Rules::default();
    let mut width = 4;
    let mut start = 0usize;
    let mut dir = None;
    let mut files = args;
    while let Some((arg, rest)) = files.split_first() {
        match arg.as_bytes() {
            b"--" => {
                files = rest;
                break;
            }
            b"-b" => rules.bare = true,
            b"--keep-cr" => rules.cr = true,
            b"--mboxrd" => rules.rd = true,
            [b'-', b'o', name @ ..] if !name.is_empty() => dir = Some(OsStr::from_bytes(name)),
            [b'-', b'd', n @ ..] => {
                width = crate::revision::number(n)?;
                if !(3..10).contains(&width) {
                    return Err(bad());
                }
            }
            [b'-', b'f', n @ ..] => {
                start = crate::revision::number(n)?;
                if start > i32::MAX as usize {
                    return Err(bad());
                }
            }
            [b'-', ..] => return Err(Error::unsupported("mailsplit option")),
            _ => break,
        }
        files = rest;
    }
    let dir = if let Some(d) = dir {
        cwd.join(d)
    } else {
        let (d, rest) = files.split_last().ok_or_else(bad)?;
        if rest.len() > 1 {
            return Err(bad());
        }
        files = rest;
        cwd.join(d)
    };
    let mut next = start;
    let mut create = || {
        next = next.checked_add(1).ok_or_else(bad)?;
        let name = dir.join(format!("{next:0width$}"));
        File::create_new(&name).map_err(|e| Error::io("create message", name, e))
    };
    let stdin = [OsString::from("-")];
    for name in if files.is_empty() { &stdin[..] } else { files } {
        let path = cwd.join(name);
        if name == "-" {
            if !rules.read(io::stdin().lock(), Path::new("-"), false, &mut create, fori_core::close)? {
                return Ok(ExitStatus::Failure);
            }
            continue;
        }
        let maildir = path.is_dir();
        let paths = if maildir { maildir_paths(&path)? } else { vec![path] };
        for file in paths {
            let input = File::open(&file).map_err(|e| Error::io("open mbox", &file, e))?;
            if !rules.read(BufReader::new(input), &file, maildir, &mut create, fori_core::close)? {
                return Ok(ExitStatus::Failure);
            }
        }
    }
    writeln!(out, "{}", next - start).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mutated_envelopes() -> Result<()> {
        let message = b"From abc Mon Sep 17 00:00:00 2001\r\nSubject: hi\n\n>>From x\n";
        let rules = Rules { bare: true, cr: false, rd: true };
        let mut seed = 31u32;
        for n in 0..4096 {
            let mut input = message.repeat(2);
            for _ in 0..=n % 5 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let at = seed as usize % input.len();
                if let Some(b) = input.get_mut(at) {
                    *b = (seed >> 24) as u8;
                }
            }
            let mut count = 0;
            rules.read(
                input.as_slice(),
                Path::new("-"),
                false,
                || {
                    count += 1;
                    Ok(io::sink())
                },
                |_| Ok(()),
            )?;
            assert!(count <= input.len());
        }
        Ok(())
    }
}
