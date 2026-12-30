use crate::{
    Repository,
    rules::{self, Matcher},
};
use fori_core::Result;
use std::{borrow::Cow, collections::HashMap, path::Path, sync::Arc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attribute<'a> {
    Set,
    Unset,
    Value(&'a [u8]),
    Unspecified,
}
#[derive(Debug)]
struct Assignment {
    id: usize,
    value: Attribute<'static>,
    text: Option<Box<[u8]>>,
}
#[derive(Debug)]
struct Rule {
    matcher: Matcher,
    assignments: Vec<usize>,
}
#[derive(Debug, Default)]
struct Layer {
    base: Box<[u8]>,
    rules: Vec<Rule>,
    macros: HashMap<usize, Vec<usize>>,
}
#[derive(Debug, Default)]
pub struct Attributes {
    fold: bool,
    names: HashMap<Arc<[u8]>, usize>,
    declared: Vec<Arc<[u8]>>,
    pending_info: Option<Vec<u8>>,
    assignments: Vec<Assignment>,
    layers: Vec<Layer>,
    inactive: HashMap<Box<[u8]>, Layer>,
    info: Layer,
    values: Vec<Option<usize>>,
    pending: Vec<usize>,
    negative_patterns: usize,
    diagnostics: Vec<String>,
}
pub(crate) fn valid(name: &[u8]) -> bool {
    !name.is_empty()
        && !name.starts_with(b"-")
        && name.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}
fn fields(mut text: &[u8]) -> Option<(Cow<'_, [u8]>, &[u8])> {
    text = text.trim_ascii_start();
    if text.is_empty() || text.starts_with(b"#") {
        return None;
    }
    if text.starts_with(b"\"") {
        return quoted(text).map(|(s, r)| (Cow::Owned(s), r));
    }
    let i = text.iter().position(u8::is_ascii_whitespace).unwrap_or(text.len());
    let (pattern, rest) = text.split_at(i);
    Some((Cow::Borrowed(pattern), rest))
}
pub(crate) fn quoted(text: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let mut rest = text.strip_prefix(b"\"")?;
    let mut out = Vec::new();
    while let Some((&b, r)) = rest.split_first() {
        rest = r;
        match b {
            b'"' => return Some((out, rest)),
            b'\\' => {
                let (&c, r) = rest.split_first()?;
                rest = r;
                out.push(match c {
                    b'a' => 7,
                    b'b' => 8,
                    b't' => 9,
                    b'n' => 10,
                    b'v' => 11,
                    b'f' => 12,
                    b'r' => 13,
                    b'"' | b'\\' => c,
                    b'0'..=b'3' => {
                        let [a @ b'0'..=b'7', b @ b'0'..=b'7', tail @ ..] = rest else { return None };
                        rest = tail;
                        ((c - b'0') << 6) | ((a - b'0') << 3) | (b - b'0')
                    }
                    _ => return None,
                })
            }
            _ => out.push(b),
        }
    }
    None
}
impl Attributes {
    pub fn new(fold: bool) -> Self {
        let mut a = Self { fold, ..Self::default() };
        a.push(b"", b"[attr]binary -diff -merge -text");
        a
    }
    /// Outside a repository only system and user rules participate.
    pub fn standalone(config: &crate::Config, cwd: &Path) -> Result<Self> {
        let mut a = Self::new(config.boolean("core.ignorecase", false)?);
        for file in [
            (!crate::discover::env_bool("GIT_ATTR_NOSYSTEM", false)?)
                .then(|| Path::new("/etc/gitattributes").to_owned()),
            rules::global_at(config, cwd, "core.attributesfile", "attributes")?,
        ]
        .into_iter()
        .flatten()
        {
            if let Some(data) = rules::read(&file, false)? {
                a.push(b"", &data)
            }
        }
        Ok(a)
    }
    pub fn open(repo: &Repository) -> Result<Self> {
        let root = repo.layout.worktree.as_ref().unwrap_or(&repo.layout.git_dir);
        let mut a = Self::standalone(&repo.config, root)?;
        // Git interns names in root, info, then subdirectory order, even
        // though info has highest priority when resolving each path.
        a.pending_info = rules::read(&repo.layout.common_dir.join("info/attributes"), false)?;
        Ok(a)
    }
    fn id(&mut self, name: &[u8]) -> usize {
        if let Some(i) = self.names.get(name) {
            return *i;
        }
        let i = self.names.len();
        let name = Arc::<[u8]>::from(name);
        self.declared.push(name.clone());
        self.names.insert(name, i);
        self.values.push(None);
        i
    }
    fn assignment(&mut self, field: &[u8]) -> Option<usize> {
        let mut parts = field.splitn(2, |b| *b == b'=');
        let key = parts.next()?;
        let text = parts.next();
        let (name, value) = match key {
            [b'-', name @ ..] => (name, Attribute::Unset),
            [b'!', name @ ..] => (name, Attribute::Unspecified),
            _ => (key, Attribute::Set),
        };
        if !valid(name) {
            return None;
        }
        let id = self.id(name);
        let index = self.assignments.len();
        self.assignments.push(Assignment { id, value, text: text.filter(|_| value == Attribute::Set).map(Into::into) });
        Some(index)
    }
    fn compile(&mut self, base: &[u8], data: &[u8]) -> Layer {
        let mut layer = Layer { base: base.into(), ..Layer::default() };
        if data.len() >= 100 * 1024 * 1024 {
            return layer;
        }
        for (number, line) in rules::lines(data) {
            if line.len() >= 2048 {
                self.diagnostics.push(format!("warning: ignoring overly long attributes line {number}"));
                continue;
            }
            let Some((pattern, rest)) = fields(line) else { continue };
            if let Some(name) = rest.split(u8::is_ascii_whitespace).find_map(|field| {
                let key = field.split(|b| *b == b'=').next()?;
                let name = key.strip_prefix(b"-").or_else(|| key.strip_prefix(b"!")).unwrap_or(key);
                name.starts_with(b"builtin_").then_some(name)
            }) {
                let dir = String::from_utf8_lossy(base);
                let sep = if base.is_empty() { "" } else { "/" };
                self.diagnostics.push(format!(
                    "{} is not a valid attribute name: {dir}{sep}.gitattributes:{number}",
                    String::from_utf8_lossy(name)
                ));
                continue;
            }
            let macro_id =
                pattern.strip_prefix(b"[attr]").filter(|name| base.is_empty() && valid(name)).map(|name| self.id(name));
            let Some(assignments) = rest
                .split(u8::is_ascii_whitespace)
                .filter(|s| !s.is_empty())
                .map(|s| self.assignment(s))
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            // The leading bang is significant after unquoting. A backslash
            // before it stays in the pattern until wildcard compilation.
            if pattern.starts_with(b"!") {
                self.negative_patterns = self.negative_patterns.saturating_add(1);
            } else if pattern.starts_with(b"[attr]") {
                if let Some(id) = macro_id {
                    layer.macros.insert(id, assignments);
                }
            } else {
                layer.rules.push(Rule { matcher: Matcher::new(&pattern, self.fold), assignments })
            }
        }
        layer
    }
    /// Diagnostics are consumed by the driver once, even if it visits the same layer again.
    pub fn take_diagnostics(&mut self) -> Vec<String> {
        std::mem::take(&mut self.diagnostics)
    }
    fn load_info(&mut self) {
        if let Some(data) = self.pending_info.take() {
            self.info = self.compile(b"", &data);
        }
    }
    /// Supply the selected worktree, index or tree image in increasing precedence.
    pub fn push(&mut self, base: &[u8], data: &[u8]) {
        if !base.is_empty() {
            self.load_info();
        }
        let layer = self.compile(base, data);
        self.layers.push(layer)
    }
    pub fn pop(&mut self) {
        if let Some(layer) = self.layers.pop()
            && !layer.base.is_empty()
        {
            self.inactive.insert(layer.base.clone(), layer);
        }
    }
    /// Re-enter a directory from this command's attribute snapshot.
    pub fn resume(&mut self, base: &[u8]) -> bool {
        if let Some(layer) = self.inactive.remove(base) {
            self.layers.push(layer);
            true
        } else {
            false
        }
    }
    /// Resolve from highest priority downward. Claiming an attribute before
    /// expanding its macro also terminates cyclic definitions.
    pub fn query(&mut self, path: &[u8], directory: bool) -> Resolved<'_> {
        self.load_info();
        self.values.fill(None);
        for layer in std::iter::once(&self.info).chain(self.layers.iter().rev()) {
            let Some(name) = rules::relative(&layer.base, path, self.fold) else { continue };
            for rule in layer.rules.iter().rev() {
                if !rule.matcher.matches(name, directory) {
                    continue;
                }
                self.pending.extend_from_slice(&rule.assignments);
                while let Some(i) = self.pending.pop() {
                    let a = &self.assignments[i];
                    if self.values[a.id].is_some() {
                        continue;
                    }
                    self.values[a.id] = Some(i);
                    if a.text.is_none()
                        && a.value == Attribute::Set
                        && let Some(body) = self
                            .info
                            .macros
                            .get(&a.id)
                            .or_else(|| self.layers.iter().rev().find_map(|l| l.macros.get(&a.id)))
                    {
                        self.pending.extend_from_slice(body)
                    }
                }
            }
        }
        Resolved(self, None)
    }
}
pub struct Resolved<'a>(&'a Attributes, Option<&'static [u8]>);
impl<'a> Resolved<'a> {
    /// Cumulative count so a driver can warn once per ignored declaration,
    /// not once per path matching the same attribute snapshot.
    pub fn negative_patterns(&self) -> usize {
        self.0.negative_patterns
    }
    pub fn diagnostics(&self) -> &[String] {
        &self.0.diagnostics
    }
    fn at(&self, id: usize) -> Attribute<'a> {
        let Some(index) = self.0.values[id] else { return Attribute::Unspecified };
        let a = &self.0.assignments[index];
        a.text.as_deref().map_or(a.value, Attribute::Value)
    }
    /// Builtins are computed only on request, never enumerated by --all.
    pub fn with_object_mode(mut self, mode: Option<u32>) -> Self {
        self.1 = match mode {
            Some(0o040000) => Some(b"040000"),
            Some(0o100644) => Some(b"100644"),
            Some(0o100755) => Some(b"100755"),
            Some(0o120000) => Some(b"120000"),
            Some(0o160000) => Some(b"160000"),
            _ => None,
        };
        self
    }
    pub fn get(&self, name: &[u8]) -> Attribute<'a> {
        let value = self.0.names.get(name).map_or(Attribute::Unspecified, |id| self.at(*id));
        if value == Attribute::Unspecified
            && name == b"builtin_objectmode"
            && let Some(mode) = self.1
        {
            return Attribute::Value(mode);
        }
        value
    }
    pub fn iter(&self) -> impl Iterator<Item = (&[u8], Attribute<'a>)> {
        self.0.declared.iter().enumerate().filter_map(|(id, name)| {
            let value = self.at(id);
            (value != Attribute::Unspecified).then_some((name.as_ref(), value))
        })
    }
}
