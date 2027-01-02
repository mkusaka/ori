use crate::{Attribute, Pattern, Resolved, discover::env_bool};
use fori_core::{Error, Result};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(Default)]
struct Magic {
    top: bool,
    literal: bool,
    glob: bool,
    icase: bool,
    exclude: bool,
    prefix: Option<usize>,
    bare_attr: bool,
    attr_clause: bool,
    requirements: Vec<Requirement>,
}
struct Requirement {
    name: Box<[u8]>,
    kind: Kind,
}
enum Kind {
    Set,
    Unset,
    Unspecified,
    Value(Vec<u8>),
}
fn invalid() -> Error {
    Error::invalid("invalid pathspec")
}
impl Requirement {
    fn parse(word: &[u8]) -> Result<Self> {
        let (name, kind) = match word {
            [b'-', name @ ..] => (name, Kind::Unset),
            [b'!', name @ ..] => (name, Kind::Unspecified),
            _ => {
                let mut pieces = word.splitn(2, |b| *b == b'=');
                let name = pieces.next().ok_or_else(invalid)?;
                let kind = if let Some(v) = pieces.next() {
                    let mut value = Vec::new();
                    let mut chars = v.iter().copied();
                    while let Some(c) = chars.next() {
                        let c = if c == b'\\' {
                            chars.next().ok_or_else(|| {
                                Error::invalid("Escape character '\\' not allowed as last character in attr value")
                            })?
                        } else {
                            c
                        };
                        if !c.is_ascii_alphanumeric() && !matches!(c, b',' | b'-' | b'_') {
                            return Err(Error::invalid(format!("cannot use '{}' for value matching", char::from(c))));
                        }
                        value.push(c)
                    }
                    Kind::Value(value)
                } else {
                    Kind::Set
                };
                (name, kind)
            }
        };
        if !crate::attributes::valid(name) {
            return Err(Error::invalid(format!("invalid attribute name {}", String::from_utf8_lossy(name))));
        }
        Ok(Self { name: name.into(), kind })
    }
    fn matches(&self, attrs: &Resolved<'_>) -> bool {
        attrs.get(&self.name)
            == match &self.kind {
                Kind::Set => Attribute::Set,
                Kind::Unset => Attribute::Unset,
                Kind::Unspecified => Attribute::Unspecified,
                Kind::Value(v) => Attribute::Value(v),
            }
    }
}
impl Magic {
    fn word(&mut self, word: &[u8], arg: &[u8]) -> Result<()> {
        match word {
            b"" => (),
            b"top" => self.top = true,
            b"literal" => self.literal = true,
            b"glob" => self.glob = true,
            b"icase" => self.icase = true,
            b"exclude" => self.exclude = true,
            _ if let Some(value) = word.strip_prefix(b"prefix:") => {
                self.prefix = Some(
                    std::str::from_utf8(value)
                        .ok()
                        .and_then(|n| n.parse().ok())
                        .ok_or_else(|| Error::invalid("invalid parameter for pathspec magic 'prefix'"))?,
                );
            }
            b"attr" => self.bare_attr = true,
            _ if let Some(req) = word.strip_prefix(b"attr:") => {
                if self.attr_clause {
                    return Err(Error::invalid("Only one 'attr:' specification is allowed."));
                }
                self.attr_clause = true;
                if req.is_empty() {
                    return Err(Error::invalid("attr spec must not be empty"));
                }
                for w in req.split(|b| *b == b' ').filter(|w| !w.is_empty()) {
                    self.requirements.push(Requirement::parse(w)?)
                }
            }
            _ => {
                return Err(Error::invalid(format!(
                    "Invalid pathspec magic '{}' in '{}'",
                    String::from_utf8_lossy(word),
                    String::from_utf8_lossy(arg)
                )));
            }
        }
        Ok(())
    }
    fn parse<'a>(&mut self, arg: &'a [u8]) -> Result<&'a [u8]> {
        let Some(mut rest) = arg.strip_prefix(b":") else { return Ok(arg) };
        if let Some(words) = rest.strip_prefix(b"(") {
            let mut from = 0;
            let mut escape = false;
            for (i, &c) in words.iter().enumerate() {
                if escape {
                    escape = false;
                    continue;
                }
                if c == b'\\' {
                    escape = true;
                    continue;
                }
                if matches!(c, b',' | b')') {
                    self.word(words.get(from..i).ok_or_else(invalid)?, arg)?;
                    from = i + 1;
                    if c == b')' {
                        return words.get(from..).ok_or_else(invalid);
                    }
                }
            }
            self.word(words.get(from..).ok_or_else(invalid)?, arg)?;
            return Err(Error::invalid(format!(
                "Missing ')' at the end of pathspec magic in '{}'",
                String::from_utf8_lossy(arg)
            )));
        }
        while let Some((&c, r)) = rest.split_first() {
            match c {
                b'/' => self.top = true,
                b'!' | b'^' => self.exclude = true,
                b':' => return Ok(r),
                b'"' | b'#' | b'%' | b'&' | b'\'' | b')' | b',' | b'-' | b';' | b'<' | b'=' | b'>' | b'@' | b'_'
                | b'`' | b'~' => {
                    return Err(Error::invalid(format!(
                        "Unimplemented pathspec magic '{}' in '{}'",
                        char::from(c),
                        String::from_utf8_lossy(arg)
                    )));
                }
                _ => break,
            }
            rest = r
        }
        Ok(rest)
    }
}
/// Whether normalization must retain a final directory separator.
pub fn directory_operand(path: &[u8]) -> bool {
    matches!(path.rsplit(|&b| b == b'/').next(), Some(b"" | b"." | b".."))
}

