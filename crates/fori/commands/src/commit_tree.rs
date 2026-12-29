use crate::{Context, ExitStatus, commit, output_error, revision, signature};
use fori_core::{Error, Format, HashKind, ObjectKind, Result, Sha1, Sha256};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
};

enum Part<'a> {
    Text(&'a [u8]),
    File(&'a [u8]),
}

#[derive(Default)]
struct Options<'a> {
    tree: Option<&'a [u8]>,
    parents: Vec<&'a [u8]>,
    message: Vec<Part<'a>>,
    signing: Option<&'a [u8]>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut args = args.iter().map(|s| s.as_bytes());
    let mut flags = true;
    while let Some(arg) = args.next() {
        match arg {
            b"--" if flags => flags = false,
            b"--no-gpg-sign" if flags => opts.signing = None,
            b"--gpg-sign" if flags => opts.signing = Some(b""),
            [b'-', b'S', key @ ..] if flags => opts.signing = Some(key),
            [b'-', flag @ (b'p' | b'm' | b'F'), rest @ ..] if flags => {
                let value = if rest.is_empty() {
                    let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                    value
                } else {
                    rest
                };
                match flag {
                    b'p' => opts.parents.push(value),
                    b'm' => opts.message.push(Part::Text(value)),
                    _ => opts.message.push(Part::File(value)),
                }
            }
            _ if flags && arg.starts_with(b"-") => {
                let Some(key) = arg.strip_prefix(b"--gpg-sign=") else { return Ok(ExitStatus::Usage) };
                opts.signing = Some(key);
            }
            _ if opts.tree.replace(arg).is_some() => return Err(Error::invalid("must give exactly one tree")),
            _ => (),
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => create::<Sha1>(ctx, opts),
        Format::Sha256 => create::<Sha256>(ctx, opts),
    }
}

fn message(ctx: &Context<'_>, parts: &[Part<'_>]) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let stdin = |buf: &mut Vec<u8>| io::stdin().lock().read_to_end(buf).map_err(|e| Error::io("read", "stdin", e));
    for part in parts {
        if !buf.is_empty() {
            buf.push(b'\n');
        }
        match part {
            Part::Text(text) => {
                buf.extend_from_slice(text);
                if !buf.is_empty() && !buf.ends_with(b"\n") {
                    buf.push(b'\n');
                }
            }
            Part::File(b"-") => {
                stdin(&mut buf)?;
            }
            Part::File(name) => {
                let path = ctx.cwd.join(OsStr::from_bytes(name));
                File::open(&path).and_then(|mut f| f.read_to_end(&mut buf)).map_err(|e| Error::io("read", path, e))?;
            }
        }
    }
    if buf.is_empty() {
        stdin(&mut buf)?;
    }
    Ok(buf)
}

fn create<H: HashKind>(ctx: &mut Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    let objects = ctx.objects::<H>()?;
    let mut parents = Vec::new();
    for name in opts.parents {
        let id = revision::resolve_as::<H>(ctx, name, revision::ambiguity::Hint::Committish, true)?.id;
        if objects.header(&id)?.0 != ObjectKind::Commit {
            return Err(Error::invalid(format!("{id} is not a valid 'commit' object")));
        }
        if parents.contains(&id) {
            let _ = writeln!(io::stderr(), "error: duplicate parent {id} ignored");
        } else {
            parents.push(id);
        }
    }
    let tree = opts.tree.ok_or_else(|| Error::invalid("must give exactly one tree"))?;
    let tree = revision::resolve_as::<H>(ctx, tree, revision::ambiguity::Hint::Tree, true)?.id;
    if objects.header(&tree)?.0 != ObjectKind::Tree {
        return Err(Error::invalid(format!("{tree} is not a valid 'tree' object")));
    }
    let text = message(ctx, &opts.message)?;
    if text.contains(&0) {
        let _ = writeln!(io::stderr(), "error: a NUL byte in commit log message not allowed.");
        return Ok(ExitStatus::Failure);
    }
    let config = &ctx.repo.config;
    let encoding = config
        .get("i18n.commitencoding")
        .filter(|e| !e.eq_ignore_ascii_case(b"utf-8") && !e.eq_ignore_ascii_case(b"utf8"));
    let mut body = Vec::new();
    writeln!(body, "tree {tree}").map_err(output_error)?;
    for parent in parents {
        writeln!(body, "parent {parent}").map_err(output_error)?;
    }
    body.extend_from_slice(b"author ");
    body.extend_from_slice(&config.author()?);
    body.extend_from_slice(b"\ncommitter ");
    body.extend_from_slice(&config.committer()?);
    if let Some(label) = encoding {
        if label.is_empty() || label.contains(&b'\n') {
            return Err(Error::invalid("invalid commit encoding"));
        }
        body.extend_from_slice(b"\nencoding ");
        body.extend_from_slice(label);
    }
    body.extend_from_slice(b"\n\n");
    body.extend_from_slice(&text);
    if encoding.is_none() {
        commit::repair_utf8(&mut body);
    }
    if let Some(key) = opts.signing {
        let signature = signature::sign(ctx, &body, Some(key))?;
        commit::insert_signature(&mut body, &signature, H::FORMAT)?;
    }
    let id = objects.write(ObjectKind::Commit, &body)?;
    ctx.line(id.hex().as_bytes())?;
    Ok(ExitStatus::Success)
}
