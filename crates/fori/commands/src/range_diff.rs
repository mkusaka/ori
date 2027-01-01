//! Compare two ordered series, pairing patches before comparing their metadata.
mod matching;
mod paint;
use crate::{Context, ExitStatus, apply, diff_tree::LogDiff, output_error, pretty::Person, ranges, revision};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_diff::text::{Unified, Workspace};
use fori_history::{Commit, Need, Options, Page};
use fori_odb::ObjectStore;
use std::{ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

struct Settings {
    notes: crate::log::notes::Selection,
    abbrev: Option<usize>,
    factor: usize,
    context: usize,
    whitespace: fori_diff::text::Whitespace,
    max_memory: Option<u64>,
    summary: bool,
    stat: bool,
    short: bool,
    patch: bool,
    words: bool,
    color: crate::colour::Palette,
    dual: bool,
    merges: bool,
    paths: Vec<OsString>,
    left: bool,
    right: bool,
}
struct Patch {
    number: usize,
    id: Vec<u8>,
    title: Vec<u8>,
    full: Vec<u8>,
    offset: usize,
    lines: usize,
    pair: Option<usize>,
    shown: bool,
}
impl Patch {
    fn diff(&self) -> &[u8] {
        self.full.get(self.offset..).unwrap_or_default()
    }
}
fn span(base: &[u8], tip: &[u8]) -> Vec<u8> {
    [base, b"..", tip].concat()
}
fn series(arg: &[u8]) -> Option<Vec<u8>> {
    // A message-search expression may itself contain two dots.
    let revision = arg.windows(3).position(|w| w == b"^{/").and_then(|at| arg.get(..at)).unwrap_or(arg);
    if revision.windows(2).any(|w| w == b"..") || arg.ends_with(b"^!") {
        return Some(arg.to_vec());
    }
    if let Some(at) = arg.windows(2).rposition(|w| w == b"^-") {
        let (tip, suffix) = arg.split_at(at);
        let n = suffix.strip_prefix(b"^-").unwrap_or_default();
        if !tip.is_empty() && n.iter().all(u8::is_ascii_digit) && n != b"0" {
            let parent = if n.is_empty() { b"1".as_slice() } else { n };
            return Some([tip, b"^", parent, b"..", tip].concat());
        }
    }
    None
}
pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Settings {
        notes: crate::log::notes::Selection { enabled: Some(true), ..Default::default() },
        abbrev: None,
        factor: 60,
        context: 3,
        whitespace: Default::default(),
        max_memory: None,
        summary: false,
        stat: false,
        short: false,
        patch: false,
        words: false,
        color: ctx.colour("diff")?,
        dual: true,
        merges: false,
        paths: Vec::new(),
        left: true,
        right: true,
    };
    let mut names = Vec::new();
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            // Submodule display affects the outer diff only. The series reader
            // always requests short gitlink patches, independent of user config.
            b"--submodule=short" | b"--submodule=log" => (),
            b"--no-color" | b"--color=never" => opts.color = opts.color.force(false),
            b"--color" | b"--color=always" => opts.color = opts.color.force(true),
            b"--color=auto" => opts.color = opts.color.auto(),
            b"--dual-color" | b"--no-dual-color" => opts.dual = arg == b"--dual-color",
            b"--stat" => opts.stat = true,
            b"--shortstat" => opts.short = true,
            b"-p" | b"--patch" => opts.patch = true,
            b"--word-diff" => opts.words = true,
            b"--word-diff=none" => opts.words = false,
            b"--diff-merges=1" | b"--diff-merges=first-parent" => opts.merges = true,
            b"--diff-merges=off" => opts.merges = false,
            b"-s" | b"--no-patch" => opts.summary = true,
            b"-w" | b"--ignore-all-space" => opts.whitespace = fori_diff::text::Whitespace::IgnoreAll,
            _ if let Some(n) = arg.strip_prefix(b"--max-memory=") => {
                opts.max_memory = Some(fori_repo::config_unsigned(n)?);
            }
            b"--no-notes" => opts.notes = crate::log::notes::Selection { enabled: Some(false), ..Default::default() },
            b"--notes" => {
                opts.notes.enabled = Some(true);
                opts.notes.defaults = true;
            }
            _ if let Some(name) = arg.strip_prefix(b"--notes=") => opts.notes.add(name),
            b"--left-only" => opts.right = false,
            b"--right-only" => opts.left = false,
            b"--" => {
                opts.paths.extend(args.map(|s| std::ffi::OsStr::from_bytes(s).to_owned()));
                break;
            }
            b"--no-abbrev" => opts.abbrev = Some(usize::MAX),
            b"--creation-factor" => opts.factor = revision::number(args.next().unwrap_or_default())?,
            _ if let Some(n) = arg.strip_prefix(b"--creation-factor=") => opts.factor = revision::number(n)?,
            _ if let Some(n) = arg.strip_prefix(b"--abbrev=") => opts.abbrev = Some(revision::number(n)?),
            _ if let Some(n) = arg.strip_prefix(b"-U").or_else(|| arg.strip_prefix(b"--unified=")) => {
                opts.context = revision::number(n)?.min(i32::MAX as usize)
            }
            [b'-', ..] => return Err(Error::unsupported("range-diff option")),
            _ => names.push(arg),
        }
    }
    if !opts.left && !opts.right {
        return Err(Error::invalid("options '--left-only' and '--right-only' cannot be used together"));
    }
    let (a, b) = match names.as_slice() {
        [base, first, second] => (span(base, first), span(base, second)),
        [a, b] => {
            let required = |arg: &[u8]| {
                series(arg)
                    .ok_or_else(|| Error::invalid(format!("not a commit range: '{}'", String::from_utf8_lossy(arg))))
            };
            (required(a)?, required(b)?)
        }
        [both] if let Some(i) = both.windows(3).position(|s| s == b"...") => {
            let (a, b) = both.split_at(i);
            let b = b.strip_prefix(b"...").unwrap_or_default();
            (span(b, a), span(a, b))
        }
        _ => return Ok(ExitStatus::Usage),
    };
    match ctx.repo.layout.format {
        Format::Sha1 => compare::<Sha1>(ctx, &a, &b, opts),
        Format::Sha256 => compare::<Sha256>(ctx, &a, &b, opts),
    }
    .and_then(|data| {
        ctx.out.write_all(&data).map_err(output_error)?;
        Ok(ExitStatus::Success)
    })
}

