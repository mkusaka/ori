use crate::{
    Context,
    colour::Palette,
    grep::pattern::{Origin, Pattern, Settings, Syntax},
};
use fori_core::{Error, Result};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Field {
    Message,
    Reflog,
    Author,
    Committer,
}

#[derive(Default)]
pub(crate) struct Query<'a> {
    pub(super) terms: Vec<(Field, &'a [u8])>,
    pub(super) syntax: Option<Syntax>,
    pub(super) fold: bool,
    pub(super) invert: bool,
    pub(super) all: bool,
}

pub(crate) struct Filter {
    message: Vec<Pattern>,
    reflog: Vec<Pattern>,
    author: Vec<Pattern>,
    committer: Vec<Pattern>,
    all: bool,
    invert: bool,
    colours: Option<Palette>,
}

impl<'a> Query<'a> {
    pub(crate) fn option(&mut self, arg: &'a [u8]) -> bool {
        match arg {
            b"--regexp-ignore-case" | b"-i" => self.fold = true,
            b"--invert-grep" => self.invert = true,
            b"--all-match" | b"--no-all-match" => self.all = arg == b"--all-match",
            b"--basic-regexp" => self.syntax = Some(Syntax::Basic),
            b"-F" | b"--fixed-strings" => self.syntax = Some(Syntax::Fixed),
            b"-E" | b"--extended-regexp" => self.syntax = Some(Syntax::Extended),
            b"-P" | b"--perl-regexp" => self.syntax = Some(Syntax::Perl),
            _ if let Some(value) = arg.strip_prefix(b"--author=") => self.terms.push((Field::Author, value)),
            _ if let Some(value) = arg.strip_prefix(b"--committer=") => self.terms.push((Field::Committer, value)),
            _ if let Some(value) = arg.strip_prefix(b"--grep=") => self.terms.push((Field::Message, value)),
            _ => return false,
        }
        true
    }

    pub(crate) fn compile(self, ctx: &Context<'_>, colour: bool) -> Result<Option<Filter>> {
        if self.terms.is_empty() {
            return Ok(None);
        }
        let config = &ctx.repo.config;
        let syntax = if let Some(syntax) = self.syntax {
            syntax
        } else {
            match config.raw("grep.patterntype") {
                Some(None) => return Err(Error::invalid("missing value for 'grep.patterntype'")),
                None | Some(Some(b"default")) if config.boolean("grep.extendedregexp", false)? => Syntax::Extended,
                None | Some(Some(b"default" | b"basic")) => Syntax::Basic,
                Some(Some(b"fixed")) => Syntax::Fixed,
                Some(Some(b"extended")) => Syntax::Extended,
                Some(Some(b"perl")) => Syntax::Perl,
                _ => return Err(Error::invalid("invalid grep.patternType")),
            }
        };
        let settings = Settings { syntax, fold: self.fold, ..Settings::default() };
        let mut message = Vec::new();
        let mut reflog = Vec::new();
        let mut author = Vec::new();
        let mut committer = Vec::new();
        // grep.c compiles headers before regular patterns, in input order within each group.
        let headers = self.terms.iter().filter(|(field, _)| *field != Field::Message);
        let messages = self.terms.iter().filter(|(field, _)| *field == Field::Message);
        for &(field, raw) in headers.chain(messages) {
            let (group, origin) = match field {
                Field::Message => (&mut message, Origin::Command),
                Field::Reflog => (&mut reflog, Origin::Header),
                Field::Author => (&mut author, Origin::Header),
                Field::Committer => (&mut committer, Origin::Header),
            };
            for term in raw.split(|&b| b == b'\n') {
                // In a boolean search, leading .* and trailing empty Perl
                // captures do not affect a literal match. Keep the original bytes.
                let mut literal = term.strip_prefix(b".*").unwrap_or(term);
                if syntax == Syntax::Perl {
                    while let Some(rest) = literal.strip_suffix(b"()") {
                        literal = rest;
                    }
                }
                if !colour
                    && !self.fold
                    && syntax != Syntax::Fixed
                    && !literal.is_empty()
                    && crate::grep::pattern::fixed(literal)
                {
                    group.push(Pattern::compile(literal, Settings { syntax: Syntax::Fixed, ..settings })?);
                } else {
                    group.push(origin.compile(term, settings)?);
                }
            }
        }
        let colours = if colour && !self.invert { Some(ctx.colour("grep")?.force(true)) } else { None };
        Ok(Some(Filter { message, reflog, author, committer, invert: self.invert, all: self.all, colours }))
    }
}

impl Filter {
    pub(crate) fn messages(ctx: &Context<'_>, patterns: &[&[u8]]) -> Result<Option<Self>> {
        let terms = patterns.iter().map(|&p| (Field::Message, p)).collect();
        Query { terms, ..Default::default() }.compile(ctx, false)
    }