fn literal_match(spec: &[u8], path: &[u8], equal: impl Fn(&[u8], &[u8]) -> bool) -> Option<PathMatch> {
    if spec.is_empty() {
        return Some(PathMatch::Recursive);
    }
    let (head, tail) = path.split_at_checked(spec.len())?;
    if !equal(spec, head) {
        None
    } else if tail.is_empty() {
        Some(PathMatch::Exact)
    } else if tail.starts_with(b"/") || spec.ends_with(b"/") {
        Some(PathMatch::Recursive)
    } else {
        None
    }
}

/// Match an already normalized literal pathspec without compiling a pattern.
pub fn matches_literal(spec: &[u8], path: &[u8]) -> bool {
    matches_literal_entry(spec, path, false)
}

pub fn matches_literal_entry(spec: &[u8], path: &[u8], directory: bool) -> bool {
    literal_match(spec, path, |a, b| a == b).is_some() || directory && spec.strip_suffix(b"/") == Some(path)
}

/// Longest common whole-directory prefix of fixed operand spellings.
pub fn common_directory<'a>(mut paths: impl Iterator<Item = &'a [u8]>) -> &'a [u8] {
    let Some(first) = paths.next() else { return b"" };
    let mut len = first.len();
    for path in paths {
        len = first[..len].iter().zip(path).take_while(|(a, b)| a == b).count();
    }
    &first[..memchr::memrchr(b'/', &first[..len]).map_or(0, |slash| slash + 1)]
}

