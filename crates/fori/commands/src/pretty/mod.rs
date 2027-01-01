mod layout;
pub(crate) use layout::trailers;
pub(crate) mod mail;
pub(crate) mod mailmap;
use crate::{for_each_ref::object::date_value, revision};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::Commit;
use fori_odb::ObjectStore;

pub(crate) fn display_parents<'a, H: HashKind>(
    commit: &'a Commit<'_, H>,
    rewritten: Option<&'a [Id<H>]>,
) -> impl Iterator<Item = Id<H>> + 'a {
    rewritten.into_iter().flatten().copied().chain(commit.parents().take(if rewritten.is_some() {
        0
    } else {
        usize::MAX
    }))
}

#[derive(Default)]
pub(crate) struct Format {
    pub(crate) style: Vec<u8>,
    pub(crate) source: Vec<u8>,
    pub(crate) source_header: bool,
    pub(crate) source_disabled: bool,
    pub(crate) graph_margin: usize,
    pub(crate) mark: Option<u8>,
    pub(crate) description: Option<Vec<u8>>,
    pub(crate) colour: crate::colour::Palette,
    pub(crate) map: mailmap::Map,
    pub(crate) use_map: bool,
    pub(crate) mail_charset: Option<Vec<u8>>,
    pub(crate) raw_mail_headers: bool,
    pub(crate) notes_disabled: bool,
    pub(crate) tabs: Option<usize>,
    pub(crate) date: Vec<u8>,
    pub(crate) abbrev: bool,
    pub(crate) show_parents: bool,
    pub(crate) child_suffix: Vec<u8>,
    pub(crate) body_only: bool,
    pub(crate) decorate: bool,
    pub(crate) full: bool,
    pub(crate) separator: bool,
}
impl Format {
    pub(crate) fn select<'a>(&mut self, config: &'a fori_repo::Config, mut value: &'a [u8]) -> Result<()> {
        // Builtin names win over user aliases. Resolve values lazily: an
        // unrelated alias loop must not prevent another format being used.
        for depth in 0..64 {
            self.separator = value.starts_with(b"format:");
            if self.separator
                || value.starts_with(b"tformat:")
                || matches!(
                    value,
                    b"oneline"
                        | b"medium"
                        | b"short"
                        | b"full"
                        | b"fuller"
                        | b"raw"
                        | b"reference"
                        | b"email"
                        | b"mboxrd"
                )
            {
                self.style = value.to_vec();
                return Ok(());
            }
            if value.contains(&b'%') || value.is_empty() {
                self.style = [b"tformat:".as_slice(), value].concat();
                return Ok(());
            }
            let Some((_, _, target)) = config
                .entries()
                .rev()
                .find(|(_, key, _)| key.strip_prefix(b"pretty.").is_some_and(|name| name.eq_ignore_ascii_case(value)))
            else {
                return Err(if depth == 0 {
                    Error::unsupported("pretty format")
                } else {
                    Error::invalid("invalid pretty format alias")
                });
            };
            value = target.ok_or_else(|| Error::invalid("missing pretty alias value"))?;
        }
        Err(Error::invalid("pretty format alias loop"))
    }

    pub(crate) fn custom(&self) -> Option<&[u8]> {
        self.style.strip_prefix(b"format:").or_else(|| self.style.strip_prefix(b"tformat:"))
    }
    pub(crate) fn mapped_identities(&self) -> bool {
        if self.custom().is_none() {
            return self.use_map && !matches!(self.style.as_slice(), b"oneline" | b"raw" | b"reference");
        }
        self.requests(|s| matches!(s, [b'a' | b'c', b'N' | b'E' | b'L', ..]))
    }
    pub(crate) fn requests(&self, field: impl Fn(&[u8]) -> bool) -> bool {
        let Some(mut pattern) = self.custom() else { return false };
        while let Some(at) = memchr::memchr(b'%', pattern) {
            pattern = &pattern[at + 1..];
            if let [b'+' | b'-' | b' ', rest @ ..] = pattern {
                pattern = rest;
            }
            match pattern {
                [b'%', rest @ ..] => pattern = rest,
                _ if field(pattern) => return true,
                _ => (),
            }
        }
        false
    }
    pub(crate) fn decorations(&self) -> bool {
        self.decorate || self.requests(|s| matches!(s.first(), Some(b'd' | b'D')) || s.starts_with(b"(decorate"))
    }
    pub(crate) fn multiline(&self) -> bool {
        self.custom().is_none() && !matches!(self.style.as_slice(), b"oneline" | b"reference")
    }
}

