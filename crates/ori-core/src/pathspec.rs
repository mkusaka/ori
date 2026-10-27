//! Pathspec parsing and matching for Git's common path-selection syntax.

use std::env;

use crate::attributes::{AttributeSet, AttributeValue};
use crate::wildmatch::{WM_CASEFOLD, WM_PATHNAME, wildmatch};
use crate::{Error, Result};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GlobalPathspecFlags {
    pub literal: bool,
    pub glob: bool,
    pub noglob: bool,
    pub icase: bool,
}

impl GlobalPathspecFlags {
    /// Read the process-wide `GIT_*_PATHSPECS` switches.
    pub fn from_environment() -> Self {
        let enabled = |key: &str| {
            env::var_os(key).is_some_and(|value| {
                let value = value.to_string_lossy();
                ["1", "true", "yes", "on"]
                    .iter()
                    .any(|truthy| value.eq_ignore_ascii_case(truthy))
            })
        };
        Self {
            literal: enabled("GIT_LITERAL_PATHSPECS"),
            glob: enabled("GIT_GLOB_PATHSPECS"),
            noglob: enabled("GIT_NOGLOB_PATHSPECS"),
            icase: enabled("GIT_ICASE_PATHSPECS"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchKind {
    Exact,
    LeadingDirectory,
    Wildcard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathspecMatch {
    /// Index into the positive input items. `None` denotes implicit `.` when
    /// the pathspec contains exclusions only.
    pub item_index: Option<usize>,
    pub kind: MatchKind,
}

#[derive(Clone, Debug)]
struct Requirement {
    name: Vec<u8>,
    expected: AttributeValue,
}

#[derive(Clone, Debug)]
struct Item {
    original: Vec<u8>,
    pattern: Vec<u8>,
    negative: bool,
    literal: bool,
    pathname: bool,
    icase: bool,
    top: bool,
    requirements: Vec<Requirement>,
    wildcard: bool,
}

#[derive(Clone, Debug)]
pub struct Pathspec {
    items: Vec<Item>,
    has_positive: bool,
}

impl Pathspec {
    /// Parse pathspecs relative to `prefix` and reject paths escaping
    /// `repository_root`. `items` and all paths remain byte-oriented.
    pub fn parse(
        items: &[Vec<u8>],
        prefix: &[u8],
        repository_root: &[u8],
        global: GlobalPathspecFlags,
    ) -> Result<Self> {
        let mut parsed = Vec::with_capacity(items.len());
        for original in items {
            let mut item = parse_item(original, global)?;
            item.pattern = resolve_pattern(&item, prefix, repository_root)?;
            item.wildcard = !item.literal && has_wildcard(&item.pattern);
            parsed.push(item);
        }
        if !global.literal && items.iter().any(|item| item.as_slice() == b":") && items.len() > 1 {
            return Err(Error::fatal("':' with other pathspecs is not supported"));
        }
        let has_positive = parsed.iter().any(|item| !item.negative);
        Ok(Self {
            items: parsed,
            has_positive,
        })
    }

    /// Match a repository-relative path and optionally its resolved attributes.
    /// Exclude items subtract from all positive matches; an exclusion-only
    /// pathspec starts from the implicit all-paths set.
    pub fn match_path(
        &self,
        path: &[u8],
        attributes: Option<&AttributeSet>,
    ) -> Option<PathspecMatch> {
        let mut first_positive = None;
        let mut excluded = false;
        for (index, item) in self.items.iter().enumerate() {
            if !requirements_match(&item.requirements, attributes) {
                continue;
            }
            let Some(kind) = item_matches(item, path) else {
                continue;
            };
            if item.negative {
                excluded = true;
            } else if first_positive.is_none() {
                first_positive = Some(PathspecMatch {
                    item_index: Some(index),
                    kind,
                });
            }
        }
        if excluded {
            return None;
        }
        if self.has_positive {
            first_positive
        } else {
            Some(PathspecMatch {
                item_index: None,
                kind: MatchKind::Exact,
            })
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The resolved positive patterns, or `None` when any of them is a wildcard.
    pub fn literal_patterns(&self) -> Option<Vec<&[u8]>> {
        self.items
            .iter()
            .filter(|item| !item.negative)
            .map(|item| (!item.wildcard).then_some(item.pattern.as_slice()))
            .collect()
    }
}

fn parse_item(original: &[u8], global: GlobalPathspecFlags) -> Result<Item> {
    if original.is_empty() {
        return Err(Error::fatal(
            "empty string is not a valid pathspec. please use . instead if you meant to match all paths",
        ));
    }
    let mut item = Item {
        original: original.to_vec(),
        pattern: Vec::new(),
        negative: false,
        literal: global.noglob,
        pathname: global.glob && !global.noglob,
        icase: global.icase,
        top: false,
        requirements: Vec::new(),
        wildcard: false,
    };

    // Global literal mode treats even the magic introducer as path bytes.
    if global.literal {
        item.literal = true;
        item.pattern = trim_trailing_slashes(original).to_vec();
        return Ok(item);
    }

    let mut raw_pattern = original;
    let mut explicit_glob = false;
    let mut explicit_literal = false;
    if original.starts_with(b":(") {
        let Some(close) = original.iter().position(|&byte| byte == b')') else {
            return Err(invalid_magic(b"", original));
        };
        let magic = &original[2..close];
        raw_pattern = &original[close + 1..];
        for word in magic.split(|&byte| byte == b',') {
            if word == b"top" {
                item.top = true;
            } else if word == b"icase" {
                item.icase = true;
            } else if word == b"literal" {
                item.literal = true;
                explicit_literal = true;
            } else if word == b"glob" {
                item.pathname = true;
                item.literal = false;
                explicit_glob = true;
            } else if word == b"exclude" || word == b"!" || word == b"^" {
                item.negative = true;
            } else if let Some(attrs) = word.strip_prefix(b"attr:") {
                if attrs.iter().all(u8::is_ascii_whitespace) || attrs.is_empty() {
                    return Err(Error::fatal("attr spec must not be empty"));
                }
                item.requirements.extend(parse_requirements(attrs));
            } else if !word.is_empty() {
                return Err(invalid_magic(word, original));
            }
        }
        if explicit_literal && explicit_glob {
            return Err(Error::fatal(format!(
                "{}: 'literal' and 'glob' are incompatible",
                String::from_utf8_lossy(original)
            )));
        }
    } else if original.starts_with(b":/") {
        item.top = true;
        raw_pattern = &original[2..];
        if raw_pattern.first() == Some(&b'!') || raw_pattern.first() == Some(&b'^') {
            item.negative = true;
            raw_pattern = &raw_pattern[1..];
        }
    } else if original.starts_with(b":!") || original.starts_with(b":^") {
        item.negative = true;
        raw_pattern = &original[2..];
    } else if original == b":" {
        item.top = true;
        raw_pattern = b"";
    } else if original.starts_with(b":") {
        // The only short pathspec signatures are '/', '!' and '^'.
        let word = original.get(1..2).unwrap_or_default();
        return Err(invalid_magic(word, original));
    }

    item.pattern = trim_trailing_slashes(raw_pattern).to_vec();
    Ok(item)
}

fn trim_trailing_slashes(path: &[u8]) -> &[u8] {
    let Some(end) = path.iter().rposition(|byte| *byte != b'/') else {
        return path;
    };
    &path[..end + 1]
}

fn invalid_magic(magic: &[u8], original: &[u8]) -> Error {
    Error::fatal(format!(
        "Invalid pathspec magic '{}' in '{}'",
        String::from_utf8_lossy(magic),
        String::from_utf8_lossy(original)
    ))
}

fn parse_requirements(input: &[u8]) -> Vec<Requirement> {
    input
        .split(|&byte| byte.is_ascii_whitespace())
        .filter(|part| !part.is_empty())
        .map(|requirement| {
            if requirement[0] == b'-' {
                Requirement {
                    name: requirement[1..].to_vec(),
                    expected: AttributeValue::Unset,
                }
            } else if requirement[0] == b'!' {
                Requirement {
                    name: requirement[1..].to_vec(),
                    expected: AttributeValue::Unspecified,
                }
            } else if let Some(equal) = requirement.iter().position(|&byte| byte == b'=') {
                Requirement {
                    name: requirement[..equal].to_vec(),
                    expected: AttributeValue::Value(requirement[equal + 1..].to_vec()),
                }
            } else {
                Requirement {
                    name: requirement.to_vec(),
                    expected: AttributeValue::Set,
                }
            }
        })
        .collect()
}

/// Resolve a literal path argument given relative to `prefix` (the current
/// directory inside the work tree) to a repository-relative path.
pub fn prefix_path(path: &[u8], prefix: &[u8], repository_root: &[u8]) -> Result<Vec<u8>> {
    join_prefix(path, path, false, prefix, repository_root)
}

fn resolve_pattern(item: &Item, prefix: &[u8], repository_root: &[u8]) -> Result<Vec<u8>> {
    if item.original == b":" && item.pattern.is_empty() {
        return Ok(Vec::new());
    }
    join_prefix(
        &item.original,
        &item.pattern,
        item.top,
        prefix,
        repository_root,
    )
}

fn join_prefix(
    original: &[u8],
    pattern: &[u8],
    top: bool,
    prefix: &[u8],
    repository_root: &[u8],
) -> Result<Vec<u8>> {
    let mut combined = Vec::new();
    if !top && !prefix.is_empty() {
        combined.extend_from_slice(prefix.strip_suffix(b"/").unwrap_or(prefix));
        combined.push(b'/');
    }
    let mut pattern = pattern;
    if top && pattern.first() == Some(&b'/') {
        pattern = &pattern[1..];
    } else if !top && pattern.first() == Some(&b'/') {
        return Err(outside_error(original, repository_root));
    }
    combined.extend_from_slice(pattern);

    let absolute = combined.first() == Some(&b'/');
    let mut parts: Vec<&[u8]> = Vec::new();
    for part in combined.split(|&byte| byte == b'/') {
        match part {
            b"" | b"." => {}
            b".." => {
                if parts.pop().is_none() {
                    return Err(outside_error(original, repository_root));
                }
            }
            _ => parts.push(part),
        }
    }
    let mut normalized = Vec::new();
    if absolute {
        normalized.push(b'/');
    }
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            normalized.push(b'/');
        }
        normalized.extend_from_slice(part);
    }
    Ok(normalized)
}

fn outside_error(original: &[u8], repository_root: &[u8]) -> Error {
    let value = String::from_utf8_lossy(original);
    let root = String::from_utf8_lossy(repository_root);
    Error::fatal(format!(
        "{value}: '{value}' is outside repository at '{root}'"
    ))
}

fn has_wildcard(pattern: &[u8]) -> bool {
    let mut escaped = false;
    for &byte in pattern {
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if matches!(byte, b'*' | b'?' | b'[') {
            return true;
        }
    }
    false
}

fn requirements_match(requirements: &[Requirement], attributes: Option<&AttributeSet>) -> bool {
    requirements.iter().all(|requirement| {
        let actual = attributes
            .and_then(|set| set.get(&requirement.name))
            .unwrap_or(&AttributeValue::Unspecified);
        actual == &requirement.expected
    })
}

fn pathspec_glob_match(item: &Item, path: &[u8], flags: u32) -> bool {
    if wildmatch(&item.pattern, path, flags) {
        return true;
    }
    if !item.pathname {
        return false;
    }
    let Some(prefix) = item.pattern.strip_suffix(b"**") else {
        return false;
    };
    if prefix.is_empty() || prefix.ends_with(b"/") {
        return false;
    }
    let mut recursive = Vec::with_capacity(prefix.len() + 3);
    recursive.extend_from_slice(prefix);
    recursive.extend_from_slice(b"/**");
    wildmatch(&recursive, path, flags)
}

fn malformed_glob(pattern: &[u8]) -> bool {
    let mut at = 0;
    while at < pattern.len() {
        match pattern[at] {
            b'\\' => {
                if at + 1 == pattern.len() {
                    return true;
                }
                at += 2;
            }
            b'[' => {
                let mut body = at + 1;
                if matches!(pattern.get(body), Some(b'!' | b'^')) {
                    body += 1;
                }
                if pattern.get(body) == Some(&b']') {
                    body += 1;
                }
                let mut end = body;
                let mut found = false;
                while end < pattern.len() {
                    if pattern[end] == b'\\' {
                        end = (end + 2).min(pattern.len());
                        continue;
                    }
                    if pattern[end] == b'['
                        && pattern.get(end + 1) == Some(&b':')
                        && let Some(posix_end) = pattern[end + 2..]
                            .windows(2)
                            .position(|window| window == b":]")
                    {
                        end += posix_end + 4;
                        continue;
                    }
                    if pattern[end] == b']' {
                        found = true;
                        break;
                    }
                    end += 1;
                }
                if !found || end == body {
                    return true;
                }
                at = end + 1;
            }
            _ => at += 1,
        }
    }
    false
}

fn literal_eq(pattern: &[u8], path: &[u8], icase: bool) -> bool {
    if !icase {
        pattern == path
    } else {
        pattern.len() == path.len()
            && pattern
                .iter()
                .zip(path)
                .all(|(&left, &right)| left.eq_ignore_ascii_case(&right))
    }
}

fn item_matches(item: &Item, path: &[u8]) -> Option<MatchKind> {
    if item.pattern.is_empty() {
        return Some(MatchKind::LeadingDirectory);
    }
    let flags =
        (if item.pathname { WM_PATHNAME } else { 0 }) | (if item.icase { WM_CASEFOLD } else { 0 });

    if item.wildcard {
        if pathspec_glob_match(item, path, flags) {
            return Some(MatchKind::Wildcard);
        }
        return (malformed_glob(&item.pattern) && literal_eq(&item.pattern, path, item.icase))
            .then_some(MatchKind::Exact);
    }
    if item.pattern.last() == Some(&b'\\') {
        return literal_eq(&item.pattern, path, item.icase).then_some(MatchKind::Exact);
    }

    let mut end_positions: Vec<usize> = path
        .iter()
        .enumerate()
        .filter_map(|(index, &byte)| (byte == b'/').then_some(index))
        .collect();
    end_positions.push(path.len());
    for end in end_positions {
        let prefix = &path[..end];
        let matched = if item.literal {
            literal_eq(&item.pattern, prefix, item.icase)
        } else {
            wildmatch(&item.pattern, prefix, flags)
        };
        if matched {
            if end == path.len() {
                return Some(MatchKind::Exact);
            }
            return Some(MatchKind::LeadingDirectory);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailing_slashes_match_the_directory_entry() {
        let pathspec = Pathspec::parse(
            &[b"init/".to_vec()],
            b"",
            b"/repo",
            GlobalPathspecFlags::default(),
        )
        .unwrap();
        assert!(pathspec.match_path(b"init", None).is_some());
        assert!(pathspec.match_path(b"init/file", None).is_some());
    }

    #[test]
    fn resolves_parent_relative_pathspecs_against_subdirectory_prefix() {
        let pathspec = Pathspec::parse(
            &[b"../file".to_vec()],
            b"sub/child",
            b"/repo",
            GlobalPathspecFlags::default(),
        )
        .unwrap();
        assert_eq!(
            pathspec.match_path(b"sub/file", None).unwrap().kind,
            MatchKind::Exact
        );
    }
}
