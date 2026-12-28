use crate::{Config, Pattern, Source};
use fori_core::{Error, Result};
use std::{
    collections::HashMap,
    env,
    ffi::OsStr,
    fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    rc::Rc,
};

fn path(b: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(b))
}
pub(crate) fn expand_path(b: &[u8], real_home: bool) -> Result<PathBuf> {
    if b.starts_with(b"%(prefix)/") {
        return Err(Error::unsupported("config installation prefix"));
    }
    let Some(rest) = b.strip_prefix(b"~") else { return Ok(path(b).to_owned()) };
    let (user, suffix) = rest.split_at(memchr::memchr(b'/', rest).unwrap_or(rest.len()));
    let mut home = if user.is_empty() {
        let home = env::var_os("HOME").ok_or_else(|| Error::invalid("HOME not set"))?;
        if real_home {
            fs::canonicalize(&home).map_err(|e| Error::io("resolve HOME", &home, e))?.into_os_string()
        } else {
            home
        }
    } else {
        let user = std::str::from_utf8(user).map_err(|_| Error::invalid("invalid account name"))?;
        nix::unistd::User::from_name(user)
            .ok()
            .flatten()
            .ok_or_else(|| Error::invalid("unknown account"))?
            .dir
            .into_os_string()
    };
    // PathBuf::join would discard HOME when the suffix begins with a slash.
    home.push(OsStr::from_bytes(suffix));
    Ok(home.into())
}
impl Config {
    pub fn path(&self, key: &str) -> Result<Option<PathBuf>> {
        match self.raw(key) {
            None => Ok(None),
            Some(Some(b)) => expand_path(b, false).map(Some),
            _ => Err(Error::invalid("missing path value")),
        }
    }
}
const URL: &[u8] = b"includeif.hasconfig:remote.*.url:";
fn remote(k: &[u8]) -> bool {
    k.starts_with(b"remote.") && k.ends_with(b".url") && k.len() >= 11
}
fn condition(k: &[u8]) -> Option<&[u8]> {
    k.strip_prefix(b"includeif.")?.strip_suffix(b".path")
}
fn base(src: &Source) -> Result<&Path> {
    src.file.as_deref().and_then(Path::parent).ok_or_else(|| Error::invalid("relative include without source file"))
}
fn branch(git: &Path, head: &[u8], format: Option<fori_core::Format>) -> Result<Option<Vec<u8>>> {
    use fori_refs::{RefName, RefStore, Reftable, Target};
    fn table<H: fori_core::HashKind>(git: &Path) -> Result<Option<Vec<u8>>> {
        match Reftable::<H>::new(git).read(RefName::new(b"HEAD")?)? {
            Some(Target::Symbolic(target)) => Ok(Some(target)),
            _ => Ok(None),
        }
    }
    let target = match format {
        Some(fori_core::Format::Sha1) => table::<fori_core::Sha1>(git)?,
        Some(fori_core::Format::Sha256) => table::<fori_core::Sha256>(git)?,
        None => head.strip_prefix(b"ref:").map(|s| s.trim_ascii().to_vec()),
    };
    Ok(target.and_then(|t| t.strip_prefix(b"refs/heads/").map(Vec::from)))
}
#[derive(Default)]
pub(crate) struct Includes {
    files: HashMap<PathBuf, Option<Rc<Config>>>,
    branch: Option<Option<Vec<u8>>>,
    head: Vec<u8>,
    table: Option<fori_core::Format>,
}
impl Includes {
    pub(crate) fn set_head(&mut self, head: Vec<u8>, table: Option<fori_core::Format>) {
        self.head = head;
        self.table = table;
    }
    fn matches(&mut self, cond: &[u8], src: &Source, git: Option<&Path>, urls: Option<&Config>) -> Result<bool> {
        if let Some(p) = cond.strip_prefix(b"hasconfig:remote.*.url:") {
            let pat = Pattern::new(p, true, false);
            return Ok(
                urls.is_some_and(|c| c.entries().any(|(_, k, v)| remote(k) && v.is_some_and(|v| pat.matches(v))))
            );
        }
        let Some(git) = git else { return Ok(false) };
        let (mut pattern, target, fold) = if let Some(p) = cond.strip_prefix(b"onbranch:") {
            if self.branch.is_none() {
                self.branch = Some(branch(git, &self.head, self.table)?)
            }
            let Some(Some(branch)) = &self.branch else { return Ok(false) };
            (p.to_vec(), branch.as_slice(), false)
        } else if let Some(p) = cond.strip_prefix(b"gitdir:").or_else(|| cond.strip_prefix(b"gitdir/i:")) {
            let mut prefix = Vec::new();
            if let Some(rest) = p.strip_prefix(b"./") {
                let dir = base(src)?;
                prefix.extend_from_slice(
                    dir.canonicalize().map_err(|e| Error::io("resolve", dir, e))?.as_os_str().as_bytes(),
                );
                prefix.push(b'/');
                prefix.extend_from_slice(rest)
            } else {
                let expanded = expand_path(p, true)?;
                if !expanded.is_absolute() {
                    prefix.extend_from_slice(b"**/")
                }
                prefix.extend_from_slice(expanded.as_os_str().as_bytes())
            }
            (prefix, git.as_os_str().as_bytes(), cond.starts_with(b"gitdir/i:"))
        } else {
            return Ok(false);
        };
        if pattern.ends_with(b"/") {
            pattern.extend_from_slice(b"**")
        }
        Ok(Pattern::new(&pattern, true, fold).matches(target))
    }
    // A URL condition can depend on a later file. Insert those subtrees only after
    // all unconditional sources have been read; never reread the earlier files.
    pub(crate) fn protected(&mut self, global: &Config, command: &Config) -> Result<Config> {
        let mut out = Config::default();
        self.visit(&mut out, global, None, None, 0, None)?;
        self.visit(&mut out, command, None, None, 0, None)?;
        self.expand(&mut out, None, true)?;
        Ok(out)
    }
    pub(crate) fn expand(&mut self, c: &mut Config, git: Option<&Path>, late: bool) -> Result<()> {
        if !c
            .entries()
            .any(|(_, k, _)| if late { k.starts_with(URL) } else { k == b"include.path" || condition(k).is_some() })
        {
            return Ok(());
        }
        let mut out = Config::default();
        self.visit(&mut out, c, git, late.then_some(&*c), 0, None)?;
        *c = out;
        Ok(())
    }
    fn visit(
        &mut self,
        out: &mut Config,
        c: &Config,
        git: Option<&Path>,
        urls: Option<&Config>,
        depth: usize,
        scope: Option<crate::Scope>,
    ) -> Result<()> {
        if depth > 10 {
            return Err(Error::invalid("too many nested config includes"));
        }
        let mut previous = None;
        let mut id = 0;
        for (index, src, k, v) in c.indexed() {
            let origin = scope.unwrap_or(src.scope);
            if previous != Some(index) {
                id = out.source(Source { scope: origin, file: src.file.clone() });
                previous = Some(index)
            }
            out.push(id, k, v);
            if urls.is_some() {
                if depth == 0 && !k.starts_with(URL) {
                    continue;
                }
                if depth != 0 && remote(k) {
                    return Err(Error::invalid("remote URL in hasconfig include"));
                }
            }
            let mut validate_only = false;
            if k != b"include.path" {
                let Some(cond) = condition(k) else { continue };
                if !self.matches(cond, src, git, urls)? {
                    if urls.is_none() || !k.starts_with(URL) {
                        continue;
                    }
                    // Git checks all hasconfig branches for forbidden URL definitions,
                    // even when the condition turns out not to match.
                    validate_only = true;
                }
            }
            let mut file = expand_path(v.ok_or_else(|| Error::invalid("missing include path"))?, false)?;
            if !file.is_absolute() {
                file = base(src)?.join(file)
            }
            let child = if let Some(cached) = self.files.get(&file) {
                cached.clone()
            } else {
                let child = match fs::read(&file) {
                    Ok(bytes) => {
                        let mut child = Config::default();
                        child.parse(Source { scope: origin, file: Some(file.clone()) }, &bytes)?;
                        Some(Rc::new(child))
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    Err(e) => return Err(Error::io("read", file, e)),
                };
                self.files.insert(file, child.clone());
                child
            };
            if let Some(child) = child {
                if validate_only {
                    self.visit(&mut Config::default(), &child, git, urls, depth + 1, Some(origin))?
                } else {
                    self.visit(out, &child, git, urls, depth + 1, Some(origin))?
                }
            }
        }
        Ok(())
    }
}
