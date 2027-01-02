use crate::{
    Context, ExitStatus, output_error,
    pretty::{self, Person},
    ranges,
    rev_list::Listing,
    revision,
};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_history::{Commit, Need, Page};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, BufRead, IsTerminal, Write},
    os::unix::ffi::OsStrExt,
};

mod width;
pub(crate) mod wrap;
pub(crate) use wrap::columns;

#[derive(Default)]
struct Group {
    count: usize,
    subjects: Vec<Vec<u8>>,
}
#[derive(Default)]
struct Report {
    summary: bool,
    numbered: bool,
    email: bool,
    author: bool,
    committer: bool,
    trailers: Vec<Vec<u8>>,
    formats: Vec<Vec<u8>>,
    output: Option<OsString>,
    fmt: pretty::Format,
    minimum: Option<usize>,
    wrap: Option<wrap::Wrap>,
    groups: BTreeMap<Vec<u8>, Group>,
}
impl Report {
    fn identity(&self, p: Person<'_>) -> Vec<u8> {
        let p = self.fmt.map.apply(p);
        let mut name = p.name.to_vec();
        if self.email {
            name.extend_from_slice(b" <");
            name.extend_from_slice(p.email);
            name.push(b'>');
        }
        name
    }
    fn record(&mut self, key: Vec<u8>, title: &[u8]) -> Result<()> {
        let group = self.groups.entry(key).or_default();
        group.count = group.count.checked_add(1).ok_or_else(|| Error::invalid("shortlog count overflow"))?;
        if !self.summary {
            let mut title = title.trim_ascii_start();
            if title.starts_with(b"[PATCH")
                && let Some(end) = title.iter().take_while(|&&b| b != b'\n').position(|&b| b == b']')
            {
                title = title.get(end..).and_then(|s| s.strip_prefix(b"]")).unwrap_or_default().trim_ascii_start();
            }
            let mut subject = Vec::new();
            for line in title.split(|&b| b == b'\n').take_while(|s| !s.trim_ascii().is_empty()) {
                if !subject.is_empty() {
                    subject.push(b' ');
                }
                subject.extend_from_slice(line.trim_ascii_end());
            }
            group.subjects.push(subject);
        }
        Ok(())
    }
    fn stdin(&mut self) -> Result<()> {
        if !self.trailers.is_empty() || !self.formats.is_empty() {
            return Err(Error::invalid("trailer or format groups require revisions"));
        }
        if self.author && self.committer {
            return Err(Error::invalid("using multiple --group options with stdin is not supported"));
        }
        let prefixes: &[&[u8]] =
            if self.committer { &[b"Commit: ", b"committer "] } else { &[b"Author: ", b"author "] };
        let mut lines = io::stdin().lock().split(b'\n');
        let read = |e| Error::io("read", "stdin", e);
        while let Some(line) = lines.next() {
            let line = line.map_err(read)?;
            let Some(raw) = prefixes.iter().find_map(|&s| line.strip_prefix(s)) else { continue };
            let key = self.identity(Person::parse(raw, b""));
            for line in lines.by_ref() {
                if line.map_err(read)?.is_empty() {
                    break;
                }
            }
            let mut title = Vec::new();
            for line in lines.by_ref() {
                title = line.map_err(read)?;
                if !title.is_empty() {
                    break;
                }
            }
            if raw.contains(&b'<') && raw.contains(&b'>') {
                self.record(key, &title)?;
            }
        }
        Ok(())
    }
    fn collect<H: HashKind>(&mut self, ctx: &Context<'_>, mut list: Listing<'_>) -> Result<()> {
        let store = ctx.objects::<H>()?;
        let attribute_index = list.attribute_index(ctx)?;
        let mut history = ranges::history(ctx, &store)?;
        let mut range = ranges::Range::quiet();
        list.filter_log(&mut history, &store, &ctx.repo, attribute_index.as_ref())?;
        let mut cherry = false;
        let mut mark = false;
        let mut boundary = false;
        let mut side = None;
        for (index, &arg) in list.revs.iter().enumerate() {
            match arg {
                b"--cherry-pick" => cherry = true,
                b"--cherry-mark" => mark = true,
                b"--boundary" => boundary = true,
                b"--left-only" | b"--right-only" => {
                    let left = arg == b"--left-only";
                    if side.replace(left).is_some_and(|previous| previous != left) {
                        return Err(Error::invalid("incompatible side selection"));
                    }
                }
                b"--simplify-by-decoration" => {
                    let labels = crate::log::revision_labels(ctx, &store, &Default::default(), false, None)?;
                    history.simplify_by_decoration(labels.into_keys());
                    list.walk.simplify_merges = true;
                }
                _ => range.add(ctx, &store, &mut history, arg).map_err(|err| list.range_error(index, arg, err))?,
            }
        }
        if cherry && mark {
            return Err(Error::invalid("incompatible cherry options"));
        }
        if (cherry || mark || side.is_some() || list.sides) && !range.left.is_empty() {
            return Err(Error::unsupported("shortlog side selection or marks with symmetric revisions"));
        }
        if side == Some(true) {
            return Ok(());
        }
        let minimum = match self.minimum {
            Some(n) => n,
            None => revision::minimum(&ctx.repo.config, &store)?,
        };
        let config = &ctx.repo.config;
        let output = crate::log::Encoding::parse(
            config.get("i18n.logoutputencoding").or_else(|| config.get("i18n.commitencoding")).unwrap_or(b"UTF-8"),
        )?;
        let mut converted = Vec::new();
        let mut grep_line = Vec::new();
        let (mut skip, mut remaining) = if list.search.is_some() {
            if list.walk.reverse && (list.walk.skip != 0 || list.walk.max_count.is_some()) {
                return Err(Error::unsupported("shortlog reverse with a limited message search"));
            }
            (std::mem::take(&mut list.walk.skip), list.walk.max_count.take().unwrap_or(usize::MAX))
        } else {
            (0, usize::MAX)
        };
        if boundary && (list.walk.reverse || list.no_walk.is_some()) {
            return Err(Error::unsupported("shortlog boundary with reverse or no-walk"));
        }
        let order = list.walk.order;
        let mut shown = std::collections::HashSet::new();
        let mut edges = Vec::new();
        let mut parents = Vec::new();
        let mut walk = if let Some(sorted) = list.no_walk.filter(|_| range.negative.is_empty()) {
            history.tip_walk(&range.tips, list.walk, sorted)?
        } else {
            history.excluding(&range.tips, &range.negative, list.walk)?
        };
        let mut page = Page::default();
        let mut title = Vec::new();
        let mut keys = Vec::new();
        let mut values = Vec::new();
        loop {
            if remaining == 0 || !walk.read_page(Need::Bodies, remaining.min(256), &mut page)? {
                if !boundary {
                    break;
                }
                boundary = false;
                remaining = usize::MAX;
                list.search = None;
                crate::log::boundaries::sort_with(&mut edges, &shown, order, |id, out| walk.boundary_row(id, out))?;
                walk.output_selected(std::mem::take(&mut edges));
                continue;
            }
            for (id, raw) in page.bodies() {
                title.clear();
                // Group identities and render subjects in the same output encoding.
                let original = Commit::<H>::parse(raw)?;
                let encoding = original.encoding();
                let bytes = output.convert(encoding, raw, &mut converted)?;
                let commit = if std::ptr::eq(raw, bytes) { original } else { Commit::parse(bytes)? };
                if let Some(search) = &list.search {
                    if !search.matches(raw, commit.message(), &self.fmt, &mut grep_line)? {
                        continue;
                    }
                    if skip > 0 {
                        skip -= 1;
                        continue;
                    }
                    remaining -= 1;
                }
                if boundary {
                    shown.insert(id);
                    if walk.boundary_parents(id, &mut parents)? {
                        edges.extend_from_slice(&parents);
                    } else {
                        edges.extend(pretty::display_parents(&commit, walk.graft_parents(id)));
                    }
                }
                let entry = pretty::Entry {
                    id,
                    commit,
                    raw: bytes,
                    encoding,
                    store: &store,
                    minimum,
                    width: None,
                    refs: b"",
                    notes: b"",
                };
                if !self.summary {
                    entry.render(&self.fmt, &mut title)?;
                }
                if self.author {
                    keys.push(self.identity(Person::parse(bytes, b"author ")));
                }
                if self.committer {
                    keys.push(self.identity(Person::parse(bytes, b"committer ")));
                }
                for options in &self.trailers {
                    values.clear();
                    pretty::trailers::render(entry.commit.message(), options, &mut values);
                    for value in values.split(|&b| b == b'\n').filter(|v| !v.is_empty()) {
                        let p = Person::parse(value, b"");
                        keys.push(if !p.email.is_empty() && value.contains(&b'>') {
                            self.identity(p)
                        } else {
                            value.to_vec()
                        });
                    }
                }
                for style in &mut self.formats {
                    let mut key = Vec::new();
                    std::mem::swap(style, &mut self.fmt.style);
                    entry.render(&self.fmt, &mut key)?;
                    std::mem::swap(style, &mut self.fmt.style);
                    keys.push(key);
                }
                // A repeated value, even across different group types, counts once per commit.
                keys.sort_unstable();
                keys.dedup();
                for key in keys.drain(..) {
                    self.record(key, &title)?;
                }
            }
        }
        Ok(())
    }
    fn print(self, out: &mut dyn Write) -> io::Result<()> {
        let mut out = io::BufWriter::new(out);
        let mut rows = self.groups.into_iter().collect::<Vec<_>>();
        if self.numbered {
            rows.sort_by_key(|(_, group)| std::cmp::Reverse(group.count));
        }
        for (name, group) in rows {
            if self.summary {
                write!(out, "{:6}\t", group.count)?;
                out.write_all(&name)?;
                out.write_all(b"\n")?;
            } else {
                out.write_all(&name)?;
                writeln!(out, " ({}):", group.count)?;
                for subject in group.subjects.iter().rev() {
                    if let Some(wrap) = &self.wrap {
                        wrap.write(&mut out, subject)?;
                    } else {
                        out.write_all(b"      ")?;
                        out.write_all(subject)?;
                    }
                    out.write_all(b"\n")?;
                }
                out.write_all(b"\n")?;
            }
        }
        out.flush()
    }
}

