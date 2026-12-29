//! Compare two ordered series, pairing patches before comparing their metadata.
mod matching;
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
    summary: bool,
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
fn series(arg: &[u8]) -> Result<Vec<u8>> {
    // A message-search expression may itself contain two dots.
    let revision = arg.windows(3).position(|w| w == b"^{/").and_then(|at| arg.get(..at)).unwrap_or(arg);
    if revision.windows(2).any(|w| w == b"..") || arg.ends_with(b"^!") {
        return Ok(arg.to_vec());
    }
    if let Some(at) = arg.windows(2).rposition(|w| w == b"^-") {
        let (tip, suffix) = arg.split_at(at);
        let n = suffix.strip_prefix(b"^-").unwrap_or_default();
        if !tip.is_empty() && n.iter().all(u8::is_ascii_digit) && n != b"0" {
            let parent = if n.is_empty() { b"1".as_slice() } else { n };
            return Ok([tip, b"^", parent, b"..", tip].concat());
        }
    }
    Err(Error::invalid(format!("not a commit range: '{}'", String::from_utf8_lossy(arg))))
}
pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Settings {
        notes: crate::log::notes::Selection { enabled: Some(true), ..Default::default() },
        abbrev: None,
        factor: 60,
        context: 3,
        summary: false,
        left: true,
        right: true,
    };
    let mut names = Vec::new();
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            // Submodule display affects the outer diff only. The series reader
            // always requests short gitlink patches, independent of user config.
            b"--no-color" | b"--no-dual-color" | b"--submodule=short" | b"--submodule=log" => (),
            b"-s" | b"--no-patch" => opts.summary = true,
            b"--no-notes" => opts.notes = crate::log::notes::Selection { enabled: Some(false), ..Default::default() },
            b"--notes" => {
                opts.notes.enabled = Some(true);
                opts.notes.defaults = true;
            }
            _ if let Some(name) = arg.strip_prefix(b"--notes=") => opts.notes.add(name),
            b"--left-only" => opts.right = false,
            b"--right-only" => opts.left = false,
            b"--" if args.len() == 0 => break,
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
        [a, b] => (series(a)?, series(b)?),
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
}
fn read<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    range: &[u8],
    minimum: usize,
    notes: &mut [crate::log::notes::Source<H>],
) -> Result<Vec<Patch>> {
    let mut history = ranges::history(ctx, store)?;
    let mut selection = ranges::Range::default();
    selection.add(ctx, store, &mut history, range)?;
    let diff = LogDiff::parse(
        ctx,
        &["-p".into(), "--no-color".into(), "--default-prefix".into(), "--submodule=short".into()],
    )?;
    let mut opts = Options { reverse: true, ..Default::default() };
    opts.parents.max = Some(1);
    let mut walk = history.excluding(&selection.tips, &selection.negative, opts)?;
    let mut page = Page::default();
    let mut scratch = Vec::new();
    let mut series = Vec::new();
    let mut body = Vec::new();
    while walk.read_page(Need::Bodies, 128, &mut page)? {
        for (id, raw) in page.bodies() {
            let commit = Commit::<H>::parse(raw)?;
            if commit.encoding().is_some_and(|e| !e.eq_ignore_ascii_case(b"utf-8")) {
                return Err(Error::unsupported("range-diff encoding"));
            }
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
            let parent = commit.parents().next().map(|id| revision::tree(store, id, &mut scratch)).transpose()?;
            body.clear();
            diff.render(store, minimum, parent, commit.tree, &mut body)?;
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
        for (n, p) in [left, right].into_iter().enumerate() {
            if n == 1 {
                self.buf.extend_from_slice(&[b' ', sign, b' ']);
            }
            if let Some(p) = p {
                write!(self.buf, "{:>width$}:  ", p.number).map_err(output_error)?;
                self.buf.extend_from_slice(&p.id);
            } else {
                write!(self.buf, "{:>width$}:  ", "-").map_err(output_error)?;
                self.buf.extend_from_slice(&self.dashes);
            }
        }
        self.buf.push(b' ');
        self.buf.extend_from_slice(&item.title);
        self.buf.push(b'\n');
        if !self.settings.summary
            && sign == b'!'
            && let (Some(old), Some(new)) = (left, right)
        {
            let mut patch = Vec::new();
            self.workspace.unified(
                &old.full,
                &new.full,
                Unified { context: self.settings.context, ..Default::default() },
                &mut patch,
            )?;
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
                    self.buf.extend_from_slice(b"@@");
                    if !section.is_empty() {
                        self.buf.push(b' ');
                        self.buf.extend_from_slice(section);
                    }
                    self.buf.push(b'\n');
                } else {
                    self.buf.extend_from_slice(line);
                }
            }
        }
        Ok(())
    }
}
fn compare<H: HashKind>(ctx: &mut Context<'_>, a: &[u8], b: &[u8], settings: Settings) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let minimum = match settings.abbrev {
        None => revision::minimum(&ctx.repo.config, &store)?,
        Some(n) => n.clamp(4, H::LEN * 2),
    };
    let mut notes = settings.notes.resolve(ctx, &store)?;
    let mut left = read(ctx, &store, a, minimum, &mut notes)?;
    let mut right = read(ctx, &store, b, minimum, &mut notes)?;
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
    ctx.out.write_all(&out.buf).map_err(output_error)?;
    Ok(ExitStatus::Success)
}
