mod binary;
pub(crate) use binary::DIGITS as BASE85;
mod files;
mod hunk;
mod image;
mod index;
pub(crate) use index::{SparseTrees, refresh_sparse_mail};
mod mail;
mod mail_rules;
mod obstructions;
pub(crate) use mail::{MailPatch, MailResult, MailSeries, replay, validate_mail_options};

// Compare patch contents independently of blob IDs and line numbers.
pub(crate) fn range_body(raw: &[u8], out: &mut Vec<u8>) -> Result<()> {
    if raw.is_empty() {
        return Ok(());
    }
    for patch in parse::parse(raw, &Options { strip: 1, ..Default::default() })? {
        let name = patch.name()?;
        out.extend_from_slice(b" ## ");
        if patch.rename
            && let Some(old) = &patch.old
        {
            out.extend_from_slice(old);
            out.extend_from_slice(b" => ");
        }
        out.extend_from_slice(name);
        if patch.old.is_none() {
            out.extend_from_slice(b" (new)");
        }
        if patch.new.is_none() {
            out.extend_from_slice(b" (deleted)");
        }
        if let (Some(a), Some(b)) = (patch.before, patch.after)
            && a != 0
            && b != 0
            && a != b
        {
            write!(out, " (mode change {a:06o} => {b:06o})").map_err(crate::output_error)?;
        }
        out.extend_from_slice(b" ##\n");
        if patch.binary.is_some() {
            out.extend_from_slice(b" Binary files ");
            fori_diff::quote_path(out, patch.old.as_deref().unwrap_or(b"/dev/null"), true);
            out.extend_from_slice(b" and ");
            fori_diff::quote_path(out, patch.new.as_deref().unwrap_or(b"/dev/null"), true);
            out.extend_from_slice(b" differ\n");
        }
        for hunk in &patch.hunks {
            let mut lines = hunk.raw.split_inclusive(|&b| b == b'\n');
            let head = lines.next().unwrap_or_default();
            out.extend_from_slice(b"@@");
            if let Some(s) = head.strip_prefix(b"@@ ")
                && let Some(i) = s.windows(3).position(|s| s == b"@@ ")
            {
                out.push(b' ');
                out.extend_from_slice(name);
                out.push(b':');
                out.extend_from_slice(s.get(i + 2..).unwrap_or_default());
            } else {
                out.push(b'\n');
            }
            for line in lines {
                if line.starts_with(b"\\") {
                    out.push(b' ');
                }
                out.extend_from_slice(line);
            }
        }
        out.push(b'\n');
    }
    out.pop();
    Ok(())
}
mod parse;
pub(crate) mod space;
mod stats;
mod three;
use fori_diff::text::merge::{Driver, Favor, Style};
#[cfg(test)]
mod tests;

use crate::{Context, ExitStatus, revision, stage::Snapshot};
use fori_core::{Error, Format, HashKind, ObjectKind, Result, Sha1, Sha256};
use fori_repo::Attribute;
use fori_work::Cleaner;
use image::Image;
pub(crate) use image::{Rules, Whitespace};
use index::{Preimage, Source, Target};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};

#[derive(Default)]
struct Options {
    ancestor: Option<OsString>,
    strip: usize,
    explicit_strip: bool,
    intent: bool,
    limits: Vec<(fori_repo::Pattern, bool)>,
    allow_empty: bool,
    directory: Vec<u8>,
    prefix: Vec<u8>,
    reverse: bool,
    recount: bool,
    inaccurate_eof: bool,
    reject: bool,
    check: bool,
    quiet: bool,
    verbose: bool,
    multiple: bool,
    quote: bool,
    rules: Rules,
    stats: stats::Output,
    apply: bool,
    target: Target,
    three: bool,
    am: bool,
    refresh_failed_mail: bool,
    no_symlinks: bool,
    mail_subject: Option<Vec<u8>>,
    favor: Favor,
    driver: Driver,
    marker_size: u16,
    style: Style,
}
impl Options {
    // Only the checkout image changes; the index always records a link.
    fn checkout_mode(&self, mode: u32) -> u32 {
        if self.no_symlinks && mode == 0o120000 { 0o100644 } else { mode }
    }
}
/// Apply only the selected @@ fragments to a single in-memory preimage.
/// No patch pathname participates in interactive staging.
pub(crate) fn selected(base: &[u8], hunks: &[u8], reverse: bool, recount: bool) -> Result<Option<Vec<u8>>> {
    Ok(selected_with_position(base, hunks, reverse, recount)?.ok())
}

pub(crate) fn selected_with_position(
    base: &[u8],
    hunks: &[u8],
    reverse: bool,
    recount: bool,
) -> Result<std::result::Result<Vec<u8>, usize>> {
    Ok(selected_with_rules(base, hunks, reverse, recount, &Rules::default())?.map(|(bytes, _)| bytes))
}