struct Item {
    magic: Magic,
    text: Vec<u8>,
    pattern: Option<(usize, Pattern)>,
    exact: usize,
}
impl Item {
    fn new(prefix: Option<&[u8]>, raw: &[u8], magic: Magic) -> Result<Self> {
        let outside = || match prefix {
            Some(_) => invalid(),
            None => Error::invalid(format!("'{}' is outside the directory tree", String::from_utf8_lossy(raw))),
        };
        if raw.contains(&0) {
            return Err(invalid());
        }
        // An explicit prefix describes an already prepared match string, never an operand to open.
        if prefix.is_none()
            && let Some(n) = magic.prefix
        {
            return Self::compile(magic, raw.to_vec(), n);
        }
        if raw.starts_with(b"/") {
            return Err(outside());
        }
        let prefix = prefix.unwrap_or_default();
        let mut text = Vec::new();
        let mut exact = 0;
        for (is_prefix, bytes) in
            [(true, if magic.top || magic.prefix.is_some() { b"".as_slice() } else { prefix }), (false, raw)]
        {
            for segment in bytes.split(|b| *b == b'/') {
                match segment {
                    b"" | b"." => continue,
                    b".." => {
                        if text.is_empty() {
                            return Err(outside());
                        }
                        text.truncate(memchr::memrchr(b'/', &text).unwrap_or(0));
                        exact = exact.min(text.len());
                    }
                    s => {
                        if !text.is_empty() {
                            text.push(b'/')
                        }
                        text.extend_from_slice(s)
                    }
                }
            }
            if is_prefix {
                exact = text.len()
            }
        }
        // A final separator requires a descendant, not a file of the
        // same name. Preserve it for wildcard matching as well.
        if !text.is_empty() && directory_operand(raw) {
            text.push(b'/')
        }
        let exact = magic.prefix.unwrap_or(exact);
        Self::compile(magic, text, exact)
    }
    fn compile(magic: Magic, text: Vec<u8>, exact: usize) -> Result<Self> {
        let tail = text.get(exact..).ok_or_else(invalid)?;
        // Git dir.c:git_fnmatch removes the fixed part before wildmatch.
        // In particular the ** in foo** then starts a fresh pattern.
        let pattern = if magic.literal {
            None
        } else {
            tail.iter().position(|c| matches!(c, b'*' | b'?' | b'[' | b'\\')).map(|n| {
                let (_, wildcard) = tail.split_at(n);
                (n, Pattern::new(wildcard, magic.glob, magic.icase))
            })
        };
        Ok(Self { magic, text, pattern, exact })
    }
    fn fixed(&self) -> &[u8] {
        let len = self.pattern.as_ref().map_or(self.text.len(), |(n, _)| self.exact + n);
        &self.text[..len]
    }
    fn shares_prefix(&self, path: &[u8]) -> bool {
        let len = self.fixed().len().min(path.len());
        self.text[..len] == path[..len] || self.magic.icase && self.text[..len].eq_ignore_ascii_case(&path[..len])
    }
    fn attributes_match(&self, attrs: Option<&Resolved<'_>>) -> Result<bool> {
        if self.magic.requirements.is_empty() {
            return Ok(true);
        }
        let attrs = attrs.ok_or_else(|| Error::invalid("pathspec requires attributes"))?;
        Ok(self.magic.requirements.iter().all(|r| r.matches(attrs)))
    }
    fn matches(&self, path: &[u8]) -> bool {
        self.match_kind(path, false).is_some()
    }
    fn within_depth(&self, path: &[u8], kind: Option<PathMatch>, depth: usize) -> bool {
        if kind == Some(PathMatch::Wildcard) {
            return true;
        }
        let Some(tail) = path.get(self.text.len()..) else { return true };
        memchr::memchr_iter(b'/', tail.strip_prefix(b"/").unwrap_or(tail)).count() <= depth
    }
    fn match_kind(&self, path: &[u8], directory: bool) -> Option<PathMatch> {
        if self.text.is_empty() {
            return Some(PathMatch::Recursive);
        }
        let (head, rest) = path.split_at_checked(self.exact)?;
        if !self.text.starts_with(head) {
            return None;
        }
        let equal = |a: &[u8], b: &[u8]| a == b || self.magic.icase && a.eq_ignore_ascii_case(b);
        if let Some(kind) = literal_match(&self.text, path, equal) {
            return Some(kind);
        }
        if directory && self.text.strip_suffix(b"/").is_some_and(|name| equal(name, path)) {
            return Some(PathMatch::Exact);
        }
        let (n, pattern) = self.pattern.as_ref()?;
        let (fixed, candidate) = rest.split_at_checked(*n)?;
        let prefix = self.text.get(self.exact..)?.get(..*n)?;
        (equal(fixed, prefix) && pattern.matches(candidate)).then_some(PathMatch::Wildcard)
    }
}
#[test]
fn filesystem_magic_diagnostics() -> Result<()> {
    let mut config = crate::Config::default();
    config.pathspec_defaults.literal = Some(false);
    for (arg, names) in [
        (":!/a", "'top' (mnemonic: '/')"),
        (":(top)../a", "'top' (mnemonic: '/')"),
        (r":(attr:key=x\,top)a", "'attr'"),
        (r":(attr:key=x\,y,top)a", "'top' (mnemonic: '/'), 'attr'"),
    ] {
        let err = config.pathspec_no_repository(&["a".into(), arg.into(), "/".into()]).err().ok_or_else(invalid)?;
        assert_eq!(err.to_string(), format!("{arg}: pathspec magic not supported by this command: {names}"));
    }
    for arg in [":(icase)d/../../a", ":(attr:key)d/../../a"] {
        let err = config.pathspec_no_repository(&[arg.into()]).err().ok_or_else(invalid)?;
        assert_eq!(err.to_string(), "'d/../../a' is outside the directory tree");
    }
    assert!(config.pathspec(b"", &[":(top,attr:key)a".into()])?.needs_attributes());
    let spec = config.pathspec_no_repository(&[":(glob)d/../*.txt".into(), ":!skip.txt".into()])?;
    assert!(spec.matches(b"file.txt", None)?);
    assert!(!spec.matches(b"skip.txt", None)?);
    config.pathspec_defaults.literal = Some(true);
    let spec = config.pathspec_no_repository(&[":/a".into()])?;
    assert!(spec.matches(b":/a", None)?);
    assert!(!spec.matches(b"a", None)?);
    Ok(())
}

#[test]
fn collapsed_directory_prefix() -> Result<()> {
    for (arg, expand) in [("folder", false), ("folder1", false), ("folder1/a", true), ("folder*/a", true)] {
        let spec = Pathspec::parse(b"", &[arg.into()])?;
        assert_eq!(spec.needs_expansion(b"folder1/"), expand, "{arg}");
    }
    Ok(())
}

#[test]
fn directory_vs_gitlink() -> Result<()> {
    let slash = Pathspec::parse(b"", &[OsString::from("sub/")])?;
    assert!(slash.matches_directory(b"sub", false)?);
    assert!(!slash.matches(b"sub", None)?);
    let nested = Pathspec::parse(b"", &[OsString::from("sub/file*")])?;
    assert!(nested.matches_directory(b"sub", true)?);
    assert!(!nested.matches_directory(b"sub", false)?);
    assert!(!nested.matches_directory(b"su", true)?);
    Ok(())
}

#[test]
fn ignored_directory_prefix() -> Result<()> {
    let spec = Pathspec::parse(b"", &["src/*.tmp".into(), ":(exclude)src/cache/".into()])?;
    assert!(spec.may_match_directory(b"src/", false));
    assert!(!spec.may_match_directory(b"src/cache/", false));
    assert!(spec.may_match_directory(b"src/cache/", true));
    assert!(!spec.may_match_directory(b"other/", true));
    let folded = Pathspec::parse(b"", &[":(icase)OUT/file".into()])?;
    assert!(folded.may_match_directory(b"out/", true));
    Ok(())
}

