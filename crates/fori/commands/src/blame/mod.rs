mod colour;
mod copies;
mod ignore;
mod render;
mod spans;
mod trace;
pub(crate) use trace::lookup;
pub(crate) mod usage;

use crate::{Context, ExitStatus, output_error, ranges, revision::number, stage::Snapshot};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, RepoPath, Result, Sha1, Sha256};
use fori_odb::ObjectStore;
use fori_work::Cleaner;
use spans::Span;
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;

#[derive(Clone, Copy, Default, Eq, Ord, PartialEq, PartialOrd)]
enum Mode {
    #[default]
    Normal,
    Porcelain,
    Line,
    Incremental,
}

#[derive(Default)]
struct Options {
    first: bool,
    reverse: bool,
    ignore: Vec<Vec<u8>>,
    ignore_files: Vec<OsString>,
    move_score: Option<usize>,
    copy_score: Option<usize>,
    copy_level: usize,
    whitespace: bool,
    diff_options: fori_diff::text::Options<'static>,
    email: bool,
    filename: bool,
    source_number: bool,
    score_debug: bool,
    show_stats: bool,
    silent: bool,
    progress: Option<bool>,
    long: bool,
    abbrev: Option<usize>,
    colours: colour::Colours,
    drivers: Option<Box<crate::diff_tree::drivers::Drivers>>,
    raw: bool,
    date: Vec<u8>,
    mode: Mode,
    encoding: Option<crate::log::Encoding>,
    revision: Option<Vec<u8>>,
    exclude: Option<Vec<u8>>,
    contents: Option<OsString>,
    since: Option<u64>,
    show_root: bool,
    blank_boundary: bool,
    mark_ignored: bool,
    mark_unblamable: bool,
    annotate: bool,
    path: Vec<u8>,
    ranges: Vec<Vec<u8>>,
}