pub(crate) fn selected_with_rules(
    base: &[u8],
    mut hunks: &[u8],
    reverse: bool,
    recount: bool,
    rules: &Rules,
) -> Result<std::result::Result<(Vec<u8>, bool), usize>> {
    let mut image = Image::new(base);
    while !hunks.is_empty() {
        let h = hunk::parse(&mut hunks, reverse, recount)?;
        if !image.apply(&h, rules)? {
            return Ok(Err(h.old));
        }
    }
    let blank = image.blank_eof;
    Ok(Ok((image.finish(), blank)))
}
pub(crate) fn whitespace(value: &[u8]) -> Result<Whitespace> {
    match value {
        b"fix" | b"strip" => Ok(Whitespace::Fix),
        b"warn" => Ok(Whitespace::Warn),
        b"nowarn" => Ok(Whitespace::Ignore),
        b"error" | b"error-all" => Ok(Whitespace::Error),
        _ => Err(Error::invalid("invalid whitespace option")),
    }
}
fn options<'a>(config: &fori_repo::Config, args: &'a [OsString]) -> Result<(Options, Vec<&'a OsString>)> {
    let mut opts = Options { strip: 1, no_symlinks: !config.boolean("core.symlinks", true)?, ..Default::default() };
    if let Some(value) = config.get("core.whitespace") {
        opts.rules.style = space::Style::parse(value)?;
    }
    if let Some(value) = config.get("apply.whitespace") {
        opts.rules.whitespace = whitespace(value)?;
    }
    if let Some(value) = config.get("apply.ignorewhitespace") {
        opts.rules.ignore_space = match value {
            b"change" => true,
            b"false" | b"no" | b"never" | b"none" => false,
            _ => return Err(Error::invalid("invalid apply.ignorewhitespace")),
        };
    }
    let mut files = Vec::new();
    let (mut index, mut cached) = (false, false);
    let mut explicit_space = false;
    const LONG: &[&[u8]] = &[
        b"--add",
        b"--allow-empty",
        b"--allow-binary-replacement",
        b"--allow-overlap",
        b"--apply",
        b"--binary",
        b"--build-fake-ancestor",
        b"--cached",
        b"--check",
        b"--directory",
        b"--exclude",
        b"--include",
        b"--index",
        b"--intent-to-add",
        b"--3way",
        b"--unsafe-paths",
        b"--ours",
        b"--theirs",
        b"--union",
        b"--stat",
        b"--numstat",
        b"--summary",
        b"--reverse",
        b"--recount",
        b"--reject",
        b"--ignore-space-change",
        b"--ignore-whitespace",
        b"--inaccurate-eof",
        b"--unidiff-zero",
        b"--quiet",
        b"--verbose",
        b"--whitespace",
    ];
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (key, value) = crate::options::long_spelling(arg.as_bytes(), LONG)?;
        let takes_value =
            matches!(key, b"--build-fake-ancestor" | b"--directory" | b"--include" | b"--exclude" | b"--whitespace");
        if value.is_some() && !takes_value {
            return Err(Error::unsupported("apply option with a value"));
        }
        let mut required = || {
            value
                .or_else(|| args.next().map(|a| a.as_bytes()))
                .ok_or_else(|| Error::invalid(format!("option `{}' requires a value", String::from_utf8_lossy(key))))
        };
        match key {
            b"--" | b"--end-of-options" => {
                files.extend(args);
                break;
            }
            b"--build-fake-ancestor" => {
                let path = required()?;
                opts.ancestor = (!path.is_empty()).then(|| std::ffi::OsStr::from_bytes(path).to_owned());
            }
            b"--no-build-fake-ancestor" => (),
            b"--check" | b"--no-check" => opts.check = key == b"--check",
            b"--index" | b"--no-index" => index = key == b"--index",
            b"--cached" | b"--no-cached" => cached = key == b"--cached",
            b"--no-add" | b"--add" | b"--no-no-add" => opts.rules.no_add = key == b"--no-add",
            b"-N" | b"--intent-to-add" | b"--no-intent-to-add" => opts.intent = key != b"--no-intent-to-add",
            b"-3" | b"--3way" | b"--no-3way" => opts.three = key != b"--no-3way",
            // shortcut: All targets still pass the repository path checks; support escaped destinations only with an equally checked writer.
            b"--unsafe-paths" | b"--no-unsafe-paths" => (),
            b"--ours" => opts.favor = Favor::Ours,
            b"--theirs" => opts.favor = Favor::Theirs,
            b"--union" => opts.favor = Favor::Union,
            b"--stat" | b"--no-stat" => opts.stats.stat = key == b"--stat",
            b"--numstat" | b"--no-numstat" => opts.stats.numstat = key == b"--numstat",
            b"--summary" | b"--no-summary" => opts.stats.summary = key == b"--summary",
            b"-z" => opts.stats.zero = true,
            b"--apply" | b"--no-apply" => opts.apply = key == b"--apply",
            b"-R" | b"--reverse" | b"--no-reverse" => opts.reverse = key != b"--no-reverse",
            b"--recount" | b"--no-recount" => opts.recount = key == b"--recount",
            b"--allow-empty" | b"--no-allow-empty" => opts.allow_empty = key == b"--allow-empty",
            b"--reject" | b"--no-reject" => opts.reject = key == b"--reject",
            b"--binary" | b"--no-binary" | b"--allow-binary-replacement" | b"--no-allow-binary-replacement" => (),
            b"--ignore-space-change" | b"--ignore-whitespace" => opts.rules.ignore_space = true,
            b"--no-ignore-space-change" | b"--no-ignore-whitespace" => opts.rules.ignore_space = false,
            b"--inaccurate-eof" | b"--no-inaccurate-eof" => opts.inaccurate_eof = key == b"--inaccurate-eof",
            b"--allow-overlap" | b"--no-allow-overlap" => opts.rules.overlap = key == b"--allow-overlap",
            b"--unidiff-zero" | b"--no-unidiff-zero" => opts.rules.zero = key == b"--unidiff-zero",
            b"--quiet" | b"-q" => {
                opts.quiet = true;
                opts.verbose = false;
            }
            b"--no-verbose" | b"--no-quiet" => {
                opts.verbose = false;
                opts.quiet = false;
            }
            b"--verbose" | b"-v" => {
                opts.verbose = true;
                opts.quiet = false;
            }
            [b'-', key @ (b'p' | b'C'), digits @ ..] => {
                let digits = if digits.is_empty() {
                    args.next().ok_or_else(|| Error::invalid("missing number"))?.as_bytes()
                } else {
                    digits
                };
                let n = revision::number(digits).map_err(|_| {
                    Error::invalid(format!(
                        "option -{} expects a non-negative integer, got '{}'",
                        char::from(*key),
                        String::from_utf8_lossy(digits)
                    ))
                })?;
                if *key == b'p' {
                    opts.strip = n;
                    opts.explicit_strip = true;
                } else {
                    opts.rules.context = Some(n);
                }
            }
            b"--include" | b"--exclude" => {
                opts.limits.push((fori_repo::Pattern::new(required()?, false, false), key == b"--include"));
            }
            b"--directory" => opts.directory = required()?.to_vec(),
            b"--whitespace" => {
                explicit_space = true;
                opts.rules.whitespace = whitespace(required()?)?;
            }
            [b'-', _, ..] => return Err(Error::unsupported("apply option")),
            _ => files.push(arg),
        }
    }
    opts.target = if cached {
        Target::Cached
    } else if index {
        Target::Both
    } else {
        Target::Worktree
    };
    if opts.reject && opts.three {
        return Err(Error::invalid(REJECT_THREE));
    }
    if opts.three {
        if opts.target == Target::Worktree {
            opts.target = Target::Both;
        }
        opts.style = match config.get("merge.conflictstyle") {
            None | Some(b"merge") => Style::Merge,
            Some(b"diff3") => Style::Diff3,
            Some(b"zdiff3") => Style::ZDiff3,
            _ => return Err(Error::unsupported("merge conflict style")),
        };
        if !matches!(config.get("merge.default"), None | Some(b"text" | b"union")) {
            return Err(Error::unsupported("custom merge driver"));
        }
    } else if opts.favor != Favor::Conflict {
        return Err(Error::invalid("--ours, --theirs, and --union require --3way"));
    }
    if opts.check && !opts.apply && config.get("apply.whitespace").is_none() && !explicit_space {
        opts.rules.whitespace = Whitespace::Ignore;
    }
    opts.intent &= opts.target == Target::Worktree;
    if !opts.directory.is_empty() {
        let invalid =
            || Error::invalid(format!("unable to normalize directory '{}'", String::from_utf8_lossy(&opts.directory)));
        if opts.directory.starts_with(b"/") {
            return Err(invalid());
        }
        let mut parts = Vec::new();
        for part in opts.directory.split(|&b| b == b'/') {
            match part {
                b"." | b"" => (),
                b".." => {
                    parts.pop().ok_or_else(invalid)?;
                }
                _ => parts.push(part),
            }
        }
        opts.directory = parts.join(&b'/');
    }
    opts.multiple = files.len() > 1 && (opts.check || opts.apply || !opts.stats.enabled());
    Ok((opts, files))
}
const REJECT_THREE: &str = "options '--reject' and '--3way' cannot be used together";