#[test]
fn double_star_at_start_of_wildcard_part() -> Result<()> {
    for (pattern, icase, matched) in [
        (b"foo**".as_slice(), false, true),
        (b"FOO**", true, true),
        (b"foo*", false, false),
        (b"foo**arr", false, false),
    ] {
        let item = Item::new(Some(b"dir/"), pattern, Magic { glob: true, icase, ..Magic::default() })?;
        assert_eq!(item.matches(b"dir/foo/bba/arr"), matched);
        assert!(!item.matches(b"DIR/foo/bba/arr"));
    }
    Ok(())
}

/// Strongest match per argument, in Git's MATCHED_* order. Only a purely
/// recursive match needs explicit permission to remove a directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PathMatch {
    Recursive,
    Leading,
    Wildcard,
    Exact,
}

/// Exact operands and their original ordinals. Look up the leaf and each
/// component boundary, never every sibling. Keep duplicate operands for hits.
pub struct LiteralSet(std::collections::BTreeMap<Vec<u8>, Vec<usize>>);

impl LiteralSet {
    pub fn new<'a>(names: impl ExactSizeIterator<Item = &'a [u8]>) -> Option<Self> {
        if names.len() < 2 {
            return None;
        }
        let mut paths = Self(Default::default());
        for (i, name) in names.enumerate() {
            if name.is_empty() || name.ends_with(b"/") {
                return None;
            }
            paths.0.entry(name.to_vec()).or_default().push(i);
        }
        Some(paths)
    }

    pub fn hits<'a>(&'a self, path: &'a [u8]) -> impl Iterator<Item = (usize, PathMatch)> + 'a {
        std::iter::once(path.len()).chain(memchr::memchr_iter(b'/', path)).flat_map(move |end| {
            let kind = if end == path.len() { PathMatch::Exact } else { PathMatch::Recursive };
            self.0.get(&path[..end]).into_iter().flatten().map(move |&i| (i, kind))
        })
    }

    pub fn matches(&self, path: &[u8]) -> bool {
        self.hits(path).next().is_some()
    }

    fn below(&self, dir: &[u8]) -> bool {
        let mut prefix = dir.to_vec();
        prefix.push(b'/');
        self.0.range(prefix.clone()..).next().is_some_and(|(name, _)| name.starts_with(&prefix))
    }
}

/// Compiled for one invocation. Paths are repository relative, even below cwd.
pub struct Pathspec {
    items: Vec<Item>,
    literals: Option<LiteralSet>,
    only_negative: bool,
    needs_attrs: bool,
}
/// Command-line overrides without changing the process environment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PathspecDefaults {
    pub literal: Option<bool>,
    pub glob: bool,
    pub noglob: bool,
    pub icase: bool,
}
impl PathspecDefaults {
    pub fn icase(self) -> Result<bool> {
        Ok(self.resolved()?.icase)
    }
    pub fn resolved(self) -> Result<Self> {
        let literal = match self.literal {
            Some(value) => value,
            None => env_bool("GIT_LITERAL_PATHSPECS", false)?,
        };
        let glob = self.glob || env_bool("GIT_GLOB_PATHSPECS", false)?;
        let noglob = self.noglob || env_bool("GIT_NOGLOB_PATHSPECS", false)?;
        let icase = self.icase || env_bool("GIT_ICASE_PATHSPECS", false)?;
        if glob && noglob {
            return Err(Error::invalid("global 'glob' and 'noglob' pathspec settings are incompatible"));
        }
        if literal && (glob || noglob || icase) {
            return Err(Error::invalid(
                "global 'literal' pathspec setting is incompatible with all other global pathspec settings",
            ));
        }
        Ok(Self { literal: Some(literal), glob, noglob, icase })
    }
}
impl Pathspec {
    pub fn parse(prefix: &[u8], args: &[OsString]) -> Result<Self> {
        Self::parse_with(prefix, args, PathspecDefaults::default())
    }
    pub fn parse_with(prefix: &[u8], args: &[OsString], defaults: PathspecDefaults) -> Result<Self> {
        Self::parse_args(Some(prefix), args, defaults)
    }
    // None means a filesystem comparison, not a worktree-root prefix.
    pub(crate) fn parse_args(prefix: Option<&[u8]>, args: &[OsString], defaults: PathspecDefaults) -> Result<Self> {
        Self::compile(prefix, args, defaults, false)
    }

    /// Unlike a filesystem diff, grep permits top and attribute magic even outside a repository.
    pub fn grep(prefix: Option<&[u8]>, args: &[OsString], defaults: PathspecDefaults) -> Result<Self> {
        Self::compile(prefix, args, defaults, true)
    }

