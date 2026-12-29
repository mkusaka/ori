//! Pickaxe filters file pairs after rename selection, before output names,
//! stats or patches. -G inspects edited lines; -S compares occurrence counts.
use crate::grep::pattern::{Pattern, Settings, Syntax};
use fori_core::{Error, Result};
use fori_diff::text::{Options, Workspace, is_binary};

pub(super) enum Search {
    Occurrences(Pattern),
    Lines(regex::bytes::Regex),
}

#[derive(Default)]
pub(super) struct Request<'a> {
    expression: Option<(u8, &'a [u8])>,
    pub(super) regex: bool,
    pub(super) fold: bool,
}

impl<'a> Request<'a> {
    pub(super) fn set(&mut self, flag: u8, value: &'a [u8]) -> Result<()> {
        if self.expression.is_some_and(|(old, _)| old != flag) {
            return Err(Error::invalid("options '-G', '-S', and '--find-object' cannot be used together"));
        }
        if value.is_empty() {
            return Err(Error::invalid("pickaxe requires a non-empty argument"));
        }
        self.expression = Some((flag, value));
        Ok(())
    }

    pub(super) fn compile(self) -> Result<Option<Search>> {
        let Some((flag, pattern)) = self.expression else { return Ok(None) };
        if flag == b'G' && self.regex {
            return Err(Error::invalid("options '-G' and '--pickaxe-regex' cannot be used together"));
        }
        let syntax = if flag == b'G' || self.regex { Syntax::Extended } else { Syntax::Fixed };
        let utf = syntax == Syntax::Fixed && self.fold && !pattern.is_ascii() && crate::grep::utf_locale();
        let settings = Settings { syntax, fold: self.fold, utf, ..Settings::default() };
        if flag == b'G' {
            // Only existence matters, so nested quantifiers need no longest-match selection.
            let text = std::str::from_utf8(pattern).map_err(|_| Error::unsupported("non-UTF-8 pickaxe regex"))?;
            let expression = crate::grep::pattern::translate(text, settings)?;
            if expression.contains("(?") {
                return Err(Error::unsupported("extended pickaxe regex syntax"));
            }
            let regex = regex::bytes::RegexBuilder::new(&expression)
                .unicode(false)
                .case_insensitive(self.fold)
                .build()
                .map_err(|_| Error::invalid("invalid pickaxe regex"))?;
            return Ok(Some(Search::Lines(regex)));
        }
        Ok(Some(Search::Occurrences(Pattern::compile(pattern, settings)?)))
    }
}

fn count(pattern: &Pattern, data: &[u8]) -> Result<usize> {
    if data.is_empty() {
        return Ok(0);
    }
    let mut start = 0;
    let mut hits = 0usize;
    while let Some(found) = pattern.find(data, start)? {
        hits = hits.saturating_add(1);
        if found.end == data.len() {
            break;
        }
        start = if found.is_empty() { found.end.saturating_add(1) } else { found.end };
    }
    Ok(hits)
}

impl Search {
    pub(super) fn matches(
        &self,
        workspace: &mut Workspace,
        old: &[u8],
        new: &[u8],
        options: Options<'_>,
        text: bool,
    ) -> Result<bool> {
        if old == new {
            return Ok(false);
        }
        let pattern = match self {
            Self::Occurrences(pattern) => return Ok(count(pattern, old)? != count(pattern, new)?),
            Self::Lines(pattern) => pattern,
        };
        if !text && (is_binary(old) || is_binary(new)) {
            return Ok(false);
        }
        if old.len().max(new.len()) > 1023 * 1024 * 1024 {
            return Err(Error::unsupported("large pickaxe text"));
        }
        let edits = workspace.diff(old, new, options);
        for (data, before) in [(old, true), (new, false)] {
            let mut changes = edits
                .iter()
                .filter(|edit| !edit.ignorable)
                .map(|edit| if before { &edit.old } else { &edit.new })
                .peekable();
            for (index, line) in data.split_inclusive(|&b| b == b'\n').enumerate() {
                while changes.next_if(|span| span.end <= index).is_some() {}
                let Some(span) = changes.peek() else { break };
                if span.contains(&index) && pattern.is_match(line.strip_suffix(b"\n").unwrap_or(line)) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