fn cli_options<'a>(config: &fori_repo::Config, args: &'a [OsString]) -> Result<Option<(Options, Vec<&'a OsString>)>> {
    match options(config, args) {
        Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg == REJECT_THREE) => {
            eprintln!("error: {e}");
            Ok(None)
        }
        result => result.map(Some),
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some((mut opts, files)) = cli_options(&ctx.repo.config, args)? else { return Ok(ExitStatus::Fatal) };
    opts.prefix.clone_from(&ctx.repo.layout.prefix);
    if !opts.prefix.is_empty() && !opts.prefix.ends_with(b"/") {
        opts.prefix.push(b'/');
    }
    let quote = ctx.repo.config.boolean("core.quotepath", true)?;
    let local = ctx.repo.layout.worktree.is_none() && opts.target == Target::Worktree && !opts.intent && !opts.three;
    let (status, report) = process((!local).then_some(&*ctx), &ctx.cwd, opts, files, quote)?;
    ctx.out.write_all(&report).map_err(crate::output_error)?;
    Ok(status)
}
pub(crate) fn standalone(ctx: &mut crate::Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some((opts, files)) = cli_options(&ctx.config, args)? else { return Ok(ExitStatus::Fatal) };
    let requires_repository = match opts.target {
        _ if opts.three => Some("--3way"),
        Target::Both => Some("--index"),
        Target::Cached => Some("--cached"),
        Target::Worktree => None,
    };
    if let Some(flag) = requires_repository {
        eprintln!("error: '{flag}' outside a repository");
        return Ok(ExitStatus::Fatal);
    }
    if opts.intent {
        return Err(Error::invalid(crate::options::NO_REPOSITORY));
    }
    let quote = ctx.config.boolean("core.quotepath", true)?;
    let (status, report) = process(None, &ctx.cwd, opts, files, quote)?;
    ctx.out.write_all(&report).map_err(crate::output_error)?;
    Ok(status)
}
fn process(
    ctx: Option<&Context<'_>>,
    cwd: &Path,
    mut opts: Options,
    files: Vec<&OsString>,
    quote: bool,
) -> Result<(ExitStatus, Vec<u8>)> {
    opts.quote = quote;
    let combined = opts.ancestor.is_some() && (opts.apply || opts.check);
    if opts.ancestor.is_some()
        && (ctx.is_none() || opts.three || opts.intent || opts.reject || combined && files.len() > 1)
    {
        return Err(Error::unsupported("combined fake ancestor request"));
    }
    let processing = opts.check || opts.apply || !opts.stats.enabled();
    // A fallback cannot replay a pipe. Reject repository-wide settings
    // before touching stdin, including when the patch operand is '-'.
    if processing && let Some(ctx) = ctx {
        check_settings(ctx, &opts)?;
    }
    let mut report = Vec::new();
    let mut status = ExitStatus::Success;
    let stdin = OsString::from("-");
    // Stage all operands together: a later refusal must not publish an earlier patch.
    let mut budget = crate::bounded::Budget::new(64 << 20);
    let mut inputs = Vec::new();
    for file in files.iter().copied().chain(files.is_empty().then_some(&stdin)) {
        let (input, name) = if file.as_bytes() == b"-" {
            (budget.stdin()?, b"<stdin>".as_slice())
        } else {
            (budget.file(&cwd.join(file))?, file.as_bytes())
        };
        inputs.push((input, name));
    }
    let mut series = Vec::new();
    let mut image = None;
    let mut had_patches = false;
    for (input, name) in &inputs {
        let mut patches = match parse::named(input, &opts, name) {
            Ok(patches) => patches,
            Err(error) => {
                let fori_core::Reason::Invalid(message) = error.reason() else { return Err(error) };
                writeln!(io::stderr().lock(), "error: {message}").map_err(crate::output_error)?;
                return Ok((ExitStatus::Fatal, report));
            }
        };
        // An allowed empty operand does nothing. A filtered operand still emits an empty image.
        if patches.is_empty() {
            continue;
        }
        had_patches = true;
        if !opts.prefix.is_empty() {
            patches.retain(|p| p.name().is_ok_and(|name| name.starts_with(&opts.prefix)));
        }
        if !opts.limits.is_empty() {
            let default = !opts.limits.iter().any(|(_, include)| *include);
            patches.retain(|patch| {
                patch.name().is_ok_and(|name| {
                    let selected = opts
                        .limits
                        .iter()
                        .find(|(pattern, _)| pattern.matches(name))
                        .map_or(default, |(_, include)| *include);
                    if !selected && (opts.verbose || opts.reject) && !opts.quiet {
                        let mut quoted = Vec::new();
                        fori_diff::quote_path(&mut quoted, name, quote);
                        eprintln!("Skipped patch '{}'.", String::from_utf8_lossy(&quoted));
                    }
                    selected
                })
            });
        }
        if opts.reverse {
            patches.reverse();
        }
        if let (Some(ctx), Some(_)) = (ctx, &opts.ancestor)
            && !combined
        {
            // Validate every operand before publishing the final independent image.
            image = match ctx.repo.layout.format {
                Format::Sha1 => index::ancestor_image(ctx, &ctx.objects::<Sha1>()?, None, &patches)?,
                Format::Sha256 => index::ancestor_image(ctx, &ctx.objects::<Sha256>()?, None, &patches)?,
            };
            if image.is_none() {
                return Ok((ExitStatus::Fatal, report));
            }
        }
        if !opts.quiet {
            report.extend(opts.stats.render(&patches, quote)?);
        }
        if processing && image.is_none() {
            series.extend(patches);
        }
    }
    let whitespace_error = opts.rules.whitespace == Whitespace::Error;
    if let (Some(ctx), Some(path), Some(bytes)) = (ctx, &opts.ancestor, image) {
        index::ancestor(ctx, &cwd.join(path), &bytes)?;
    } else if combined && had_patches || !series.is_empty() {
        let patches = series;
        status = if let Some(ctx) = ctx {
            match ctx.repo.layout.format {
                Format::Sha1 => execute::<Sha1>(ctx, opts, &patches, None)?,
                Format::Sha256 => execute::<Sha256>(ctx, opts, &patches, None)?,
            }
        } else {
            if let Some(status) = check_links(&patches, |path| files::symlink(cwd, path))? {
                return Ok((status, report));
            }
            let styles = std::iter::repeat_n((opts.rules.style, opts.favor, Driver::Auto, 7), patches.len());
            let plan =
                prepare::<Sha1>(cwd, None, None, &mut opts, &patches, styles, |patch, _, _| Source::local(cwd, patch))?;
            plan.finish(cwd, &opts, |changes| index::worktree(cwd, changes, &opts, false).map(|_| ()))?
        };
    }
    if status != ExitStatus::Success && inputs.len() == 1 && !(status == ExitStatus::Fatal && whitespace_error) {
        report.clear();
    }
    Ok((status, report))
}
#[derive(Default)]
struct Change {
    work: Option<Vec<u8>>,
    gitlink: bool,
    reject_file: bool,
    name: Vec<u8>,
    expected: Option<files::Identity>,
    result: Option<(Vec<u8>, u32)>,
    sides: Option<three::Sides>,
}
#[derive(Default)]
struct Plan {
    changes: Vec<Change>,
    completed: usize,
    failed: bool,
    rejected_base: bool,
    progress: mail::Progress,
    whitespace: Vec<u8>,
    notes: Vec<u8>,
    results: Vec<u8>,
    missing: Vec<(Vec<u8>, Vec<u8>, u32)>,
    errors: usize,
}
impl Plan {
    fn reject(&mut self, name: &[u8], opts: &Options) {
        self.problem(name, b"patch does not apply", opts);
    }
    fn problem(&mut self, name: &[u8], message: &[u8], opts: &Options) {
        self.failed = true;
        if !opts.quiet {
            self.notes.extend_from_slice(b"error: ");
            self.notes.extend_from_slice(name);
            self.notes.extend_from_slice(b": ");
            self.notes.extend_from_slice(message);
            self.notes.push(b'\n');
        }
    }
    fn record(
        &mut self,
        p: &parse::Patch<'_>,
        before: Option<files::Identity>,
        body: Vec<u8>,
        mode: u32,
        sides: Option<three::Sides>,
    ) -> Result<()> {
        if !p.copy
            && p.old != p.new
            && let Some(old) = &p.old
        {
            self.changes.push(Change { name: old.clone(), expected: before, ..Change::default() });
        }
        if let Some(new) = &p.new {
            if mode == 0o120000 && (body.is_empty() || body.contains(&0)) {
                return Err(Error::invalid("invalid symbolic link target"));
            }
            let expected = if p.old == p.new || p.old.is_none() { before } else { None };
            self.changes.push(Change {
                name: new.clone(),
                expected,
                result: Some((body, mode)),
                sides,
                ..Change::default()
            });
        }
        Ok(())
    }
    fn prepare<H: HashKind>(
        &mut self,
        root: &Path,
        store: Option<&fori_odb::ObjectStore<H>>,
        p: &parse::Patch<'_>,
        opts: &Options,
        source: Source,
        obstruction: Option<&[u8]>,
    ) -> Result<()> {
        let name = p.name()?;
        let Source { identity: before, mode: prior, bytes: data } = source;
        if let (Some(expected), Some(actual), Some(name)) = (p.before, prior, p.old.as_deref())
            && expected != actual
        {
            if (expected ^ actual) & 0o170000 != 0 {
                self.problem(name, b"wrong type", opts);
                return Ok(());
            }
            if !opts.quiet {
                writeln!(
                    self.notes,
                    "warning: {} has type {actual:o}, expected {expected:o}",
                    String::from_utf8_lossy(name)
                )
                .map_err(crate::output_error)?;
            }
        }
        if opts.target == Target::Both
            && before.is_none()
            && let (Some(old), Some(mode)) = (&p.old, prior)
        {
            if p.copy {
                return Err(Error::unsupported("copy from missing preimage"));
            }
            self.missing.push((old.clone(), data.clone(), mode));
        }
        if let Some(reason) = obstruction {
            self.problem(name, reason, opts);
            return Ok(());
        }
        let deleted = opts.mail_subject.is_some() && prior.is_none() && p.old.is_some();
        let add_add = opts.three && p.old.is_none() && prior.is_some();
        if add_add && opts.mail_subject.is_none() && p.after.is_some() && p.after != prior {
            return Err(Error::unsupported("three-way addition with different modes"));
        }
        let verbose = (opts.reject || opts.verbose) && !opts.quiet;
        let path = p.old.as_deref().unwrap_or(name);
        let mode = p.after.or(prior).unwrap_or(0o100644);
        if let Some(store) = store
            && (p.old.is_some() || add_add && (opts.mail_subject.is_none() || before.is_some()))
            && let Some(merged) = three::attempt(store, p, (!deleted).then_some(data.as_slice()), prior, opts, self)?
        {
            if verbose && (!opts.check || opts.apply) {
                p.progress(&mut self.results, b"Applied patch ", b" cleanly.\n", opts.quote);
            }
            self.errors = self.errors.saturating_add(merged.errors);
            let mode = merged.sides.modes.result();
            if opts.mail_subject.is_some()
                && merged.sides.conflict.is_none()
                && (add_add || p.old == p.new)
                && before.is_some()
                && prior == Some(merged.sides.modes.theirs)
                && merged.sides.incoming == data
            {
                return Ok(());
            }
            return self.record(p, before, merged.data, mode, Some(merged.sides));
        }
        if self.rejected_base {
            self.failed = true;
            return Ok(());
        }
        if opts.three && !opts.quiet && !add_add {
            self.notes.extend_from_slice(b"Falling back to direct application...\n");
        }
        if deleted {
            self.reject(name, opts);
            return Ok(());
        }
        let mut image = Image::new(if p.binary.is_some() || add_add { &[] } else { &data });
        let mut rejects = Vec::new();
        let mut failed = Vec::new();
        for (i, hunk) in p.hunks.iter().enumerate() {
            if image.apply(hunk, &opts.rules)? {
                if verbose && image.position != hunk.new.saturating_sub(1) {
                    let offset = image.position as i128 - hunk.new.saturating_sub(1) as i128;
                    let offset = if opts.reverse { -offset } else { offset };
                    let plural = if offset == 1 { "" } else { "s" };
                    writeln!(
                        self.notes,
                        "Hunk #{} succeeded at {} (offset {offset} line{plural}).",
                        i + 1,
                        image.position + 1
                    )
                    .map_err(crate::output_error)?;
                }
                if !opts.quiet
                    && let Some((leading, trailing)) = image.reduced
                {
                    writeln!(
                        self.notes,
                        "Context reduced to ({leading}/{trailing}) to apply fragment at {}",
                        image.position + 1
                    )
                    .map_err(crate::output_error)?;
                }
                continue;
            }
            if verbose {
                self.notes.extend_from_slice(b"error: while searching for:\n");
                for line in &hunk.lines {
                    if line.kind != hunk::Kind::Add {
                        self.notes.extend_from_slice(line.bytes);
                    }
                }
                self.notes.push(b'\n');
            }
            if !opts.quiet {
                self.notes.extend_from_slice(b"error: patch failed: ");
                self.notes.extend_from_slice(path);
                writeln!(self.notes, ":{}", hunk.old).map_err(crate::output_error)?;
            }
            if !opts.reject {
                self.reject(path, opts);
                return Ok(());
            }
            self.failed = true;
            failed.push(i + 1);
            if rejects.is_empty() {
                rejects.extend_from_slice(b"diff a/");
                rejects.extend_from_slice(name);
                rejects.extend_from_slice(b" b/");
                rejects.extend_from_slice(name);
                rejects.extend_from_slice(b"\t(rejected hunks)\n");
            }
            rejects.extend_from_slice(hunk.raw);
        }
        if verbose && (!opts.check || opts.apply) {
            if failed.is_empty() {
                p.progress(&mut self.results, b"Applied patch ", b" cleanly.\n", opts.quote);
            } else {
                let count = failed.len();
                let plural = if count == 1 { "" } else { "s" };
                let suffix = format!(" with {count} reject{plural}...\n");
                p.progress(&mut self.results, b"Applying patch ", suffix.as_bytes(), opts.quote);
                for n in failed {
                    writeln!(self.results, "Rejected hunk #{n}.").map_err(crate::output_error)?;
                }
            }
        }
        if !opts.quiet && opts.rules.whitespace != Whitespace::Ignore {
            for &(line, crlf) in image.violations.iter().take(5usize.saturating_sub(self.errors)) {
                let message = opts.rules.style.describe(line, crlf);
                if message.is_empty() {
                    continue;
                }
                // Count actual newlines only for the bounded set of diagnostics.
                let offset = line.as_ptr().addr().saturating_sub(p.input.as_ptr().addr());
                let prefix = p.input.get(..offset).unwrap_or_default();
                let number = prefix.iter().filter(|&&b| b == b'\n').count() + 1;
                self.whitespace.extend_from_slice(p.source);
                writeln!(self.whitespace, ":{number}: {message}.").map_err(crate::output_error)?;
                self.whitespace.extend_from_slice(line.strip_suffix(b"\n").unwrap_or(line));
                self.whitespace.push(b'\n');
            }
            if image.blank_eof {
                self.whitespace.extend_from_slice(path);
                self.whitespace.extend_from_slice(b": new blank line at EOF.\n");
            }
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
        if add_add {
            if before.is_none() || body != data || p.after.unwrap_or(0o100644) != prior.unwrap_or_default() {
                self.reject(name, opts);
            }
            return Ok(());
        }
        if p.new.is_none() && !body.is_empty() {
            self.reject(name, opts);
            return Ok(());
        }
        self.record(p, before, body, mode, None)?;
        if !rejects.is_empty()
            && let Some(new) = &p.new
        {
            let name = [new.as_slice(), b".rej"].concat();
            let expected = files::leaf(root, &name)?;
            self.changes.push(Change {
                name,
                expected,
                reject_file: true,
                result: Some((rejects, 0o100644)),
                ..Change::default()
            });
        }
        Ok(())
    }
    fn operand_results(&mut self, start: usize, opts: &Options) -> Result<()> {
        if opts.check && !opts.apply {
            return Ok(());
        }
        self.notes.append(&mut self.results);
        if opts.three && !opts.quiet {
            let mut conflicts: Vec<_> = self
                .changes
                .iter()
                .skip(start)
                .filter(|c| c.sides.as_ref().is_some_and(|s| s.conflict.is_some()))
                .map(|c| c.name.as_slice())
                .collect();
            conflicts.sort_unstable();
            for name in conflicts {
                writeln!(self.notes, "U {}", String::from_utf8_lossy(name)).map_err(crate::output_error)?;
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
        let failed = self.failed;
        let write = (!opts.check || opts.apply) && (!failed || opts.reject || self.completed > 0);
        // Git checks out missing indexed preimages even for --check. A
        // successful replacement can create its final image directly.
        if !write || self.errors != 0 && opts.rules.whitespace == Whitespace::Error {
            for (name, data, mode) in &self.missing {
                files::write(root, name, None, Some((data, opts.checkout_mode(*mode))))?;
            }
        }
        io::stderr().write_all(&self.whitespace).map_err(crate::output_error)?;
        let fatal = self.errors != 0 && opts.rules.whitespace == Whitespace::Error;
        if !fatal {
            io::stderr().write_all(&self.notes).map_err(crate::output_error)?;
            if write {
                publish(&self.changes)?;
                io::stderr().write_all(&self.results).map_err(crate::output_error)?;
            }
        }
        if self.errors != 0 && opts.rules.whitespace != Whitespace::Ignore && !opts.quiet {
            let count = self.errors;
            if count > 5 {
                let plural = if count == 6 { "" } else { "s" };
                eprintln!("warning: squelched {} whitespace error{plural}", count - 5);
            }
            let plural = if count == 1 { "" } else { "s" };
            if opts.rules.whitespace == Whitespace::Fix && write {
                eprintln!("warning: {count} line{plural} applied after fixing whitespace errors.");
            } else {
                let verb = if count == 1 { "adds" } else { "add" };
                let level = if opts.rules.whitespace == Whitespace::Error { "error" } else { "warning" };
                eprintln!("{level}: {count} line{plural} {verb} whitespace errors.");
            }
        }
        if fatal {
            return Ok(ExitStatus::Fatal);
        }
        let conflict = write && self.changes.iter().any(|c| c.sides.as_ref().is_some_and(|s| s.conflict.is_some()));
        Ok(if conflict || failed && (!opts.reject || write) { ExitStatus::Failure } else { ExitStatus::Success })
    }
}
fn check_settings(ctx: &Context<'_>, opts: &Options) -> Result<()> {
    if opts.target != Target::Worktree || opts.intent {
        crate::working::check_write_config(ctx)?;
    }
    Ok(())
}
#[derive(Default)]
struct Attributes {
    styles: Vec<(space::Style, Favor, Driver, u16)>,
    text: HashMap<Vec<u8>, (fori_work::checkout::Smudge, fori_work::CheckoutEol)>,
    filters: HashMap<Vec<u8>, Vec<u8>>,
}
fn path_rules(
    ctx: &Context<'_>,
    opts: &Options,
    attrs: &fori_repo::Resolved<'_>,
) -> Result<(space::Style, Favor, Driver, u16)> {
    let style = opts.rules.style.resolve(attrs.get(b"whitespace"))?;
    let (favor, driver, marker_size) = if opts.three {
        use fori_diff::merge::MergeDriver;
        let selection = crate::merge::selection(attrs, &ctx.repo.config, None)?;
        let (favor, driver) = match selection.driver {
            MergeDriver::Text => (opts.favor, Driver::Auto),
            MergeDriver::Union => (Favor::Union, Driver::Auto),
            MergeDriver::Binary if opts.am => (opts.favor, Driver::Binary),
            _ => return Err(Error::unsupported("three-way attributes")),
        };
        (favor, driver, selection.marker_size)
    } else {
        (opts.favor, Driver::Auto, 7)
    };
    Ok((style, favor, driver, marker_size))
}
fn preflight<H: HashKind>(
    ctx: &Context<'_>,
    opts: &Options,
    patches: &[parse::Patch<'_>],
    index: &Snapshot<H>,
    store: &fori_odb::ObjectStore<H>,
    after_skip: bool,
) -> Result<Attributes> {
    check_settings(ctx, opts)?;
    let mut result = Attributes::default();
    let mut cleaner = ctx
        .repo
        .layout
        .worktree
        .as_ref()
        .map(|_| Cleaner::with_blobs(&ctx.repo, &index.index, |id, buf| store.read(id, buf).map(|_| ())))
        .transpose()?;
    let mut cached = cleaner
        .is_none()
        .then(|| fori_work::SnapshotAttributes::from_index(&ctx.repo, &index.index, |id, buf| store.read(id, buf)))
        .transpose()?;
    if opts.target != Target::Worktree || opts.intent {
        if !after_skip && index.index.conflicts().next().is_some() {
            return Err(Error::unsupported("apply to unmerged index"));
        }
        if let Some(cleaner) = &mut cleaner {
            crate::working::preflight_racy(index, cleaner)?;
        }
    }
    let mut cursor = index.index.cursor();
    let mut changed_rules = HashSet::new();
    for patch in patches {
        if opts.reject
            && (opts.target != Target::Worktree || opts.intent)
            && let Some(name) = &patch.new
            && cursor.get(&[name.as_slice(), b".rej"].concat(), 0)?.is_some()
        {
            return Err(Error::invalid("tracked reject destination"));
        }
        let mut style = opts.rules.style;
        let mut favor = opts.favor;
        let mut driver = Driver::Auto;
        let mut marker_size = 7;
        for name in patch.paths() {
            if opts.multiple {
                if changed_rules.contains(b"".as_slice())
                    || obstructions::parents(name).any(|dir| changed_rules.contains(&dir.to_ascii_lowercase()))
                {
                    return Err(Error::unsupported("patch path below changed attributes"));
                }
                if name.rsplit(|&b| b == b'/').next().is_some_and(|leaf| leaf.eq_ignore_ascii_case(b".gitattributes")) {
                    changed_rules.insert(obstructions::parents(name).last().unwrap_or_default().to_ascii_lowercase());
                }
            }
            let attrs = match &mut cleaner {
                Some(cleaner) => cleaner.checkout_attributes(name)?,
                None => {
                    cached.as_mut().ok_or_else(|| Error::corrupt("missing index attributes"))?.query(name, false)?
                }
            };
            (style, favor, driver, marker_size) = path_rules(ctx, opts, &attrs)?;
            if opts.target != Target::Cached && !patch.gitlink() {
                let conversion = &ctx.repo.policies()?.conversion;
                if let Some(recipe) = fori_work::checkout::Smudge::select(&attrs, conversion)? {
                    result.text.insert(name.clone(), recipe);
                }
                if let Attribute::Value(driver) = attrs.get(b"filter")
                    && conversion.driver(driver).is_some()
                {
                    result.filters.insert(name.clone(), driver.to_vec());
                }
            }
        }
        if patch.after.or(patch.before) == Some(0o120000) {
            style = style.symlink();
        }
        result.styles.push((style, favor, driver, marker_size));
    }
    Ok(result)
}
fn sparse_plan<H: HashKind>(
    ctx: &Context<'_>,
    index: &Snapshot<H>,
    options: &Options,
    patches: &[parse::Patch<'_>],
) -> Result<Option<crate::sparse_checkout::Rules>> {
    let mut expand = false;
    if options.target != Target::Worktree && index.index.has_sparse_directories() {
        let mut cursor = index.index.cursor();
        'paths: for path in patches.iter().flat_map(parse::Patch::paths) {
            for i in memchr::memchr_iter(b'/', path) {
                if cursor.get(&path[..=i], 0)?.is_some_and(|entry| entry.mode == fori_diff::DIRECTORY) {
                    expand = true;
                    break 'paths;
                }
            }
        }
    }
    // Removing a revealed leaf can leave only skipped siblings. Rebuild their
    // directory even though the old name no longer crosses a collapsed row.
    if !expand
        && options.am
        && !options.three
        && !options.reject
        && patches.iter().all(|p| !p.copy && !p.gitlink() && p.before != Some(0o120000) && p.after != Some(0o120000))
        && patches.iter().any(|p| p.old.is_some() && p.old != p.new)
        && let Some(rules) = index.sparse_rules(ctx, true)?
        && patches.iter().any(|p| p.old != p.new && p.old.as_ref().is_some_and(|old| !rules.includes(old)))
    {
        return Ok(Some(rules));
    }
    let sparse = index.sparse_rules(ctx, expand)?;
    if sparse.is_some()
        && (options.three
            || options.reject
            || options.intent
            || options.mail_subject.is_some()
            || patches.iter().any(|p| {
                p.old != p.new && (p.copy || p.gitlink() || p.before == Some(0o120000) || p.after == Some(0o120000))
            }))
    {
        return Err(Error::unsupported("structural patch in a sparse directory"));
    }
    Ok(sparse)
}
fn execute<H: HashKind>(
    ctx: &Context<'_>,
    mut options: Options,
    patches: &[parse::Patch<'_>],
    mut publication: Option<&mut mail::Publication<'_, H>>,
) -> Result<ExitStatus> {
    let root = if options.target == Target::Cached && !options.reject { &ctx.cwd } else { ctx.root()? };
    let mut index = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let store = ctx.objects::<H>()?;
    let target = options.target;
    if options.ancestor.is_some() {
        index::check_ancestor(ctx, &index, &options, patches)?;
    }
    let sparse = sparse_plan(ctx, &index, &options, patches)?;
    if sparse.is_some() {
        index = crate::sparse_checkout::expand_snapshot(ctx, index)?.0;
    }
    let mut cursor = index.index.cursor();
    let mut deleted_files = HashSet::new();
    for patch in patches {
        if patch.new.is_none()
            && !patch.gitlink()
            && let Some(path) = &patch.old
        {
            deleted_files.insert(path.as_slice());
        }
        for path in patch.paths() {
            for parent in obstructions::parents(path) {
                if cursor.get(parent, 0)?.is_some_and(|e| e.mode == 0o160000) {
                    return Err(Error::invalid("patch would enter a submodule"));
                }
            }
        }
        if patch.gitlink() {
            if sparse.is_some() || options.intent || options.reject || !patch.simple_gitlink() {
                return Err(Error::unsupported("complex gitlink patch"));
            }
            let name = patch.name()?;
            let old = patch.old.as_ref().map(|_| patch.link_id::<H>(true)).transpose()?;
            // An earlier regular deletion validates the file and its index entry.
            if old.is_none() && deleted_files.contains(name) {
                continue;
            }
            if target != Target::Worktree {
                let entry = cursor.get(name, 0)?;
                if entry.as_ref().is_some_and(|e| e.mode != 0o160000 || e.flags.skip_worktree) {
                    return Err(Error::invalid("gitlink does not match index"));
                }
                if entry.as_ref().map(|e| e.id) != old {
                    if !options.quiet {
                        let path = String::from_utf8_lossy(name);
                        if options.three {
                            eprintln!("Falling back to direct application...");
                        }
                        if old.is_none() {
                            eprintln!("error: {path}: already exists in index");
                        } else if entry.is_none() {
                            eprintln!("error: {path}: does not exist in index");
                        } else {
                            eprintln!("error: patch failed: {path}:1\nerror: {path}: patch does not apply");
                        }
                    }
                    return Ok(ExitStatus::Failure);
                }
            }
            if target != Target::Cached {
                files::gitlink(root, name, patch.new.is_some(), false)?;
            }
        }
    }
    if let Some(status) = check_links(patches, |path| {
        // A missing indexed source or a regular placeholder can still move a link.
        Ok(target != Target::Worktree && cursor.get(path, 0)?.is_some_and(|entry| entry.mode == 0o120000)
            || target != Target::Cached && files::symlink(root, path)?)
    })? {
        return Ok(status);
    }
    let attrs = preflight(ctx, &options, patches, &index, &store, false)?;
    let mut cleaner = (target != Target::Cached)
        .then(|| Cleaner::with_blobs(&ctx.repo, &index.index, |id, buf| store.read(id, buf).map(|_| ())))
        .transpose()?;
    let mut plan =
        prepare(root, Some(&store), Some(&index), &mut options, patches, attrs.styles, |patch, vacated, opts| {
            Source::load(ctx, &index, &store, patch, opts, vacated, |name, source, keep_crlf| {
                if source.identity.is_some()
                    && source.mode != Some(0o120000)
                    && let Some(cleaner) = &mut cleaner
                {
                    if opts.target == Target::Worktree {
                        cleaner.convert_patch_input(name, &mut source.bytes, keep_crlf)?;
                    } else {
                        cleaner.convert_input(name, &mut source.bytes)?;
                    }
                }
                Ok(())
            })
        })?;
    let mut filters = cleaner.map_or_else(fori_work::SmudgeFilters::default, Cleaner::into_smudge_filters);
    let mut scratch = Vec::new();
    let mut checkout = |name: &[u8], bytes: &mut Vec<u8>| -> Result<()> {
        if let Some((smudge, eol)) = attrs.text.get(name) {
            let id = fori_core::hash_object::<H>(ObjectKind::Blob, bytes)?;
            smudge.apply(id, bytes, &mut scratch, eol.convert(bytes))?;
        }
        if let Some(driver) = attrs.filters.get(name) {
            filters.apply(&ctx.repo, driver, name, Default::default(), bytes)?;
        }
        Ok(())
    };
    let write = (!options.check || options.apply) && (!plan.failed || options.reject || plan.completed > 0);
    let fatal = plan.errors != 0 && options.rules.whitespace == Whitespace::Error;
    // Stage canonical bytes, including all conflict sides, never the checkout image.
    if write && !fatal {
        for change in &mut plan.changes {
            if !change.gitlink
                && !change.reject_file
                && let Some((bytes, 0o100644 | 0o100755)) = &change.result
                && (attrs.text.contains_key(&change.name) || attrs.filters.contains_key(&change.name))
            {
                checkout(&change.name, change.work.insert(bytes.clone()))?;
            }
        }
    } else {
        for (name, bytes, mode) in &mut plan.missing {
            if *mode != 0o120000 {
                checkout(name, bytes)?;
            }
        }
    }
    // A failed reconstruction leaves the original ancestor available to am --retry.
    if plan.rejected_base {
        index::save_mail_ancestor(ctx, &store, patches)?;
    }
    if let Some(receipt) = publication.as_deref_mut()
        && !plan.failed
    {
        receipt.progress = std::mem::take(&mut plan.progress);
    }
    // Rerere needs both the published stages and worktree conflict markers.
    let rerere = target != Target::Cached
        && plan.changes.iter().any(|c| c.sides.as_ref().is_some_and(|s| s.conflict.is_some()))
        && crate::rerere::enabled(ctx)?;
    if let Some(rules) = sparse {
        if plan.completed > 0 {
            return Err(Error::unsupported("partial application in a sparse directory"));
        }
        // The lookup expanded the index even for --check or a failed hunk.
        if !options.am && ctx.repo.config.boolean("advice.sparseindexexpanded", true)? {
            crate::sparse_checkout::expansion_advice(ctx);
        }
        return plan.finish(root, &options, |changes| {
            index::publish_sparse(ctx, index, &store, &options, changes, &rules, publication)
        });
    }
    // Prepare the auxiliary image before any checkout (even --check can restore a missing file).
    let ancestor = if let Some(path) = &options.ancestor
        && !plan.failed
    {
        let Some(bytes) = index::ancestor_image(ctx, &store, Some(&index), patches)? else {
            return Ok(ExitStatus::Fatal);
        };
        Some(index::PendingAncestor::stage(ctx, ctx.cwd.join(path), &bytes)?)
    } else {
        None
    };
    // Lock failure takes precedence over a dirty preimage, but no lock
    // may be created until every unsupported case has been ruled out.
    let mut locked = if (target != Target::Worktree || options.intent) && (!options.check || options.apply) {
        Some(index::lock(ctx, index, &plan.changes, &options)?)
    } else {
        None
    };
    // A failed series never publishes its pending index. Successful operands
    // still leave blobs, and cached rejects write only the reject files.
    if plan.failed && (options.reject || plan.completed > 0) && (target != Target::Worktree || options.intent) {
        let completed = plan.completed;
        return plan.finish(root, &options, |changes| {
            for change in changes.iter().take(completed) {
                if !change.gitlink
                    && let Some((data, _)) = &change.result
                {
                    if !options.intent {
                        store.write(ObjectKind::Blob, data)?;
                    } else if change.expected.is_none() {
                        store.write(ObjectKind::Blob, b"")?;
                    }
                }
            }
            if target == Target::Cached {
                for change in changes.iter().filter(|c| c.reject_file) {
                    index::worktree(root, std::slice::from_ref(change), &options, false)?;
                }
            } else {
                index::worktree(root, changes, &options, false)?;
            }
            Ok(())
        });
    }
    // am refreshes before trying a letter. Successful publication already checks
    // racy entries; on failure publish only their invalidated stats, never the patch.
    if options.refresh_failed_mail
        && plan.failed
        && !options.reject
        && plan.missing.is_empty()
        && !ctx.repo.config.entries().any(|(_, key, _)| key.starts_with(b"filter."))
        && let Some(held) = locked.take_if(|held| {
            let image = &held.base().index;
            !image.racy().is_empty() && image.extension(b"sdir").is_none()
        })
    {
        let updates = crate::working::Updates::for_image(held.base());
        let expected = publication.as_ref().map(|_| updates.project(ctx, held.base())).transpose()?;
        held.check(ctx, updates)?.publish(ctx)?;
        if let (Some(receipt), Some(image)) = (&publication, expected) {
            (receipt.verify)(&image)?;
        }
    }
    let status = plan.finish(root, &options, |changes| {
        index::publish(ctx, locked, &store, &options, changes, patches, publication)?;
        if rerere {
            crate::rerere::record::<H>(ctx)?;
        }
        Ok(())
    })?;
    // Whitespace errors are reported after the independent ancestor output.
    if let Some(ancestor) = ancestor {
        ancestor.publish()?;
    }
    Ok(status)
}
fn check_links(
    patches: &[parse::Patch<'_>],
    mut symlink: impl FnMut(&[u8]) -> Result<bool>,
) -> Result<Option<ExitStatus>> {
    // A newly renamed symlink is not yet visible in the worktree. A
    // check of the destination alone cannot detect this obstruction.
    let mut links = HashMap::<&[u8], bool>::new();
    let mut removed = HashSet::new();
    for patch in patches {
        for name in patch.paths() {
            for (i, &b) in name.iter().enumerate() {
                if b != b'/' {
                    continue;
                }
                let parent = name.split_at(i).0;
                let Some(&moved) = links.get(parent) else {
                    if removed.contains(parent) {
                        break;
                    }
                    if !symlink(parent)? {
                        continue;
                    }
                    return Err(Error::invalid(format!(
                        "affected file '{}' is beyond a symbolic link",
                        String::from_utf8_lossy(name)
                    )));
                };
                // A directory-to-link patch can describe the new link
                // before deleting the old directory's children. These
                // deletions still address the original, no-follow tree.
                if !moved && patch.new.is_none() && !symlink(parent)? {
                    continue;
                }
                let name = String::from_utf8_lossy(name);
                if patch.old.is_some() {
                    writeln!(io::stderr().lock(), "error: {name}: No such file or directory")
                        .map_err(crate::output_error)?;
                } else {
                    writeln!(io::stderr().lock(), "error: affected file '{name}' is beyond a symbolic link")
                        .map_err(crate::output_error)?;
                    return Ok(Some(ExitStatus::Fatal));
                }
                return Ok(Some(ExitStatus::Failure));
            }
        }
        if !patch.copy
            && patch.old != patch.new
            && let Some(old) = &patch.old
        {
            removed.insert(old.as_slice());
            links.remove(old.as_slice());
        }
        let moved_link = match &patch.old {
            Some(old) if patch.rename || patch.copy => symlink(old)?,
            _ => false,
        };
        if let Some(new) = &patch.new
            && (patch.after == Some(0o120000) || moved_link)
        {
            links.insert(new.as_slice(), moved_link);
        }
    }
    Ok(None)
}
fn prepare<H: HashKind>(
    root: &Path,
    store: Option<&fori_odb::ObjectStore<H>>,
    index: Option<&Snapshot<H>>,
    options: &mut Options,
    patches: &[parse::Patch<'_>],
    styles: impl IntoIterator<Item = (space::Style, Favor, Driver, u16)>,
    mut load: impl FnMut(&parse::Patch<'_>, bool, &Options) -> Result<Preimage>,
) -> Result<Plan> {
    let mut plan = Plan::default();
    // Separate diffs in a concatenated patch see earlier results. Keep a
    // single physical preimage and only publish the final image per path.
    let mut staged = HashMap::<Vec<u8>, usize>::new();
    let removals = obstructions::Removals::planned(patches);
    let cycle = !options.three && !options.reject && obstructions::permutation(patches);
    let mut operand = None;
    let mut start_operand = 0;
    let mut overlap = false;
    for (patch, (style, favor, driver, marker_size)) in patches.iter().zip(styles) {
        // Rejects stop after the failing operand, not after its first rejected hunk.
        if options.multiple && operand.replace(patch.input).is_some_and(|prior| !std::ptr::eq(prior, patch.input)) {
            if plan.failed && (!options.check || options.apply) {
                break;
            }
            plan.operand_results(start_operand, options)?;
            if options.check && !options.apply {
                // Independent checks see the original preimage, not a simulated write.
                staged.clear();
                plan.changes.clear();
            }
            start_operand = plan.changes.len();
            overlap = false;
        }
        options.rules.style = style;
        options.favor = favor;
        options.driver = driver;
        options.marker_size = marker_size;
        let opts = &*options;
        if patch.gitlink() {
            if store.is_none() {
                return Err(Error::unsupported("gitlink patch outside repository"));
            }
            if opts.three && !opts.quiet {
                plan.notes.extend_from_slice(b"Falling back to direct application...\n");
            }
            let result = if patch.new.is_some() {
                Some((patch.link_id::<H>(false)?.hex().as_bytes().to_vec(), 0o160000))
            } else {
                None
            };
            if patch.old.is_none()
                && let Some(i) = staged.remove(patch.name()?)
            {
                let earlier = plan.changes.get_mut(i).ok_or_else(|| Error::invalid("invalid pending change"))?;
                if earlier.result.is_some() || earlier.sides.is_some() {
                    return Err(Error::unsupported("overlapping gitlink edits"));
                }
                earlier.gitlink = true;
                earlier.result = result;
                continue;
            }
            plan.changes.push(Change { gitlink: true, name: patch.name()?.to_vec(), result, ..Change::default() });
            continue;
        }
        // A copy within one diff reads the source before other edits to it.
        let original = cycle || patch.copy && !opts.multiple && !opts.three && !opts.reject;
        let prior = patch.old.as_ref().filter(|_| !original).and_then(|name| staged.get(name)).copied();
        let target = patch.new.as_ref().and_then(|name| staged.get(name)).copied();
        // A deletion followed by a fresh addition has no three-way base to carry forward.
        let recreate =
            patch.old.is_none() && target.and_then(|i| plan.changes.get(i)).is_some_and(|c| c.result.is_none());
        overlap |= [prior, target].into_iter().flatten().any(|i| i < start_operand);
        let sequential = opts.multiple
            && patch.old == patch.new
            && prior.is_some_and(|i| {
                i < start_operand
                    && plan
                        .changes
                        .get(i)
                        .is_some_and(|c| !c.reject_file && c.sides.as_ref().is_none_or(|s| s.conflict.is_none()))
            });
        if (prior.is_some() || target.is_some())
            && ((opts.three && !recreate || opts.reject) && !sequential || patch.copy)
        {
            return Err(Error::unsupported("overlapping three-way, reject or copy patch"));
        }
        if (opts.reject || opts.verbose) && !opts.quiet {
            patch.progress(&mut plan.notes, b"Checking patch ", b"...\n", opts.quote);
        }
        if patch.new != patch.old && target.and_then(|i| plan.changes.get(i)).is_some_and(|c| c.result.is_some()) {
            plan.reject(patch.name()?, opts);
            continue;
        }
        let vacated = cycle || target.is_some() || patch.new.as_deref().is_some_and(|name| removals.clears(name));
        let source = if let Some(i) = prior {
            let earlier = plan.changes.get_mut(i).ok_or_else(|| Error::invalid("invalid pending change"))?;
            let Some((bytes, mode)) = earlier.result.take() else {
                plan.reject(patch.name()?, opts);
                continue;
            };
            Source { identity: earlier.expected, mode: Some(mode), bytes }
        } else {
            match load(patch, vacated, opts)? {
                Preimage::Ready(source) => source,
                failure => {
                    let reason: &[u8] = match failure {
                        Preimage::Mismatch => b"does not match index",
                        _ if opts.target == Target::Worktree => b"No such file or directory",
                        _ => b"does not exist in index",
                    };
                    plan.problem(patch.old.as_deref().unwrap_or(patch.name()?), reason, opts);
                    continue;
                }
            }
        };
        let obstruction = if !vacated
            && patch.old != patch.new
            && (patch.old.is_some() || source.mode.is_none())
            && let Some(new) = &patch.new
        {
            index::obstruction(root, index, new, opts.target)?
        } else {
            None
        };
        let start = plan.changes.len();
        let checkouts = plan.missing.len();
        plan.prepare(root, store, patch, opts, source, obstruction)?;
        if prior.is_some() {
            plan.missing.truncate(checkouts);
        }
        if patches.len() > 1 && (!opts.reject || opts.multiple) {
            let pending = plan.changes.split_off(start);
            for change in pending {
                if let Some(&i) = staged.get(&change.name) {
                    let original = plan.changes.get_mut(i).ok_or_else(|| Error::invalid("invalid pending change"))?;
                    // A rename destination may have been seen before its
                    // source. Keep the destination and attach its old identity.
                    if change.reject_file || original.reject_file {
                        return Err(Error::unsupported("overlapping reject destination"));
                    }
                    if cycle && change.result.is_none() {
                        original.expected = change.expected;
                    } else {
                        original.result = change.result;
                        original.sides = change.sides;
                    }
                } else {
                    staged.insert(change.name.clone(), plan.changes.len());
                    plan.changes.push(change);
                }
            }
        }
    }
    if plan.failed && options.multiple {
        if overlap || options.three || !plan.missing.is_empty() || cycle {
            return Err(Error::unsupported("partial application across dependent patch inputs"));
        }
        plan.completed = start_operand;
        if !options.reject {
            plan.changes.truncate(start_operand);
            plan.results.clear();
        }
    }
    if options.three {
        plan.operand_results(start_operand, options)?;
    }
    plan.preflight()?;
    if options.target != Target::Cached && plan.changes.len() > 1 {
        obstructions::check(root, &plan.changes)?;
    }
    Ok(plan)
}