    fn compile(prefix: Option<&[u8]>, args: &[OsString], defaults: PathspecDefaults, grep: bool) -> Result<Self> {
        let PathspecDefaults { literal, glob, noglob, icase } = defaults.resolved()?;
        let literal = literal == Some(true);
        let mut items = Vec::new();
        let mut needs_attrs = false;
        let mut only_negative = true;
        for arg in args {
            if arg.is_empty() {
                return Err(Error::invalid(
                    "empty string is not a valid pathspec. please use . instead if you meant to match all paths",
                ));
            }
            let mut magic = Magic::default();
            let raw = if literal { arg.as_bytes() } else { magic.parse(arg.as_bytes())? };
            magic.literal |= literal || noglob && !magic.glob;
            magic.glob |= glob && !magic.literal;
            magic.icase |= icase;
            if magic.literal && magic.glob {
                return Err(Error::invalid(format!(
                    "{}: 'literal' and 'glob' are incompatible",
                    arg.to_string_lossy()
                )));
            }
            let attr = magic.bare_attr || magic.attr_clause;
            if !grep && prefix.is_none() && (magic.top || attr) {
                let unsupported = match (magic.top, attr) {
                    (true, true) => "'top' (mnemonic: '/'), 'attr'",
                    (true, false) => "'top' (mnemonic: '/')",
                    _ => {
                        // A non-rooted path must normalize before Git checks the magic mask.
                        if magic.prefix.is_none() {
                            Item::new(None, raw, magic)?;
                        }
                        "'attr'"
                    }
                };
                return Err(Error::invalid(format!(
                    "{}: pathspec magic not supported by this command: {unsupported}",
                    arg.to_string_lossy()
                )));
            }
            if magic.bare_attr || magic.attr_clause && magic.requirements.is_empty() {
                return Err(invalid());
            }
            needs_attrs |= !magic.requirements.is_empty();
            only_negative &= magic.exclude;
            // Rooted grep patterns are match strings, not operands to resolve on disk.
            items.push(if grep && magic.top {
                Item::compile(magic, raw.to_vec(), 0)?
            } else {
                Item::new(prefix, raw, magic)?
            })
        }
        let literals =
            if !needs_attrs && items.iter().all(|i| !i.magic.exclude && !i.magic.icase && i.pattern.is_none()) {
                LiteralSet::new(items.iter().map(|i| i.text.as_slice()))
            } else {
                None
            };
        Ok(Self { items, literals, needs_attrs, only_negative })
    }
    /// Exclusions need not match anything when validating user arguments.
    pub fn only_negative(&self) -> bool {
        self.only_negative
    }
    /// Depth limits start at each matched path, not at the tree root.
    pub fn descend_at_depth(&self, path: &[u8], depth: usize) -> bool {
        let prefix_tail = |name: &[u8], prefix: &[u8]| {
            name.strip_prefix(prefix).is_some_and(|tail| tail.is_empty() || tail.starts_with(b"/"))
        };
        self.items
            .iter()
            .filter(|item| prefix_tail(path, &item.text) || prefix_tail(&item.text, path))
            .max_by(|a, b| a.text.cmp(&b.text))
            .is_some_and(|item| {
                path.len() < item.text.len() || path[item.text.len()..].iter().filter(|&&b| b == b'/').count() < depth
            })
    }
    pub fn has_wildcards(&self) -> bool {
        self.items.iter().any(|item| item.pattern.is_some())
    }
    /// Maximum parent depth of a wildcard hit. Ordinary `*` and glob `**`
    /// can cross separators. The literal spelling can still name a subtree.
    pub fn glob_parent_depth(&self) -> Option<usize> {
        let mut depth = None;
        for item in self.items.iter().filter(|i| !i.magic.exclude) {
            if !item.magic.glob || item.pattern.is_none() || item.text.windows(2).any(|w| w == b"**") {
                return None;
            }
            depth = depth.max(Some(memchr::memchr_iter(b'/', &item.text).count()));
        }
        depth
    }
    pub fn single_wildcard(&self) -> bool {
        matches!(self.items.as_slice(), [item] if !item.magic.exclude && item.pattern.is_some())
    }
    /// Repository-relative patterns, in argument order, before wildcard expansion.
    pub fn patterns(&self) -> impl DoubleEndedIterator<Item = &[u8]> {
        self.items.iter().map(|item| item.text.as_slice())
    }
    /// Git's PATHSPEC_PREFIX_ORIGIN spelling for diagnostics on a parsed argument.
    pub fn prefix_origin(&self, position: usize, arg: &[u8]) -> Result<Vec<u8>> {
        let item = self.items.get(position).ok_or_else(invalid)?;
        let mut out = b":(".to_vec();
        if let Some(long) = arg.strip_prefix(b":(") {
            let words = long.split(|&c| c == b')').next().unwrap_or_default();
            if words.split(|&c| c == b',').any(|w| !w.is_empty() && !w.starts_with(b"prefix:")) {
                out.extend_from_slice(words);
                out.push(b',');
            }
        } else {
            if item.magic.top {
                out.extend_from_slice(b"top,");
            }
            if item.magic.exclude {
                out.extend_from_slice(b"exclude,");
            }
        }
        // The matcher stores the directory without its final separator.
        let n = item.exact;
        let slash = item.magic.prefix.is_none() && n != 0 && item.text.get(n) == Some(&b'/');
        out.extend_from_slice(format!("prefix:{})", n + usize::from(slash)).as_bytes());
        out.extend_from_slice(&item.text);
        Ok(out)
    }
    /// Directory prefix from which a worktree walk starts, in operand spelling.
    pub fn leading_directory(&self) -> &[u8] {
        common_directory(self.items.iter().filter(|item| !item.magic.exclude).map(|item| {
            if item.magic.icase {
                &item.text[..item.exact + usize::from(item.text.get(item.exact) == Some(&b'/'))]
            } else {
                item.fixed()
            }
        }))
    }

