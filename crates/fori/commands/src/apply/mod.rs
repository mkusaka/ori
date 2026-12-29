mod files;
mod hunk;
mod image;
mod index;
mod parse;
mod stats;
#[cfg(test)]
mod tests;

use crate::{Context, ExitStatus, revision, stage::Snapshot};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_repo::Attribute;
use fori_work::Cleaner;
use image::{Image, Rules, Whitespace};
use index::{Source, Target};
use std::{
    collections::HashSet,
    ffi::OsString,
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::Path,
};

#[derive(Default)]
struct Options {
    strip: usize,
    directory: Vec<u8>,
    reverse: bool,
    recount: bool,
    reject: bool,
    check: bool,
    quiet: bool,
    rules: Rules,
    stats: stats::Output,
    apply: bool,
    target: Target,
}
fn whitespace(value: &[u8]) -> Result<Whitespace> {
    match value {
        b"fix" | b"strip" => Ok(Whitespace::Fix),
        b"warn" => Ok(Whitespace::Warn),
        b"nowarn" => Ok(Whitespace::Ignore),
        b"error" | b"error-all" => Ok(Whitespace::Error),
        _ => Err(Error::invalid("invalid whitespace option")),
    }
}
fn options<'a>(ctx: &Context<'_>, args: &'a [OsString]) -> Result<(Options, Vec<&'a OsString>)> {
    let mut opts = Options { strip: 1, ..Default::default() };
    if let Some(value) = ctx.repo.config.get("apply.whitespace") {
        opts.rules.whitespace = whitespace(value)?;
    }
    if let Some(value) = ctx.repo.config.get("apply.ignorewhitespace") {
        opts.rules.ignore_space = match value {
            b"change" => true,
            b"false" | b"no" | b"never" | b"none" => false,
            _ => return Err(Error::invalid("invalid apply.ignorewhitespace")),
        };
    }
    let mut files = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--" => {
                files.extend(args);
                break;
            }
            b"--check" => opts.check = true,
            b"--index" => {
                if opts.target != Target::Cached {
                    opts.target = Target::Both
                }
            }
            b"--cached" => opts.target = Target::Cached,
            b"--stat" => opts.stats.stat = true,
            b"--numstat" => opts.stats.numstat = true,
            b"--summary" => opts.stats.summary = true,
            b"-z" => opts.stats.zero = true,
            b"--apply" => opts.apply = true,
            b"-R" | b"--reverse" => opts.reverse = true,
            b"--recount" => opts.recount = true,
            b"--reject" => opts.reject = true,
            b"--ignore-space-change" | b"--ignore-whitespace" => opts.rules.ignore_space = true,
            b"--allow-overlap" => opts.rules.overlap = true,
            b"--unidiff-zero" => opts.rules.zero = true,
            b"--quiet" | b"-q" => opts.quiet = true,
            [b'-', key @ (b'p' | b'C'), digits @ ..] => {
                let digits = if digits.is_empty() {
                    args.next().ok_or_else(|| Error::invalid("missing number"))?.as_bytes()
                } else {
                    digits
                };
                let n = revision::number(digits)?;
                if *key == b'p' {
                    opts.strip = n;
                } else {
                    opts.rules.context = Some(n);
                }
            }
            b"--directory" => {
                opts.directory = args.next().ok_or_else(|| Error::invalid("missing directory"))?.as_bytes().to_vec()
            }
            s if let Some(dir) = s.strip_prefix(b"--directory=") => opts.directory = dir.to_vec(),
            s if let Some(value) = s.strip_prefix(b"--whitespace=") => opts.rules.whitespace = whitespace(value)?,
            [b'-', _, ..] => return Err(Error::unsupported("apply option")),
            _ => files.push(arg),
        }
    }
    if opts.reject && opts.target != Target::Worktree {
        return Err(Error::unsupported("reject with index"));
    }
    if files.len() > 1 {
        return Err(Error::unsupported("multiple patch inputs"));
    }
    Ok((opts, files))
}
pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let (opts, files) = options(ctx, args)?;
    let mut input = Vec::new();
    if let Some(file) = files.first().filter(|s| s.as_bytes() != b"-") {
        let path = ctx.cwd.join(file);
        input = std::fs::read(&path).map_err(|e| Error::io("read patch", path, e))?;
    } else {
        io::stdin().lock().read_to_end(&mut input).map_err(|e| Error::io("read patch", "stdin", e))?;
    }
    let mut patches = parse::parse(&input, &opts)?;
    if opts.reverse {
        patches.reverse();
    }
    let report = opts.stats.render(&patches, ctx.repo.config.boolean("core.quotepath", true)?)?;
    let status = if opts.check || opts.apply || !opts.stats.enabled() {
        match ctx.repo.layout.format {
            Format::Sha1 => execute::<Sha1>(ctx, &opts, &patches)?,
            Format::Sha256 => execute::<Sha256>(ctx, &opts, &patches)?,
        }
    } else {
        ExitStatus::Success
    };
    ctx.out.write_all(&report).map_err(crate::output_error)?;
    Ok(status)
}
struct Change {
    name: Vec<u8>,
    expected: Option<files::Identity>,
    result: Option<(Vec<u8>, u32)>,
}
#[derive(Default)]
struct Plan {
    changes: Vec<Change>,
    failed: bool,
    errors: usize,
}
impl Plan {
    fn reject(&mut self, name: &[u8], opts: &Options) {
        self.failed = true;
        if !opts.quiet {
            eprintln!("error: {}: patch does not apply", String::from_utf8_lossy(name));
        }
    }
    fn prepare(&mut self, root: &Path, p: &parse::Patch<'_>, opts: &Options, source: Source) -> Result<()> {
        let name = p.name()?;
        let Source { identity: before, mode: prior, bytes: data } = source;
        let mut image = Image::new(&data);
        let mut rejects = Vec::new();
        for hunk in &p.hunks {
            if image.apply(hunk, &opts.rules)? {
                continue;
            }
            self.reject(name, opts);
            if !opts.reject {
                return Ok(());
            }
            if rejects.is_empty() {
                rejects.extend_from_slice(b"diff a/");
                rejects.extend_from_slice(name);
                rejects.extend_from_slice(b" b/");
                rejects.extend_from_slice(name);
                rejects.extend_from_slice(b"\t(rejected hunks)\n");
            }
            rejects.extend_from_slice(hunk.raw);
        }
        self.errors = self.errors.saturating_add(image.errors);
        let body = image.finish();
        if p.new.is_none() && !body.is_empty() {
            self.reject(name, opts);
            return Ok(());
        }
        if !p.copy
            && p.old != p.new
            && let Some(old) = &p.old
        {
            self.changes.push(Change { name: old.clone(), expected: before, result: None });
        }
        if let Some(new) = &p.new {
            let expected = if p.old == p.new { before } else { None };
            let mode = p.after.or(prior).unwrap_or(0o100644);
            self.changes.push(Change { name: new.clone(), expected, result: Some((body, mode)) });
            if !rejects.is_empty() {
                let mut name = new.clone();
                name.extend_from_slice(b".rej");
                let expected = files::stat(root, &name)?;
                self.changes.push(Change { name, expected, result: Some((rejects, 0o100644)) });
            }
        }
        Ok(())
    }
    fn finish(self, opts: &Options, publish: impl FnOnce(&[Change]) -> Result<()>) -> Result<ExitStatus> {
        if self.errors != 0 && opts.rules.whitespace != Whitespace::Ignore && !opts.quiet {
            eprintln!("warning: {} whitespace errors", self.errors);
        }
        if self.errors != 0 && opts.rules.whitespace == Whitespace::Error {
            return Err(Error::invalid("patch has whitespace errors"));
        }
        if !opts.check && (!self.failed || opts.reject) {
            let mut names = HashSet::new();
            for change in &self.changes {
                if !names.insert(&change.name) {
                    return Err(Error::unsupported("overlapping patch destinations"));
                }
            }
            publish(&self.changes)?;
        }
        Ok(if self.failed { ExitStatus::Failure } else { ExitStatus::Success })
    }
}
fn execute<H: HashKind>(ctx: &Context<'_>, opts: &Options, patches: &[parse::Patch<'_>]) -> Result<ExitStatus> {
    let root = ctx.root()?;
    let layout = &ctx.repo.layout;
    if !layout.prefix.is_empty()
        || ctx.repo.config.get("core.whitespace").is_some()
        || ctx.repo.config.get("core.autocrlf").is_some_and(|v| !v.eq_ignore_ascii_case(b"false"))
    {
        return Err(Error::unsupported("apply settings"));
    }
    let index = Snapshot::<H>::read(&layout.index_file)?;
    let store = ctx.objects::<H>()?;
    let mut cleaner = Cleaner::with_blobs(&ctx.repo, &index.index, |id, buf| store.read(id, buf).map(|_| ()))?;
    if opts.target != Target::Worktree {
        if index.index.conflicts().next().is_some() {
            return Err(Error::unsupported("apply to unmerged index"));
        }
        crate::working::check_write_config(ctx)?;
    }
    let mut plan = Plan::default();
    for patch in patches {
        for name in patch.old.iter().chain(patch.new.iter()) {
            let attrs = cleaner.checkout_attributes(name)?;
            if [b"filter".as_slice(), b"ident", b"working-tree-encoding", b"eol", b"crlf", b"text", b"whitespace"]
                .iter()
                .any(|k| !matches!(attrs.get(k), Attribute::Unspecified))
            {
                return Err(Error::unsupported("apply attributes"));
            }
        }
        if let Some(source) = Source::load(root, &index, &store, patch, opts.target)? {
            plan.prepare(root, patch, opts, source)?;
        } else {
            plan.reject(patch.name()?, opts);
        }
    }
    drop(cleaner);
    plan.finish(opts, |changes| index::publish(ctx, index, &store, opts, changes))
}
