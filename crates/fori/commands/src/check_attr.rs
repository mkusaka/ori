use crate::{
    Context, ExitStatus,
    check_ignore::{paths, relative},
    output_error, revision,
    stage::Snapshot,
};
use fori_core::{Error, Format, HashKind, Reason, Result, Sha1, Sha256};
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
    match ctx.repo.layout.format {
        Format::Sha1 => check::<Sha1>(ctx, o),
        Format::Sha256 => check::<Sha256>(ctx, o),
    }
}

fn check<H: HashKind>(ctx: &mut Context<'_>, o: Options<'_>) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    // Attribute lookup follows sparse trees, but objectmode needs the leaf entry itself.
    let base = if o.cached && o.attrs.contains(&b"builtin_objectmode".as_slice()) {
        crate::sparse_checkout::read_expanded::<H>(ctx)?.0
    } else {
        Snapshot::<H>::read(&ctx.repo.layout.index_file)?
    };
    let mut cursor = base.index.cursor();
    let repo = &ctx.repo;
    let high = repo.config.boolean("core.quotepath", true)?;
    let read = |id: &fori_core::Id<H>, out: &mut Vec<u8>| store.read(id, out);
    let env = std::env::var_os("GIT_ATTR_SOURCE");
    let requested = o.source.or_else(|| env.as_ref().map(|s| s.as_bytes()));
    let tree = if let Some(source) = requested.or_else(|| repo.config.get("attr.tree")) {
        let result =
            revision::resolve::<H>(ctx, source).and_then(|rev| revision::tree(&store, rev.id, &mut Vec::new()));
        match result {
            Ok(tree) => Some(tree),
            Err(e) if !matches!(e.reason(), Reason::Invalid(_) | Reason::Missing(_)) => return Err(e),
            // A configured default can point at an unborn branch. Only an
            // explicit request makes a missing revision fatal.
            Err(_) if requested.is_none() => None,
            Err(_) => return Err(Error::invalid("bad --attr-source or GIT_ATTR_SOURCE")),
        }
    } else {
        None
    };
    let mut snapshot = if let Some(tree) = tree.filter(|_| !o.cached) {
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
    let mut diagnosed = 0;
    paths(&o.files, o.nul, |raw| {
        let path = relative(repo.layout.worktree.as_deref(), &repo.layout.prefix, raw)?;
        let directory = raw.ends_with(b"/");
        let mode = if o.attrs.contains(&b"builtin_objectmode".as_slice()) {
            let indexed = cursor.get(&path, 0)?.map(|e| e.mode);
            if let Some(cleaner) = &mut work {
                let stat = cleaner.stat(&path)?.ok_or_else(|| {
                    Error::invalid(format!(
                        "unable to stat '{}': No such file or directory",
                        String::from_utf8_lossy(&path)
                    ))
                })?;
                Some(match stat.mode & 0o170000 {
                    0o040000 if indexed == Some(0o160000) => 0o160000,
                    0o040000
                        if indexed.is_none()
                            && crate::ls_files::gitlink::<H>(repo, &ctx.overrides, &path)?.is_some() =>
                    {
                        0o160000
                    }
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
        for diagnostic in attrs.diagnostics().iter().skip(diagnosed) {
            let _ = writeln!(std::io::stderr(), "{diagnostic}");
        }
        diagnosed = attrs.diagnostics().len();
        quoted.clear();
        if o.nul {
            quoted.extend_from_slice(raw);
        } else {
            fori_diff::quote_path(&mut quoted, raw, high);
        }
        let mut emit = |key: &[u8], attr: Attribute<'_>| -> Result<()> {
            let value: &[u8] = match attr {
                Attribute::Set => b"set".as_slice(),
                Attribute::Unset => b"unset",
                Attribute::Value(v) => v,
                Attribute::Unspecified if key == b"builtin_objectmode" => match mode {
                    Some(0o040000) => b"040000",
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
            Ok(())
        };
        if o.all {
            for (key, value) in attrs.iter() {
                emit(key, value)?;
            }
        } else {
            for key in &o.attrs {
                emit(key, attrs.get(key))?;
            }
        }
        if snapshot.is_none()
            && let Some(cleaner) = &mut work
        {
            for file in cleaner.take_attribute_symlinks() {
                let _ = writeln!(
                    std::io::stderr(),
                    "warning: unable to access '{}': Too many levels of symbolic links",
                    file.display()
                );
            }
        }
        if o.stdin {
            ctx.out.flush().map_err(output_error)?;
        }
        Ok(())
    })?;
    Ok(ExitStatus::Success)
}