    /// A changed path must touch at least one of these whole components.
    /// Return None if any positive alternative can match without a fixed prefix.
    pub fn literal_prefixes(&self) -> Option<Vec<Vec<u8>>> {
        if self.only_negative {
            return None;
        }
        self.items
            .iter()
            .filter(|item| !item.magic.exclude)
            .map(|item| {
                if item.magic.icase {
                    return None;
                }
                let prefix = if let Some((n, _)) = &item.pattern {
                    let fixed = item.text.get(..item.exact.checked_add(*n)?)?;
                    fixed.get(..memchr::memrchr(b'/', fixed)?)?
                } else {
                    item.text.strip_suffix(b"/").unwrap_or(&item.text)
                };
                (!prefix.is_empty()).then(|| prefix.to_vec())
            })
            .collect()
    }

    /// Depth is counted from a literal path component, never a wildcard match.
    pub fn check_depth(&self) -> Result<()> {
        if self.items.iter().any(|item| item.pattern.is_some()) {
            return Err(Error::invalid("max-depth cannot be used with wildcard pathspecs"));
        }
        if self.items.iter().any(|item| item.magic.icase || item.magic.exclude) {
            return Err(Error::refused("--max-depth with icase or exclude pathspec"));
        }
        Ok(())
    }

    pub fn needs_attributes(&self) -> bool {
        self.needs_attrs
    }
    fn object_mode_items(&self) -> impl Iterator<Item = &Item> {
        self.items
            .iter()
            .filter(|item| item.magic.requirements.iter().any(|r| r.name.as_ref() == b"builtin_objectmode"))
    }
    pub fn has_object_mode(&self) -> bool {
        self.object_mode_items().next().is_some()
    }
    /// Tree walks check the name first; index walks test attributes first.
    /// Only evaluate exclusions after a positive item (including its rules) matched.
    pub fn diff_needs_object_mode(&self, path: &[u8], tree: bool, attrs: Option<&Resolved<'_>>) -> Result<bool> {
        let mut negative = false;
        for item in self.object_mode_items() {
            if tree && !item.matches(path) {
                continue;
            }
            if !item.magic.exclude {
                return Ok(true);
            }
            negative = true;
        }
        Ok(negative && self.matches_positive(path, false, attrs)?)
    }
    pub fn needs_object_mode(&self, path: &[u8], directory: bool) -> bool {
        let mut negative = false;
        for item in self.object_mode_items() {
            if !item.magic.exclude {
                return true;
            }
            negative = true;
        }
        // Git evaluates exclusions only after a positive match. In particular
        // a missing, unrelated file must not cause a fatal lstat error.
        negative
            && (self.only_negative
                || path.ends_with(b"/")
                || self.items.iter().any(|item| !item.magic.exclude && item.match_kind(path, directory).is_some()))
    }
    /// Git dir.c:dir_match tests attributes on untracked directories before
    /// descending, even when the pathspec itself names a file further down.
    pub fn descend_with_attributes(&self, dir: &[u8], attrs: &Resolved<'_>) -> Result<bool> {
        self.match_path(dir, Some(attrs), None, b"", true, false)
    }
    /// dir.c:exclude_matches_pathspec includes the fixed part of negative
    /// arguments, independently of the eventual attribute selection.
    pub fn fixed_prefixes(&self) -> impl Iterator<Item = &[u8]> {
        self.items.iter().map(Item::fixed)
    }
    /// builtin/add.c accepts an existing path even when its attributes did
    /// not match. Explicit glob and icase arguments require a real hit.
    pub fn add_fallback(&self, index: usize) -> Option<&[u8]> {
        let item = self.items.get(index)?;
        (item.text.is_empty() || !(item.magic.glob || item.magic.icase)).then_some(&item.text)
    }
    pub fn has_exclusions(&self) -> bool {
        self.items.iter().any(|item| item.magic.exclude)
    }
    pub fn exclusions(&self) -> Vec<bool> {
        self.items.iter().map(|item| item.magic.exclude).collect()
    }
    /// As if each argument were parsed on its own, including negative-only selection.
    pub fn mark_matches(&self, path: &[u8], attrs: Option<&Resolved<'_>>, hits: &mut [bool]) -> Result<()> {
        self.mark_matches_entry(path, false, attrs, hits)
    }