impl Options {
    fn parse<H: HashKind>(
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        args: &[OsString],
    ) -> Result<Option<(Self, Option<Id<H>>)>> {
        let mut opts = Self {
            email: ctx.repo.config.boolean("blame.showemail", false)?,
            date: ctx.repo.config.get("blame.date").unwrap_or(b"iso").to_vec(),
            show_root: ctx.repo.config.boolean("blame.showroot", false)?,
            blank_boundary: ctx.repo.config.boolean("blame.blankboundary", false)?,
            mark_ignored: ctx.repo.config.boolean("blame.markignoredlines", false)?,
            mark_unblamable: ctx.repo.config.boolean("blame.markunblamablelines", false)?,
            ..Default::default()
        };
        if ctx.repo.config.raw("color.blame.highlightrecent") == Some(None) {
            return Err(Error::invalid("missing value for 'color.blame.highlightrecent'"));
        }
        opts.diff_options.indent_heuristic = ctx.repo.config.boolean("diff.indentheuristic", true)?;
        if let Some(value) = ctx.repo.config.get("diff.algorithm") {
            opts.algorithm(value)?;
        }
        let mut args = args.iter();
        let mut encoding = ctx
            .repo
            .config
            .get("i18n.logoutputencoding")
            .or_else(|| ctx.repo.config.get("i18n.commitencoding"))
            .unwrap_or(b"UTF-8");
        let mut words = Vec::new();
        let mut selection = colour::Selection::default();
        let mut textconv = true;
        let mut separator = None;
        while let Some(arg) = args.next() {
            match arg.as_bytes() {
                b"--" => {
                    separator = Some(words.len());
                    words.extend(args.map(|arg| arg.as_bytes()));
                    break;
                }
                b"--first-parent" => opts.first = true,
                b"--no-abbrev" => opts.abbrev = Some(usize::MAX),
                value if value.starts_with(b"--abbrev=") => {
                    let n = number(value.strip_prefix(b"--abbrev=").unwrap_or_default())?;
                    opts.abbrev = Some(if n == 0 { usize::MAX } else { n.max(4) });
                }
                b"--color-lines" => selection.repeated = true,
                b"--no-color-lines" => selection.repeated = false,
                b"--color-by-age" => selection.recent = true,
                b"--no-color-by-age" => selection.recent = false,
                b"--indent-heuristic" => opts.diff_options.indent_heuristic = true,
                b"--no-indent-heuristic" => opts.diff_options.indent_heuristic = false,
                b"--minimal" => opts.diff_options.minimal = true,
                b"--diff-algorithm" => {
                    opts.algorithm(args.next().ok_or_else(|| Error::invalid("missing diff algorithm"))?.as_bytes())?
                }
                value if value.starts_with(b"--diff-algorithm=") => {
                    opts.algorithm(value.strip_prefix(b"--diff-algorithm=").unwrap_or_default())?
                }
                b"--reverse" => opts.reverse = true,
                b"--root" => opts.show_root = true,
                b"--no-root" => opts.show_root = false,
                b"--no-ignore-revs-file" => opts.ignore_files.push(OsString::new()),
                b"--ignore-rev" => opts
                    .ignore
                    .push(args.next().ok_or_else(|| Error::invalid("missing ignored revision"))?.as_bytes().to_vec()),
                b"--ignore-revs-file" => opts
                    .ignore_files
                    .push(args.next().ok_or_else(|| Error::invalid("missing ignored revisions file"))?.clone()),
                bytes if bytes.starts_with(b"--ignore-rev=") => {
                    opts.ignore.push(bytes.strip_prefix(b"--ignore-rev=").unwrap_or_default().to_vec())
                }
                bytes if bytes.starts_with(b"--ignore-revs-file=") => opts.ignore_files.push(
                    std::ffi::OsStr::from_bytes(bytes.strip_prefix(b"--ignore-revs-file=").unwrap_or_default())
                        .to_owned(),
                ),
                b"--contents" => {
                    opts.contents = Some(args.next().ok_or_else(|| Error::invalid("missing contents path"))?.clone())
                }
                bytes if bytes.starts_with(b"--contents=") => {
                    let value = bytes.strip_prefix(b"--contents=").unwrap_or_default();
                    opts.contents = Some(std::ffi::OsStr::from_bytes(value).to_owned());
                }
                b"--date" => {
                    opts.date = args.next().ok_or_else(|| Error::invalid("missing date format"))?.as_bytes().to_vec()
                }
                value if let Some(mode) = value.strip_prefix(b"--date=") => opts.date = mode.to_vec(),
                b"--since" => {
                    let value = args.next().ok_or_else(|| Error::invalid("missing since date"))?;
                    opts.since = Some(since(value.as_bytes())?);
                }
                bytes if bytes.starts_with(b"--since=") => {
                    let value = bytes.strip_prefix(b"--since=").unwrap_or_default();
                    opts.since = Some(since(value)?);
                }
                b"--textconv" => textconv = true,
                b"--no-textconv" => textconv = false,
                b"--progress" => opts.progress = Some(true),
                b"--no-progress" => opts.progress = Some(false),
                b"--porcelain" => opts.mode = opts.mode.max(Mode::Porcelain),
                b"--line-porcelain" => opts.mode = opts.mode.max(Mode::Line),
                b"--incremental" => opts.mode = Mode::Incremental,
                b"--encoding" => encoding = args.next().ok_or_else(|| Error::invalid("missing encoding"))?.as_bytes(),
                value if value.starts_with(b"--encoding=") => {
                    encoding = value.strip_prefix(b"--encoding=").unwrap_or_default();
                }
                b"--show-email" => opts.email = true,
                b"--no-show-email" => opts.email = false,
                b"--show-number" | b"--no-show-number" => opts.source_number = arg == "--show-number",
                b"--score-debug" | b"--no-score-debug" => opts.score_debug = arg == "--score-debug",
                b"--show-stats" | b"--no-show-stats" => opts.show_stats = arg == "--show-stats",
                bytes if bytes.starts_with(b"-M") || bytes.starts_with(b"-C") => {
                    let mut rest = bytes.strip_prefix(b"-").unwrap_or_default();
                    while let Some((&key, tail)) = rest.split_first() {
                        let threshold = if tail.is_empty() || matches!(tail.first(), Some(b'M' | b'C')) {
                            None
                        } else {
                            Some(number(tail)?).filter(|&n| n != 0)
                        };
                        match key {
                            b'M' => opts.move_score = Some(threshold.unwrap_or(20)),
                            b'C' => {
                                opts.move_score.get_or_insert(20);
                                opts.copy_level = opts.copy_level.saturating_add(1);
                                opts.copy_score = Some(threshold.unwrap_or(40));
                            }
                            _ => return Err(Error::unsupported("blame move option")),
                        }
                        if tail.first().is_some_and(u8::is_ascii_digit) {
                            break;
                        }
                        rest = tail;
                    }
                }
                b"-L" => opts
                    .ranges
                    .push(args.next().ok_or_else(|| Error::invalid("missing line range"))?.as_bytes().to_vec()),
                bytes if bytes.starts_with(b"-L") => opts.ranges.push(bytes.get(2..).unwrap_or_default().to_vec()),
                bytes if bytes.starts_with(b"-") => {
                    for key in bytes.iter().skip(1) {
                        match key {
                            b'b' => opts.blank_boundary = true,
                            b'c' => opts.annotate = true,
                            b'w' => opts.whitespace = true,
                            b'e' => opts.email = true,
                            b'f' => opts.filename = true,
                            b'n' => opts.source_number = true,
                            b's' => opts.silent = true,
                            b't' => opts.raw = true,
                            b'l' => opts.long = true,
                            b'p' => opts.mode = opts.mode.max(Mode::Porcelain),
                            _ => return Err(Error::unsupported("blame option")),
                        }
                    }
                }
                bytes => words.push(bytes),
            }
        }
        opts.show_stats &= opts.mode != Mode::Incremental;
        if opts.show_stats && (opts.move_score.is_some() || opts.copy_score.is_some()) {
            return Err(Error::unsupported("blame work statistics with copy or move detection"));
        }
        opts.score_debug &= opts.mode == Mode::Normal && !opts.annotate;
        if opts.progress == Some(true) && opts.mode != Mode::Normal {
            return Err(Error::invalid("--progress can't be used with --incremental or porcelain formats"));
        }
        // Blame, like annotate, accepts the older path-first spelling.
        let mut resolved = None;
        if let [_, last] = words.as_slice() {
            if separator == Some(0) {
                words.reverse();
            } else if separator.is_none()
                && let Ok(id) = ranges::display_commit(ctx, store, last)
            {
                resolved = Some(id);
                words.reverse();
            }
        }
        let path = match words.as_slice() {
            [] => return Ok(None),
            [revision, path] => {
                if let Some(lower) = revision.strip_prefix(b"^").filter(|_| !opts.reverse) {
                    // A negative tip alone still blames the working file, not HEAD.
                    opts.exclude = Some(lower.to_vec());
                } else {
                    opts.revision = Some(revision.to_vec());
                }
                *path
            }
            [path] => *path,
            _ => return Err(Error::unsupported("blame revision range")),
        };
        if opts.revision.is_none() && ctx.repo.layout.worktree.is_none() && opts.contents.is_none() && !opts.reverse {
            opts.revision = Some(b"HEAD".to_vec());
        }
        if opts.contents.is_some() && opts.reverse {
            // Diagnostic from Git blame.c:setup_scoreboard.
            return Err(Error::invalid("--contents and --reverse do not blend well."));
        }
        if path.starts_with(b"/") {
            return Err(Error::unsupported("absolute blame path"));
        }
        if !opts.annotate && opts.mode == Mode::Normal {
            opts.colours = selection.resolve(&ctx.repo.config)?;
        }
        opts.path = crate::revision::prefix_path(&ctx.repo.layout.prefix, path)?;
        RepoPath::new(&opts.path)?;
        if !encoding.eq_ignore_ascii_case(b"none") {
            opts.encoding = Some(crate::log::Encoding::parse(encoding)?);
        }
        if textconv && ctx.repo.config.entries().any(|(_, k, _)| k.starts_with(b"diff.") && k.ends_with(b".textconv")) {
            // The driver can have external effects. Decline unsupported combinations before starting it.
            if opts.contents.is_some() || !opts.ranges.is_empty() || ctx.repo.layout.worktree.is_none() {
                return Err(Error::unsupported("blame textconv with ranges, external input or bare repository"));
            }
            opts.drivers =
                crate::diff_tree::drivers::Drivers::build(Some(ctx), &ctx.repo.config, ctx.root()?, false, true)?;
        }
        Ok(Some((opts, resolved)))
    }

