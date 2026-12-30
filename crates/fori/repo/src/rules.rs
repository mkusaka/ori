use crate::{Pattern, Repository, Scope};
use fori_core::{Error, Result};
use std::{
    env, fs,
    io::Read,
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub(crate) fn lines(data: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    data.split(|c| *c == b'\n').enumerate().map(|(i, line)| (i + 1, line.strip_suffix(b"\r").unwrap_or(line)))
}
#[derive(Debug)]
pub(crate) struct Matcher {
    pattern: Pattern,
    basename: bool,
    directory: bool,
}
impl Matcher {
    pub(crate) fn new(text: &[u8], fold: bool) -> Self {
        let directory = text.ends_with(b"/");
        let text = text.strip_suffix(b"/").unwrap_or(text);
        let basename = !text.contains(&b'/');
        Self { pattern: Pattern::new(text.strip_prefix(b"/").unwrap_or(text), true, fold), basename, directory }
    }
    pub(crate) fn matches(&self, relative: &[u8], directory: bool) -> bool {
        if self.directory && !directory {
            return false;
        }
        let name = if self.basename { relative.rsplit(|c| *c == b'/').next().unwrap_or_default() } else { relative };
        self.pattern.matches(name)
    }
}
pub(crate) fn relative<'a>(base: &[u8], path: &'a [u8], fold: bool) -> Option<&'a [u8]> {
    if base.is_empty() {
        return Some(path);
    }
    let (prefix, rest) = path.split_at_checked(base.len())?;
    if prefix == base || fold && prefix.eq_ignore_ascii_case(base) { rest.strip_prefix(b"/") } else { None }
}
pub fn global(repo: &Repository, key: &str, default: &str) -> Result<Option<PathBuf>> {
    global_at(&repo.config, repo.layout.worktree.as_ref().unwrap_or(&repo.layout.git_dir), key, default)
}
pub(crate) fn global_at(config: &crate::Config, cwd: &Path, key: &str, default: &str) -> Result<Option<PathBuf>> {
    if let Some(p) = config.path(key)? {
        return Ok(Some(cwd.join(p)));
    }
    Ok(env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|v| PathBuf::from(v).join(".config")))
        .map(|dir| dir.join("git").join(default)))
}
pub(crate) fn read(path: &Path, nofollow: bool) -> Result<Option<Vec<u8>>> {
    Ok(read_with_stat(path, nofollow)?.map(|(_, bytes)| bytes))
}
fn read_with_stat(path: &Path, nofollow: bool) -> Result<Option<(fs::Metadata, Vec<u8>)>> {
    use rustix::fs::OFlags;
    let mut flags = OFlags::NONBLOCK | OFlags::NOCTTY;
    if nofollow {
        flags |= OFlags::NOFOLLOW;
    }
    let file = match fs::OpenOptions::new().read(true).custom_flags(flags.bits() as i32).open(path) {
        Ok(f) => f,
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                || nofollow && e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(Error::io("open", path, e)),
    };
    let mut data = Vec::new();
    const LIMIT: u64 = 100 * 1024 * 1024;
    let meta = file.metadata().map_err(|e| Error::io("stat", path, e))?;
    if !meta.is_file() {
        // /dev/null (including a symlink to it) explicitly disables a rule source.
        if meta.file_type().is_char_device() && fs::metadata("/dev/null").is_ok_and(|null| meta.rdev() == null.rdev()) {
            return Ok(Some((meta, data)));
        }
        return Err(Error::invalid(format!("rule source '{}' is not a regular file", path.display())));
    }
    let size = meta.len();
    if size >= LIMIT {
        return Ok(None);
    }
    data.reserve(size.min(8192) as usize);
    file.take(LIMIT).read_to_end(&mut data).map_err(|e| Error::io("read", path, e))?;
    if data.len() as u64 >= LIMIT {
        return Ok(None);
    }
    Ok(Some((meta, data)))
}
fn trim(mut line: &[u8]) -> &[u8] {
    while let Some(rest) = line.strip_suffix(b" ") {
        if rest.iter().rev().take_while(|b| **b == b'\\').count() % 2 == 1 {
            break;
        }
        line = rest
    }
    line
}
#[derive(Debug)]
struct Rule {
    matcher: Matcher,
    negative: bool,
    line: usize,
    text: Box<[u8]>,
}
#[derive(Debug)]
struct Layer {
    base: Box<[u8]>,
    origin: PathBuf,
    rules: Vec<Rule>,
}
#[derive(Debug)]
pub struct IgnoreMatch<'a> {
    pub origin: &'a Path,
    pub line: usize,
    pub pattern: &'a [u8],
    pub ignored: bool,
}
#[derive(Clone, Debug, Default)]
pub struct Ignore {
    fold: bool,
    layers: Vec<std::sync::Arc<Layer>>,
    priority: usize,
}
impl Ignore {
    pub fn new(fold: bool) -> Self {
        Self { fold, ..Self::default() }
    }
    /// A no-index walk outside a repository has global rules but no info/exclude.
    pub fn standalone(config: &crate::Config, cwd: &Path) -> Result<Self> {
        let mut rules = Self::new(config.boolean("core.ignorecase", false)?);
        if let Some(file) = global_at(config, cwd, "core.excludesfile", "ignore")?
            && let Some(data) = read(&file, false)?
        {
            rules.push(b"", file, &data);
        }
        Ok(rules)
    }
    /// The directory walk adds .gitignore layers after these two lower priorities.
    pub fn open(repo: &Repository) -> Result<Self> {
        Self::open_with(repo, |_, _, _| Ok(()))
    }
    /// Report the exact bytes used for global and info exclusions so the
    /// untracked cache can compare blob IDs without reopening either file.
    pub fn open_with(
        repo: &Repository,
        mut observe: impl FnMut(Scope, &fs::Metadata, &[u8]) -> Result<()>,
    ) -> Result<Self> {
        let mut rules = Self::new(repo.config.boolean("core.ignorecase", false)?);
        for (scope, file) in [
            (Scope::Global, global(repo, "core.excludesfile", "ignore")?),
            (Scope::Local, Some(repo.layout.common_dir.join("info/exclude"))),
        ] {
            if let Some(file) = file
                && let Some((meta, data)) = read_with_stat(&file, false)?
            {
                observe(scope, &meta, &data)?;
                rules.push(b"", file, &data)
            }
        }
        Ok(rules)
    }
    pub fn push(&mut self, base: &[u8], origin: PathBuf, data: &[u8]) {
        let rules = lines(data)
            .filter_map(|(line, text)| {
                let text = trim(text);
                if text.is_empty() || text.starts_with(b"#") {
                    return None;
                }
                let negative = text.starts_with(b"!");
                let pattern = text.strip_prefix(b"!").unwrap_or(text);
                Some(Rule { matcher: Matcher::new(pattern, self.fold), negative, line, text: text.into() })
            })
            .collect();
        self.layers
            .insert(self.layers.len() - self.priority, std::sync::Arc::new(Layer { base: base.into(), origin, rules }))
    }
    /// Command-line exclusions outrank even subsequently discovered .gitignore files.
    pub fn command_line(&mut self, patterns: &[u8]) {
        self.push(b"", "--exclude".into(), patterns);
        self.priority += 1;
    }
    pub fn pop(&mut self) {
        if self.layers.len() > self.priority {
            self.layers.remove(self.layers.len() - self.priority - 1);
        }
    }
    /// Used by a walk that already checked the parents.
    pub fn direct(&self, path: &[u8], directory: bool) -> Option<IgnoreMatch<'_>> {
        self.layers.iter().rev().find_map(|layer| {
            let name = relative(&layer.base, path, self.fold)?;
            let rule = layer.rules.iter().rev().find(|r| r.matcher.matches(name, directory))?;
            Some(IgnoreMatch { origin: &layer.origin, line: rule.line, pattern: &rule.text, ignored: !rule.negative })
        })
    }
    pub fn check(&self, path: &[u8], directory: bool) -> Option<IgnoreMatch<'_>> {
        for i in memchr::memchr_iter(b'/', path) {
            if let Some(hit) = self.direct(path.get(..i)?, true)
                && hit.ignored
            {
                return Some(hit);
            }
        }
        self.direct(path, directory)
    }
}
