//! Git ignore-file parsing and precedence, independent of repository I/O.

use crate::wildmatch::{WM_PATHNAME, wildmatch};

/// Supplies the bytes of an ignore file for the repository-facing caller.
pub trait IgnoreFileProvider {
    fn read_ignore_file(&self, path: &[u8]) -> Option<Vec<u8>>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IgnoreOptions {
    /// Git directory relative to the repository root (normally `.git`).
    pub git_dir: Vec<u8>,
    /// Configured `core.excludesFile`, if any.
    pub core_excludes_file: Option<Vec<u8>>,
    /// Ordered `--exclude`/`--exclude-from` patterns from the command line.
    pub command_line_patterns: Vec<Vec<u8>>,
}

impl Default for IgnoreOptions {
    fn default() -> Self {
        Self {
            git_dir: b".git".to_vec(),
            core_excludes_file: None,
            command_line_patterns: Vec::new(),
        }
    }
}

/// The winning exclude rule. A negated matching rule has `ignored == false`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IgnoreMatch {
    pub source: Vec<u8>,
    pub line: usize,
    pub pattern: Vec<u8>,
    pub ignored: bool,
}

#[derive(Clone, Debug)]
struct Rule {
    source: Vec<u8>,
    line: usize,
    display_pattern: Vec<u8>,
    pattern: Vec<u8>,
    base: Vec<u8>,
    negative: bool,
    anchored: bool,
    has_slash: bool,
    directory_only: bool,
    invalid: bool,
}

/// Return the rule that determines whether a repository-relative path is
/// ignored. Parent directories are checked first: an excluded directory cannot
/// be re-included by a rule below it.
pub fn check_ignore<P: IgnoreFileProvider + ?Sized>(
    files: &P,
    path: &[u8],
    is_dir: bool,
    options: &IgnoreOptions,
) -> Option<IgnoreMatch> {
    let components: Vec<&[u8]> = path
        .split(|&b| b == b'/')
        .filter(|part| !part.is_empty())
        .collect();
    if components.is_empty()
        || components
            .iter()
            .any(|part| *part == b"." || *part == b"..")
    {
        return None;
    }

    for count in 1..=components.len() {
        let prefix = join_components(&components[..count]);
        let prefix_is_dir = count < components.len() || is_dir;
        let Some(winner) = matching_rule(files, &prefix, prefix_is_dir, options) else {
            continue;
        };
        if winner.ignored {
            return Some(winner);
        }
        if count == components.len() {
            return Some(winner);
        }
    }
    None
}

fn matching_rule<P: IgnoreFileProvider + ?Sized>(
    files: &P,
    path: &[u8],
    is_dir: bool,
    options: &IgnoreOptions,
) -> Option<IgnoreMatch> {
    let mut rules = Vec::new();

    // Lowest precedence first; the last matching rule wins.
    if let Some(source) = &options.core_excludes_file
        && let Some(contents) = files.read_ignore_file(source)
    {
        append_rules(&mut rules, source, b"", &contents);
    }

    let info_path = join_path(&options.git_dir, b"info/exclude");
    if let Some(contents) = files.read_ignore_file(&info_path) {
        append_rules(&mut rules, &info_path, b"", &contents);
    }

    let components: Vec<&[u8]> = path
        .split(|&b| b == b'/')
        .filter(|part| !part.is_empty())
        .collect();
    let directory_count = if is_dir {
        components.len()
    } else {
        components.len().saturating_sub(1)
    };
    for count in 0..=directory_count {
        let base = join_components(&components[..count]);
        let file_path = if base.is_empty() {
            b".gitignore".to_vec()
        } else {
            join_path(&base, b".gitignore")
        };
        if let Some(contents) = files.read_ignore_file(&file_path) {
            append_rules(&mut rules, &file_path, &base, &contents);
        }
    }

    for (line, pattern) in options.command_line_patterns.iter().enumerate() {
        if let Some(rule) = parse_rule(pattern, b"<command line>", line + 1, b"") {
            rules.push(rule);
        }
    }

    let mut winner = None;
    for rule in &rules {
        if rule_matches(rule, path, is_dir) {
            winner = Some(IgnoreMatch {
                source: rule.source.clone(),
                line: rule.line,
                pattern: rule.display_pattern.clone(),
                ignored: !rule.negative,
            });
        }
    }
    winner
}

