mod binary;
mod files;
mod hunk;
mod image;
mod index;
mod mail;
pub(crate) use mail::MailPatch;
mod parse;
mod stats;
mod three;
use fori_diff::text::merge::{Favor, Style};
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
    three: bool,
    favor: Favor,
    style: Style,
}
/// Apply only the selected @@ fragments to a single in-memory preimage.
/// No patch pathname participates in interactive staging.
pub(crate) fn selected(base: &[u8], mut hunks: &[u8], reverse: bool, recount: bool) -> Result<Option<Vec<u8>>> {
    let mut image = Image::new(base);
    let rules = Rules::default();
    while !hunks.is_empty() {
        let h = hunk::parse(&mut hunks, reverse, recount)?;
        if !image.apply(&h, &rules)? {
            return Ok(None);
        }
    }
    Ok(Some(image.finish()))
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
            b"-3" | b"--3way" => opts.three = true,
            b"--ours" => opts.favor = Favor::Ours,
            b"--theirs" => opts.favor = Favor::Theirs,
            b"--union" => opts.favor = Favor::Union,
            b"--stat" => opts.stats.stat = true,
            b"--numstat" => opts.stats.numstat = true,
            b"--summary" => opts.stats.summary = true,
            b"-z" => opts.stats.zero = true,
            b"--apply" => opts.apply = true,
            b"-R" | b"--reverse" => opts.reverse = true,
            b"--recount" => opts.recount = true,
            b"--reject" => opts.reject = true,
            b"--binary" | b"--allow-binary-replacement" => (),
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
    if opts.three {
        if opts.target == Target::Worktree {
            opts.target = Target::Both;
        }
        opts.style = match ctx.repo.config.get("merge.conflictstyle") {
            None | Some(b"merge") => Style::Merge,
            Some(b"diff3") => Style::Diff3,
            Some(b"zdiff3") => Style::ZDiff3,
            _ => return Err(Error::unsupported("merge conflict style")),
        };
        if ctx.repo.config.get("merge.default").is_some() {
            return Err(Error::unsupported("custom merge driver"));
        }
    } else if opts.favor != Favor::Conflict {
        return Err(Error::invalid("merge variant requires --3way"));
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
    sides: Option<three::Sides>,
}
#[derive(Default)]
struct Plan {
    changes: Vec<Change>,
    failures: Vec<Vec<u8>>,
    missing: Vec<(Vec<u8>, Vec<u8>, u32)>,
    errors: usize,
}
impl Plan {
    fn reject(&mut self, name: &[u8], _opts: &Options) {
        self.failures.push(name.to_vec());
    }
    fn prepare<H: HashKind>(
        &mut self,
        root: &Path,
        store: &fori_odb::ObjectStore<H>,
        p: &parse::Patch<'_>,
        opts: &Options,
        source: Source,
    ) -> Result<()> {
        let name = p.name()?;
        let Source { identity: before, mode: prior, bytes: data } = source;
        if opts.target == Target::Both
            && before.is_none()
            && let (Some(old), Some(mode)) = (&p.old, prior)
        {
            if p.copy {
                return Err(Error::unsupported("copy from missing preimage"));
            }
            self.missing.push((old.clone(), data.clone(), mode));
        }
        if let Some(merged) = three::attempt(store, p, &data, opts)? {
            self.errors = self.errors.saturating_add(merged.errors);
            if p.old != p.new
                && !p.copy
                && let Some(old) = &p.old
            {
                self.changes.push(Change { name: old.clone(), expected: before, result: None, sides: None });
            }
            let expected = if p.old == p.new { before } else { None };
            self.changes.push(Change {
                name: name.to_vec(),
                expected,
                result: Some((merged.data, p.after.or(prior).unwrap_or(0o100644))),
                sides: Some(merged.sides),
            });
            return Ok(());
        }
        let mut image = Image::new(if p.binary.is_some() { &[] } else { &data });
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
        let body = if let Some(binary) = &p.binary {
            let Some(result) = binary.apply(store, p, &data)? else {
                self.reject(name, opts);
                return Ok(());
            };
            result
        } else {
            image.finish()
        };
        if p.new.is_none() && !body.is_empty() {
            self.reject(name, opts);
            return Ok(());
        }
        if !p.copy
            && p.old != p.new
            && let Some(old) = &p.old
        {
            self.changes.push(Change { name: old.clone(), expected: before, result: None, sides: None });
        }
        if let Some(new) = &p.new {
            let expected = if p.old == p.new { before } else { None };
            let mode = p.after.or(prior).unwrap_or(0o100644);
            self.changes.push(Change { name: new.clone(), expected, result: Some((body, mode)), sides: None });
            if !rejects.is_empty() {
                let mut name = new.clone();
                name.extend_from_slice(b".rej");
                let expected = files::stat(root, &name)?;
                self.changes.push(Change { name, expected, result: Some((rejects, 0o100644)), sides: None });
            }
        }
        Ok(())
    }
    fn preflight(&self) -> Result<()> {
        let mut names = HashSet::new();
        for change in &self.changes {
            if !names.insert(&change.name) {
                return Err(Error::unsupported("overlapping patch destinations"));
            }
        }
        Ok(())
    }
    fn finish(self, root: &Path, opts: &Options, publish: impl FnOnce(&[Change]) -> Result<()>) -> Result<ExitStatus> {
        let failed = !self.failures.is_empty();
        let write = (!opts.check || opts.apply) && (!failed || opts.reject);
        // Git checks out missing indexed preimages even for --check. A
        // successful replacement can create its final image directly.
        if !write || self.errors != 0 && opts.rules.whitespace == Whitespace::Error {
            for (name, data, mode) in &self.missing {
                files::write(root, name, None, Some((data, *mode)))?;
            }
        }
        if !opts.quiet {
            for name in &self.failures {
                eprintln!("error: {}: patch does not apply", String::from_utf8_lossy(name));
            }
        }
        if self.errors != 0 && opts.rules.whitespace != Whitespace::Ignore && !opts.quiet {
            eprintln!("warning: {} whitespace errors", self.errors);
        }
        if self.errors != 0 && opts.rules.whitespace == Whitespace::Error {
            return Err(Error::invalid("patch has whitespace errors"));
        }
        if write {
            publish(&self.changes)?;
            let mut conflicts: Vec<_> = self
                .changes
                .iter()
                .filter(|c| c.sides.as_ref().is_some_and(|s| s.conflict.is_some()))
                .map(|c| c.name.as_slice())
                .collect();
            if !conflicts.is_empty() {
                conflicts.sort_unstable();
                if !opts.quiet {
                    for name in conflicts {
                        eprintln!("U {}", String::from_utf8_lossy(name));
                    }
                }
                return Ok(ExitStatus::Failure);
            }
        }
        Ok(if failed { ExitStatus::Failure } else { ExitStatus::Success })
    }
}
fn preflight<H: HashKind>(
    ctx: &Context<'_>,
    opts: &Options,
    patches: &[parse::Patch<'_>],
    index: &Snapshot<H>,
    store: &fori_odb::ObjectStore<H>,
) -> Result<()> {
    let layout = &ctx.repo.layout;
    if !layout.prefix.is_empty()
        || ctx.repo.config.get("core.whitespace").is_some()
        || ctx.repo.config.get("core.autocrlf").is_some_and(|v| !v.eq_ignore_ascii_case(b"false"))
    {
        return Err(Error::unsupported("apply settings"));
    }
    let mut cleaner = Cleaner::with_blobs(&ctx.repo, &index.index, |id, buf| store.read(id, buf).map(|_| ()))?;
    if opts.target != Target::Worktree {
        if index.index.conflicts().next().is_some() {
            return Err(Error::unsupported("apply to unmerged index"));
        }
        crate::working::check_write_config(ctx)?;
    }
    for patch in patches {
        for name in patch.old.iter().chain(patch.new.iter()) {
            let attrs = cleaner.checkout_attributes(name)?;
            if opts.three
                && [b"merge".as_slice(), b"conflict-marker-size"]
                    .iter()
                    .any(|k| !matches!(attrs.get(k), Attribute::Unspecified))
            {
                return Err(Error::unsupported("three-way attributes"));
            }
            if [b"filter".as_slice(), b"ident", b"working-tree-encoding", b"eol", b"crlf", b"text", b"whitespace"]
                .iter()
                .any(|k| !matches!(attrs.get(k), Attribute::Unspecified))
            {
                return Err(Error::unsupported("apply attributes"));
            }
        }
    }
    Ok(())
}
fn execute<H: HashKind>(ctx: &Context<'_>, opts: &Options, patches: &[parse::Patch<'_>]) -> Result<ExitStatus> {
    let root = ctx.root()?;
    let index = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let store = ctx.objects::<H>()?;
    preflight(ctx, opts, patches, &index, &store)?;
    let mut plan = Plan::default();
    for patch in patches {
        if let Some(source) = Source::load(ctx, &index, &store, patch, opts.target)? {
            plan.prepare(root, &store, patch, opts, source)?;
        } else {
            plan.reject(patch.name()?, opts);
        }
    }
    plan.preflight()?;
    // Lock failure takes precedence over a dirty preimage, but no lock
    // may be created until every unsupported case has been ruled out.
    let locked = if opts.target != Target::Worktree && (!opts.check || opts.apply) {
        Some(crate::working::LockedIndex::after_preflight(ctx, index)?)
    } else {
        None
    };
    plan.finish(root, opts, |changes| index::publish(ctx, locked, &store, opts, changes))
}
