use crate::{Context, ExitStatus, Standalone, output_error, stage::Snapshot};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_odb::{Fsck, ObjectStore};
use fori_work::Cleaner;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

#[derive(Default)]
struct Options<'a> {
    kind: Option<ObjectKind>,
    write: bool,
    literal: bool,
    stdin: bool,
    paths: bool,
    raw: bool,
    path: Option<&'a [u8]>,
    files: Vec<&'a [u8]>,
}

fn parse(args: &[OsString]) -> Result<Option<Options<'_>>> {
    let mut o = Options::default();
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" => {
                o.files.extend(args);
                break;
            }
            b"-w" => o.write = true,
            b"--literally" => o.literal = true,
            b"--stdin" if !o.stdin => o.stdin = true,
            b"--stdin-paths" => o.paths = true,
            b"--no-filters" => o.raw = true,
            b"--path" => {
                o.path = args.next();
                if o.path.is_none() {
                    return Ok(None);
                }
            }
            [b'-', b'-', b'p', b'a', b't', b'h', b'=', p @ ..] => o.path = Some(p),
            [b'-', b't', rest @ ..] | [b'-', b'w', b't', rest @ ..] => {
                o.write |= arg.starts_with(b"-w");
                let Some(t) = (if rest.is_empty() { args.next() } else { Some(rest) }) else { return Ok(None) };
                o.kind = Some(ObjectKind::from_name(t).ok_or_else(|| {
                    Error::invalid(format!("invalid object type \"{}\"", String::from_utf8_lossy(t)))
                })?);
            }
            [b'-', _, ..] => return Ok(None),
            _ => o.files.push(arg),
        }
    }
    Ok((!(o.paths && (o.stdin || !o.files.is_empty() || o.path.is_some()) || o.raw && o.path.is_some())).then_some(o))
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some(o) = parse(args)? else { return Ok(ExitStatus::Usage) };
    // Git consults the size threshold only for regular-file inputs,
    // not for streaming stdin or a device such as /dev/null.
    if let Some(value) = ctx.repo.config.get("core.bigfilethreshold")
        && (o.paths || o.files.iter().any(|name| ctx.cwd.join(OsStr::from_bytes(name)).is_file()))
        && ctx.repo.config.integer("core.bigfilethreshold", 0)? < 0
    {
        return Err(Error::invalid(format!(
            "bad numeric config value '{}' for 'core.bigfilethreshold': invalid unit",
            String::from_utf8_lossy(value)
        )));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => repository::<Sha1>(ctx, o),
        Format::Sha256 => repository::<Sha256>(ctx, o),
    }
}

pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some(o) = parse(args)? else { return Ok(ExitStatus::Usage) };
    if o.write {
        return Err(Error::invalid("not a git repository"));
    }
    process::<Sha1>(&o, &ctx.cwd, ctx.out, None, |_, _| Ok(()))
}