pub(super) fn request<H: HashKind>(
    ctx: &mut Context<'_>,
    base: fori_core::Id<H>,
    tip: fori_core::Id<H>,
    out: &mut Vec<u8>,
) -> Result<()> {
    let args = [OsString::from(format!("^{base}")), OsString::from(tip.hex().as_str())];
    let mut report = Report { author: true, ..Default::default() };
    report.fmt.style = b"format:%s".to_vec();
    report.fmt.map.load(ctx)?;
    report.collect::<H>(ctx, Listing::parse(ctx, &args)?)?;
    report.print(out).map_err(output_error)
}

fn parse(args: &[OsString]) -> Result<Option<(Report, Vec<OsString>)>> {
    let mut report = Report::default();
    report.fmt.style = b"format:%s".to_vec();
    let mut revs = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--" | b"--end-of-options" => {
                revs.push(arg.clone());
                revs.extend(args.cloned());
                break;
            }
            b"--summary" => report.summary = true,
            [b'-', b'w', spec @ ..] => report.wrap = Some(wrap::Wrap::parse(spec)?),
            b"--numbered" => report.numbered = true,
            b"--email" => report.email = true,
            b"--group=author" => report.author = true,
            b"--committer" | b"--group=committer" => report.committer = true,
            b"--no-committer" => report.committer = false,
            opt if opt.starts_with(b"--committer=") || opt.starts_with(b"--no-committer=") => {
                crate::options::no_value(b"committer", !opt.starts_with(b"--no-"))?;
                return Ok(None);
            }
            b"--no-group" => {
                report.author = false;
                report.committer = false;
                report.trailers.clear();
                report.formats.clear();
            }
            s if let Some(path) = s.strip_prefix(b"--output=") => {
                report.output = Some(std::ffi::OsStr::from_bytes(path).to_owned())
            }
            s if let Some(key) = s.strip_prefix(b"--group=trailer:") => {
                if key.is_empty() || key.contains(&b',') {
                    return Err(Error::invalid("invalid trailer group"));
                }
                report.trailers.push([b"valueonly,unfold,key=".as_slice(), key].concat());
            }
            s if let Some(group) = s.strip_prefix(b"--group=") => {
                if !group.starts_with(b"format:") && !group.contains(&b'%') {
                    return Err(Error::invalid("unknown group type"));
                }
                report.formats.push([b"format:".as_slice(), group.strip_prefix(b"format:").unwrap_or(group)].concat());
            }
            // As Git's option parser, `-sn20` is `-s -n -20`.
            [b'-', rest @ ..]
                if let flags = &rest[..rest.iter().position(|b| !b"snec".contains(b)).unwrap_or(rest.len())]
                    && let count = &rest[flags.len()..]
                    && !flags.is_empty()
                    && count.iter().all(u8::is_ascii_digit) =>
            {
                if !count.is_empty() {
                    revs.push(format!("--max-count={}", String::from_utf8_lossy(count)).into());
                }
                report.summary |= flags.contains(&b's');
                report.numbered |= flags.contains(&b'n');
                report.email |= flags.contains(&b'e');
                report.committer |= flags.contains(&b'c');
            }
            s if let Some(date) = s.strip_prefix(b"--date=") => report.fmt.date = date.to_vec(),
            s if let Some(n) = s.strip_prefix(b"--abbrev=") => report.minimum = Some(revision::number(n)?.max(4)),
            s if s.starts_with(b"--format=") => {
                let pattern = s.strip_prefix(b"--format=").unwrap_or_default();
                report.fmt.style =
                    [b"format:".as_slice(), pattern.strip_prefix(b"format:").unwrap_or(pattern)].concat();
            }
            _ => revs.push(arg.clone()),
        }
    }
    report.author |= !report.committer && report.formats.is_empty() && report.trailers.is_empty();
    Ok(Some((report, revs)))
}

