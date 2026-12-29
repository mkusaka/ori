use crate::{
    Context,
    colour::Palette,
    grep::pattern::{Pattern, Settings, Syntax},
};
use fori_core::{Error, Result};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Field {
    Message,
    Author,
    Committer,
}

#[derive(Default)]
pub(super) struct Query<'a> {
    pub(super) terms: Vec<(Field, &'a [u8])>,
    pub(super) syntax: Option<Syntax>,
    pub(super) fold: bool,
    pub(super) invert: bool,
}

pub(super) struct Filter {
    field: Field,
    patterns: Vec<Pattern>,
    invert: bool,
    colours: Option<Palette>,
}

impl Query<'_> {
    pub(super) fn compile(self, ctx: &Context<'_>, colour: bool) -> Result<Option<Filter>> {
        let Some(&(field, _)) = self.terms.first() else { return Ok(None) };
        if self.terms.iter().any(|&(f, _)| f != field) || self.invert && field != Field::Message {
            return Err(Error::unsupported("mixed log grep fields"));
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
        let patterns = self
            .terms
            .into_iter()
            .flat_map(|(_, raw)| raw.split(|&b| b == b'\n'))
            .map(|term| Pattern::compile(term, settings))
            .collect::<Result<_>>()?;
        let colours = if colour && !self.invert { Some(ctx.colour("grep")?.force(true)) } else { None };
        Ok(Some(Filter { field, patterns, invert: self.invert, colours }))
    }
}

impl Filter {
    fn hit(&self, line: &[u8]) -> Result<bool> {
        for pattern in &self.patterns {
            if pattern.find(line, 0)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub(super) fn matches(&self, raw: &[u8], message: &[u8]) -> Result<bool> {
        let prefix = match self.field {
            Field::Author => b"author ".as_slice(),
            Field::Committer => b"committer ".as_slice(),
            Field::Message => {
                for line in message.split_inclusive(|&b| b == b'\n') {
                    if self.hit(line.strip_suffix(b"\n").unwrap_or(line))? {
                        return Ok(!self.invert);
                    }
                }
                return Ok(self.invert);
            }
        };
        for header in raw.split(|&b| b == b'\n').take_while(|s| !s.is_empty()) {
            if let Some(person) = header.strip_prefix(prefix) {
                let end = person.iter().rposition(|&b| b == b'>').and_then(|n| person.get(..=n)).unwrap_or(person);
                return self.hit(end);
            }
        }
        Ok(false)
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
            let content = match self.field {
                Field::Message => line.strip_prefix(b"    "),
                Field::Author => line.strip_prefix(b"Author:").map(<[u8]>::trim_ascii_start),
                Field::Committer => line.strip_prefix(b"Commit:").map(<[u8]>::trim_ascii_start),
            };
            let Some(content) = content else {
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
                for pattern in &self.patterns {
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