fn repository<H: HashKind>(ctx: &mut Context<'_>, o: Options<'_>) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let target = o.write.then_some(&store);
    let layout = &ctx.repo.layout;
    let Some(root) = layout.worktree.as_deref().filter(|_| {
        !o.raw
            && (o.paths || o.path.is_some() || !o.files.is_empty())
            && o.kind.unwrap_or(ObjectKind::Blob) == ObjectKind::Blob
    }) else {
        return process::<H>(&o, &ctx.cwd, ctx.out, target, |_, _| Ok(()));
    };
    // A later unsupported filter must not leave earlier inputs published.
    // Keep a flat buffer only for the writable, filtered stdin-paths case.
    let mut input = Vec::new();
    let mut decoded = Vec::new();
    let mut o = o;
    if o.write && o.paths {
        io::stdin().lock().read_to_end(&mut input).map_err(|e| Error::io("read", "stdin", e))?;
        let mut scratch = Vec::new();
        for line in input.split_inclusive(|b| *b == b'\n') {
            let line = line.strip_suffix(b"\n").unwrap_or(line);
            let name = unquote(line.strip_suffix(b"\r").unwrap_or(line), &mut scratch)?;
            if name.contains(&0) {
                return Err(Error::invalid("invalid path"));
            }
            decoded.extend_from_slice(name);
            decoded.push(0);
        }
        o.paths = false;
        o.files.extend(decoded.split_inclusive(|b| *b == 0).filter_map(|s| s.strip_suffix(&[0])));
    }
    let base = Snapshot::<H>::read(&layout.index_file)?;
    let mut cleaner = Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| store.read(id, buf).map(|_| ()))?;
    if o.write {
        cleaner = cleaner.for_add();
        let paths = o.path.as_slice().iter().chain(o.files.iter().filter(|_| o.path.is_none()));
        for path in paths {
            let absolute = ctx.cwd.join(OsStr::from_bytes(path));
            let Ok(relative) = absolute.strip_prefix(root) else { continue };
            let name = relative.as_os_str().as_bytes();
            if cleaner.would_convert(name)? {
                if o.path.is_some() {
                    return Err(Error::unsupported("clean filter with a virtual path"));
                }
                cleaner.preflight(name)?;
                if cleaner.stat(name)?.is_some_and(|stat| stat.mode & 0o170000 != 0o100000) {
                    return Err(Error::unsupported("filter on nonregular file"));
                }
            }
        }
    }
    process::<H>(&o, &ctx.cwd, ctx.out, target, |path, buf| {
        let absolute = ctx.cwd.join(OsStr::from_bytes(path));
        let Ok(relative) = absolute.strip_prefix(root) else { return Ok(()) };
        let name = relative.as_os_str().as_bytes();
        if !cleaner.would_convert(name)? {
            return Ok(());
        }
        if o.path.is_some() {
            return Err(Error::unsupported("clean filter with a virtual path"));
        }
        let stat = cleaner.stat(name)?.ok_or_else(|| Error::invalid("missing filter input"))?;
        if stat.mode & 0o170000 != 0o100000 {
            return Err(Error::invalid("filter input is not a regular file"));
        }
        cleaner.read(name, &stat, buf)?;
        Ok(())
    })
}

fn diagnostic(key: &str, kind: ObjectKind) -> &str {
    match key {
        "missingtree" => "missingTree: invalid format - expected 'tree' line",
        "badtreesha1" => "badTreeSha1: invalid 'tree' line format - bad sha1",
        "badparentsha1" => "badParentSha1: invalid 'parent' line format - bad sha1",
        "missingauthor" => "missingAuthor: invalid format - expected 'author' line",
        "multipleauthors" => "multipleAuthors: invalid format - multiple 'author' lines",
        "missingcommitter" => "missingCommitter: invalid format - expected 'committer' line",
        "missingobject" => "missingObject: invalid format - expected 'object' line",
        "badobjectsha1" => "badObjectSha1: invalid 'object' line format - bad sha1",
        "missingtypeentry" => "missingTypeEntry: invalid format - expected 'type' line",
        "badtype" => "badType: invalid 'type' value",
        "missingtagentry" => "missingTagEntry: invalid format - expected 'tag' line",
        "badtagname" => "badTagName: invalid 'tag' name: ",
        "missingtaggerentry" => "missingTaggerEntry: invalid format - expected 'tagger' line",
        "badname" => "badName: invalid author/committer line - bad name",
        "missingemail" => "missingEmail: invalid author/committer line - missing email",
        "bademail" => "badEmail: invalid author/committer line - bad email",
        "missingnamebeforeemail" => {
            "missingNameBeforeEmail: invalid author/committer line - missing space before email"
        }
        "missingspacebeforeemail" => {
            "missingSpaceBeforeEmail: invalid author/committer line - missing space before email"
        }
        "missingspacebeforedate" => "missingSpaceBeforeDate: invalid author/committer line - missing space before date",
        "baddate" => "badDate: invalid author/committer line - bad date",
        "zeropaddeddate" => "zeroPaddedDate: invalid author/committer line - zero-padded date",
        "baddateoverflow" => "badDateOverflow: invalid author/committer line - date causes integer overflow",
        "badtimezone" => "badTimezone: invalid author/committer line - bad time zone",
        "unterminatedHeader" => "unterminatedHeader: unterminated header",
        "nulInHeader" => "nulInHeader: NUL byte in the header",
        "duplicateentries" => "duplicateEntries: contains duplicate file entries",
        "treenotsorted" => "treeNotSorted: not properly sorted",
        "invalid incoming pack" | "emptyname" | "badtree" if kind == ObjectKind::Tree => {
            "badTree: cannot be parsed as a tree"
        }
        _ => key,
    }
}