    fn hit(patterns: &[Pattern], line: &[u8]) -> Result<bool> {
        for pattern in patterns {
            if pattern.find(line, 0)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub(super) fn identities(&self) -> bool {
        !self.author.is_empty() || !self.committer.is_empty()
    }

    pub(crate) fn matches(
        &self,
        raw: &[u8],
        message: &[u8],
        fmt: &crate::pretty::Format,
        scratch: &mut Vec<u8>,
    ) -> Result<bool> {
        // Each header group is required, even when message grep is inverted.
        for (prefix, group) in [(b"author ".as_slice(), &self.author), (b"committer ", &self.committer)] {
            if group.is_empty() {
                continue;
            }
            let Some(person) =
                raw.split(|&b| b == b'\n').take_while(|s| !s.is_empty()).find_map(|h| h.strip_prefix(prefix))
            else {
                return Ok(false);
            };
            let end = person.iter().rposition(|&b| b == b'>').and_then(|n| person.get(..=n)).unwrap_or(person);
            let identity = if fmt.use_map {
                let original = crate::pretty::Person::parse(end, b"");
                let mapped = fmt.map.apply(original);
                if mapped.name == original.name && mapped.email == original.email {
                    end
                } else {
                    scratch.clear();
                    scratch.extend_from_slice(mapped.name);
                    scratch.extend_from_slice(b" <");
                    scratch.extend_from_slice(mapped.email);
                    scratch.push(b'>');
                    scratch.as_slice()
                }
            } else {
                end
            };
            if !Self::hit(group, identity)? {
                return Ok(false);
            }
        }
        self.matches_message(message)
    }

    fn found(patterns: &[Pattern], message: &[u8]) -> Result<bool> {
        for line in message.split_inclusive(|&b| b == b'\n') {
            if Self::hit(patterns, line.strip_suffix(b"\n").unwrap_or(line))? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn matches_reflog(&self, message: &[u8]) -> Result<bool> {
        Ok(self.reflog.is_empty() || Self::found(&self.reflog, message)?)
    }

    pub(crate) fn matches_message(&self, message: &[u8]) -> Result<bool> {
        if self.message.is_empty() {
            return Ok(true);
        }
        if self.all {
            for pattern in &self.message {
                if !Self::found(std::slice::from_ref(pattern), message)? {
                    return Ok(self.invert);
                }
            }
            Ok(!self.invert)
        } else {
            Ok(Self::found(&self.message, message)? != self.invert)
        }
    }

    pub(super) fn highlight(&self, bytes: &[u8], out: &mut Vec<u8>) -> Result<()> {
        let Some(colours) = &self.colours else {
            out.extend_from_slice(bytes);
            return Ok(());
        };
        let selected = colours.slot("selected", b"");
        let matched = colours.slot("matchSelected", colours.slot("match", b"\x1b[1;31m"));
        for raw in bytes.split_inclusive(|&b| b == b'\n') {
            let line = raw.strip_suffix(b"\n").unwrap_or(raw);
            let selected_field = line
                .strip_prefix(b"    ")
                .map(|s| (s, &self.message))
                .or_else(|| line.strip_prefix(b"Author:").map(|s| (s.trim_ascii_start(), &self.author)))
                .or_else(|| line.strip_prefix(b"Commit:").map(|s| (s.trim_ascii_start(), &self.committer)));
            let Some((content, patterns)) = selected_field.filter(|(_, group)| !group.is_empty()) else {
                out.extend_from_slice(raw);
                continue;
            };
            out.extend_from_slice(line.get(..line.len().saturating_sub(content.len())).unwrap_or_default());
            let mut paint = |style: &[u8], segment: &[u8]| {
                if !segment.is_empty() {
                    out.extend_from_slice(style);
                    out.extend_from_slice(segment);
                    if !style.is_empty() {
                        out.extend_from_slice(colours.reset());
                    }
                }
            };
            let mut offset = 0;
            while offset < content.len() {
                let mut best: Option<std::ops::Range<usize>> = None;
                for pattern in patterns {
                    if let Some(hit) = pattern.find(content, offset)?
                        && !hit.is_empty()
                        && best.as_ref().is_none_or(|b| hit.start < b.start || hit.start == b.start && hit.end > b.end)
                    {
                        best = Some(hit);
                    }
                }
                let Some(hit) = best else { break };
                paint(selected, content.get(offset..hit.start).unwrap_or_default());
                paint(matched, content.get(hit.clone()).unwrap_or_default());
                offset = hit.end;
            }
            paint(if offset == 0 { b"" } else { selected }, content.get(offset..).unwrap_or_default());
            if raw.ends_with(b"\n") {
                out.push(b'\n');
            }
        }
        Ok(())
    }
}
