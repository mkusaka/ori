use super::{
    Mode, Options, copies,
    trace::{Credit, Origins},
};
use crate::{for_each_ref::object::date_value, output_error, pretty::Person, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::Commit;
use fori_odb::ObjectStore;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;

struct Info {
    band: Option<usize>,
    who: Vec<u8>,
    when: Vec<u8>,
    details: Vec<u8>,
}

fn identity(out: &mut Vec<u8>, role: &str, p: &Person<'_>) -> Result<()> {
    let mut date = p.date.split(|&b| b == b' ');
    write!(out, "{role} ").map_err(output_error)?;
    out.extend_from_slice(p.name);
    write!(out, "\n{role}-mail <").map_err(output_error)?;
    out.extend_from_slice(p.email);
    write!(out, ">\n{role}-time ").map_err(output_error)?;
    out.extend_from_slice(date.next().unwrap_or(b"0"));
    write!(out, "\n{role}-tz ").map_err(output_error)?;
    out.extend_from_slice(date.next().unwrap_or(b"+0000"));
    out.push(b'\n');
    Ok(())
}

fn info<H: HashKind>(
    store: &mut fori_odb::Reader<'_, H>,
    overrides: &fori_history::Overrides<H>,
    id: Id<H>,
    raw: &mut Vec<u8>,
    converted: &mut Vec<u8>,
    opts: &Options,
    format: &crate::pretty::Format,
) -> Result<Info> {
    raw.clear();
    if id.is_null() {
        let now = jiff::Timestamp::now();
        let zone = fori_repo::local_zone();
        let offset = zone.to_offset(now).seconds() / 60;
        let sign = if offset < 0 { '-' } else { '+' };
        let minutes = offset.unsigned_abs();
        let identity = if opts.contents.is_some() {
            "External file (--contents) <external.file>"
        } else {
            "Not Committed Yet <not.committed.yet>"
        };
        writeln!(raw, "tree {}", id.hex().as_str()).map_err(output_error)?;
        for role in ["author", "committer"] {
            writeln!(raw, "{role} {identity} {} {sign}{:02}{:02}", now.as_second(), minutes / 60, minutes % 60)
                .map_err(output_error)?;
        }
        raw.extend_from_slice(b"\nVersion of ");
        raw.extend_from_slice(&opts.path);
        raw.extend_from_slice(b" from ");
        raw.extend_from_slice(match &opts.contents {
            None => &opts.path,
            Some(arg) if arg == "-" => b"standard input",
            Some(arg) => arg.as_bytes(),
        });
        raw.push(b'\n');
    } else if store.read(&overrides.resolve(id)?, raw)? != ObjectKind::Commit {
        return Err(Error::corrupt("expected blame commit"));
    }
    // Recode commit metadata as a unit. Blamed file content stays byte-for-byte intact.
    let raw = match &opts.encoding {
        Some(encoding) if !id.is_null() => encoding.convert(Commit::<H>::parse(raw)?.encoding(), raw, converted)?,
        _ => raw.as_slice(),
    };
    let author = format.map.apply(Person::parse(raw, b"author "));
    let mut result =
        Info { band: opts.colours.band(author.date), who: Vec::new(), when: Vec::new(), details: Vec::new() };
    if opts.mode == Mode::Normal {
        if opts.email {
            result.who.push(b'<');
            result.who.extend_from_slice(author.email);
            result.who.push(b'>');
        } else {
            result.who.extend_from_slice(author.name);
        }
        let mode = if opts.raw { b"raw".as_slice() } else { &opts.date };
        date_value(author.date, mode, &mut result.when)?;
        let width = match mode.strip_suffix(b"-local").unwrap_or(mode) {
            b"iso-strict" | b"iso8601-strict" => 25,
            b"relative" => 22,
            b"human" => 16,
            b"rfc" | b"rfc2822" => 31,
            b"default" | b"normal" | b"local" => 30,
            b"raw" if !opts.raw => 16,
            b"unix" => 10,
            _ => 0,
        };
        result.when.resize(width.max(result.when.len()), b' ');
    } else {
        let details = &mut result.details;
        identity(details, "author", &author)?;
        identity(details, "committer", &format.map.apply(Person::parse(raw, b"committer ")))?;
        details.extend_from_slice(b"summary ");
        let message = Commit::<H>::parse(raw)?.message().trim_ascii_start();
        details.extend_from_slice(message.split(|&b| b == b'\n').next().unwrap_or_default());
        details.push(b'\n');
    }
    Ok(result)
}

#[derive(Default)]
struct Widths {
    digits: usize,
    source_digits: usize,
    score_digits: usize,
    name: usize,
    path: usize,
    hash: usize,
    filename: bool,
}

fn padded(out: &mut Vec<u8>, value: &[u8], width: usize) {
    out.extend_from_slice(value);
    out.extend(std::iter::repeat_n(b' ', width.saturating_sub(value.len())));
}

impl Widths {
    fn line<H: HashKind>(
        &self,
        out: &mut Vec<u8>,
        credit: &Credit<H>,
        meta: &Info,
        opts: &Options,
        (source, number): (usize, usize),
        (score, refs): (usize, usize),
    ) -> Result<()> {
        let start = out.len();
        if credit.boundary && !opts.blank_boundary && !opts.annotate {
            out.push(b'^');
        }
        if opts.mark_unblamable && credit.span.marks.unblamable {
            out.push(b'*');
        }
        if opts.mark_ignored && credit.span.marks.ignored {
            out.push(b'?');
        }
        // Marks consume field width before the hash itself is truncated.
        let hash = credit.id.hex();
        let width = self.hash.saturating_sub(out.len().saturating_sub(start)).min(hash.as_bytes().len());
        if credit.boundary && opts.blank_boundary {
            padded(out, b"", width);
        } else {
            out.extend_from_slice(hash.as_bytes().get(..width).unwrap_or(hash.as_bytes()));
        }
        if opts.annotate {
            out.extend_from_slice(b"\t(");
            for value in [&meta.who, &meta.when] {
                out.extend(std::iter::repeat_n(b' ', 10usize.saturating_sub(value.len())));
                out.extend_from_slice(value);
                out.push(b'\t');
            }
            return write!(out, "{number})").map_err(output_error);
        }
        if opts.score_debug {
            write!(out, " {score:>width$} {refs:02}", width = self.score_digits).map_err(output_error)?;
        }
        if self.filename {
            out.push(b' ');
            padded(out, &credit.path, self.path);
        }
        if opts.source_number {
            write!(out, " {source:>width$}", width = self.source_digits).map_err(output_error)?;
        }
        if !opts.silent {
            out.extend_from_slice(b" (");
            // Git pads names by screen columns, paths by bytes.
            let pad = self.name.saturating_sub(crate::shortlog::columns(&meta.who, true));
            out.extend_from_slice(&meta.who);
            out.extend(std::iter::repeat_n(b' ', pad));
            out.push(b' ');
            out.extend_from_slice(&meta.when);
        }
        write!(out, " {number:>width$}) ", width = self.digits).map_err(output_error)
    }
}

fn header<H: HashKind>(out: &mut Vec<u8>, c: &Credit<H>, meta: &Info, first: bool, quote: bool) -> Result<()> {
    if first {
        out.extend_from_slice(&meta.details);
        if c.boundary {
            out.extend_from_slice(b"boundary\n");
        }
    }
    if let Some((id, path)) = &c.previous {
        write!(out, "previous {} ", id.hex().as_str()).map_err(output_error)?;
        fori_diff::quote_path(out, path, quote);
        out.push(b'\n');
    }
    out.extend_from_slice(b"filename ");
    fori_diff::quote_path(out, &c.path, quote);
    out.push(b'\n');
    Ok(())
}

pub(super) fn render<H: HashKind>(
    ctx: &crate::Context<'_>,
    store: &ObjectStore<H>,
    opts: &Options,
    overrides: &fori_history::Overrides<H>,
    data: &[u8],
    mut credits: Vec<Credit<H>>,
    origins: &Origins<H>,
) -> Result<Vec<u8>> {
    let path = opts.path.as_slice();
    if opts.mode != Mode::Incremental {
        credits.sort_unstable_by_key(|c| c.span.final_line);
        credits.dedup_by(|right, left| {
            if left.id != right.id
                || left.span.marks != right.span.marks
                || left.path != right.path
                || left.span.source.end != right.span.source.start
                || left.span.final_line.saturating_add(left.span.source.len()) != right.span.final_line
            {
                return false;
            }
            left.span.source.end = right.span.source.end;
            true
        });
    }
    let mut widths = Widths { filename: opts.filename, ..Default::default() };
    let mut format = crate::pretty::Format::default();
    format.map.load(ctx)?;
    let mut authors = HashMap::new();
    let mut reader = store.reader();
    let mut raw = Vec::new();
    let mut converted = Vec::new();
    let mut last = 0;
    let mut last_source = 0;
    for c in &credits {
        // A commit can contribute more than one file with -C. Only the
        // author is then reusable across groups, not filename or previous.
        use std::collections::hash_map::Entry;
        match authors.entry(c.id) {
            Entry::Vacant(slot) => {
                let meta = info(&mut reader, overrides, c.id, &mut raw, &mut converted, opts, &format)?;
                widths.name = widths.name.max(crate::shortlog::columns(&meta.who, true));
                slot.insert((meta, Some(c.path.as_ref())));
            }
            Entry::Occupied(mut slot) => {
                if slot.get().1 != Some(c.path.as_ref()) {
                    slot.get_mut().1 = None;
                }
            }
        }
        last = last.max(c.span.final_line.saturating_add(c.span.source.len()));
        last_source = last_source.max(c.span.source.end);
        widths.path = widths.path.max(c.path.len());
        widths.filename |= c.path.as_ref() != path;
    }
    let mut refs = HashMap::<_, usize>::new();
    let mut scores = Vec::new();
    if opts.score_debug {
        let image = copies::Lines::new(data);
        let mut visited = HashSet::new();
        for c in &credits {
            let score = copies::score(image.slice(&c.span)?);
            scores.push(score);
            let mut name = (c.id, c.path.clone());
            *refs.entry(name.clone()).or_default() += 1;
            // Every live origin owns one reference to its predecessor.
            while visited.insert(name.clone())
                && let Some(previous) = origins.get(&name)
            {
                *refs.entry(previous.clone()).or_default() += 1;
                name = previous.clone();
            }
        }
        widths.score_digits = scores.iter().copied().max().unwrap_or(0).to_string().len();
    }
    widths.digits = last.to_string().len();
    widths.source_digits = last_source.to_string().len();
    if opts.mode == Mode::Normal && (opts.long || opts.abbrev == Some(usize::MAX)) {
        // Validate explicit settings without counting packs for the automatic width.
        if !matches!(ctx.repo.config.get("core.abbrev"), None | Some(b"auto")) {
            revision::minimum(&ctx.repo.config, store)?;
        }
        widths.hash = Id::<H>::null().hex().as_bytes().len();
    } else if opts.mode == Mode::Normal {
        let width = if let Some(width) = opts.abbrev {
            width
        } else {
            let ids: Vec<_> = authors.keys().copied().collect();
            let mut lengths = vec![0; ids.len()];
            store.abbreviations(&ids, revision::minimum(&ctx.repo.config, store)?, &mut lengths)?;
            lengths.into_iter().max().unwrap_or(0)
        };
        let full = Id::<H>::null().hex().as_bytes().len();
        let extra = credits
            .iter()
            .map(|c| {
                usize::from(!opts.annotate && !opts.blank_boundary && c.boundary)
                    + usize::from(opts.mark_unblamable && c.span.marks.unblamable)
                    + usize::from(opts.mark_ignored && c.span.marks.ignored)
            })
            .max()
            .unwrap_or(0);
        widths.hash = if width < full { width.saturating_add(extra).min(full) } else { width };
    }
    let quote = ctx.repo.config.boolean("core.quotepath", true)?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut lines = data.split_inclusive(|&b| b == b'\n').enumerate().peekable();
    let mut previous = None;
    for (i, c) in credits.iter().enumerate() {
        let score = scores.get(i).map_or((0, 0), |&s| (s, refs[&(c.id, c.path.clone())]));
        let (meta, single_path) = authors.get(&c.id).ok_or_else(|| Error::corrupt("missing blame author"))?;
        for (offset, source) in c.span.source.clone().enumerate() {
            let dest = c.span.final_line.saturating_add(offset);
            let number = dest.saturating_add(1);
            if opts.mode == Mode::Normal {
                let colour = opts.colours.prefix(offset != 0 || previous == Some(c.id), meta.band);
                if let Some(code) = colour {
                    out.extend_from_slice(code);
                }
                widths.line(&mut out, c, meta, opts, (source.saturating_add(1), number), score)?;
                if colour.is_some() {
                    out.extend_from_slice(b"\x1b[m");
                }
                previous = Some(c.id);
            } else {
                write!(out, "{} {} {number}", c.id.hex().as_str(), source.saturating_add(1)).map_err(output_error)?;
                if offset == 0 {
                    write!(out, " {}", c.span.source.len()).map_err(output_error)?;
                }
                out.push(b'\n');
                let first = opts.mode == Mode::Line || seen.insert(c.id);
                if first || opts.mode == Mode::Incremental || (offset == 0 && single_path.is_none()) {
                    header(&mut out, c, meta, first, quote)?;
                }
                if opts.mode == Mode::Incremental {
                    break;
                }
                if opts.mark_unblamable && c.span.marks.unblamable {
                    out.extend_from_slice(b"unblamable\n");
                }
                if opts.mark_ignored && c.span.marks.ignored {
                    out.extend_from_slice(b"ignored\n");
                }
                out.push(b'\t');
            }
            while lines.next_if(|(i, _)| *i < dest).is_some() {}
            let (_, line) =
                lines.next_if(|(i, _)| *i == dest).ok_or_else(|| Error::corrupt("blame line outside file"))?;
            out.extend_from_slice(line);
            if !line.ends_with(b"\n") {
                out.push(b'\n');
            }
        }
    }
    Ok(out)
}
