use crate::{
    Context, ExitStatus,
    check_ignore::{paths, relative},
    output_error, revision,
    stage::Snapshot,
};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_repo::Attribute;
use fori_work::{Cleaner, SnapshotAttributes};
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;

#[derive(Default)]
struct Options<'a> {
    cached: bool,
    source: Option<&'a [u8]>,
    stdin: bool,
    nul: bool,
    all: bool,
    attrs: Vec<&'a [u8]>,
    files: Vec<&'a [u8]>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut o = Options::default();
    let mut split = None;
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" => {
                split = Some(o.attrs.len());
                o.attrs.extend(args);
                break;
            }
            b"--cached" => o.cached = true,
            b"--stdin" => o.stdin = true,
            b"-a" | b"--all" => o.all = true,
            b"-z" => o.nul = true,
            b"-az" | b"-za" => {
                o.all = true;
                o.nul = true;
            }
            b"--source" => {
                o.source = args.next();
                if o.source.is_none() {
                    return Ok(ExitStatus::Usage);
                }
            }
            _ if arg.starts_with(b"--source=") => o.source = arg.strip_prefix(b"--source="),
            [b'-', _, ..] => return Ok(ExitStatus::Usage),
            _ => o.attrs.push(arg),
        }
    }
    let count = split.unwrap_or({
        if o.all {
            0
        } else if o.stdin {
            o.attrs.len()
        } else {
            1
        }
    });
    if count > o.attrs.len() || o.all != (count == 0) || o.stdin != (count == o.attrs.len()) {
        return Ok(ExitStatus::Usage);
    }
    o.files = o.attrs.split_off(count);
    for key in &o.attrs {
        if key.is_empty()
            || key.starts_with(b"-")
            || !key.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Ok(ExitStatus::Negative);
        }
    }
    if o.all {
        return Err(Error::unsupported("check-attr --all declaration order"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => check::<Sha1>(ctx, o),
        Format::Sha256 => check::<Sha256>(ctx, o),
    }
}

fn check<H: HashKind>(ctx: &mut Context<'_>, o: Options<'_>) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let mut cursor = base.index.cursor();
    let repo = &ctx.repo;
    let high = repo.config.boolean("core.quotepath", true)?;
    let read = |id: &fori_core::Id<H>, out: &mut Vec<u8>| store.read(id, out);
    let mut snapshot = if let Some(source) = o.source {
        let rev = revision::resolve::<H>(ctx, source)?;
        let tree = revision::tree(&store, rev.id, &mut Vec::new())?;
        Some(SnapshotAttributes::from_tree(repo, tree, read)?)
    } else if o.cached || repo.layout.worktree.is_none() {
        Some(SnapshotAttributes::from_index(repo, &base.index, read)?)
    } else {
        None
    };
    let mut work = if repo.layout.worktree.is_some() && (!o.cached || snapshot.is_none()) {
        Some(Cleaner::with_blobs(repo, &base.index, |id, data| store.read(id, data).map(|_| ()))?)
    } else {
        None
    };
    let mut quoted = Vec::new();
    let sep: &[u8] = if o.nul { b"\0" } else { b": " };
    let end: &[u8] = if o.nul { b"\0" } else { b"\n" };
    let mut warned = 0;
    paths(&o.files, o.nul, |raw| {
        let path = relative(repo.layout.worktree.as_deref(), &repo.layout.prefix, raw)?;
        let directory = raw.ends_with(b"/");
        let mode = if o.attrs.contains(&b"builtin_objectmode".as_slice()) {
            let indexed = cursor.get(&path, 0)?.map(|e| e.mode);
            if let Some(cleaner) = &mut work {
                let stat = cleaner.stat(&path)?.ok_or_else(|| Error::invalid("cannot stat attribute path"))?;
                Some(match stat.mode & 0o170000 {
                    0o040000 if indexed == Some(0o160000) => 0o160000,
                    0o100000 if stat.mode & 0o100 != 0 => 0o100755,
                    0o100000 => 0o100644,
                    other => other,
                })
            } else {
                indexed
            }
        } else {
            None
        };
        let attrs = match (&mut snapshot, &mut work) {
            (Some(source), _) => source.query(&path, directory)?,
            (_, Some(cleaner)) if directory => cleaner.attributes(&path, true)?,
            (_, Some(cleaner)) => cleaner.checkout_attributes(&path)?,
            _ => return Err(Error::invalid("missing attributes source")),
        };
        for _ in warned..attrs.negative_patterns() {
            // Diagnostic from Git attr.c, parse_attr_line.
            let _ = std::io::stderr().write_all(
                b"warning: Negative patterns are ignored in git attributes\nUse '\\!' for literal leading exclamation.\n",
            );
        }
        warned = attrs.negative_patterns();
        quoted.clear();
        if o.nul {
            quoted.extend_from_slice(raw);
        } else {
            fori_diff::quote_path(&mut quoted, raw, high);
        }
        for key in &o.attrs {
            let value: &[u8] = match attrs.get(key) {
                Attribute::Set => b"set".as_slice(),
                Attribute::Unset => b"unset",
                Attribute::Value(v) => v,
                Attribute::Unspecified if *key == b"builtin_objectmode" => match mode {
                    Some(0o040000) => b"40000",
                    Some(0o100644) => b"100644",
                    Some(0o100755) => b"100755",
                    Some(0o120000) => b"120000",
                    Some(0o160000) => b"160000",
                    _ => b"unspecified",
                },
                Attribute::Unspecified => b"unspecified",
            };
            for bytes in [quoted.as_slice(), sep, key, sep, value, end] {
                ctx.out.write_all(bytes).map_err(output_error)?;
            }
        }
        if o.stdin {
            ctx.out.flush().map_err(output_error)?;
        }
        Ok(())
    })?;
    Ok(ExitStatus::Success)
}