pub(crate) fn commentary<H: HashKind>(
    ctx: &Context<'_>,
    prior: &[u8],
    base: Option<fori_core::Id<H>>,
    tip: &[u8],
    notes: &crate::log::notes::Selection,
    factor: usize,
) -> Result<Vec<u8>> {
    let previous = series(prior);
    let b = if let Some(base) = base {
        span(base.hex().as_bytes(), tip)
    } else if previous.is_some() {
        return Err(Error::invalid("failed to infer range-diff origin of current series"));
    } else {
        eprintln!("warning: using '{}' as range-diff origin of current series", String::from_utf8_lossy(prior));
        span(prior, tip)
    };
    let a = previous.unwrap_or_else(|| span(tip, prior));
    let settings = Settings {
        notes: crate::log::notes::Selection {
            enabled: notes.enabled,
            defaults: notes.defaults,
            extra: notes.extra.clone(),
        },
        abbrev: None,
        // Rerolls describe the same series, so prefer pairing changed patches.
        factor,
        context: 3,
        whitespace: Default::default(),
        max_memory: None,
        summary: false,
        stat: false,
        short: false,
        patch: false,
        words: false,
        color: Default::default(),
        dual: false,
        merges: false,
        paths: Vec::new(),
        left: true,
        right: true,
    };
    compare::<H>(ctx, &a, &b, settings)
}
fn read<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    selection: &ranges::Range<H>,
    minimum: usize,
    notes: &mut [crate::log::notes::Source<H>],
    settings: &Settings,
    history: &mut fori_history::History<'_, H>,
) -> Result<Vec<Patch>> {
    let mut flags =
        vec!["-p".into(), "--no-color".into(), "--default-prefix".into(), "--submodule=short".into(), "--".into()];
    flags.extend_from_slice(&settings.paths);
    let diff = LogDiff::parse(ctx, &flags)?.with_blob_replacements(ctx)?;
    // As range-diff.c asks of `log`: `--reverse --date-order`.
    let mut opts = Options { reverse: true, order: fori_history::Order::Date, ..Default::default() };
    if !settings.merges {
        opts.parents.max = Some(1);
    }
    let mut walk = history.excluding(&selection.tips, &selection.negative, opts)?;
    let trees = crate::show::Trees::new(store);
    let mut page = Page::default();
    let mut scratch = Vec::new();
    let output = crate::log::Encoding::configured(&ctx.repo.config)?;
    let mut converted = Vec::new();
    let mut series = Vec::new();
    let mut body = Vec::new();
    while walk.read_page(Need::Bodies, 128, &mut page)? {
        for (id, raw) in page.bodies() {
            let raw = output.convert(Commit::<H>::parse(raw)?.encoding(), raw, &mut converted)?;
            let commit = Commit::<H>::parse(raw)?;
            let author = Person::parse(raw, b"author ");
            let mut full = b" ## Metadata ##\nAuthor: ".to_vec();
            full.extend_from_slice(author.name);
            full.extend_from_slice(b" <");
            full.extend_from_slice(author.email);
            full.extend_from_slice(b">\n\n ## Commit message ##\n");
            let mut title = Vec::new();
            let mut subject = true;
            for line in commit.message().split_inclusive(|&b| b == b'\n') {
                let line = line.trim_ascii_end();
                if line.is_empty() {
                    subject = false;
                } else {
                    full.extend_from_slice(b"    ");
                    if subject {
                        if !title.is_empty() {
                            title.push(b' ');
                        }
                        title.extend_from_slice(line);
                    }
                }
                full.extend_from_slice(line);
                full.push(b'\n');
            }
            for source in notes.iter_mut() {
                source.range_section(store, id, &mut scratch, &mut full)?;
            }
            let parent = crate::patch_id::parent_tree(store, walk.overrides(), id, &commit, &mut scratch)?;
            body.clear();
            diff.render_follow(None, &trees, minimum, (parent, commit.tree), &mut body, None)?;
            if body.is_empty() && !settings.paths.is_empty() {
                continue;
            }
            if !body.is_empty() {
                full.push(b'\n');
            }
            let offset = if body.is_empty() { 0 } else { full.len() };
            apply::range_body(&body, &mut full)?;
            let lines = full.get(offset..).unwrap_or_default().iter().filter(|&&b| b == b'\n').count();
            let hex = id.hex();
            let id = revision::abbreviated(store, id, &hex, minimum)?.to_vec();
            series.push(Patch { number: series.len() + 1, id, title, full, offset, lines, pair: None, shown: false });
        }
    }
    Ok(series)
}
struct Output {
    settings: Settings,
    workspace: Workspace,
    buf: Vec<u8>,
    width: usize,
    dashes: Vec<u8>,
}
impl Output {
    fn show(&mut self, left: Option<&Patch>, right: Option<&Patch>) -> Result<()> {
        let Some(item) = left.or(right) else { return Ok(()) };
        if self.dashes.is_empty() {
            self.dashes.resize(item.id.len(), b'-');
        }
        let sign = match (left, right) {
            (None, _) => b'>',
            (_, None) => b'<',
            (Some(a), Some(b)) if a.full == b.full => b'=',
            _ => b'!',
        };
        let width = self.width;
        let p = &self.settings.color;
        let red = p.slot("old", b"\x1b[31m");
        let green = p.slot("new", b"\x1b[32m");
        let yellow = p.slot("commit", b"\x1b[33m");
        let reset = p.reset();
        self.buf.extend_from_slice(match sign {
            b'!' | b'<' => red,
            b'>' => green,
            _ => yellow,
        });
        for (n, p) in [left, right].into_iter().enumerate() {
            if n == 1 {
                self.buf.push(b' ');
                if sign == b'!' {
                    self.buf.extend_from_slice(reset);
                    self.buf.extend_from_slice(yellow);
                }
                self.buf.push(sign);
                if sign == b'!' {
                    self.buf.extend_from_slice(reset);
                    self.buf.extend_from_slice(green);
                }
                self.buf.push(b' ');
            }
            if let Some(p) = p {
                write!(self.buf, "{:>width$}:  ", p.number).map_err(output_error)?;
                self.buf.extend_from_slice(&p.id);
            } else {
                write!(self.buf, "{:>width$}:  ", "-").map_err(output_error)?;
                self.buf.extend_from_slice(&self.dashes);
            }
        }
        if sign == b'!' {
            self.buf.extend_from_slice(reset);
            self.buf.extend_from_slice(yellow);
        }
        self.buf.push(b' ');
        self.buf.extend_from_slice(&item.title);
        self.buf.extend_from_slice(reset);
        self.buf.push(b'\n');
        if !self.settings.summary
            && sign == b'!'
            && let (Some(old), Some(new)) = (left, right)
        {
            if self.settings.words && (!self.settings.stat && !self.settings.short || self.settings.patch) {
                return Err(Error::unsupported("range-diff word rendering for a changed patch"));
            }
            let mut patch = Vec::new();
            let stat = self.workspace.unified(
                &old.full,
                &new.full,
                Unified {
                    context: self.settings.context,
                    diff: fori_diff::text::Options { whitespace: self.settings.whitespace, ..Default::default() },
                    ..Default::default()
                },
                &mut patch,
            )?;
            if self.settings.stat || self.settings.short {
                paint::stat(&mut self.buf, stat, p, self.settings.short)?;
                if !self.settings.patch {
                    return Ok(());
                }
                self.buf.push(b'\n');
            }
            let mut source = old.full.split(|&b| b == b'\n').enumerate().peekable();
            let mut section = b"".as_slice();
            for line in patch.split_inclusive(|&b| b == b'\n') {
                self.buf.extend_from_slice(b"    ");
                if let Some(header) = line.strip_prefix(b"@@ -") {
                    let digits = header.split(|&b| b == b',' || b == b' ').next().unwrap_or_default();
                    let start = revision::number(digits)?.saturating_sub(1);
                    while let Some((_, text)) = source.next_if(|(i, _)| *i < start) {
                        if let Some(s) = text
                            .strip_prefix(b" ## ")
                            .and_then(|s| s.strip_suffix(b" ##"))
                            .or_else(|| text.strip_prefix(b"@@ "))
                        {
                            section = s;
                        }
                    }
                    if p.enabled() && self.settings.dual {
                        self.buf.extend_from_slice(b"\x1b[7m");
                    }
                    self.buf.extend_from_slice(p.slot("frag", b"\x1b[36m"));
                    self.buf.extend_from_slice(b"@@");
                    self.buf.extend_from_slice(reset);
                    if !section.is_empty() {
                        self.buf.push(b' ');
                        self.buf.extend_from_slice(reset);
                        self.buf.extend_from_slice(p.slot("func", b""));
                        self.buf.extend_from_slice(section);
                        self.buf.extend_from_slice(reset);
                    }
                    self.buf.push(b'\n');
                } else {
                    paint::line(&mut self.buf, p, self.settings.dual, line);
                }
            }
        }
        Ok(())
    }
}
fn compare<H: HashKind>(ctx: &Context<'_>, a: &[u8], b: &[u8], settings: Settings) -> Result<Vec<u8>> {
    let store = ctx.objects::<H>()?;
    let minimum = match settings.abbrev {
        None => revision::minimum(&ctx.repo.config, &store)?,
        Some(n) => n.clamp(4, H::LEN * 2),
    };
    let mut notes = settings.notes.resolve(ctx, &store)?;
    // Resolve both ranges before starting the two independent patch walks.
    let [mut first, mut second] = [ranges::Range::default(), ranges::Range::default()];
    let mut history = ranges::history(ctx, &store)?;
    first.add(ctx, &store, &mut history, a)?;
    second.add(ctx, &store, &mut history, b)?;
    // The two ranges usually share most of their excluded ancestry.
    let mut left = read(ctx, &store, &first, minimum, &mut notes, &settings, &mut history)?;
    let mut right = read(ctx, &store, &second, minimum, &mut notes, &settings, &mut history)?;
    let series = left.len().saturating_add(right.len()) as u64;
    if settings.max_memory.is_some_and(|limit| series.saturating_mul(series).saturating_mul(4) >= limit) {
        return Err(Error::unsupported("range-diff cost matrix exceeds --max-memory"));
    }
    matching::pair(&mut left, &mut right, settings.factor)?;
    let width = (left.len().max(right.len()) + 1).to_string().len();
    let mut out = Output { settings, width, buf: Vec::new(), workspace: Workspace::default(), dashes: Vec::new() };
    let mut cursor = 0;
    for current in right.iter().map(Some).chain(std::iter::once(None)) {
        while let Some(old) = left.get(cursor) {
            if !old.shown {
                if old.pair.is_some() {
                    break;
                }
                if out.settings.left {
                    out.show(Some(old), None)?;
                }
            }
            cursor += 1;
        }
        let Some(new) = current else { break };
        if let Some(i) = new.pair {
            let old = left.get_mut(i).ok_or_else(|| Error::invalid("invalid patch correspondence"))?;
            out.show(Some(old), Some(new))?;
            old.shown = true;
        } else if out.settings.right {
            out.show(None, Some(new))?;
        }
    }
    Ok(out.buf)
}
