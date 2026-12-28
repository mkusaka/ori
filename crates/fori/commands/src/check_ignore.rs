use crate::{Context, ExitStatus, hash_object::unquote, output_error, revision, stage::Snapshot};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_index::Image;
use fori_repo::{Ignore, IgnoreMatch};
use fori_work::Cleaner;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

#[derive(Default)]
struct Options {
    verbose: bool,
    quiet: bool,
    unmatched: bool,
    no_index: bool,
    stdin: bool,
    nul: bool,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut o = Options::default();
    let mut files = Vec::new();
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" => {
                files.extend(args);
                break;
            }
            b"--verbose" => o.verbose = true,
            b"--quiet" => o.quiet = true,
            b"--non-matching" => o.unmatched = true,
            b"--no-index" => o.no_index = true,
            b"--stdin" => o.stdin = true,
            [b'-', flags @ ..] if !flags.is_empty() => {
                for flag in flags {
                    match flag {
                        b'v' => o.verbose = true,
                        b'q' => o.quiet = true,
                        b'n' => o.unmatched = true,
                        b'z' => o.nul = true,
                        _ => return Ok(ExitStatus::Usage),
                    }
                }
            }
            _ => files.push(arg),
        }
    }
    if o.stdin != files.is_empty()
        || o.nul && !o.stdin
        || o.quiet && (o.verbose || files.len() > 1)
        || o.unmatched && !o.verbose
    {
        return Err(Error::invalid("invalid check-ignore arguments"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => check::<Sha1>(ctx, o, &files),
        Format::Sha256 => check::<Sha256>(ctx, o, &files),
    }
}

pub(super) fn paths(files: &[&[u8]], nul: bool, mut visit: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
    if !files.is_empty() {
        for path in files {
            visit(path)?;
        }
        return Ok(());
    }
    let mut input = io::stdin().lock();
    let mut buf = Vec::new();
    let mut decoded = Vec::new();
    let sep = if nul { 0 } else { b'\n' };
    loop {
        buf.clear();
        if input.read_until(sep, &mut buf).map_err(|e| Error::io("read", "stdin", e))? == 0 {
            break;
        }
        if buf.last() == Some(&sep) {
            buf.pop();
        }
        visit(if nul { &buf } else { unquote(&buf, &mut decoded)? })?;
    }
    Ok(())
}

pub(super) fn relative(root: Option<&Path>, prefix: &[u8], path: &[u8]) -> Result<Vec<u8>> {
    if path.starts_with(b"/") {
        let absolute = Path::new(OsStr::from_bytes(path));
        let relative =
            root.and_then(|r| absolute.strip_prefix(r).ok()).ok_or_else(|| Error::invalid("path outside worktree"))?;
        revision::prefix_path(b"", relative.as_os_str().as_bytes())
    } else {
        revision::prefix_path(prefix, path)
    }
}

fn check<H: HashKind>(ctx: &mut Context<'_>, o: Options, files: &[&[u8]]) -> Result<ExitStatus> {
    let root = ctx.repo.layout.worktree.as_deref();
    let image = if o.no_index { Image::<H>::empty() } else { Snapshot::<H>::read(&ctx.repo.layout.index_file)?.index };
    let mut cursor = image.cursor();
    let store = ctx.objects::<H>()?;
    let mut cleaner = Cleaner::with_blobs(&ctx.repo, &image, |id, data| store.read(id, data).map(|_| ()))?;
    let mut rules = Ignore::open(&ctx.repo)?;
    let mut data = Vec::new();
    let mut active = Vec::<usize>::new();
    let mut previous = Vec::new();
    let mut ignore_file = Vec::new();
    let mut output = Vec::new();
    let mut found = false;
    let high = ctx.repo.config.boolean("core.quotepath", true)?;
    paths(files, o.nul, |raw| {
        let path = if let Some(path) = raw.strip_prefix(b":/") {
            revision::prefix_path(b"", path)?
        } else if raw.starts_with(b":") {
            return Err(Error::invalid("invalid pathspec magic"));
        } else {
            relative(root, &ctx.repo.layout.prefix, raw)?
        };
        if path.is_empty() {
            return Err(Error::invalid("empty path"));
        }
        let mut tracked = !image.directory(&path).is_empty();
        for stage in 0..=3 {
            if cursor.get(&path, stage)?.is_some() {
                tracked = true;
                break;
            }
        }
        let mut depth = 0;
        let mut directory = raw.ends_with(b"/");
        for end in std::iter::once(0).chain(path.iter().enumerate().filter_map(|(i, &b)| (b == b'/').then_some(i))) {
            let base = path.get(..end).ok_or_else(|| Error::invalid("invalid path"))?;
            if end != 0 {
                if cursor.get(base, 0)?.is_some_and(|e| e.mode == 0o160000) {
                    return Err(Error::invalid("path is in submodule"));
                }
                if cleaner.stat(base)?.is_some_and(|s| s.mode & 0o170000 == 0o120000) {
                    return Err(Error::invalid("path is beyond a symbolic link"));
                }
            }
            if active.get(depth) != Some(&end) || previous.get(..end) != Some(base) {
                while active.len() > depth {
                    active.pop();
                    rules.pop();
                }
                ignore_file.clear();
                ignore_file.extend_from_slice(base);
                if end != 0 {
                    ignore_file.push(b'/');
                }
                ignore_file.extend_from_slice(b".gitignore");
                cleaner.read_raw(&ignore_file, &mut data)?;
                rules.push(base, OsStr::from_bytes(&ignore_file).into(), &data);
                active.push(end);
            }
            depth += 1;
        }
        while active.len() > depth {
            active.pop();
            rules.pop();
        }
        previous.clear();
        previous.extend_from_slice(&path);
        if !directory {
            directory = cleaner.stat(&path)?.is_some_and(|s| s.mode & 0o170000 == 0o040000);
        }
        let hit = if tracked { None } else { rules.check(&path, directory).filter(|m| o.verbose || m.ignored) };
        found |= hit.is_some();
        if !o.quiet && (hit.is_some() || o.unmatched) {
            output.clear();
            if o.verbose {
                pattern(&mut output, hit, root, o.nul, high)?;
            }
            if o.nul {
                output.extend_from_slice(raw);
                output.push(0);
            } else {
                fori_diff::quote_path(&mut output, raw, high);
                output.push(b'\n');
            }
            ctx.out.write_all(&output).map_err(output_error)?;
        }
        if o.stdin {
            ctx.out.flush().map_err(output_error)?;
        }
        Ok(())
    })?;
    Ok(if found { ExitStatus::Success } else { ExitStatus::Failure })
}

fn pattern(out: &mut Vec<u8>, hit: Option<IgnoreMatch<'_>>, root: Option<&Path>, nul: bool, high: bool) -> Result<()> {
    let sep = if nul { 0 } else { b':' };
    if let Some(hit) = hit {
        let origin = root.and_then(|r| hit.origin.strip_prefix(r).ok()).unwrap_or(hit.origin).as_os_str().as_bytes();
        if nul {
            out.extend_from_slice(origin);
        } else {
            fori_diff::quote_path(out, origin, high);
        }
        out.push(sep);
        write!(out, "{}", hit.line).map_err(output_error)?;
        out.push(sep);
        out.extend_from_slice(hit.pattern);
    } else {
        out.extend_from_slice(&[sep, sep]);
    }
    out.push(if nul { 0 } else { b'\t' });
    Ok(())
}