pub(crate) struct Reflog<'a> {
    pub(crate) pattern: &'a [u8],
    pub(crate) message: &'a [u8],
    pub(crate) who: Person<'a>,
    pub(crate) selector: &'a mut dyn FnMut(bool, &mut Vec<u8>) -> Result<()>,
}

#[derive(Clone, Copy)]
pub(crate) struct Person<'a> {
    pub(crate) name: &'a [u8],
    pub(crate) email: &'a [u8],
    pub(crate) date: &'a [u8],
}
impl<'a> Person<'a> {
    pub(crate) fn parse(raw: &'a [u8], key: &[u8]) -> Self {
        let value = raw
            .split(|&b| b == b'\n')
            .take_while(|s| !s.is_empty())
            .find_map(|s| s.strip_prefix(key))
            .unwrap_or_default();
        let mut parts = value.splitn(2, |&b| b == b'<');
        let name = parts.next().unwrap_or_default().trim_ascii_end();
        let mut rest = parts.next().unwrap_or_default().splitn(2, |&b| b == b'>');
        // A malformed address may contain more angle brackets. Git takes
        // the first email terminator but the last one before the timestamp.
        let email = rest.next().unwrap_or_default();
        let tail = rest.next().unwrap_or_default();
        let date = tail.rsplit(|&b| b == b'>').next().unwrap_or_default().trim_ascii();
        Self { name, email, date }
    }
    pub(crate) fn display_date(&self, fmt: &[u8], custom: bool, out: &mut Vec<u8>) -> Result<()> {
        let mut fields = self.date.split(|&b| b == b' ');
        let seconds = fields.next().unwrap_or_default();
        let zone = fields.next().unwrap_or_default();
        let valid = !seconds.is_empty()
            && seconds.iter().all(u8::is_ascii_digit)
            && matches!(zone, [b'+' | b'-', digits @ ..] if digits.len() == 4 && digits.iter().all(u8::is_ascii_digit));
        if custom && !valid {
            return Ok(());
        }
        let overflow =
            seconds.len() >= 19 && std::str::from_utf8(seconds).ok().and_then(|s| s.parse::<i64>().ok()).is_none();
        let raw = if !valid || overflow && fmt != b"unix" { b"0 +0000" } else { self.date };
        date_value(raw, fmt, out)
    }
    fn print(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.name);
        out.extend_from_slice(b" <");
        out.extend_from_slice(self.email);
        out.extend_from_slice(b">\n");
    }
    fn field(&self, c: u8, date: &[u8], out: &mut Vec<u8>) -> Result<()> {
        let fmt: &[u8] = match c {
            b'n' | b'N' => {
                out.extend_from_slice(self.name);
                return Ok(());
            }
            b'e' | b'E' => {
                out.extend_from_slice(self.email);
                return Ok(());
            }
            b'l' | b'L' => {
                out.extend_from_slice(self.email.split(|&b| b == b'@').next().unwrap_or_default());
                return Ok(());
            }
            b't' => b"unix",
            b'r' => b"relative",
            b'h' => b"human",
            b'd' => date,
            b'D' => b"rfc",
            b'i' => b"iso",
            b'I' => b"iso-strict",
            b's' => b"short",
            _ => return Err(Error::unsupported("pretty identity field")),
        };
        self.display_date(fmt, true, out)
    }
}
fn skip_blank(mut text: &[u8]) -> &[u8] {
    while let Some(i) = text.iter().position(|&b| b == b'\n') {
        let (line, tail) = text.split_at(i + 1);
        if !line.trim_ascii().is_empty() {
            break;
        }
        text = tail;
    }
    text
}
fn message(raw: &[u8]) -> (&[u8], &[u8]) {
    let msg = skip_blank(raw);
    let end =
        msg.split_inclusive(|&b| b == b'\n').take_while(|line| !line.trim_ascii().is_empty()).map(<[u8]>::len).sum();
    let (title, body) = msg.split_at(end);
    (title.trim_ascii_end(), skip_blank(body))
}
pub(crate) fn filename(s: &[u8], out: &mut Vec<u8>) {
    let start = out.len();
    let mut gap = false;
    for &c in s.iter().take_while(|&&b| b != b'\n') {
        if c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_') {
            if gap && out.len() > start {
                out.push(b'-');
            }
            if c != b'.' || out.len() == start || out.last() != Some(&b'.') {
                out.push(c);
            }
            gap = false;
        } else {
            gap = true;
        }
    }
    while out.len() > start && matches!(out.last(), Some(b'.' | b'-')) {
        out.pop();
    }
}
pub(crate) fn commit_subject(raw: &[u8], out: &mut Vec<u8>) {
    subject(message(raw).0, out);
}
fn subject(s: &[u8], out: &mut Vec<u8>) {
    for (i, line) in s.split(|&b| b == b'\n').enumerate() {
        if i != 0 {
            out.push(b' ');
        }
        out.extend_from_slice(line.trim_ascii_end());
    }
}
fn expand(mut line: &[u8], tabs: usize, out: &mut Vec<u8>) {
    // Git pretty.c:strbuf_add_tabexpand leaves the rest of this line intact
    // once a segment has no defined display width.
    while tabs != 0
        && let Some(at) = memchr::memchr(b'\t', line)
    {
        let (text, rest) = line.split_at(at);
        let Ok(text) = std::str::from_utf8(text) else { break };
        let Some(width) =
            text.chars().try_fold(0, |width, c| (!c.is_control()).then(|| width + crate::shortlog::wrap::cell(c)))
        else {
            break;
        };
        out.extend_from_slice(text.as_bytes());
        out.extend(std::iter::repeat_n(b' ', tabs - width % tabs));
        line = &rest[1..];
    }
    out.extend_from_slice(line);
}

