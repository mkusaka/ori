//! Gitattributes parsing and attribute resolution without repository I/O.

use std::collections::{BTreeMap, BTreeSet};

use crate::wildmatch::{WM_PATHNAME, wildmatch};

/// Supplies attribute-file contents; the resolver itself has no filesystem
/// dependency and can be used with an index-backed provider as well.
pub trait AttributeFileProvider {
    fn read_attribute_file(&self, path: &[u8]) -> Option<Vec<u8>>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttributeValue {
    Unspecified,
    Set,
    Unset,
    Value(Vec<u8>),
}

pub type AttributeSet = BTreeMap<Vec<u8>, AttributeValue>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributeOptions {
    pub git_dir: Vec<u8>,
    pub global_attributes_file: Option<Vec<u8>>,
}

impl Default for AttributeOptions {
    fn default() -> Self {
        Self {
            git_dir: b".git".to_vec(),
            global_attributes_file: None,
        }
    }
}

#[derive(Clone, Debug)]
struct Assignment {
    name: Vec<u8>,
    value: AttributeValue,
}

#[derive(Clone, Debug)]
struct AttributeRule {
    pattern: Vec<u8>,
    base: Vec<u8>,
    assignments: Vec<Assignment>,
    anchored: bool,
    directory_only: bool,
}

#[derive(Default)]
struct ParsedFile {
    rules: Vec<AttributeRule>,
    macros: BTreeMap<Vec<u8>, Vec<Assignment>>,
}

/// Return the requested attributes for a repository-relative path.
pub fn check_attributes<P: AttributeFileProvider + ?Sized>(
    files: &P,
    path: &[u8],
    names: &[&[u8]],
    options: &AttributeOptions,
) -> AttributeSet {
    let resolved = resolve_attributes(files, path, options);
    names
        .iter()
        .map(|name| {
            let value = resolved
                .get(*name)
                .cloned()
                .unwrap_or(AttributeValue::Unspecified);
            (name.to_vec(), value)
        })
        .collect()
}

/// Return all explicitly assigned attributes for a path, corresponding to
/// `git check-attr -a`. Explicitly unspecified attributes are omitted.
pub fn all_attributes<P: AttributeFileProvider + ?Sized>(
    files: &P,
    path: &[u8],
    options: &AttributeOptions,
) -> AttributeSet {
    resolve_attributes(files, path, options)
        .into_iter()
        .filter(|(_, value)| *value != AttributeValue::Unspecified)
        .collect()
}

fn resolve_attributes<P: AttributeFileProvider + ?Sized>(
    files: &P,
    path: &[u8],
    options: &AttributeOptions,
) -> AttributeSet {
    let mut parsed = Vec::new();

    if let Some(global_path) = &options.global_attributes_file
        && let Some(contents) = files.read_attribute_file(global_path)
    {
        parsed.push(parse_file(&contents, b"", true));
    }

    // Worktree attribute files are read from the root toward the path. A
    // deeper file overrides its parent, attribute by attribute.
    let components: Vec<&[u8]> = path
        .split(|&byte| byte == b'/')
        .filter(|part| !part.is_empty())
        .collect();
    let directory_count = components.len().saturating_sub(1);
    for count in 0..=directory_count {
        let base = join_components(&components[..count]);
        let file_path = if base.is_empty() {
            b".gitattributes".to_vec()
        } else {
            join_path(&base, b".gitattributes")
        };
        if let Some(contents) = files.read_attribute_file(&file_path) {
            parsed.push(parse_file(&contents, &base, count == 0));
        }
    }

    let info_path = join_path(&options.git_dir, b"info/attributes");
    if let Some(contents) = files.read_attribute_file(&info_path) {
        parsed.push(parse_file(&contents, b"", true));
    }

    let mut macros = BTreeMap::new();
    macros.insert(
        b"binary".to_vec(),
        vec![
            Assignment {
                name: b"diff".to_vec(),
                value: AttributeValue::Unset,
            },
            Assignment {
                name: b"merge".to_vec(),
                value: AttributeValue::Unset,
            },
            Assignment {
                name: b"text".to_vec(),
                value: AttributeValue::Unset,
            },
        ],
    );
    for file in &parsed {
        macros.extend(
            file.macros
                .iter()
                .map(|(name, values)| (name.clone(), values.clone())),
        );
    }

    let mut attrs = AttributeSet::new();
    for file in parsed {
        for rule in &file.rules {
            if rule_matches(rule, path) {
                for assignment in &rule.assignments {
                    expand_assignment(assignment, &macros, &mut attrs, &mut BTreeSet::new(), 0);
                }
            }
        }
    }
    attrs
}

fn parse_file(contents: &[u8], base: &[u8], allow_macros: bool) -> ParsedFile {
    let mut file = ParsedFile::default();
    for raw in contents.split(|&byte| byte == b'\n') {
        let line = trim_ascii(raw);
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        let Some((pattern, fields)) = split_attribute_line(line) else {
            continue;
        };
        if fields.is_empty() {
            continue;
        }
        let assignments = fields
            .iter()
            .filter_map(|field| parse_assignment(field))
            .collect::<Vec<_>>();
        if pattern.starts_with(b"[attr]") {
            if allow_macros {
                let name = pattern[6..].to_vec();
                if !name.is_empty() {
                    file.macros.insert(name, assignments);
                }
            }
            continue;
        }

        // Attribute patterns do not support negation. A leading backslash
        // still permits a literal exclamation mark.
        if pattern[0] == b'!' {
            continue;
        }
        let mut pattern = pattern.to_vec();
        if pattern.starts_with(b"\\!") {
            pattern.remove(0);
        }
        let anchored = pattern.first() == Some(&b'/');
        if anchored {
            pattern.remove(0);
        }
        let directory_only = pattern.last() == Some(&b'/');
        if directory_only {
            pattern.pop();
        }
        file.rules.push(AttributeRule {
            pattern,
            base: base.to_vec(),
            assignments,
            anchored,
            directory_only,
        });
    }
    file
}

fn split_attribute_line(line: &[u8]) -> Option<(Vec<u8>, Vec<Vec<u8>>)> {
    let mut at = 0;
    while at < line.len() && line[at].is_ascii_whitespace() {
        at += 1;
    }
    if at == line.len() {
        return None;
    }

    let pattern = if line[at] == b'"' {
        let (value, end) = parse_c_quoted(line, at)?;
        at = end;
        value
    } else {
        let start = at;
        while at < line.len() && !line[at].is_ascii_whitespace() {
            at += 1;
        }
        line[start..at].to_vec()
    };

    let mut fields = Vec::new();
    while at < line.len() {
        while at < line.len() && line[at].is_ascii_whitespace() {
            at += 1;
        }
        if at == line.len() {
            break;
        }
        let mut field = Vec::new();
        while at < line.len() && !line[at].is_ascii_whitespace() {
            if line[at] == b'\\' && at + 1 < line.len() {
                field.push(line[at]);
                at += 1;
                field.push(line[at]);
                at += 1;
            } else {
                field.push(line[at]);
                at += 1;
            }
        }
        fields.push(field);
    }
    Some((pattern, fields))
}

fn parse_c_quoted(line: &[u8], quote: usize) -> Option<(Vec<u8>, usize)> {
    let mut out = Vec::new();
    let mut at = quote + 1;
    while at < line.len() {
        let byte = line[at];
        at += 1;
        match byte {
            b'"' => return Some((out, at)),
            b'\\' => {
                let escaped = *line.get(at)?;
                at += 1;
                match escaped {
                    b'a' => out.push(7),
                    b'b' => out.push(8),
                    b't' => out.push(b'\t'),
                    b'n' => out.push(b'\n'),
                    b'v' => out.push(11),
                    b'f' => out.push(12),
                    b'r' => out.push(b'\r'),
                    b'\\' | b'"' => out.push(escaped),
                    b'0'..=b'7' => {
                        let mut value = (escaped - b'0') as u16;
                        let mut digits = 1;
                        while digits < 3 && at < line.len() && (b'0'..=b'7').contains(&line[at]) {
                            value = value * 8 + (line[at] - b'0') as u16;
                            at += 1;
                            digits += 1;
                        }
                        out.push(value as u8);
                    }
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    None
}

fn parse_assignment(field: &[u8]) -> Option<Assignment> {
    if field.is_empty() {
        return None;
    }
    let (name, value) = match field[0] {
        b'!' => (&field[1..], AttributeValue::Unspecified),
        b'-' => (&field[1..], AttributeValue::Unset),
        _ => {
            if let Some(equal) = field.iter().position(|&byte| byte == b'=') {
                (
                    &field[..equal],
                    AttributeValue::Value(field[equal + 1..].to_vec()),
                )
            } else {
                (field, AttributeValue::Set)
            }
        }
    };
    if name.is_empty() || name.starts_with(b"builtin_") {
        return None;
    }
    Some(Assignment {
        name: name.to_vec(),
        value,
    })
}

fn expand_assignment(
    assignment: &Assignment,
    macros: &BTreeMap<Vec<u8>, Vec<Assignment>>,
    attrs: &mut AttributeSet,
    active: &mut BTreeSet<Vec<u8>>,
    depth: usize,
) {
    if depth > 64 || assignment.name.starts_with(b"builtin_") {
        return;
    }
    attrs.insert(assignment.name.clone(), assignment.value.clone());
    if assignment.value != AttributeValue::Set || !active.insert(assignment.name.clone()) {
        return;
    }
    if let Some(expanded) = macros.get(&assignment.name) {
        for nested in expanded {
            expand_assignment(nested, macros, attrs, active, depth + 1);
        }
    }
    active.remove(&assignment.name);
}

fn rule_matches(rule: &AttributeRule, path: &[u8]) -> bool {
    if rule.directory_only {
        return false;
    }
    let relative = if rule.base.is_empty() {
        path
    } else if path == rule.base {
        b"".as_slice()
    } else if path.starts_with(&rule.base) && path.get(rule.base.len()) == Some(&b'/') {
        &path[rule.base.len() + 1..]
    } else {
        return false;
    };
    if relative.is_empty() {
        return false;
    }

    if rule.anchored || rule.pattern.contains(&b'/') {
        wildmatch(&rule.pattern, relative, WM_PATHNAME)
    } else {
        relative
            .split(|&byte| byte == b'/')
            .any(|component| wildmatch(&rule.pattern, component, WM_PATHNAME))
    }
}

fn trim_ascii(mut bytes: &[u8]) -> &[u8] {
    while bytes.first().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[1..];
    }
    while bytes.last().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

fn join_components(components: &[&[u8]]) -> Vec<u8> {
    let length = components.iter().map(|part| part.len()).sum::<usize>()
        + components.len().saturating_sub(1);
    let mut joined = Vec::with_capacity(length);
    for (index, part) in components.iter().enumerate() {
        if index > 0 {
            joined.push(b'/');
        }
        joined.extend_from_slice(part);
    }
    joined
}

fn join_path(base: &[u8], child: &[u8]) -> Vec<u8> {
    if base.is_empty() {
        return child.to_vec();
    }
    let mut path = Vec::with_capacity(base.len() + child.len() + 1);
    path.extend_from_slice(base);
    path.push(b'/');
    path.extend_from_slice(child);
    path
}