fn process<H: HashKind>(
    o: &Options<'_>,
    cwd: &Path,
    out: &mut dyn Write,
    store: Option<&ObjectStore<H>>,
    mut clean: impl FnMut(&[u8], &mut Vec<u8>) -> Result<()>,
) -> Result<ExitStatus> {
    let kind = o.kind.unwrap_or(ObjectKind::Blob);
    let mut data = Vec::new();
    let mut emit = |name: Option<&[u8]>| -> Result<()> {
        data.clear();
        if let Some(name) = name {
            let path = cwd.join(OsStr::from_bytes(name));
            std::fs::File::open(&path)
                .and_then(|mut f| f.read_to_end(&mut data))
                .map_err(|e| Error::io("read", path, e))?;
        } else {
            io::stdin().lock().read_to_end(&mut data).map_err(|e| Error::io("read", "stdin", e))?;
        }
        if let Some(path) = o.path.or(name) {
            clean(path, &mut data)?;
        }
        if !o.literal && kind != ObjectKind::Blob {
            let mut policy = Fsck::default();
            // Unlike index-pack, object creation rejects even informational
            // findings such as a tag without a tagger.
            for name in [
                "badtagname",
                "missingtaggerentry",
                "badfilemode",
                "gitattributessymlink",
                "gitignoresymlink",
                "mailmapsymlink",
            ] {
                policy.set(name, "error")?;
            }
            if let Err(error) = policy.inspection::<H>(true).check(&Id::null(), kind, &data, |_, _| Ok(())) {
                let fori_core::Reason::Corrupt(key) = error.reason() else { return Err(error) };
                let mut stderr = io::stderr().lock();
                if kind == ObjectKind::Tree && matches!(key.as_ref(), "invalid incoming pack" | "badtree" | "emptyname")
                {
                    let detail = if key == "emptyname" {
                        "empty filename in tree entry"
                    } else if data.len() < H::LEN + 3 || !data.contains(&0) {
                        "too-short tree object"
                    } else {
                        "malformed mode in tree entry"
                    };
                    let _ = writeln!(stderr, "error: {detail}");
                }
                let detail = diagnostic(key, kind);
                let _ = writeln!(stderr, "error: object fails fsck: {detail}");
                return Err(Error::invalid("refusing to create malformed object"));
            }
        }
        let id = match store {
            Some(s) => s.write(kind, &data)?,
            None => hash_object::<H>(kind, &data)?,
        };
        writeln!(out, "{}", id.hex().as_str()).and_then(|()| out.flush()).map_err(output_error)
    };
    if o.stdin {
        emit(None)?;
    }
    for file in &o.files {
        emit(Some(file))?;
    }
    if o.paths {
        let mut input = io::stdin().lock();
        let mut line = Vec::new();
        let mut decoded = Vec::new();
        loop {
            line.clear();
            if input.read_until(b'\n', &mut line).map_err(|e| Error::io("read", "stdin", e))? == 0 {
                break;
            }
            if line.last() == Some(&b'\n') {
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
            }
            emit(Some(unquote(&line, &mut decoded)?))?;
        }
    }
    Ok(ExitStatus::Success)
}

pub(super) fn unquote<'a>(input: &'a [u8], decoded: &'a mut Vec<u8>) -> Result<&'a [u8]> {
    let Some(body) = input.strip_prefix(b"\"") else { return Ok(input) };
    let bad = || Error::invalid("line is badly quoted");
    decoded.clear();
    let mut bytes = body.iter().copied();
    while let Some(b) = bytes.next() {
        match b {
            b'"' => return Ok(decoded),
            b'\\' => decoded.push(match bytes.next().ok_or_else(bad)? {
                b'a' => 7,
                b'b' => 8,
                b't' => 9,
                b'n' => 10,
                b'v' => 11,
                b'f' => 12,
                b'r' => 13,
                b @ (b'\\' | b'"') => b,
                n @ b'0'..=b'3' => {
                    let mut digit =
                        || bytes.next().filter(|c| matches!(c, b'0'..=b'7')).map(|c| c - b'0').ok_or_else(bad);
                    ((n - b'0') << 6) | (digit()? << 3) | digit()?
                }
                _ => return Err(bad()),
            }),
            _ => decoded.push(b),
        }
    }
    Err(bad())
}