    fn convert<H: HashKind>(&self, path: &[u8], data: &mut Vec<u8>, mode: u32, id: Id<H>) -> Result<()> {
        if let Some(drivers) = &self.drivers {
            drivers.convert_for_display(path, data, mode, Some(id.hex().as_bytes()))?;
        }
        Ok(())
    }

    fn algorithm(&mut self, name: &[u8]) -> Result<()> {
        use fori_diff::text::Algorithm;
        self.diff_options.minimal = name.eq_ignore_ascii_case(b"minimal");
        self.diff_options.algorithm = match name.to_ascii_lowercase().as_slice() {
            b"default" | b"myers" | b"minimal" => Algorithm::Myers,
            b"patience" => Algorithm::Patience(&[]),
            b"histogram" => Algorithm::Histogram,
            _ => return Err(Error::invalid("unknown diff algorithm")),
        };
        Ok(())
    }

    fn diff(&self) -> fori_diff::text::Options<'static> {
        use fori_diff::text::{Options, Whitespace};
        Options {
            whitespace: if self.whitespace { Whitespace::IgnoreAll } else { Whitespace::Exact },
            ..self.diff_options
        }
    }

    fn selected(&self, data: &[u8], mut finder: Option<fori_diff::text::Finder<'_>>) -> Result<Vec<Span>> {
        let total = memchr::memchr_iter(b'\n', data)
            .count()
            .saturating_add(usize::from(!data.is_empty() && !data.ends_with(b"\n")));
        if self.ranges.is_empty() {
            return Ok(vec![Span { final_line: 0, source: 0..total, ..Span::default() }]);
        }
        let mut spans = Vec::new();
        let mut anchor = 0;
        for range in &self.ranges {
            let range = if let Some(rest) = range.strip_prefix(b"^") {
                anchor = 0;
                rest
            } else {
                range.as_slice()
            };
            if let Some(pattern) = range.strip_prefix(b":") {
                let driver = finder.as_mut().ok_or_else(|| Error::invalid("missing blame function driver"))?;
                let start = find_line(data, pattern, anchor, Some(driver))?;
                let end = find_function_end(data, start, driver);
                spans.push(Span { final_line: start, source: start..end, ..Span::default() });
                anchor = end;
                continue;
            }
            let (a, b) = fields(range)?;
            let mut start = if a.is_empty() {
                0
            } else if let Some(p) = delimited(a) {
                find_line(data, p, anchor, None)?
            } else {
                number(a)?.checked_sub(1).ok_or_else(|| Error::invalid("zero blame line"))?
            };
            let end = if b.is_empty() {
                total
            } else if let Some(p) = delimited(b) {
                find_line(data, p, start.saturating_add(1), None)?.saturating_add(1)
            } else if let Some(length) = b.strip_prefix(b"-") {
                let end = start.saturating_add(1);
                start = end.saturating_sub(number(length)?);
                end
            } else if let Some(length) = b.strip_prefix(b"+") {
                start.saturating_add(number(length)?)
            } else {
                let last = number(b)?.checked_sub(1).ok_or_else(|| Error::invalid("zero blame line"))?;
                let end = start.max(last).saturating_add(1);
                start = start.min(last);
                end
            };
            if start >= total {
                let path = String::from_utf8_lossy(&self.path);
                let unit = if total == 1 { "line" } else { "lines" };
                return Err(Error::invalid(format!("file {path} has only {total} {unit}")));
            }
            if end <= start {
                return Err(Error::invalid("blame range outside file"));
            }
            anchor = end.min(total);
            spans.push(Span { final_line: start, source: start..anchor, ..Span::default() });
        }
        spans.sort_unstable_by_key(|span| span.final_line);
        spans.dedup_by(|right, left| {
            if right.source.start > left.source.end {
                return false;
            }
            left.source.end = left.source.end.max(right.source.end);
            true
        });
        Ok(spans)
    }
}