pub(crate) fn standalone(ctx: &mut crate::Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some((mut report, revs)) = parse(args)? else { return Ok(ExitStatus::Usage) };
    if report.output.is_some() {
        return Err(Error::unsupported("shortlog output outside repository"));
    }
    // --author filters revision walks only; it never filters a log stream.
    if revs.iter().any(|arg| !arg.as_bytes().starts_with(b"--author=")) {
        if revs.iter().any(|arg| arg.as_bytes().starts_with(b"-")) {
            return Err(Error::unsupported("shortlog revisions outside repository"));
        }
        // Git 2.98 builtin/shortlog.c: nongit usage and option descriptions.
        let mut err = io::stderr().lock();
        let _ = writeln!(err, "error: too many arguments given outside repository");
        crate::help::usage(&mut err, b"shortlog")?;
        let _ = writeln!(
            err,
            "\n    -c, --[no-]committer  group by committer rather than author
    -n, --[no-]numbered   sort output according to the number of commits per author
    -s, --[no-]summary    suppress commit descriptions, only provides commit count
    -e, --[no-]email      show the email address of each author
    -w[<w>[,<i1>[,<i2>]]] linewrap output
    --[no-]group <field>  group by field\n"
        );
        return Ok(ExitStatus::Usage);
    }
    if io::stdin().is_terminal() {
        let _ = writeln!(io::stderr(), "(reading log message from standard input)");
    }
    report.fmt.map.standalone(ctx)?;
    report.stdin()?;
    report.print(ctx.out).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some((mut report, revs)) = parse(args)? else { return Ok(ExitStatus::Usage) };
    let destination = report
        .output
        .take()
        .map(|path| crate::diff_tree::Destination::prepare(Some(ctx), &ctx.cwd, path.as_bytes()))
        .transpose()?;
    report.fmt.map.load(ctx)?;
    let mut query = crate::log::MessageQuery::default();
    let mut options = Vec::new();
    let mut parsing = true;
    let mut literal = false;
    for arg in &revs {
        if parsing && arg == "--end-of-options" {
            literal = true;
            continue;
        }
        parsing &= arg != "--";
        if parsing && literal && arg.as_bytes().starts_with(b"-") {
            eprintln!("error: unrecognized argument: {}", arg.to_string_lossy());
            return crate::help::usage_error(b"shortlog");
        }
        if parsing && arg == "--cherry" {
            options.extend(["--right-only".into(), "--cherry-mark".into(), "--no-merges".into()]);
        } else if parsing && arg == "--bisect" {
            match ctx.repo.layout.format {
                Format::Sha1 => crate::log::bisect_refs::<Sha1>(ctx, &mut options)?,
                Format::Sha256 => crate::log::bisect_refs::<Sha256>(ctx, &mut options)?,
            }
        } else if !parsing || !query.option(arg.as_bytes()) {
            options.push(arg.clone());
        }
    }
    let mut list = Listing::parse_log(ctx, &options, true)?;
    list.search = query.compile(ctx, false)?;
    // Listing consumes walk options and leaves ref selectors for Range.
    for &arg in &list.revs {
        if arg == b"--default" {
            if list.revs.last() != Some(&arg) {
                return Err(Error::unsupported("shortlog default revision"));
            }
            eprintln!("error: bad --default argument");
            return Ok(ExitStatus::Usage);
        }
        if arg.starts_with(b"-")
            && !arg.contains(&b'=')
            && !matches!(
                arg,
                b"--all"
                    | b"--branches"
                    | b"--tags"
                    | b"--remotes"
                    | b"--not"
                    | b"--reflog"
                    | b"--alternate-refs"
                    | b"--cherry-pick"
                    | b"--cherry-mark"
                    | b"--boundary"
                    | b"--simplify-by-decoration"
                    | b"--left-only"
                    | b"--right-only"
            )
        {
            eprintln!("error: unknown option `{}'", String::from_utf8_lossy(arg));
            return Ok(ExitStatus::Usage);
        }
    }
    if list.count || list.objects {
        return Err(Error::unsupported("shortlog revision option"));
    }
    if list.revs.iter().all(|&arg| arg == b"--cherry-pick") {
        list.revs.clear();
    }
    if list
        .revs
        .iter()
        .all(|&arg| matches!(arg, b"--left-only" | b"--right-only" | b"--cherry-mark" | b"--simplify-by-decoration"))
        && (list.sides || !list.revs.is_empty())
    {
        return Err(Error::unsupported("shortlog side or decoration options without revisions"));
    }
    if list.revs.is_empty() && io::stdin().is_terminal() {
        list.revs.push(b"HEAD");
    }
    if list.revs.is_empty() {
        report.stdin()?;
    } else {
        match ctx.repo.layout.format {
            Format::Sha1 => report.collect::<Sha1>(ctx, list)?,
            Format::Sha256 => report.collect::<Sha256>(ctx, list)?,
        }
    }
    if let Some(destination) = destination {
        let mut out = Vec::new();
        report.print(&mut out).map_err(output_error)?;
        destination.publish(&out)?;
    } else {
        report.print(ctx.out).map_err(output_error)?;
    }
    Ok(ExitStatus::Success)
}
