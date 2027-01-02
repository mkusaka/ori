use super::{Rules, cone::Cone, metadata::Update, pattern_lines, read_rules, reapply};
use crate::{Context, ExitStatus, hash_object::unquote, revision, stage::Snapshot};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
};

const ROOT: &[u8] = b"/*\n!/*/\n";

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Operation {
    Init,
    Set,
    Add,
    Disable,
    Reapply,
}

// The pattern lock excludes cooperating writers, not editors or checkout hooks.
pub(super) enum Patterns {
    Unused,
    Absent,
    Present(Id<Sha256>),
}

impl Patterns {
    fn read(file: &std::path::Path) -> Result<Option<Vec<u8>>> {
        if file.parent().is_some_and(|p| p.is_symlink()) {
            return Err(Error::invalid("symbolic sparse-checkout metadata"));
        }
        match std::fs::symlink_metadata(file) {
            Ok(meta) if meta.is_file() => read_rules(file).map(Some),
            Ok(_) => Err(Error::invalid("expected a regular sparse-checkout metadata file")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::io("stat", file, e)),
        }
    }

    pub(super) fn verify(&self, ctx: &Context<'_>) -> Result<()> {
        if matches!(self, Self::Unused) {
            return Ok(());
        }
        let current = Self::read(&ctx.repo.layout.git_dir.join("info/sparse-checkout"))?;
        match (self, current) {
            (Self::Absent, None) => Ok(()),
            (Self::Present(before), Some(data)) if hash_object(ObjectKind::Blob, &data)? == *before => Ok(()),
            _ => Err(Error::invalid("sparse checkout patterns changed during update")),
        }
    }
}

#[derive(Default)]
struct Options<'a> {
    paths: Vec<&'a [u8]>,
    cone: Option<bool>,
    sparse: Option<bool>,
    skip_checks: bool,
    stdin: bool,
}

