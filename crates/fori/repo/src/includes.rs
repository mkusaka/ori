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

#[cfg(any(test, all(target_os = "linux", target_env = "gnu", target_feature = "crt-static")))]
mod account;

fn path(b: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(b))
}
pub(crate) fn expand_path(b: &[u8], real_home: bool) -> Result<PathBuf> {
    if b.starts_with(b"%(prefix)/") {
        return Err(Error::unsupported("config installation prefix"));
    }
    let Some(rest) = b.strip_prefix(b"~") else { return Ok(path(b).to_owned()) };
    let (user, suffix) = rest.split_at(memchr::memchr(b'/', rest).unwrap_or(rest.len()));
    let missing = || Error::invalid(format!("failed to expand user dir in: '{}'", String::from_utf8_lossy(b)));
    let mut home = if user.is_empty() {
        let home = env::var_os("HOME").ok_or_else(missing)?;
        if real_home {
            fs::canonicalize(&home).map_err(|e| Error::io("resolve HOME", &home, e))?.into_os_string()
        } else {
            home
        }
    } else {
        let user = std::str::from_utf8(user).map_err(|_| Error::invalid("invalid account name"))?;
        #[cfg(all(target_os = "linux", target_env = "gnu", target_feature = "crt-static"))]
        let named = account::named_home(user)?;
        #[cfg(not(all(target_os = "linux", target_env = "gnu", target_feature = "crt-static")))]
        let named = nix::unistd::User::from_name(user).ok().flatten().map(|entry| entry.dir.into_os_string());
        named.ok_or_else(missing)?
    };
    // PathBuf::join would discard HOME when the suffix begins with a slash.
    home.push(OsStr::from_bytes(suffix));
    Ok(home.into())
}
impl Config {
    /// Interpolate a path value on read, without canonicalizing the home directory.
    pub fn expand_path(value: &[u8]) -> Result<PathBuf> {
        expand_path(value, false)
    }
    pub fn paths<'a>(&'a self, key: &str) -> impl Iterator<Item = Result<PathBuf>> + use<'a> {
        self.all(key).map(|value| expand_path(value.ok_or_else(|| Error::invalid("missing path value"))?, false))
    }
    pub fn path(&self, key: &str) -> Result<Option<PathBuf>> {
        match self.raw(key) {
            None => Ok(None),
            Some(Some(b)) => expand_path(b, false).map(Some),
            _ => Err(Error::invalid("missing path value")),
        }
    }
}
const URL: &[u8] = b"includeif.hasconfig:remote.*.url:";
impl Config {
    /// Expand a single explicit input without inheriting the repository's values.
    pub fn expand_input(&mut self, layout: Option<&crate::Layout>, cwd: &Path) -> Result<()> {
        if !self.includes {
            return Ok(());
        }
        let mut includes = Includes { cwd: Some(cwd), ..Includes::default() };
        let head;
        if let Some(repo) = layout {
            let table = (repo.ref_storage == crate::RefStorage::Reftable).then_some(repo.format);
            head = if table.is_none() {
                crate::discover::head_bytes(&repo.ref_dirs().0.join("HEAD"))?
            } else {
                Vec::new()
            };
            includes.ref_dir = Some(repo.ref_dirs().0);
            includes.set_worktree(repo.worktree.as_deref());
            includes.set_head(&head, table, false);
        }
        let git = layout.map(|repo| repo.git_dir.as_path());
        includes.expand(self, git, false)?;
        includes.expand(self, git, true)
    }
}