    pub fn mark_matches_entry(
        &self,
        path: &[u8],
        directory: bool,
        attrs: Option<&Resolved<'_>>,
        hits: &mut [bool],
    ) -> Result<()> {
        if let Some(set) = &self.literals {
            for (i, _) in set.hits(path) {
                if let Some(hit) = hits.get_mut(i) {
                    *hit = true;
                }
            }
            return Ok(());
        }
        for (item, hit) in self.items.iter().zip(hits) {
            if !*hit {
                *hit =
                    (item.match_kind(path, directory).is_some() && item.attributes_match(attrs)?) != item.magic.exclude;
            }
        }
        Ok(())
    }
    /// Exact matches with case folding can name more than one index row.
    pub fn has_icase_exact(&self) -> bool {
        self.items.iter().any(|item| item.magic.icase && item.pattern.is_none())
    }

    /// Like ce_path_match: record positives even if an exclusion wins, and
    /// stop using a non-wildcard item after its first exact hit.
    pub fn match_index(
        &self,
        path: &[u8],
        directory: bool,
        attrs: Option<&Resolved<'_>>,
        seen: &mut [Option<PathMatch>],
    ) -> Result<bool> {
        if seen.len() != self.items.len() {
            return Err(invalid());
        }
        let mut selected = self.only_negative;
        if let Some(set) = &self.literals {
            for (i, kind) in set.hits(path) {
                if seen[i] != Some(PathMatch::Exact) {
                    seen[i] = seen[i].max(Some(kind));
                    selected = true;
                }
            }
            return Ok(selected);
        }
        for (item, hit) in self.items.iter().zip(seen.iter_mut()) {
            if !item.magic.exclude
                && !(*hit == Some(PathMatch::Exact) && item.pattern.is_none())
                && let Some(kind) = item.match_kind(path, directory)
                && item.attributes_match(attrs)?
            {
                *hit = (*hit).max(Some(kind));
                selected = true;
            }
        }
        if selected {
            for (item, hit) in self.items.iter().zip(seen) {
                if item.magic.exclude && !(*hit == Some(PathMatch::Exact) && item.pattern.is_none()) {
                    *hit = (*hit).max(Some(PathMatch::Wildcard));
                    if let Some(kind) = item.match_kind(path, directory)
                        && item.attributes_match(attrs)?
                    {
                        *hit = (*hit).max(Some(kind));
                        selected = false;
                    }
                }
            }
        }
        Ok(selected)
    }
    /// A partial selection below a collapsed row needs its logical entries.
    pub fn needs_expansion(&self, dir: &[u8]) -> bool {
        self.items.iter().any(|item| {
            let fixed = item.fixed();
            fixed.len() > dir.len() && fixed.starts_with(dir)
                || item.pattern.is_some() && dir.starts_with(fixed) && !item.matches(dir)
        })
    }
    /// `dir.c:simplify_away` tests only the fixed prefix before ignore rules.
    /// An ignored directory skips the subsequent exclusion pathspec check.
    pub fn may_match_directory(&self, path: &[u8], ignored: bool) -> bool {
        let name = path.strip_suffix(b"/").unwrap_or(path);
        let mut possible = self.only_negative;
        for item in &self.items {
            if !ignored && item.magic.exclude && item.matches(path) {
                return false;
            }
            if item.shares_prefix(name) {
                possible = true;
            }
        }
        possible
    }

    /// Like dir.c's leading match: an unmatched wildcard may require a deeper walk
    /// even when another argument matches the directory recursively.
    pub fn directory_match(&self, path: &[u8], attrs: Option<&Resolved<'_>>) -> Result<Option<PathMatch>> {
        let mut best = self.only_negative.then_some(PathMatch::Recursive);
        for item in &self.items {
            let kind = item.match_kind(path, false).or_else(|| {
                (!item.magic.exclude
                    && (item.pattern.is_some() || path.len() < item.text.len())
                    && item.shares_prefix(path))
                .then_some(PathMatch::Leading)
            });
            if let Some(kind) = kind
                && item.attributes_match(attrs)?
            {
                if item.magic.exclude {
                    return Ok(None);
                }
                best = best.max(Some(kind));
            }
        }
        Ok(best)
    }

