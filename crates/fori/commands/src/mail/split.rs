use crate::{ExitStatus, diff_tree::OutputDirectory, output_error, prune_packed::Stamp};
use fori_core::{Error, FileMode, Result, TempFile};
use rustix::fs::{self, AtFlags, Mode, OFlags};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufRead, BufReader, BufWriter, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

// Git's isspace() for mailbox prefixes excludes vertical tab and form feed.
fn trim_start(mut bytes: &[u8]) -> &[u8] {
    while let [b' ' | b'\t' | b'\r' | b'\n', rest @ ..] = bytes {
        bytes = rest;
    }
    bytes
}

pub(crate) fn messages(input: &[u8], cr: bool, rd: bool, maildir: bool) -> impl Iterator<Item = Vec<u8>> {
    let rules = Rules { cr, rd, bare: true };
    let input = if maildir { input } else { trim_start(input) };
    let mut lines = input.split_inclusive(|&c| c == b'\n').peekable();
    let bare = lines.peek().is_some_and(|line| !envelope(line));
    std::iter::from_fn(move || {
        let mut message = Vec::new();
        while let Some(line) = lines.next_if(|line| bare || message.is_empty() || !envelope(line)) {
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
    .take(if maildir { 1 } else { usize::MAX })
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
        close: impl Fn(W) -> Result<()>,
    ) -> Result<bool> {
        let mut input = input;
        let mut buf = Vec::new();
        let mut current: Option<BufWriter<W>> = None;
        let write_error = |e| Error::io("write message from", path, e);
        let finish = |dest: BufWriter<W>| close(dest.into_inner().map_err(|e| write_error(e.into_error()))?);
        let mut bare = false;
        loop {
            buf.clear();
            if input.read_until(b'\n', &mut buf).map_err(|e| Error::io("read mailbox", path, e))? == 0 {
                break;
            }
            let mut line = buf.as_slice();
            if current.is_none() {
                if !maildir {
                    line = trim_start(line);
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
                dest.write_all(content).and_then(|_| dest.write_all(b"\n")).map_err(write_error)?;
            } else {
                dest.write_all(line).map_err(write_error)?;
            }
        }
        if let Some(dest) = current {
            finish(dest)?;
        } else if path != Path::new("-") {
            eprintln!("error: empty mbox: '{}'", path.display());
            if !maildir {
                eprintln!("error: cannot split patches from {}", path.display());
            }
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
fn diagnostic(action: &str, path: &Path, e: io::Error) {
    let text = e.to_string();
    let reason = text.split_once(" (os error ").map_or(text.as_str(), |(reason, _)| reason);
    eprintln!("error: {action} {}: {reason}", path.display());
}

// Only the root is a caller-supplied path. Pin cur/new, then open the
// enumerated names relative to those descriptors, never through a link.
pub(crate) fn maildir(
    cwd: &Path,
    name: &Path,
    mut visit: impl FnMut(&File, &Path, u64, &dyn Fn() -> Result<()>) -> Result<()>,
) -> Result<bool> {
    let flags = OFlags::RDONLY | OFlags::CLOEXEC;
    let root = fs::open(cwd.join(name), flags | OFlags::DIRECTORY, Mode::empty())
        .map_err(|e| Error::io("open maildir", name, e.into()))?;
    let flags = flags | OFlags::NOFOLLOW;
    let mut dirs = Vec::new();
    let mut paths = Vec::new();
    for sub in ["cur", "new"] {
        let path = name.join(sub);
        let dir = match fs::openat(&root, sub, flags | OFlags::DIRECTORY, Mode::empty()) {
            Ok(dir) => dir,
            Err(rustix::io::Errno::NOENT) => continue,
            Err(e) => {
                diagnostic("cannot opendir", &path, e.into());
                return Ok(false);
            }
        };
        let fail = |e: rustix::io::Errno| Error::io("read maildir", &path, e.into());
        for item in fs::Dir::read_from(&dir).map_err(fail)? {
            let item = item.map_err(fail)?;
            let leaf = OsStr::from_bytes(item.file_name().to_bytes());
            if leaf.as_bytes().starts_with(b".") {
                continue;
            }
            if paths.len() >= 65_536 {
                return Err(Error::invalid("too many maildir entries"));
            }
            let stat = fs::statat(&dir, leaf, AtFlags::SYMLINK_NOFOLLOW).map_err(fail)?;
            if !fs::FileType::from_raw_mode(stat.st_mode).is_file() {
                return Err(Error::invalid("expected a regular Maildir message"));
            }
            paths.push((dirs.len(), leaf.to_owned(), fori_work::FileStat::from(stat)));
        }
        dirs.push((dir, path));
    }
    paths.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| natural(a.1.as_bytes(), b.1.as_bytes())));
    for (index, leaf, expected) in paths {
        let (dir, path) = &dirs[index];
        let file = path.join(&leaf);
        let input = match fs::openat(dir, &leaf, flags | OFlags::NONBLOCK, Mode::empty()) {
            Ok(fd) => File::from(fd),
            Err(e) => {
                diagnostic("cannot open mail", &file, e.into());
                return Ok(false);
            }
        };
        let verify = || {
            let stat = fs::fstat(&input).map_err(|e| Error::io("stat mail", &file, e.into()))?;
            if fori_work::FileStat::from(stat) != expected {
                return Err(Error::invalid("Maildir message changed"));
            }
            Ok(())
        };
        verify()?;
        let len = input.metadata().map_err(|e| Error::io("stat mail", &file, e))?.len();
        if len == 0 {
            diagnostic("cannot read mail", &file, io::Error::from_raw_os_error(0));
            return Ok(false);
        }
        visit(&input, &file, len, &verify)?;
    }
    Ok(true)
}

fn decimal(bytes: &[u8]) -> Option<i32> {
    let bytes = bytes.iter().position(|b| !b.is_ascii_whitespace() && *b != 11).map_or(&[][..], |i| &bytes[i..]);
    let digits = match bytes {
        [b'+' | b'-', tail @ ..] => tail,
        _ => bytes,
    };
    let n = digits.iter().take_while(|b| b.is_ascii_digit()).count();
    if n == 0 {
        return Some(0);
    }
    std::str::from_utf8(&bytes[..bytes.len() - digits.len() + n]).ok()?.parse().ok()
}
fn bad() -> Error {
    Error::invalid("invalid mailsplit arguments")
}
// Keep one draft per active message. A blocked reader must never expose a
// partial numbered file or resume writing into a draft changed by a peer.
struct Message {
    target: PathBuf,
    file: Option<TempFile>,
    stamp: Stamp,
}

impl Message {
    fn check(&mut self) -> io::Result<()> {
        if let Some(file) = &self.file
            && self.stamp.matches(file.path())
        {
            return Ok(());
        }
        if let Some(file) = self.file.take() {
            file.into_closed_path().map_err(io::Error::other)?;
        }
        Err(io::Error::other("staged message changed"))
    }

    fn finish(mut self, dir: &OutputDirectory) -> Result<()> {
        self.check().map_err(|e| Error::io("check message", &self.target, e))?;
        let file = self.file.ok_or_else(|| Error::invalid("missing staged message"))?;
        dir.checked_root()?;
        file.persist_new(&self.target)
    }
}

impl Write for Message {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.check()?;
        let file = self.file.as_mut().ok_or_else(|| io::Error::other("missing staged message"))?;
        let n = file.write(bytes)?;
        self.stamp = Stamp::from_metadata(&file.file().metadata()?);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.check()
    }
}

pub(super) fn run(
    repo: Option<&fori_repo::Repository>,
    cwd: &Path,
    out: &mut dyn Write,
    args: &[OsString],
) -> Result<ExitStatus> {
    let mut rules = Rules::default();
    let mut width = 4;
    let mut start = 0i32;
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
                let Some(value @ 3..=9) = decimal(n) else {
                    return crate::help::usage_error(b"mailsplit");
                };
                width = value as usize;
            }
            [b'-', b'f', n @ ..] => start = decimal(n).ok_or_else(bad)?,
            [b'-', ..] => return Err(Error::invalid(format!("unknown option: {}", arg.to_string_lossy()))),
            _ => break,
        }
        files = rest;
    }
    let dir = if let Some(d) = dir {
        Path::new(d)
    } else {
        let Some((d, rest)) = files.split_last().filter(|(_, rest)| rest.len() <= 1) else {
            return crate::help::usage_error(b"mailsplit");
        };
        files = rest;
        Path::new(d)
    };
    let requested = cwd.join(dir);
    let folder = OutputDirectory::bind(repo, &requested)?;
    // Git am delegates splitting to a child after creating an empty journal.
    let journal =
        repo.filter(|r| rules.bare && width == 4 && start == 0 && requested == r.layout.git_dir.join("rebase-apply"));
    if journal.is_some()
        && (folder.initially_missing()
            || folder.checked_root()? != requested
            || requested.read_dir().map_err(|e| Error::io("inspect am directory", &requested, e))?.next().is_some())
    {
        return Err(Error::invalid("expected an empty am directory"));
    }
    let check_journal = || {
        if journal.is_some() {
            let root = folder.checked_root()?;
            for marker in [
                root.with_extension("lock"),
                root.join("applying"),
                root.join("rebasing"),
                root.join("next"),
                root.join("last"),
            ] {
                if !marker.symlink_metadata().is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
                    return Err(Error::invalid("am directory is in use"));
                }
            }
        }
        Ok(())
    };
    check_journal()?;
    let mut next = start;
    let create = |next: &mut i32| {
        *next = next.checked_add(1).ok_or_else(bad)?;
        let name = format!("{next:0width$}");
        let failure = |reason: &str| Error::invalid(format!("unable to create '{}/{}': {reason}", dir.display(), name));
        if folder.initially_missing() {
            return Err(failure("No such file or directory"));
        }
        let target = if let Some(r) = journal {
            check_journal()?;
            let target = folder.checked_root()?.join(&name);
            if target == r.layout.index_file {
                return Err(Error::invalid("message overlaps index"));
            }
            target
        } else {
            folder.numbered(repo, &name)?
        };
        match target.symlink_metadata() {
            Ok(_) => return Err(failure("File exists")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(Error::io("stat message", target, e)),
        }
        let file = TempFile::new(folder.checked_root()?, FileMode::Normal)?;
        let stamp = Stamp::from_metadata(&file.file().metadata().map_err(|e| Error::io("stat message", &target, e))?);
        Ok(Message { target, file: Some(file), stamp })
    };
    let finish = |message: Message| {
        check_journal()?;
        message.finish(&folder)
    };
    let stdin = [OsString::from("-")];
    for name in if files.is_empty() { &stdin[..] } else { files } {
        let path = cwd.join(name);
        let display = Path::new(name);
        let mut open = || create(&mut next);
        let source = if name == "-" {
            None
        } else {
            match path.metadata() {
                Ok(meta) => Some(meta),
                Err(e) => {
                    diagnostic("cannot stat", display, e);
                    return Ok(ExitStatus::Failure);
                }
            }
        };
        if source.is_none() {
            if !rules.read(io::stdin().lock(), display, false, open, finish)? {
                return Ok(ExitStatus::Failure);
            }
        } else if source.is_some_and(|meta| meta.is_dir()) {
            if !maildir(cwd, display, |input, file, _, verify| {
                if !rules.read(BufReader::new(input), file, true, &mut open, |message| {
                    verify()?;
                    finish(message)
                })? {
                    return Err(Error::invalid("Maildir message changed"));
                }
                Ok(())
            })? {
                eprintln!("error: cannot split patches from {}", display.display());
                return Ok(ExitStatus::Failure);
            }
        } else {
            let input = File::open(&path).map_err(|e| Error::io("open mbox", &path, e))?;
            if !rules.read(BufReader::new(input), display, false, open, finish)? {
                return Ok(ExitStatus::Failure);
            }
        }
        if next < 0 {
            let source = if name == "-" { Path::new("stdin") } else { display };
            eprintln!("error: cannot split patches from {}", source.display());
            return Ok(ExitStatus::Failure);
        }
    }
    writeln!(out, "{}", i64::from(next) - i64::from(start)).map_err(output_error)?;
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
