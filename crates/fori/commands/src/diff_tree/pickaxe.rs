//! Pickaxe filters file pairs after rename selection, before output names,
//! stats or patches. -G inspects edited lines; -S compares occurrence counts.
use crate::grep::pattern::{Pattern, Settings, Syntax};
use fori_core::{Error, Result};
use fori_diff::text::{Workspace, is_binary};

const MIXED: &str = "options '-G', '-S', and '--find-object' cannot be used together";

fn regex_error(err: Error) -> Error {
    match err.reason() {
        fori_core::Reason::Invalid(detail) => Error::invalid(format!("invalid regex: {detail}")),
        _ => err,
    }
}

pub(super) enum Search {
    Occurrences { pattern: Pattern, by_line: bool },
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
        if value.is_empty() {
            return Err(Error::invalid(format!("-{} requires a non-empty argument", char::from(flag))));
        }
        if self.expression.is_some_and(|(old, _)| old != flag) {
            return Err(Error::invalid(MIXED));
        }
        self.expression = Some((flag, value));
        Ok(())
    }

    pub(super) fn compile(self, objects: bool, all: bool) -> Result<Option<Search>> {
        if objects && self.expression.is_some() {
            return Err(Error::invalid(MIXED));
        }
        if objects && all {
            return Err(Error::invalid(
                "options '--pickaxe-all' and '--find-object' cannot be used together, use '--pickaxe-all' with '-G' and '-S'",
            ));
        }
        if objects && self.regex {
            return Err(Error::unsupported("object search with --pickaxe-regex"));
        }
        let Some((flag, pattern)) = self.expression else { return Ok(None) };
        if flag == b'G' && self.regex {
            return Err(Error::invalid(
                "options '-G' and '--pickaxe-regex' cannot be used together, use '--pickaxe-regex' with '-S'",
            ));
        }
        let syntax = if flag == b'G' || self.regex { Syntax::Extended } else { Syntax::Fixed };
        let utf = syntax == Syntax::Fixed && self.fold && !pattern.is_ascii() && crate::grep::utf_locale();
        let settings = Settings { syntax, fold: self.fold, utf, ..Settings::default() };
        if flag == b'G' {
            // Only existence matters, so nested quantifiers need no longest-match selection.
            let text = std::str::from_utf8(pattern).map_err(|_| Error::unsupported("non-UTF-8 pickaxe regex"))?;
            let expression = crate::grep::pattern::translate(text, settings).map_err(regex_error)?;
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
        // REG_NEWLINE anchors and negated classes apply per line. Literal needles may span lines.
        let by_line = self.regex && !pattern.contains(&b'\n') && (pattern.contains(&b'^') || pattern.contains(&b'$'));
        Ok(Some(Search::Occurrences { pattern: Pattern::compile(pattern, settings).map_err(regex_error)?, by_line }))
    }
}

fn count(pattern: &Pattern, data: &[u8], by_line: bool) -> Result<usize> {
    if by_line {
        return data
            .split_inclusive(|&b| b == b'\n')
            .try_fold(0, |hits, line| Ok(hits + occurrences(pattern, line.strip_suffix(b"\n").unwrap_or(line))?));
    }
    if data.is_empty() {
        return Ok(0);
    }
    occurrences(pattern, data)
}

fn occurrences(pattern: &Pattern, data: &[u8]) -> Result<usize> {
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
        text: bool,
        binary: Option<bool>,
    ) -> Result<bool> {
        if old == new {
            return Ok(false);
        }
        let pattern = match self {
            Self::Occurrences { pattern, by_line } => {
                return Ok(count(pattern, old, *by_line)? != count(pattern, new, *by_line)?);
            }
            Self::Lines(pattern) => pattern,
        };
        if !text && binary.unwrap_or_else(|| is_binary(old) || is_binary(new)) {
            return Ok(false);
        }
        if old.len().max(new.len()) > 1023 * 1024 * 1024 {
            return Err(Error::unsupported("large pickaxe text"));
        }
        // A line absent from both inputs cannot appear in the diff.
        if ![old, new].into_iter().any(|data| data.split(|&b| b == b'\n').any(|line| pattern.is_match(line))) {
            return Ok(false);
        }
        // Git searches a plain textual diff, independently of output whitespace and -I rules.
        workspace.diff(old, new, Default::default());
        for (data, before) in [(old, true), (new, false)] {
            for edit in workspace.edits().iter().filter(|edit| !edit.ignorable) {
                for index in if before { edit.old.clone() } else { edit.new.clone() } {
                    let line = workspace.line(before, data, index);
                    if pattern.is_match(line.strip_suffix(b"\n").unwrap_or(line)) {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }
}