    /// Non-recursive tree output includes a directory when an argument
    /// names one of its children. A gitlink accepts a trailing slash but
    /// never represents a path inside the nested repository.
    pub fn matches_directory(&self, path: &[u8], descend: bool) -> Result<bool> {
        if self.needs_attrs {
            return Err(Error::unsupported("directory pathspec with attributes"));
        }
        if let Some(set) = &self.literals {
            return Ok(set.matches(path) || descend && set.below(path));
        }
        let mut selected = self.only_negative;
        for item in &self.items {
            let deeper = item.text.split_at_checked(path.len()).is_some_and(|(head, tail)| {
                (head == path || item.magic.icase && head.eq_ignore_ascii_case(path))
                    && (tail == b"/" || descend && !item.magic.exclude && tail.starts_with(b"/"))
            });
            if item.matches(path) || deeper {
                if item.magic.exclude {
                    return Ok(false);
                }
                selected = true;
            }
        }
        Ok(selected)
    }
    /// Tree traversal keeps directories when only the entries inside can
    /// decide the match, including wildcard and attribute pathspecs.
    pub fn matches_tree_directory(&self, path: &[u8], recursive: bool) -> bool {
        if let Some(set) = &self.literals {
            return set.matches(path) || set.below(path);
        }
        let parent = path.iter().rposition(|&b| b == b'/').map_or(b"".as_slice(), |at| &path[..=at]);
        let mut selected = self.only_negative;
        for item in &self.items {
            let deeper = item.text.split_at_checked(path.len()).is_some_and(|(head, tail)| {
                (head == path || item.magic.icase && head.eq_ignore_ascii_case(path)) && tail.starts_with(b"/")
            });
            if item.magic.exclude {
                if item.pattern.is_none()
                    && item.magic.requirements.is_empty()
                    && !parent.is_empty()
                    && item.matches(parent)
                {
                    return false;
                }
            } else if item.matches(path) || deeper || recursive && item.pattern.is_some() && item.shares_prefix(parent)
            {
                selected = true;
            }
        }
        selected
    }

    /// An excluded index row can still satisfy a positive --error-unmatch argument.
    pub fn matches_positive(&self, path: &[u8], directory: bool, attrs: Option<&Resolved<'_>>) -> Result<bool> {
        if let Some(set) = &self.literals {
            return Ok(set.matches(path));
        }
        if self.only_negative {
            return Ok(true);
        }
        for item in &self.items {
            if !item.magic.exclude && item.match_kind(path, directory).is_some() && item.attributes_match(attrs)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub fn matches(&self, path: &[u8], attrs: Option<&Resolved<'_>>) -> Result<bool> {
        self.matches_entry(path, false, attrs)
    }

    pub fn matches_entry(&self, path: &[u8], directory: bool, attrs: Option<&Resolved<'_>>) -> Result<bool> {
        self.match_path(path, attrs, None, b"", false, directory)
    }

    /// Apply depth to each matching item before combining inclusions and exclusions.
    /// A wildcard match is recursive regardless of the limit (Git dir.c).
    pub fn matches_at_depth(
        &self,
        path: &[u8],
        attrs: Option<&Resolved<'_>>,
        depth: Option<usize>,
        prefix: &[u8],
    ) -> Result<bool> {
        self.match_path(path, attrs, depth, prefix, path.ends_with(b"/"), false)
    }

    /// Git tree-walk.c considers depth-limited items in reverse spelling order.
    /// An over-depth directory match stops that search, unlike an index scan.
    pub fn matches_tree_at_depth(
        &self,
        path: &[u8],
        attrs: Option<&Resolved<'_>>,
        depth: usize,
        prefix: &[u8],
    ) -> Result<bool> {
        if self.items.len() <= 1 {
            return self.matches_at_depth(path, attrs, Some(depth), prefix);
        }
        let matches = |exclude| -> Result<bool> {
            let mut best = None;
            for item in self.items.iter().filter(|item| item.magic.exclude == exclude) {
                let Some(kind) = item.match_kind(path, false) else { continue };
                let allowed = item.within_depth(path, Some(kind), depth);
                if (!allowed || item.attributes_match(attrs)?)
                    && best.is_none_or(|(name, _)| item.text.as_slice() > name)
                {
                    best = Some((item.text.as_slice(), allowed));
                }
            }
            Ok(best.is_some_and(|(_, allowed)| allowed))
        };
        let selected = if self.only_negative {
            path.strip_prefix(prefix).is_some_and(|p| memchr::memchr_iter(b'/', p).count() <= depth)
        } else {
            matches(false)?
        };
        Ok(selected && !matches(true)?)
    }

    fn match_path(
        &self,
        path: &[u8],
        attrs: Option<&Resolved<'_>>,
        depth: Option<usize>,
        prefix: &[u8],
        leading: bool,
        directory: bool,
    ) -> Result<bool> {
        if !leading
            && depth.is_none()
            && let Some(set) = &self.literals
        {
            return Ok(set.matches(path));
        }
        let shallow = |tail: &[u8]| depth.is_none_or(|max| memchr::memchr_iter(b'/', tail).count() <= max);
        let mut selected = self.only_negative
            && (leading && prefix.starts_with(path) || path.strip_prefix(prefix).is_some_and(shallow));
        for item in &self.items {
            let kind = item.match_kind(path, directory);
            // A possible wildcard descendant still has to pass the directory depth check.
            if kind.is_none()
                && !(leading
                    && !item.magic.exclude
                    && (item.pattern.is_some() || path.len() < item.text.len())
                    && item.shares_prefix(path))
            {
                continue;
            }
            if depth.is_some_and(|max| !item.within_depth(path, kind, max)) {
                continue;
            }
            if !item.attributes_match(attrs)? {
                continue;
            }
            if item.magic.exclude {
                return Ok(false);
            }
            selected = true
        }
        Ok(selected)
    }
}