use crate::rev_list::time as since;

fn fields(range: &[u8]) -> Result<(&[u8], &[u8])> {
    // A comma inside the first /pattern/ is not a range separator.
    let mut pattern = range.starts_with(b"/");
    let mut escape = false;
    for (i, &c) in range.iter().enumerate() {
        if pattern {
            if !escape && i != 0 && c == b'/' {
                pattern = false;
            }
            escape = !escape && c == b'\\';
        } else if c == b',' {
            let (left, rest) = range.split_at(i);
            return Ok((left, rest.strip_prefix(b",").unwrap_or_default()));
        }
    }
    if pattern {
        return Err(Error::invalid("line range argument not 'start,end:file': unfinished pattern"));
    }
    Ok((range, b""))
}

fn delimited(bytes: &[u8]) -> Option<&[u8]> {
    bytes.strip_prefix(b"/")?.strip_suffix(b"/")
}

fn find_function_end(data: &[u8], start: usize, driver: &mut fori_diff::text::Finder<'_>) -> usize {
    let mut end = start.saturating_add(1);
    for line in data.split_inclusive(|&b| b == b'\n').skip(end) {
        if driver.find(line).is_some() {
            break;
        }
        end = end.saturating_add(1);
    }
    end
}

fn find_line(
    data: &[u8],
    pattern: &[u8],
    anchor: usize,
    mut header: Option<&mut fori_diff::text::Finder<'_>>,
) -> Result<usize> {
    let matches = crate::grep::basic(pattern)?;
    for (i, line) in data.split_inclusive(|&b| b == b'\n').enumerate().skip(anchor) {
        if matches(line.strip_suffix(b"\n").unwrap_or(line))? && header.as_mut().is_none_or(|f| f.find(line).is_some())
        {
            return Ok(i);
        }
    }
    Err(Error::invalid("no match for line range pattern"))
}