pub(super) fn run(ctx: &Context<'_>, op: Operation, args: &[OsString]) -> Result<ExitStatus> {
    ctx.root()?;
    if op == Operation::Add && !ctx.repo.config.boolean("core.sparsecheckout", false)? {
        return Err(Error::invalid("no sparse-checkout to add to"));
    }
    let mut options = Options::default();
    let mut flags = true;
    for arg in args {
        match arg.as_bytes() {
            b"--" | b"--end-of-options" if flags => flags = false,
            b"--cone" | b"--no-cone"
                if flags && matches!(op, Operation::Set | Operation::Init | Operation::Reapply) =>
            {
                options.cone = Some(arg == "--cone");
            }
            b"--no-sparse-index" | b"--sparse-index"
                if flags && matches!(op, Operation::Set | Operation::Init | Operation::Reapply) =>
            {
                options.sparse = Some(arg == "--sparse-index");
            }
            b"--stdin" if flags && matches!(op, Operation::Set | Operation::Add) => options.stdin = true,
            b"--skip-checks" if flags && matches!(op, Operation::Set | Operation::Add) => options.skip_checks = true,
            b"--no-stdin" if flags && op == Operation::Add => options.stdin = false,
            [b'-', b'-', name @ ..]
                if flags
                    && op == Operation::Add
                    && !name.contains(&b'=')
                    && ![b"skip-checks".as_slice(), b"stdin", b"no-stdin", b"end-of-options", b"help", b"help-all"]
                        .iter()
                        .any(|option| option.starts_with(name)) =>
            {
                // Usage text from builtin/sparse-checkout.c:sparse_checkout_add.
                let mut err = io::stderr().lock();
                let _ = writeln!(
                    err,
                    "error: unknown option `{}'\nusage: git sparse-checkout add [--skip-checks] (--stdin | <patterns>)\n\n    --skip-checks         skip some sanity checks on the given paths that might give false positives\n    --[no-]stdin          read patterns from standard in\n",
                    String::from_utf8_lossy(name)
                );
                return Ok(ExitStatus::Usage);
            }
            [b'-', b'-', option @ ..] if flags && op == Operation::Set => {
                eprintln!("error: unknown option `{}'", String::from_utf8_lossy(option));
                return crate::help::usage_error(b"sparse-checkout");
            }
            [b'-', option, ..] if flags && op == Operation::Set => {
                eprintln!("error: unknown switch `{}'", char::from(*option));
                return crate::help::usage_error(b"sparse-checkout");
            }
            path if flags && path.starts_with(b"-") => return Err(Error::unsupported("sparse-checkout option")),
            path if matches!(op, Operation::Set | Operation::Add) => options.paths.push(path),
            _ => return Ok(ExitStatus::Usage),
        }
    }
    if options.stdin && !options.paths.is_empty() {
        return Err(Error::unsupported("mixed sparse-checkout input"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => modify::<Sha1>(ctx, op, options),
        Format::Sha256 => modify::<Sha256>(ctx, op, options),
    }
}

fn modify<H: HashKind>(ctx: &Context<'_>, op: Operation, opts: Options<'_>) -> Result<ExitStatus> {
    let config = &ctx.repo.config;
    let active = config.boolean("core.sparsecheckout", false)?;
    let cone = opts.cone.unwrap_or(!active || config.boolean("core.sparsecheckoutcone", false)?);
    if !active && op == Operation::Reapply {
        return Err(Error::invalid("must be in a sparse-checkout to reapply sparsity patterns"));
    }
    let sparse = op != Operation::Disable && opts.sparse.unwrap_or(config.boolean("index.sparse", false)?);
    if sparse && !cone {
        return Err(Error::unsupported("non-cone sparse index"));
    }
    let selective = sparse && matches!(op, Operation::Set | Operation::Add);
    let (base, expanded) = if selective {
        let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let collapsed = base.index.extension(b"sdir").is_some();
        (base, collapsed)
    } else {
        super::read_expanded::<H>(ctx)?
    };
    if base.index.conflicts().len() != 0 && (sparse || expanded) {
        return Err(Error::unsupported("sparse index conversion with conflicts"));
    }
    crate::effects::index::check_write_config(ctx)?;
    let conversion = (sparse || expanded).then_some(sparse);
    let mut update = if op == Operation::Disable || !active || opts.cone.is_some() || opts.sparse.is_some() {
        Update::configure(ctx, op != Operation::Disable, cone, opts.sparse)?
    } else {
        Update::default()
    };
    let fold = config.boolean("core.ignorecase", false)?;
    if op == Operation::Disable {
        return reapply::apply(ctx, base, &Rules::patterns(b"/*\n", true, fold), Patterns::Unused, update, conversion);
    }
    let file = ctx.repo.layout.git_dir.join("info/sparse-checkout");
    let old = Patterns::read(&file)?;
    let patterns = match &old {
        Some(data) => Patterns::Present(hash_object(ObjectKind::Blob, data)?),
        None => Patterns::Absent,
    };
    if op == Operation::Reapply || (op == Operation::Init && old.is_some()) {
        let Some(data) = old.as_deref() else {
            update.start()?.publish()?;
            return Ok(ExitStatus::Success);
        };
        return reapply::apply(ctx, base, &Rules::patterns(data, cone, fold), patterns, update, conversion);
    }
    let mut input = Vec::new();
    if opts.stdin {
        io::stdin().lock().read_to_end(&mut input).map_err(|e| Error::io("read", "stdin", e))?;
    }
    let mut validate = |base: &Snapshot<H>| {
        let result = validate(ctx, base, &opts, cone);
        // Git enables the mode before checking cone operands. No index or
        // patterns write follows a rejected operand.
        if op == Operation::Set
            && result.as_ref().is_err_and(|err| matches!(err.reason(), fori_core::Reason::Invalid(_)))
        {
            std::mem::take(&mut update).start()?.publish()?;
        }
        result
    };
    let mut paths = validate(&base)?;
    // Checking a literal below a collapsed row needs the hidden file names.
    let mut hidden = false;
    if selective && expanded && !opts.skip_checks {
        let mut cursor = base.index.cursor();
        for path in &paths {
            for slash in memchr::memchr_iter(b'/', path) {
                hidden |= cursor.get(path.get(..=slash).ok_or_else(|| Error::invalid("cone path"))?, 0)?.is_some();
            }
        }
    }
    if opts.stdin {
        let mut buf = Vec::new();
        for raw in input.split_inclusive(|&c| c == b'\n') {
            let raw = raw.strip_suffix(b"\n").unwrap_or(raw);
            let line = raw.strip_suffix(b"\r").unwrap_or(raw);
            if cone {
                paths.push(revision::prefix_path(b"", unquote(line, &mut buf)?.trim_ascii())?);
            } else {
                paths.push(line.to_vec());
            }
        }
    }
    let prior = if op == Operation::Add {
        old.as_deref().ok_or_else(|| Error::invalid("missing sparse-checkout file"))?
    } else {
        b""
    };
    let data = if cone {
        let lines: Vec<_> = pattern_lines(prior).collect();
        let current = Cone::parse(&lines, false)
            .ok_or_else(|| Error::invalid("existing sparse-checkout patterns do not use cone mode"))?;
        paths.extend(current.dirs);
        encode_cone(&paths)?
    } else if op != Operation::Add && paths.is_empty() && !opts.stdin {
        ROOT.to_vec()
    } else {
        let mut out = Vec::new();
        for line in pattern_lines(prior).chain(paths.iter().map(Vec::as_slice)) {
            out.extend_from_slice(line);
            out.push(b'\n');
        }
        out
    };
    let rules = Rules::patterns(&data, cone, fold);
    let base = if selective && expanded {
        let (base, _) = super::convert::expand_to(ctx, base, (!hidden).then_some(&rules))?;
        if hidden && super::advise_expansion(ctx)? {
            super::expansion_advice(ctx);
        }
        // A newly included directory may have hidden a file named on the command line.
        if !opts.skip_checks {
            validate(&base)?;
        }
        base
    } else {
        base
    };
    update.patterns(file, old, data);
    reapply::apply(ctx, base, &rules, patterns, update, conversion)
}

fn validate<H: HashKind>(
    ctx: &Context<'_>,
    base: &Snapshot<H>,
    opts: &Options<'_>,
    cone: bool,
) -> Result<Vec<Vec<u8>>> {
    let prefix = &ctx.repo.layout.prefix;
    let mut cursor = base.index.cursor();
    let mut paths = Vec::new();
    for &raw in &opts.paths {
        if raw.contains(&b'\n') {
            return Err(Error::invalid("newline in sparse pattern"));
        }
        let name = if cone && !prefix.is_empty() { revision::prefix_path(prefix, raw)? } else { raw.to_vec() };
        if !opts.skip_checks {
            if !cone && !prefix.is_empty() {
                return Err(Error::invalid("please run from the toplevel directory in non-cone mode"));
            }
            if cone && (name.starts_with(b"/") || name.starts_with(b"!") || name.iter().any(|b| b"*?[]".contains(b))) {
                return Err(Error::invalid("specify directories rather than patterns"));
            }
            if !name.is_empty() && cursor.get(&name, 0)?.is_some_and(|e| e.mode != fori_diff::DIRECTORY) {
                if cone {
                    return Err(Error::invalid(format!(
                        "'{}' is not a directory; to treat it as a directory anyway, rerun with --skip-checks",
                        String::from_utf8_lossy(&name)
                    )));
                }
                let _ = writeln!(
                    io::stderr(),
                    "warning: pass a leading slash before paths such as '{}' if you want a single file",
                    String::from_utf8_lossy(&name)
                );
            }
        }
        paths.push(if cone {
            let normalized = revision::prefix_path(b"", name.trim_ascii());
            normalized
                .map_err(|_| Error::invalid(format!("could not normalize path {}", String::from_utf8_lossy(&name))))?
        } else {
            name
        });
    }
    Ok(paths)
}

fn encode_cone(paths: &[Vec<u8>]) -> Result<Vec<u8>> {
    let mut dirs = BTreeSet::new();
    let mut parents = BTreeSet::new();
    for path in paths {
        if path.is_empty() {
            continue;
        }
        if path.contains(&b'\n') || path.contains(&0) || path.iter().filter(|&&c| c == b'/').count() >= 128 {
            return Err(Error::invalid("invalid cone path"));
        }
        dirs.insert(path.as_slice());
    }
    let mut selected = Vec::new();
    'outer: for &path in &dirs {
        for (i, &b) in path.iter().enumerate() {
            if b != b'/' {
                continue;
            }
            let parent = path.split_at(i).0;
            if dirs.contains(parent) {
                continue 'outer;
            }
            parents.insert(parent);
        }
        selected.push(path);
    }
    let mut out = ROOT.to_vec();
    for (path, parent) in parents.into_iter().map(|p| (p, true)).chain(selected.into_iter().map(|p| (p, false))) {
        let start = out.len();
        out.push(b'/');
        for &c in path {
            if b"*?[\\".contains(&c) {
                out.push(b'\\');
            }
            out.push(c);
        }
        out.extend_from_slice(b"/\n");
        if parent {
            let end = out.len().saturating_sub(1);
            out.push(b'!');
            out.extend_from_within(start..end);
            out.extend_from_slice(b"*/\n");
        }
    }
    Ok(out)
}
