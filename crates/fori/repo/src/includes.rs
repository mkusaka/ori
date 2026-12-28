use crate::{Config, Pattern, Source};
use fori_core::{Error, Result};
use std::{
    env,
    ffi::OsStr,
    fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

fn path(b: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(b))
}
fn expand_path(b: &[u8]) -> Result<PathBuf> {
    if let Some(rest) = b.strip_prefix(b"~/") {
        let home = env::var_os("HOME").ok_or_else(|| Error::invalid("HOME not set"))?;
        return Ok(PathBuf::from(home).join(path(rest)));
    }
    if b.starts_with(b"~") || b.starts_with(b"%(prefix)/") {
        return Err(Error::unsupported("config path expansion"));
    }
    Ok(path(b).to_owned())
}
impl Config {
    pub fn path(&self, key: &str) -> Result<Option<PathBuf>> {
        match self.raw(key) {
            None => Ok(None),
            Some(Some(b)) => expand_path(b).map(Some),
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
fn branch(git: &Path) -> Result<Option<Vec<u8>>> {
    use fori_refs::{RefName, RefStore, Reftable, Target};
    fn table<H: fori_core::HashKind>(git: &Path) -> Result<Option<Vec<u8>>> {
        match Reftable::<H>::new(git).read(RefName::new(b"HEAD")?)? {
            Some(Target::Symbolic(target)) => Ok(Some(target)),
            _ => Ok(None),
        }
    }
    let bytes = crate::discover::head_bytes(&git.join("HEAD"))?;
    let Some(target) = bytes.strip_prefix(b"ref:").map(<[u8]>::trim_ascii) else { return Ok(None) };
    let target = if target == b"refs/heads/.invalid" {
        let Some(name) = table::<fori_core::Sha1>(git).or_else(|_| table::<fori_core::Sha256>(git))? else {
            return Ok(None);
        };
        name
    } else {
        target.to_vec()
    };
    Ok(target.strip_prefix(b"refs/heads/").map(Vec::from))
}
fn matches(cond: &[u8], src: &Source, git: &Path, urls: Option<&Config>) -> Result<bool> {
    if let Some(p) = cond.strip_prefix(b"hasconfig:remote.*.url:") {
        let pat = Pattern::new(p, true, false);
        return Ok(urls.is_some_and(|c| c.entries().any(|(_, k, v)| remote(k) && v.is_some_and(|v| pat.matches(v)))));
    }
    let (mut pattern, target, fold) = if let Some(p) = cond.strip_prefix(b"onbranch:") {
        let Some(branch) = branch(git)? else { return Ok(false) };
        (p.to_vec(), branch, false)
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
            let expanded = expand_path(p)?;
            if !expanded.is_absolute() {
                prefix.extend_from_slice(b"**/")
            }
            prefix.extend_from_slice(expanded.as_os_str().as_bytes())
        }
        (prefix, git.as_os_str().as_bytes().to_vec(), cond.starts_with(b"gitdir/i:"))
    } else {
        return Ok(false);
    };
    if pattern.ends_with(b"/") {
        pattern.extend_from_slice(b"**")
    }
    Ok(Pattern::new(&pattern, true, fold).matches(&target))
}
// A URL condition can depend on a later file. Insert those subtrees only after
// all unconditional sources have been read; never reread the earlier files.
pub(crate) fn expand(c: &mut Config, git: &Path, late: bool) -> Result<()> {
    if !c
        .entries()
        .any(|(_, k, _)| if late { k.starts_with(URL) } else { k == b"include.path" || condition(k).is_some() })
    {
        return Ok(());
    }
    let mut out = Config::default();
    visit(&mut out, c, git, late.then_some(&*c), 0)?;
    *c = out;
    Ok(())
}
fn visit(out: &mut Config, c: &Config, git: &Path, urls: Option<&Config>, depth: usize) -> Result<()> {
    if depth > 10 {
        return Err(Error::invalid("too many nested config includes"));
    }
    let mut previous = None;
    let mut id = 0;
    for (src, k, v) in c.entries() {
        if previous != Some(std::ptr::from_ref(src)) {
            id = out.source(Source { scope: src.scope, file: src.file.clone() });
            previous = Some(std::ptr::from_ref(src))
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
        if k != b"include.path" {
            let Some(cond) = condition(k) else { continue };
            if !matches(cond, src, git, urls)? {
                continue;
            }
        }
        let mut file = expand_path(v.ok_or_else(|| Error::invalid("missing include path"))?)?;
        if !file.is_absolute() {
            file = base(src)?.join(file)
        }
        let bytes = match fs::read(&file) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io("read", file, e)),
        };
        let mut child = Config::default();
        child.parse(Source { scope: src.scope, file: Some(file) }, &bytes)?;
        visit(out, &child, git, urls, depth + 1)?
    }
    Ok(())
}