fn contents(ctx: &Context<'_>, source: &std::ffi::OsStr) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut data = Vec::new();
    if source == "-" {
        std::io::stdin().lock().read_to_end(&mut data).map_err(|e| Error::io("read", "stdin", e))?;
    } else {
        use rustix::fs::{Mode, OFlags, open};
        let path = ctx.cwd.join(source);
        let fd = open(&path, OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty()).map_err(|e| {
            if e == rustix::io::Errno::NOENT {
                Error::invalid(format!("Cannot stat '{}': No such file or directory", source.to_string_lossy()))
            } else {
                Error::io("open", &path, e.into())
            }
        })?;
        let file = std::fs::File::from(fd);
        let stat = file.metadata().map_err(|e| Error::io("stat", &path, e))?;
        if !stat.is_file() {
            return Err(Error::invalid(format!("unsupported file type {}", source.to_string_lossy())));
        }
        file.take(stat.len().saturating_add(1)).read_to_end(&mut data).map_err(|e| Error::io("read", &path, e))?;
        if data.len() as u64 != stat.len() {
            return Err(Error::invalid("blame input changed during read"));
        }
    }
    Ok(data)
}

fn worktree<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, opts: &Options) -> Result<Vec<u8>> {
    let path = opts.path.as_slice();
    if let Some(source) = &opts.contents
        && ctx.repo.layout.worktree.is_none()
    {
        return contents(ctx, source);
    }
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let mut cleaner = Cleaner::with_blobs(&ctx.repo, &base.index, |id: &Id<H>, data| {
        if store.read(id, data)? != ObjectKind::Blob {
            return Err(Error::corrupt("expected attribute blob"));
        }
        Ok(())
    })?;
    if let Some(source) = &opts.contents {
        let mut bytes = contents(ctx, source)?;
        // Git blame.c:fake_working_tree_commit converts the target, not the input filename.
        cleaner.convert_indexed_if(path, &mut bytes, |attrs| {
            if let fori_repo::Attribute::Value(name) = attrs.get(b"filter")
                && let Some(driver) = ctx.repo.policies()?.conversion.driver(name)
                && (driver.clean.is_some() || driver.process.is_some() || driver.required)
            {
                return Err(Error::unsupported("blame worktree filter"));
            }
            Ok(true)
        })?;
        return Ok(bytes);
    }
    // Diagnostic from Git blame.c:fake_working_tree_commit.
    let stat = cleaner.stat(path)?.ok_or_else(|| {
        Error::invalid(format!("Cannot lstat '{}': No such file or directory", String::from_utf8_lossy(path)))
    })?;
    // A clean filter can publish effects even in a read-only command. Do not
    // run one until every later stage can finish without a refusal.
    if matches!(cleaner.attributes(path, false)?.get(b"filter"), fori_repo::Attribute::Value(_)) {
        return Err(Error::unsupported("blame worktree filter"));
    }
    let mut bytes = Vec::new();
    if let Some(drivers) = &opts.drivers
        && drivers.convert_for_display(path, &mut bytes, stat.mode, None)?
    {
        cleaner.convert_input(path, &mut bytes)?;
    } else {
        cleaner.read(path, &stat, &mut bytes)?;
    }
    Ok(bytes)
}