fn remote(k: &[u8]) -> bool {
    k.starts_with(b"remote.") && k.ends_with(b".url") && k.len() >= 11
}
fn condition(k: &[u8]) -> Option<&[u8]> {
    k.strip_prefix(b"includeif.")?.strip_suffix(b".path")
}
fn base(src: &Source) -> Result<&Path> {
    let file = src.file.as_ref().ok_or_else(|| Error::invalid("relative include without source file"))?;
    let raw = file.as_os_str().as_bytes();
    // Path::parent drops dot components that Git retains in included origins.
    Ok(path(&raw[..memchr::memrchr(b'/', raw).map_or(0, |i| i + 1)]))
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
pub(crate) struct Includes<'a> {
    pub(crate) selection: crate::config::Selection<'a>,
    worktree: Option<&'a Path>,
    pub(crate) cwd: Option<&'a Path>,
    files: HashMap<(Option<&'a Path>, PathBuf), Option<Rc<Config>>>,
    branch: Option<Option<Vec<u8>>>,
    pub(crate) ref_dir: Option<&'a Path>,
    head: &'a [u8],
    table: Option<fori_core::Format>,
    local_dot_git: bool,
    logical: Option<Option<PathBuf>>,
}
impl<'a> Includes<'a> {
    pub(crate) fn set_worktree(&mut self, worktree: Option<&'a Path>) {
        self.worktree = worktree;
    }
    pub(crate) fn set_head(&mut self, head: &'a [u8], table: Option<fori_core::Format>, local_dot_git: bool) {
        self.local_dot_git = local_dot_git;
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
        if let Some(p) = cond.strip_prefix(b"hostname:") {
            return Ok(crate::hostname().is_some_and(|host| Pattern::new(p, false, false).matches(host.as_bytes())));
        }
        let Some(git) = git else { return Ok(false) };
        let mut literal = 0;
        let (mut pattern, target, fold) = if let Some(p) = cond.strip_prefix(b"onbranch:") {
            if self.branch.is_none() {
                self.branch = Some(branch(self.ref_dir.unwrap_or(git), self.head, self.table)?)
            }
            let Some(Some(branch)) = &self.branch else { return Ok(false) };
            (p.to_vec(), branch.as_slice(), false)
        } else if let Some((kind, p)) = [b"gitdir:".as_slice(), b"gitdir/i:", b"worktree:", b"worktree/i:"]
            .into_iter()
            .find_map(|kind| cond.strip_prefix(kind).map(|p| (kind, p)))
        {
            let target = if kind.starts_with(b"worktree") {
                let Some(root) = self.worktree else { return Ok(false) };
                root
            } else {
                git
            };
            let mut prefix = Vec::new();
            if let Some(rest) = p.strip_prefix(b"./") {
                // The config's own directory is literal, even when it
                // contains wildcard characters or the file is a symlink.
                let Some(file) = src.file.as_deref() else { return Ok(false) };
                let absolute = self.cwd.filter(|_| file.is_relative()).map(|cwd| cwd.join(file));
                let resolved =
                    absolute.as_deref().unwrap_or(file).canonicalize().map_err(|e| Error::io("resolve", file, e))?;
                let Some(dir) = resolved.parent() else { return Ok(false) };
                prefix.extend_from_slice(dir.as_os_str().as_bytes());
                if !prefix.ends_with(b"/") {
                    prefix.push(b'/')
                }
                literal = prefix.len();
                prefix.extend_from_slice(rest)
            } else {
                let expanded = expand_path(p, true)?;
                if !expanded.is_absolute() {
                    prefix.extend_from_slice(b"**/")
                }
                prefix.extend_from_slice(expanded.as_os_str().as_bytes())
            }
            (prefix, target.as_os_str().as_bytes(), kind.ends_with(b"/i:"))
        } else {
            return Ok(false);
        };
        if pattern.ends_with(b"/") {
            pattern.extend_from_slice(b"**")
        }
        let (prefix, tail) = pattern.split_at(literal);
        let compiled = Pattern::new(tail, true, fold);
        let matches = |candidate: &[u8]| {
            candidate.split_at_checked(literal).is_some_and(|(head, rest)| {
                (head == prefix || fold && head.eq_ignore_ascii_case(prefix)) && compiled.matches(rest)
            })
        };
        if matches(target) {
            return Ok(true);
        }
        if !self.local_dot_git || !cond.starts_with(b"gitdir") {
            return Ok(false);
        }
        // Git retries a relative .git under the shell's logical PWD, but
        // only when PWD really denotes the directory in which Git ran.
        let logical = self.logical.get_or_insert_with(|| {
            let cwd = env::current_dir().ok()?;
            let pwd = env::var_os("PWD")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute() && p.canonicalize().ok().as_ref() == Some(&cwd))
                .unwrap_or(cwd);
            let name = pwd.join(".git");
            (name.canonicalize().ok().as_deref() == Some(git)).then_some(name)
        });
        Ok(logical.as_ref().is_some_and(|p| matches(p.as_os_str().as_bytes())))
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
        if !c.includes
            || !c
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
            return Err(Error::invalid("exceeded maximum include depth (10) while including config"));
        }
        let mut previous = None;
        let mut id = 0;
        for (position, (index, src, k, v)) in c.indexed().enumerate() {
            let origin = scope.unwrap_or(src.scope);
            if previous != Some(index) {
                id = out.source(Source { scope: origin, file: src.file.clone() });
                previous = Some(index)
            }
            out.push_at(id, c.entry_line(position).unwrap_or(0), k, v);
            if urls.is_some() {
                if depth == 0 && !k.starts_with(URL) {
                    continue;
                }
                if depth != 0 && remote(k) {
                    return Err(Error::invalid(
                        "remote URLs cannot be configured in file directly or indirectly included by includeIf.hasconfig:remote.*.url",
                    ));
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
            // Protected and post-setup reads can resolve the same relative name differently.
            let key = (self.cwd.filter(|_| file.is_relative()), file);
            let child = if let Some(cached) = self.files.get(&key) {
                cached.clone()
            } else {
                let (cwd, file) = &key;
                let absolute = cwd.map(|cwd| cwd.join(file));
                let child = match fs::read(absolute.as_ref().unwrap_or(file)) {
                    Ok(bytes) => {
                        let mut child = Config::default();
                        child.parse_selected(
                            Source { scope: origin, file: Some(file.clone()) },
                            &bytes,
                            self.selection,
                        )?;
                        Some(Rc::new(child))
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    Err(e) => return Err(Error::io("read", file, e)),
                };
                self.files.insert(key, child.clone());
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

#[test]
fn worktree_and_hostname_conditions_use_distinct_contexts() -> Result<()> {
    let src = Source { scope: crate::Scope::Global, file: None };
    let mut includes = Includes::default();
    let git = Some(Path::new("/main/.git/worktrees/topic"));
    assert!(!includes.matches(b"worktree:**", &src, git, None)?);
    assert!(!includes.matches(b"worktree:**", &src, None, None)?);
    includes.set_worktree(Some(Path::new("/linked/topic")));
    assert!(includes.matches(b"worktree:/linked/", &src, git, None)?);
    assert!(includes.matches(b"worktree/i:/LINKED/topic", &src, git, None)?);
    assert!(!includes.matches(b"worktree:/LINKED/topic", &src, git, None)?);
    assert!(!includes.matches(b"gitdir:/linked/", &src, git, None)?);
    assert_eq!(includes.matches(b"hostname:*", &src, None, None)?, crate::hostname().is_some());
    Ok(())
}

#[test]
fn protected_and_final_pass_share_include_image() {
    let dir = std::env::temp_dir().join(format!("fori-includes-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("child");
    fs::write(&path, b"[demo]\nv=initial\n").unwrap();
    let mut global = Config::default();
    global
        .parse(
            Source { scope: crate::Scope::Global, file: Some(dir.join("parent")) },
            b"[include]\npath=child\npath=child\n",
        )
        .unwrap();
    let mut includes = Includes::default();
    let protected = includes.protected(&global, &Config::default()).unwrap();
    assert_eq!(protected.get("demo.v"), Some(b"initial".as_slice()));
    fs::remove_dir_all(dir).unwrap();
    includes.expand(&mut global, None, false).unwrap();
    assert_eq!(includes.files.len(), 1);
    assert_eq!(global.all("demo.v").flatten().collect::<Vec<_>>(), [b"initial", b"initial"]);
}