pub(crate) fn indent(msg: &[u8], tabs: usize, out: &mut Vec<u8>) {
    for line in msg.trim_ascii_end().split(|&b| b == b'\n') {
        let line = line.trim_ascii_end();
        out.extend_from_slice(b"    ");
        expand(line, tabs, out);
        out.push(b'\n');
    }
}

pub(crate) struct Entry<'a, H: HashKind> {
    pub(crate) id: Id<H>,
    pub(crate) commit: Commit<'a, H>,
    pub(crate) raw: &'a [u8],
    pub(crate) encoding: Option<&'a [u8]>,
    pub(crate) store: &'a ObjectStore<H>,
    pub(crate) minimum: usize,
    pub(crate) width: Option<usize>,
    pub(crate) refs: &'a [u8],
    pub(crate) notes: &'a [u8],
}
impl<H: HashKind> Entry<'_, H> {
    fn oid(&self, id: Id<H>, short: bool, out: &mut Vec<u8>) -> Result<()> {
        let hex = id.hex();
        let bytes = if !short {
            hex.as_bytes()
        } else if id == self.id
            && let Some(width) = self.width
        {
            hex.as_bytes().get(..width).ok_or_else(|| Error::invalid("invalid abbreviation length"))?
        } else {
            revision::abbreviated(self.store, id, &hex, self.minimum)?
        };
        out.extend_from_slice(bytes);
        Ok(())
    }
    fn parents(&self, ids: impl Iterator<Item = Id<H>>, short: bool, out: &mut Vec<u8>) -> Result<()> {
        for (i, p) in ids.enumerate() {
            if i != 0 {
                out.push(b' ');
            }
            self.oid(p, short, out)?;
        }
        Ok(())
    }
    fn decorate(refs: &[u8], colour: Option<&crate::colour::Palette>, out: &mut Vec<u8>) {
        if !refs.is_empty() {
            let paint = colour.map_or(b"".as_slice(), |c| c.slot("commit", b"\x1b[33m"));
            let reset = colour.map_or(b"".as_slice(), |c| c.reset());
            out.extend_from_slice(paint);
            out.extend_from_slice(b" (");
            out.extend_from_slice(reset);
            out.extend_from_slice(refs);
            out.extend_from_slice(paint);
            out.push(b')');
            out.extend_from_slice(reset);
        }
    }
    pub(crate) fn render(&self, fmt: &Format, out: &mut Vec<u8>) -> Result<()> {
        self.render_with_parents(fmt, out, None)
    }

    pub(crate) fn render_with_parents(
        &self,
        fmt: &Format,
        out: &mut Vec<u8>,
        rewritten: Option<&[Id<H>]>,
    ) -> Result<()> {
        self.render_fields(fmt, out, rewritten, None, None).map(|_| ())
    }

    pub(crate) fn render_fields(
        &self,
        fmt: &Format,
        out: &mut Vec<u8>,
        rewritten: Option<&[Id<H>]>,
        mut signatures: Option<&mut crate::log::signatures::Fields<'_, '_>>,
        mut reflog: Option<Reflog<'_>>,
    ) -> Result<usize> {
        let start = out.len();
        let parents = || display_parents(&self.commit, rewritten);
        let msg = self.commit.message();
        let commit_colour = fmt.colour.slot("commit", b"\x1b[33m");
        if let Some(mut pattern) = reflog.as_ref().map(|log| log.pattern).or_else(|| fmt.custom()) {
            // The caller may batch several records in out, including their separators.
            let entry_start = out.len();
            let author = Person::parse(self.raw, b"author ");
            let committer = Person::parse(self.raw, b"committer ");
            let (title, body) = message(msg);
            let mut auto = false;
            // One pattern can switch between plain and colored decorations.
            // Ref names cannot contain ESC, so only renderer-supplied colors are removed.
            let plain = std::cell::LazyCell::new(|| {
                let mut names = Vec::new();
                let mut rest = self.refs;
                while let Some((&byte, tail)) = rest.split_first() {
                    if let Some(len) = crate::shortlog::wrap::colour_len(rest) {
                        rest = &rest[len..];
                    } else {
                        names.push(byte);
                        rest = tail;
                    }
                }
                names
            });
            let labels = |auto: bool| if auto || !self.refs.contains(&0x1b) { self.refs } else { plain.as_slice() };
            let mut padding: Option<(layout::Padding<'_>, Option<usize>)> = None;
            let mut wrap = layout::Wrap::default();
            while let Some(i) = pattern.iter().position(|&b| b == b'%') {
                let (literal, rest) = pattern.split_at(i);
                out.extend_from_slice(literal);
                let mut rest = rest.strip_prefix(b"%").unwrap_or_default();
                let modifier = match rest.split_first() {
                    Some((&m @ (b'+' | b'-' | b' '), tail)) => {
                        rest = tail;
                        m
                    }
                    _ => 0,
                };
                let start = out.len();
                let Some((&c, tail)) = rest.split_first() else {
                    if modifier == 0 {
                        out.push(b'%');
                    }
                    pattern = b"";
                    break;
                };
                pattern = tail;
                match c {
                    b'<' | b'>' => {
                        let Ok((pad, rest)) = layout::Padding::parse(c, tail, fmt.graph_margin) else {
                            out.extend_from_slice(&[b'%', c]);
                            continue;
                        };
                        // A padding asked for while one waits is its empty field,
                        // and goes with it (pretty.c:format_and_pad_commit).
                        match padding.take() {
                            Some((waiting, field)) => {
                                let at = field.unwrap_or(out.len());
                                waiting.apply(entry_start, at, out);
                            }
                            None => padding = Some((pad, None)),
                        }
                        pattern = rest;
                        continue;
                    }
                    b'w' if tail.starts_with(b"(") => {
                        if modifier != 0 {
                            out.extend_from_slice(&[b'%', modifier, c]);
                            continue;
                        }
                        let Ok((spec, next)) = layout::arguments(tail) else {
                            out.extend_from_slice(b"%w");
                            continue;
                        };
                        let Ok(mut next_wrap) = layout::Wrap::parse(spec) else {
                            out.extend_from_slice(b"%w");
                            continue;
                        };
                        if let Some((pad, field)) = padding.take() {
                            let at = field.unwrap_or(start);
                            pad.apply(entry_start, at, out);
                            // A padded %w formats an empty field before wrapping the entry.
                            if next_wrap.format != wrap.format {
                                next_wrap.start = entry_start;
                                wrap = next_wrap;
                            }
                        } else if next_wrap.format != wrap.format {
                            wrap.finish(out)?;
                            next_wrap.start = out.len();
                            wrap = next_wrap;
                        }
                        pattern = next;
                        continue;
                    }
                    b'g' if matches!(tail.first(), Some(b'D' | b'd' | b's' | b'n' | b'N' | b'e' | b'E')) => {
                        let (&code, next) = tail.split_first().ok_or_else(|| Error::invalid("reflog field"))?;
                        pattern = next;
                        if let Some(log) = &mut reflog {
                            match code {
                                b'D' | b'd' => (log.selector)(code == b'd', out)?,
                                b's' => out.extend_from_slice(log.message),
                                b'N' | b'E' => fmt.map.apply(log.who).field(code, &fmt.date, out)?,
                                _ => log.who.field(code, &fmt.date, out)?,
                            }
                        }
                    }
                    b'S' if !fmt.source_disabled => out.extend_from_slice(&fmt.source),
                    b'%' => out.push(b'%'),
                    b'n' => out.push(b'\n'),
                    b'H' | b'h' => {
                        if auto {
                            out.extend_from_slice(commit_colour);
                        }
                        self.oid(self.id, c == b'h', out)?;
                        if auto {
                            out.extend_from_slice(fmt.colour.reset());
                        }
                    }
                    b'T' | b't' => self.oid(self.commit.tree, c == b't', out)?,
                    b'P' | b'p' => self.parents(parents(), c == b'p', out)?,
                    b'a' | b'c' if tail.first().is_some_and(|v| b"nNeElLtrhdDiIs".contains(v)) => {
                        let (&code, next) = tail.split_first().ok_or_else(|| Error::invalid("pretty field"))?;
                        pattern = next;
                        let person = if c == b'a' { author } else { committer };
                        let person = if matches!(code, b'N' | b'E' | b'L') { fmt.map.apply(person) } else { person };
                        person.field(code, &fmt.date, out)?;
                    }
                    b'm' => out.push(fmt.mark.unwrap_or(b'>')),
                    b'f' => filename(title, out),
                    b'(' if tail.starts_with(b"describe)") || tail.starts_with(b"describe:") => {
                        let (_, next) = layout::arguments(rest)?;
                        let value =
                            fmt.description.as_ref().ok_or_else(|| Error::unsupported("describe outside log"))?;
                        out.extend_from_slice(value);
                        pattern = next;
                    }
                    b'(' if tail.starts_with(b"trailers") => {
                        let (spec, next) = layout::arguments(rest)?;
                        let args = spec.strip_prefix(b"trailers:").unwrap_or_default();
                        trailers::render(msg, args, out);
                        pattern = next;
                    }
                    b'(' if tail.starts_with(b"decorate:") => {
                        let (args, next) = layout::arguments(rest)?;
                        layout::decorations(labels(auto), args.strip_prefix(b"decorate:").unwrap_or_default(), out)?;
                        pattern = next;
                    }
                    b'(' if tail.starts_with(b"decorate)") => {
                        Self::decorate(labels(auto), auto.then_some(&fmt.colour), out);
                        pattern = tail.strip_prefix(b"decorate)").unwrap_or_default();
                    }
                    b'C' if tail.starts_with(b"(") && !tail.contains(&b')') => out.extend_from_slice(b"%C"),
                    b'C' => {
                        if let Some(rest) = tail.strip_prefix(b"(") {
                            let end = rest
                                .iter()
                                .position(|&b| b == b')')
                                .ok_or_else(|| Error::invalid("color placeholder"))?;
                            let (spec, next) = rest.split_at(end);
                            auto = spec == b"auto";
                            let field_start = padding.as_ref().map_or(entry_start, |(_, first)| first.unwrap_or(start));
                            if auto && out.len() > field_start {
                                out.extend_from_slice(fmt.colour.reset());
                            } else if !auto && (fmt.colour.enabled() || spec.starts_with(b"always,")) {
                                let name = spec
                                    .strip_prefix(b"always,")
                                    .or_else(|| spec.strip_prefix(b"auto,"))
                                    .unwrap_or(spec);
                                out.extend_from_slice(&crate::colour::parse(name)?);
                            }
                            pattern = next.strip_prefix(b")").unwrap_or_default();
                        } else if let Some((name, next)) = [b"red".as_slice(), b"blue", b"green", b"reset"]
                            .iter()
                            .find_map(|&word| tail.strip_prefix(word).map(|next| (word, next)))
                        {
                            auto = false;
                            if fmt.colour.enabled() {
                                out.extend_from_slice(&crate::colour::parse(name)?);
                            }
                            pattern = next;
                        } else {
                            out.extend_from_slice(b"%C");
                        }
                    }
                    b'G' => {
                        // Git pretty.c checks once at the first unescaped %G, even for an unknown suffix.
                        let info = signatures.as_deref_mut().map(|fields| fields.get::<H>()).transpose()?;
                        if let [code @ (b'?' | b'T' | b'G' | b'S' | b'K' | b'F' | b'P'), next @ ..] = tail {
                            pattern = next;
                            if let Some(info) = info {
                                info.field(*code, out)?;
                            } else if self.commit.signatures().next().is_none() {
                                crate::log::signatures::Details::default().field(*code, out)?;
                            } else {
                                return Err(Error::unsupported("pretty placeholder"));
                            }
                        } else if modifier == 0 {
                            out.extend_from_slice(b"%G");
                        } else {
                            pattern = rest;
                        }
                    }
                    b'd' => Self::decorate(labels(auto), auto.then_some(&fmt.colour), out),
                    b'D' => out.extend_from_slice(labels(auto)),
                    b's' => subject(title, out),
                    b'b' => out.extend_from_slice(body),
                    b'B' => out.extend_from_slice(msg),
                    b'e' => out.extend_from_slice(self.encoding.unwrap_or_default()),
                    b'N' if !fmt.notes_disabled => out.extend_from_slice(self.notes),
                    b'x' if tail.get(..2).is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit)) => {
                        let (hex, next) = tail.split_at_checked(2).ok_or_else(|| Error::invalid("hex escape"))?;
                        out.push(
                            std::str::from_utf8(hex)
                                .ok()
                                .and_then(|s| u8::from_str_radix(s, 16).ok())
                                .ok_or_else(|| Error::invalid("hex escape"))?,
                        );
                        pattern = next;
                    }
                    // An unknown field consumes only the modifier (pretty.c:format_commit_item).
                    _ if modifier != 0 => pattern = rest,
                    _ => out.extend_from_slice(&[b'%', c]),
                }
                if let Some((pad, colour_start)) = padding.take() {
                    // A leading colour modifier belongs to the padded field (pretty.c:format_and_pad_commit).
                    let field = colour_start.unwrap_or(start);
                    if c == b'C' && pattern.starts_with(b"%") {
                        padding = Some((pad, Some(field)));
                        continue;
                    }
                    pad.apply(entry_start, field, out);
                }
                // A modifier refers to the starting column before %>>
                // borrowed any spaces, even after the field moved left.
                let start = start.min(out.len());
                match modifier {
                    b'+' | b' ' if out.len() != start => out.insert(start, if modifier == b'+' { b'\n' } else { b' ' }),
                    b'-' if out.len() == start => {
                        while out.len() > entry_start && out.last() == Some(&b'\n') {
                            out.pop();
                        }
                    }
                    _ => {}
                }
            }
            out.extend_from_slice(pattern);
            return wrap.finish(out).map(|()| start);
        }
        let person = |key| {
            let p = Person::parse(self.raw, key);
            if fmt.use_map { fmt.map.apply(p) } else { p }
        };
        let style = fmt.style.as_slice();
        let tabs = fmt.tabs.unwrap_or(if matches!(style, b"" | b"medium" | b"full" | b"fuller") { 8 } else { 0 });
        if style == b"reference" {
            let author = Person::parse(self.raw, b"author ");
            let (title, _) = message(msg);
            out.extend_from_slice(commit_colour);
            self.oid(self.id, true, out)?;
            out.extend_from_slice(fmt.colour.reset());
            out.extend_from_slice(b" (");
            subject(title, out);
            out.extend_from_slice(b", ");
            date_value(author.date, if fmt.date.is_empty() { b"short" } else { &fmt.date }, out)?;
            out.push(b')');
            return Ok(start);
        }
        if matches!(style, b"email" | b"mboxrd") {
            let author = person(b"author ");
            let (title, body) = message(msg);
            let charset = fmt.mail_charset.as_deref().unwrap_or(b"UTF-8");
            let encode = !fmt.raw_mail_headers;
            let start = if fmt.body_only && out.last() == Some(&b'\n') { out.len() - 1 } else { out.len() };
            if !fmt.body_only {
                out.extend_from_slice(b"From ");
                self.oid(self.id, false, out)?;
                out.extend_from_slice(b" Mon Sep 17 00:00:00 2001\n");
            }
            let body_start = out.len();
            out.extend_from_slice(b"From: ");
            mail::field(out, author.name, true, encode, charset)?;
            out.extend_from_slice(b" <");
            out.extend_from_slice(author.email);
            out.extend_from_slice(b">\nDate: ");
            mail::fold_from(out, start, encode)?;
            date_value(author.date, b"rfc", out)?;
            out.extend_from_slice(if fmt.body_only { b"\nSubject: " } else { b"\nSubject: [PATCH] " });
            let mut text = Vec::new();
            subject(title, &mut text);
            mail::subject(out, &text, encode, charset)?;
            if !msg.is_ascii() || msg.contains(&0x1b) {
                out.extend_from_slice(b"\nMIME-Version: 1.0\nContent-Type: text/plain; charset=");
                out.extend_from_slice(charset);
                out.extend_from_slice(b"\nContent-Transfer-Encoding: 8bit");
            }
            out.extend_from_slice(b"\n\n");
            mail::body(body, style == b"mboxrd", tabs, out);
            return Ok(body_start);
        }
        if !fmt.body_only {
            out.extend_from_slice(commit_colour);
            if style != b"oneline" {
                out.extend_from_slice(b"commit ");
            }
            if let Some(mark) = fmt.mark {
                out.extend_from_slice(&[mark, b' ']);
            }
            self.oid(self.id, fmt.abbrev, out)?;
            if fmt.show_parents {
                for parent in parents() {
                    out.push(b' ');
                    self.oid(parent, fmt.abbrev, out)?;
                }
            }
            out.extend_from_slice(&fmt.child_suffix);
            out.extend_from_slice(fmt.colour.reset());
            if fmt.source_header || !fmt.source.is_empty() {
                out.push(b'\t');
                out.extend_from_slice(&fmt.source);
            }
            if fmt.decorate {
                Self::decorate(self.refs, Some(&fmt.colour), out);
            }
            out.push(if style == b"oneline" { b' ' } else { b'\n' });
        }
        let body_start = out.len();
        if style == b"oneline" {
            subject(message(msg).0, out);
            return Ok(body_start);
        }
        if style == b"raw" {
            let len = self.raw.len().saturating_sub(msg.len());
            let headers = self.raw.get(..len).unwrap_or_default();
            if msg.trim_ascii().is_empty() {
                out.extend_from_slice(headers.trim_ascii_end());
                out.push(b'\n');
            } else {
                out.extend_from_slice(headers);
                indent(skip_blank(msg), tabs, out);
            }
            return Ok(body_start);
        }
        if parents().nth(1).is_some() {
            out.extend_from_slice(b"Merge: ");
            self.parents(parents(), true, out)?;
            out.push(b'\n');
        }
        let author = person(b"author ");
        out.extend_from_slice(if style == b"fuller" { b"Author:     " } else { b"Author: " });
        author.print(out);
        if matches!(style, b"" | b"medium" | b"fuller") {
            out.extend_from_slice(if style == b"fuller" { b"AuthorDate: " } else { b"Date:   " });
            author.display_date(&fmt.date, false, out)?;
            out.push(b'\n');
        }
        if matches!(style, b"full" | b"fuller") {
            let committer = person(b"committer ");
            out.extend_from_slice(if style == b"fuller" { b"Commit:     " } else { b"Commit: " });
            committer.print(out);
            if style == b"fuller" {
                out.extend_from_slice(b"CommitDate: ");
                committer.display_date(&fmt.date, false, out)?;
                out.push(b'\n');
            }
        }
        if !msg.trim_ascii().is_empty() {
            out.push(b'\n');
            indent(if style == b"short" { message(msg).0 } else { skip_blank(msg) }, tabs, out);
        }
        out.extend_from_slice(self.notes);
        Ok(body_start)
    }
}