pub(crate) fn line_ranges<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    path: &[u8],
    ranges: Vec<Vec<u8>>,
    data: &[u8],
) -> Result<Vec<std::ops::Range<usize>>> {
    let opts = Options { path: path.to_vec(), ranges, ..Default::default() };
    Ok(select(ctx, store, &opts, data)?.into_iter().map(|s| s.source).collect())
}

fn select<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, opts: &Options, data: &[u8]) -> Result<Vec<Span>> {
    let mut drivers = fori_diff::text::Drivers::default();
    let finder = if opts.ranges.iter().any(|r| r.starts_with(b":") || r.starts_with(b"^:")) {
        let index = Snapshot::<H>::read_for_diff(&ctx.repo.layout.index_file)?.index;
        let mut attrs = Cleaner::with_blobs(&ctx.repo, &index, |id: &Id<H>, data| {
            if store.read(id, data)? != ObjectKind::Blob {
                return Err(Error::corrupt("expected attribute blob"));
            }
            Ok(())
        })?;
        let driver = match attrs.checkout_attributes(&opts.path)?.get(b"diff") {
            fori_repo::Attribute::Value(name) => name,
            _ => b"default",
        };
        Some(crate::grep::functions(&ctx.repo.config, driver, &mut drivers)?)
    } else {
        None
    };
    opts.selected(data, finder)
}