fn append_rules(rules: &mut Vec<Rule>, source: &[u8], base: &[u8], contents: &[u8]) {
    for (line, raw) in contents.split(|&byte| byte == b'\n').enumerate() {
        if let Some(rule) = parse_rule(raw, source, line + 1, base) {
            rules.push(rule);
        }
    }
}

fn parse_rule(raw: &[u8], source: &[u8], line: usize, base: &[u8]) -> Option<Rule> {
    let mut end = raw.len();
    while end > 0 && raw[end - 1] == b' ' {
        let mut slashes = 0;
        let mut at = end - 1;
        while at > 0 && raw[at - 1] == b'\\' {
            slashes += 1;
            at -= 1;
        }
        if slashes % 2 == 1 {
            break;
        }
        end -= 1;
    }
    let display = raw[..end].to_vec();
    if display.is_empty() || display[0] == b'#' {
        return None;
    }

    let mut pattern = display.as_slice();
    let mut negative = false;
    if pattern.starts_with(b"\\#") || pattern.starts_with(b"\\!") {
        pattern = &pattern[1..];
    } else if pattern[0] == b'!' {
        negative = true;
        pattern = &pattern[1..];
    }
    if pattern.is_empty() {
        return None;
    }

    let mut anchored = false;
    if pattern.first() == Some(&b'/') {
        anchored = true;
        pattern = &pattern[1..];
    }
    let directory_only = pattern.last() == Some(&b'/');
    if directory_only {
        pattern = &pattern[..pattern.len() - 1];
    }
    if pattern.is_empty() {
        return None;
    }
    let has_slash = pattern.contains(&b'/');
    let invalid = pattern.last() == Some(&b'\\');
    let parsed_pattern = pattern.to_vec();
    Some(Rule {
        source: source.to_vec(),
        line,
        display_pattern: display,
        pattern: parsed_pattern,
        base: base.to_vec(),
        negative,
        anchored,
        has_slash,
        directory_only,
        invalid,
    })
}

fn rule_matches(rule: &Rule, path: &[u8], is_dir: bool) -> bool {
    if rule.invalid || (rule.directory_only && !is_dir) {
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

    if rule.has_slash || rule.anchored {
        path_prefixes(relative, is_dir).any(|(candidate, candidate_is_dir)| {
            (!rule.directory_only || candidate_is_dir)
                && wildmatch(&rule.pattern, candidate, WM_PATHNAME)
        })
    } else {
        path_components(relative, is_dir).any(|(candidate, candidate_is_dir)| {
            (!rule.directory_only || candidate_is_dir)
                && wildmatch(&rule.pattern, candidate, WM_PATHNAME)
        })
    }
}

fn path_prefixes(path: &[u8], final_is_dir: bool) -> impl Iterator<Item = (&[u8], bool)> {
    let mut ends: Vec<usize> = path
        .iter()
        .enumerate()
        .filter_map(|(i, &byte)| (byte == b'/').then_some(i))
        .collect();
    ends.push(path.len());
    let length = path.len();
    ends.into_iter()
        .map(move |end| (&path[..end], end < length || final_is_dir))
}

fn path_components(path: &[u8], final_is_dir: bool) -> impl Iterator<Item = (&[u8], bool)> {
    let pieces: Vec<&[u8]> = path
        .split(|&byte| byte == b'/')
        .filter(|part| !part.is_empty())
        .collect();
    let len = pieces.len();
    pieces
        .into_iter()
        .enumerate()
        .map(move |(index, piece)| (piece, index + 1 < len || final_is_dir))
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