fn blame<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let store = ctx.display_objects::<H>()?;
    let Some((opts, resolved)) = Options::parse(ctx, &store, args)? else {
        use std::io::Write;
        let _ = writeln!(std::io::stderr().lock(), "usage: git blame [<options>] [<rev-opts>] [<rev>] [--] <file>");
        return Ok(ExitStatus::Usage);
    };
    let revision = opts.revision.as_deref().unwrap_or(b"HEAD");
    let mut history = ranges::history(ctx, &store)?;
    let mut excluded = std::collections::HashSet::new();
    let mut explicit = opts.revision.is_some();
    let mut shorthand = None;
    let (start, end) = if opts.reverse {
        if opts.revision.is_none() {
            return Err(Error::invalid("reverse blame needs a starting revision"));
        }
        let (start, end) = memchr::memmem::find(revision, b"..").map_or((revision, b"HEAD".as_slice()), |i| {
            let (a, b) = revision.split_at(i);
            (a, b.strip_prefix(b"..").filter(|v| !v.is_empty()).unwrap_or(b"HEAD"))
        });
        (start, Some(ranges::commit(ctx, &store, end)?))
    } else if let Some(lower) = &opts.exclude {
        let base = ranges::commit(ctx, &store, lower)?;
        excluded = history.ancestors(&[base], None)?;
        (revision, None)
    } else if let Some(i) = memchr::memmem::find(revision, b"..") {
        let (left, rest) = revision.split_at(i);
        if rest.starts_with(b"...") {
            return Err(Error::unsupported("symmetric blame range"));
        }
        let left = if left.is_empty() { b"HEAD" } else { left };
        let base = ranges::commit(ctx, &store, left)?;
        // All parents reachable from the lower endpoint are boundaries,
        // including those reached via a different side of a merge.
        excluded = history.ancestors(&[base], None)?;
        (rest.strip_prefix(b"..").filter(|v| !v.is_empty()).unwrap_or(b"HEAD"), None)
    } else if !revision.contains(&b':')
        && (revision.ends_with(b"^!") || revision.ends_with(b"^@") || ranges::parent_range(revision)?.is_some())
    {
        let mut range = ranges::Range::default();
        range.add(ctx, &store, &mut history, revision)?;
        match range.tips.as_slice() {
            [] => explicit = false,
            [tip] => shorthand = Some(*tip),
            _ => return Err(Error::invalid("More than one commit to dig from")),
        }
        if !range.negative.is_empty() {
            excluded = history.ancestors(&range.negative, None)?;
        }
        (b"HEAD".as_slice(), None)
    } else {
        (revision, None)
    };
    let id = match shorthand.or(resolved) {
        Some(id) => id,
        None => ranges::display_commit(ctx, &store, start)?,
    };
    let position = history.position(id)?;
    let reverse = end.map(|tip| trace::Reverse::build(&mut history, position, tip, opts.first)).transpose()?;
    let tree = history.get(position)?.tree;
    let mut reader = store.reader();
    let ignored = ignore::resolve(ctx, &store, history.overrides(), &opts)?;
    if opts.show_stats && !ignored.is_empty() {
        return Err(Error::unsupported("blame work statistics with ignored commits"));
    }
    // Pattern ranges, copy sources and worktree filters can still refuse.
    // Do not publish a promisor pack before those checks.
    let lazy = (explicit && opts.contents.is_none() && opts.ranges.is_empty() && opts.move_score.is_none())
        .then_some((&*ctx, &store));
    let mut bases: Vec<_> =
        trace::start(&mut reader, lazy, history.overrides(), position, tree, &opts.path)?.into_iter().collect();
    let synthetic = !explicit || opts.contents.is_some();
    if synthetic && !opts.first {
        let path = ctx.repo.layout.git_dir.join("MERGE_HEAD");
        let raw = match std::fs::read(&path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(Error::io("read", path, e)),
        };
        for line in raw.split_inclusive(|&b| b == b'\n') {
            let id = Id::<H>::from_hex(line.trim_ascii_end()).ok_or_else(|| Error::invalid("invalid MERGE_HEAD"))?;
            let parent = history.position(id)?;
            let tree = history.get(parent)?.tree;
            if let Some(base) = trace::start(&mut reader, None, history.overrides(), parent, tree, &opts.path)? {
                bases.push(base);
            }
        }
    }
    let mut staged_index = None;
    if bases.is_empty() {
        if !synthetic {
            return Err(Error::invalid("missing blame path"));
        }
        let index = Snapshot::<H>::read(&ctx.repo.layout.index_file)?.index;
        if !index.slots().any(|slot| index.path(slot).is_ok_and(|p| p == opts.path)) {
            return Err(Error::invalid(format!("no such path '{}' in HEAD", String::from_utf8_lossy(&opts.path))));
        }
        staged_index = Some(index);
    }
    let modified = synthetic.then(|| worktree(ctx, &store, &opts)).transpose()?;
    for base in &mut bases {
        if let Some(data) = &mut base.data {
            opts.convert(&opts.path, data, base.mode, base.blob)?;
        }
    }
    let data = match modified {
        Some(data) => data,
        None => {
            bases.first_mut().and_then(|base| base.data.take()).ok_or_else(|| Error::invalid("missing blame path"))?
        }
    };
    let final_data = data.as_slice();
    let lines = select(ctx, &store, &opts, final_data)?;
    let image = opts.move_score.map(|_| copies::Lines::new(final_data));
    let mut trace = trace::Trace {
        store: &store,
        reader,
        history,
        reverse,
        excluded,
        ignored,
        opts: &opts,
        origins: Default::default(),
        stats: opts.show_stats.then_some(trace::Stats { blobs: 1, unloaded_tip: !synthetic, ..Default::default() }),
    };
    let sources = match staged_index {
        Some(index) => trace.staged_sources(position, &index, final_data, &mut bases)?,
        None => Vec::new(),
    };
    let progress = (opts.mode == Mode::Normal
        && opts.progress.unwrap_or_else(|| std::io::IsTerminal::is_terminal(&std::io::stderr())))
    .then(|| {
        let total = lines.iter().fold(0usize, |n, span| n.saturating_add(span.source.len()));
        (std::time::Instant::now(), total)
    });
    // Worktree, range and staged-copy checks are complete. Parent blobs can
    // now be faulted in without publishing a pack for a refused request.
    let lazy = lazy.or_else(|| opts.drivers.is_none().then_some((&*ctx, &store)));
    let credits = trace.run(lazy, bases, &sources, final_data, lines, image.as_ref())?;
    let output = render::render(ctx, &store, &opts, trace.history.overrides(), final_data, credits, &trace.origins)?;
    if let Some((start, total)) = progress
        && total != 0
        && crate::maintenance::show_progress(start)
    {
        use std::io::Write;
        let _ = writeln!(std::io::stderr().lock(), "Blaming lines: 100% ({total}/{total}), done.");
    }
    if let Some(drivers) = &opts.drivers {
        drivers.publish(ctx);
    }
    ctx.out.write_all(&output).map_err(output_error)?;
    if let Some(stats) = trace.stats {
        writeln!(
            ctx.out,
            "num read blob: {}\nnum get patch: {}\nnum commits: {}",
            stats.blobs, stats.patches, stats.commits
        )
        .map_err(output_error)?;
    }
    Ok(ExitStatus::Success)
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let words = if args.first().is_some_and(|arg| arg == "-c") { args.get(1..).unwrap_or_default() } else { args };
    if let [arg] = words
        && matches!(arg.as_bytes(), b"--git-completion-helper" | b"--git-completion-helper-all")
    {
        return usage::complete(ctx.out, arg == "--git-completion-helper-all");
    }
    if let Some(arg) = words.first()
        && matches!(arg.as_bytes(), b"--exclude-promisor-objects" | b"--no-exclude-promisor-objects")
    {
        use std::io::Write;
        let mut err = std::io::stderr().lock();
        writeln!(err, "error: unknown option `{}'", arg.to_string_lossy()).map_err(output_error)?;
        usage::help(&mut err, b"blame", false)?;
        return Ok(ExitStatus::Usage);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => blame::<Sha1>(ctx, args),
        Format::Sha256 => blame::<Sha256>(ctx, args),
    }
}
