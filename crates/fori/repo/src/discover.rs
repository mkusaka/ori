use crate::{Config, Scope, Source, config::Selection};
use fori_core::{Error, Format, Result};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::Read,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefStorage {
    Files,
    Reftable,
}
#[derive(Clone, Debug)]
pub struct Layout {
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub objects_dir: PathBuf,
    pub index_file: PathBuf,
    pub worktree: Option<PathBuf>,
    pub prefix: Vec<u8>,
    pub format: Format,
    pub ref_storage: RefStorage,
    /// Original URI payload, before resolution against the common directory.
    pub ref_payload: Option<PathBuf>,
    ref_dirs: Option<(PathBuf, PathBuf)>,
    pub precious_objects: bool,
    /// Only `submodule.<name>.gitdir` locates a submodule repository, never its name.
    pub submodule_paths: bool,
    pub partial_clone: Option<Vec<u8>>,
    pub alternates: Vec<PathBuf>,
}
#[derive(Debug)]
pub struct Repository {
    pub layout: Layout,
    pub config: Config,
    pub optional_locks: bool,
    /// Per-invocation --no-replace-objects, never a process-wide env mutation.
    pub no_replace_objects: bool,
    dot_git_here: bool,
    discovered_head: Vec<u8>,
    pub(crate) policies: std::sync::OnceLock<crate::Policies>,
    pub(crate) hook_warnings: crate::hooks::Warnings,
    pub(crate) nested: bool,
    pub(crate) child_git_dir: Option<PathBuf>,
    pub(crate) child_worktree: bool,
    pub(crate) child_parameters: Option<OsString>,
}
fn path(bytes: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(bytes))
}
// Reserve the separator and suffix together instead of growing a copy of
// the parent. Only fixed, relative components use this scratch buffer.
fn child<'a>(buf: &'a mut PathBuf, parent: &Path, name: &str) -> &'a Path {
    buf.clear();
    buf.reserve(parent.as_os_str().len() + 1 + name.len().max("commondir".len()));
    buf.push(parent);
    buf.push(name);
    buf.as_path()
}

fn owned_child(parent: &Path, name: &str) -> PathBuf {
    let mut buf = PathBuf::new();
    child(&mut buf, parent, name);
    buf
}

#[cfg(test)]
mod paths;

fn real(p: &Path) -> Result<PathBuf> {
    p.canonicalize().map_err(|e| Error::io("resolve", p, e))
}
// setup.c resolves the parent even if the worktree itself has not yet
// been created. Existing paths, including symlinks, still resolve fully.
fn worktree_path(p: &Path) -> Result<PathBuf> {
    match p.canonicalize() {
        Ok(path) => Ok(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !p.is_symlink() => {
            if let (Some(parent), Some(name)) = (p.parent(), p.file_name()) {
                return Ok(real(parent)?.join(name));
            }
            Err(Error::io("resolve", p, e))
        }
        Err(e) => Err(Error::io("resolve", p, e)),
    }
}
fn optional(p: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(p) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("read", p, e)),
    }
}
// Joining an absolute override replaces the entire base. Keep its original
// bytes and allocation, including redundant separators and dot components.
fn anchored(cwd: &Path, path: PathBuf) -> PathBuf {
    if path.is_absolute() { path } else { cwd.join(path) }
}
fn setting(cwd: &Path, name: &str) -> Option<PathBuf> {
    env::var_os(name).map(|p| anchored(cwd, p.into()))
}
pub fn env_bool(key: &str, default: bool) -> Result<bool> {
    env::var_os(key).map_or(Ok(default), |v| {
        crate::config::boolean(Some(v.as_bytes()))
            .map_err(|_| Error::invalid(format!("bad boolean environment value '{}' for '{key}'", v.to_string_lossy())))
    })
}
fn bounded(file: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut data = Vec::with_capacity(limit.min(1024) as usize);
    fs::File::open(file).and_then(|f| f.take(limit).read_to_end(&mut data)).map_err(|e| Error::io("read", file, e))?;
    Ok(data)
}
pub(crate) fn head_bytes(head: &Path) -> Result<Vec<u8>> {
    let Ok(meta) = head.symlink_metadata() else { return Ok(Vec::new()) };
    if meta.is_symlink() {
        let target = fs::read_link(head).map_err(|e| Error::io("readlink", head, e))?;
        let raw = target.as_os_str().as_bytes();
        if raw.starts_with(b"refs/") {
            return Ok([b"ref: ".as_slice(), raw].concat());
        }
    }
    if !meta.is_file() && !(meta.is_symlink() && head.is_file()) {
        return Ok(Vec::new());
    }
    bounded(head, 255)
}
fn line(mut b: &[u8]) -> &[u8] {
    while let Some((b'\n' | b'\r', r)) = b.split_last() {
        b = r
    }
    b
}
struct Found {
    git: PathBuf,
    head: Vec<u8>,
    common: PathBuf,
    common_override: bool,
    objects_override: Option<OsString>,
    objects: PathBuf,
    root: Option<PathBuf>,
    link: Option<PathBuf>,
}
fn invalid_destination(dir: &Path) -> Error {
    Error::invalid(format!("gitfile does not point to a valid repository: {}", dir.display()))
}
fn probe(cwd: &Path, dir: &Path, root: Option<&Path>) -> Result<Option<Found>> {
    probe_from(Some(cwd), dir, root)
}
fn probe_from(env_base: Option<&Path>, dir: &Path, root: Option<&Path>) -> Result<Option<Found>> {
    probe_with(env_base, dir, root, &mut PathBuf::new())
}
fn probe_with(
    env_base: Option<&Path>,
    dir: &Path,
    root: Option<&Path>,
    scratch: &mut PathBuf,
) -> Result<Option<Found>> {
    // The ordinary probe is a single .git component under a canonical
    // ancestor. Resolve symlinks as before, but don't rewalk its ancestors.
    let mut direct = env_base.is_some() && root.is_some();
    let stat = if direct {
        dir.symlink_metadata().and_then(|meta| {
            if meta.is_symlink() {
                direct = false;
                dir.metadata()
            } else {
                Ok(meta)
            }
        })
    } else {
        dir.metadata()
    };
    let meta = match stat {
        Ok(m) => m,
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(e) => return Err(Error::io("stat", dir, e)),
    };
    let (git, link) = if meta.is_file() {
        let bytes = bounded(dir, (1 << 20) + 1)?;
        if bytes.len() > 1 << 20 {
            return Err(Error::invalid("oversized gitfile"));
        }
        let dest = line(&bytes)
            .strip_prefix(b"gitdir: ")
            .filter(|v| !v.is_empty())
            .ok_or_else(|| Error::invalid(format!("invalid gitfile format: {}", dir.display())))?;
        (real(&dir.with_file_name(path(dest))).map_err(|_| invalid_destination(dir))?, Some(dir.to_owned()))
    } else if meta.is_dir() {
        (if direct { dir.to_owned() } else { real(dir)? }, None)
    } else {
        return Err(Error::invalid(format!("not a regular file: '{}'", dir.display())));
    };
    let invalid = || if link.is_some() { Err(invalid_destination(dir)) } else { Ok(None) };
    // Reuse storage, not observations. Each candidate gets fresh filesystem
    // checks, including the common directory of a linked worktree.
    let data = head_bytes(child(scratch, &git, "HEAD"))?;
    let h = line(&data);
    if !h.strip_prefix(b"ref:").is_some_and(|v| v.trim_ascii_start().starts_with(b"refs/"))
        && !(matches!(h.len(), 40 | 64) && h.iter().all(u8::is_ascii_hexdigit))
    {
        return invalid();
    }
    let (common, common_override) = if let Some(p) = env_base.and_then(|cwd| setting(cwd, "GIT_COMMON_DIR")) {
        (real(&p)?, true)
    } else if let Some(p) = optional(child(scratch, &git, "commondir"))? {
        (real(&git.join(path(line(&p))))?, true)
    } else {
        (git.clone(), false)
    };
    let objects_override = env_base.and_then(|_| env::var_os("GIT_OBJECT_DIRECTORY"));
    let objects =
        env_base.zip(objects_override.as_ref()).map_or_else(|| owned_child(&common, "objects"), |(cwd, p)| cwd.join(p));
    if !objects.is_dir() || !child(scratch, &common, "refs").is_dir() {
        return invalid();
    }
    Ok(Some(Found {
        git,
        head: data,
        common,
        common_override,
        objects_override,
        objects,
        root: root.map(Path::to_owned),
        link,
    }))
}
#[derive(Debug, Default, Clone, Copy)]
pub struct DiscoverOptions<'a> {
    pub git_dir: Option<&'a Path>,
    pub worktree: Option<&'a Path>,
    pub overrides: &'a [OsString],
}
type ImplicitBare = fn(&Config, &Path);
static IMPLICIT_BARE: std::sync::OnceLock<ImplicitBare> = std::sync::OnceLock::new();

fn find(cwd: &Path, git_dir: Option<&Path>) -> Result<(Found, bool)> {
    if let Some(dir) = git_dir.map(|p| cwd.join(p)).or_else(|| setting(cwd, "GIT_DIR")) {
        return probe(cwd, &dir, None)?.map(|f| (f, true)).ok_or_else(|| Error::invalid("invalid GIT_DIR"));
    }
    find_implicit(cwd, Some(cwd)).map(|f| (f, false))
}

fn find_implicit(cwd: &Path, env_base: Option<&Path>) -> Result<Found> {
    let ceilings = env::var_os("GIT_CEILING_DIRECTORIES")
        .map(|v| {
            let mut resolve = true;
            env::split_paths(&v)
                .filter_map(|p| {
                    if p.as_os_str().is_empty() {
                        resolve = false;
                        None
                    } else if !p.is_absolute() {
                        None
                    } else if resolve {
                        p.canonicalize().ok()
                    } else {
                        Some(p)
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let across = env::var_os("GIT_DISCOVERY_ACROSS_FILESYSTEM")
        .map(|v| crate::config::boolean(Some(v.as_bytes())))
        .transpose()?
        .unwrap_or(false);
    let mut device = None;
    let mut candidate = PathBuf::new();
    let mut scratch = PathBuf::new();
    for root in cwd.ancestors() {
        if root != cwd && ceilings.iter().any(|p| p == root) {
            break;
        }
        // No boundary can have been crossed before the first probe. Only
        // stat the starting device if we actually need to ascend.
        if !across && root != cwd {
            let dev = |p: &Path| p.metadata().map(|m| m.dev()).map_err(|e| Error::io("stat", p, e));
            let previous = match device {
                Some(d) => d,
                None => dev(cwd)?,
            };
            let current = dev(root)?;
            if previous != current {
                break;
            }
            device = Some(current);
        }
        let dir = child(&mut candidate, root, ".git");
        if let Some(f) = probe_with(env_base, dir, Some(root), &mut scratch)? {
            return Ok(f);
        }
        if let Some(f) = probe_with(env_base, root, None, &mut scratch)? {
            return Ok(f);
        }
    }
    Err(Error::invalid("not a git repository"))
}
fn owned(f: &Found) -> Result<bool> {
    let uid = rustix::process::geteuid().as_raw();
    let sudo = if uid == 0 { env::var("SUDO_UID").ok().and_then(|v| v.parse::<u32>().ok()) } else { None };
    Ok(!env_bool("GIT_TEST_ASSUME_DIFFERENT_OWNER", false)?
        && f.root
            .iter()
            .chain(&f.link)
            .chain([&f.git])
            .all(|p| p.symlink_metadata().is_ok_and(|m| m.uid() == uid || Some(m.uid()) == sudo)))
}
fn check_owner(cwd: &Path, f: &Found, c: &Config) -> Result<()> {
    let target = f.root.as_ref().unwrap_or(&f.git);
    let mut safe = false;
    for value in c.all("safe.directory") {
        match value.unwrap_or_default() {
            b"." if target == cwd => safe = true,
            b"" => safe = false,
            b"*" => safe = true,
            v => {
                let base = v.strip_suffix(b"/*");
                let raw = base.unwrap_or(v);
                let p = if raw.is_empty() {
                    PathBuf::from("/")
                } else if let Ok(p) = crate::includes::expand_path(raw, false) {
                    p
                } else {
                    continue;
                };
                if p.is_absolute()
                    && p.canonicalize().is_ok_and(|p| {
                        if base.is_some() { target.starts_with(&p) && target != &p } else { target == &p }
                    })
                {
                    safe = true
                }
            }
        }
    }
    if safe {
        Ok(())
    } else {
        Err(Error::invalid(format!("detected dubious ownership in repository at '{}'", target.display())))
    }
}
fn alternates(base: &Path) -> Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    let Some(value) = env::var_os("GIT_ALTERNATE_OBJECT_DIRECTORIES") else { return Ok(dirs) };
    let mut rest = value.as_bytes();
    while !rest.is_empty() {
        if rest.starts_with(b"\"")
            && let Some((bytes, tail)) = crate::attributes::quoted(rest)
        {
            if !bytes.is_empty() {
                dirs.push(base.join(path(&bytes)))
            }
            rest = tail;
        } else {
            let (name, tail) = rest.split_at(memchr::memchr(b':', rest).unwrap_or(rest.len()));
            if !name.is_empty() {
                dirs.push(base.join(path(name)))
            }
            rest = tail
        }
        if !rest.is_empty() {
            rest = rest.strip_prefix(b":").ok_or_else(|| Error::invalid("alternate separator"))?
        }
    }
    Ok(dirs)
}
fn load(c: &mut Config, scope: Scope, p: PathBuf, selection: Selection<'_>, cwd: &Path) -> Result<()> {
    // Open relative to the command's virtual directory without changing the origin spelling.
    let absolute = p.is_relative().then(|| cwd.join(&p));
    let mut file = match fs::File::open(absolute.as_ref().unwrap_or(&p)) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io("read", p, e)),
    };
    // Read small configs without a size stat or a heap copy. Short reads
    // need not be EOF (including when the source is a pipe).
    let mut buf = [0; 4096];
    let mut used = 0;
    while let Some(rest) = buf.get_mut(used..).filter(|s| !s.is_empty()) {
        match file.read(rest) {
            Ok(0) if used == 0 => return Ok(()),
            Ok(0) => {
                return c.parse_selected(
                    Source { scope, file: Some(p) },
                    buf.get(..used).unwrap_or_default(),
                    selection,
                );
            }
            Ok(n) => used += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::io("read", p, e)),
        }
    }
    let mut data = buf.to_vec();
    file.read_to_end(&mut data).map_err(|e| Error::io("read", &p, e))?;
    c.parse_selected(Source { scope, file: Some(p) }, &data, selection)
}
impl Config {
    /// Read system, global and command configuration without repository discovery.
    pub fn standalone(cwd: &Path, overrides: &[OsString]) -> Result<Self> {
        let cwd = real(cwd)?;
        let (mut config, command) = Self::base(&cwd, overrides, Selection::default())?;
        config.append(command);
        config.expand_standalone(&cwd)
    }
    /// Values for an explicitly selected early trace, never command policy
    /// or trace destinations. Discovery retains ownership and bare checks.
    pub fn trace_values(cwd: &Path, options: &DiscoverOptions<'_>) -> Result<Self> {
        match Repository::open(cwd, options, false, Selection::default(), Extensions::Trace) {
            Ok(repo) => Ok(repo.config),
            Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg == "not a git repository") => {
                Self::standalone(cwd, options.overrides)
            }
            Err(e) => Err(e),
        }
    }
    /// Re-read only the primary sources for `config --no-includes`. Repository
    /// discovery and trust have already run with the normal include policy.
    pub fn unexpanded(cwd: &Path, args: &[OsString], repo: Option<&Repository>) -> Result<Self> {
        let selection = Selection::default();
        let cwd = repo.map_or(cwd, |repo| repo.layout.config_base(cwd));
        let (mut config, command) = Self::base(cwd, args, selection)?;
        if let Some(repo) = repo {
            load(&mut config, Scope::Local, owned_child(&repo.layout.common_dir, "config"), selection, cwd)?;
            if repo.config.boolean("extensions.worktreeconfig", false)? {
                load(
                    &mut config,
                    Scope::Worktree,
                    owned_child(&repo.layout.git_dir, "config.worktree"),
                    selection,
                    cwd,
                )?;
            }
        }
        config.append(command);
        Ok(config)
    }

    fn expand_standalone(mut self, cwd: &Path) -> Result<Self> {
        let mut includes = crate::includes::Includes::default();
        includes.cwd = Some(cwd);
        includes.expand(&mut self, None, false)?;
        includes.expand(&mut self, None, true)?;
        Ok(self)
    }
    /// System and global files before command parameters or repository setup.
    /// The caller supplies the process working directory, not a `-C` override.
    pub fn early(cwd: &Path) -> Result<Self> {
        Self::files(cwd, Selection::default(), None)?.expand_standalone(cwd)
    }
    fn base(cwd: &Path, args: &[OsString], selection: Selection<'_>) -> Result<(Self, Self)> {
        Ok((Self::files(cwd, selection, None)?, crate::parameters::command(args)?))
    }
    /// Git normalizes the system path lexically, but preserves the global path spelling.
    pub fn system_path() -> PathBuf {
        Self::normalize_path(PathBuf::from(env::var_os("GIT_CONFIG_SYSTEM").unwrap_or_else(|| "/etc/gitconfig".into())))
    }

    /// Lexical spelling for system configuration and reported variable paths, without following links.
    pub fn normalize_path(path: PathBuf) -> PathBuf {
        let mut clean = PathBuf::new();
        for component in path.components() {
            match component {
                std::path::Component::CurDir => (),
                std::path::Component::ParentDir => {
                    if !clean.pop() {
                        return path;
                    }
                }
                other => clean.push(other),
            }
        }
        if path.as_os_str().as_bytes().ends_with(b"/") {
            clean.push("");
        }
        clean
    }
    fn files(cwd: &Path, selection: Selection<'_>, early: Option<&Self>) -> Result<Self> {
        let mut c = Config::default();
        let mut read = |scope, file: PathBuf| {
            // After a directory change only relative sources move. Retain the
            // protected image of each absolute file, including its absence.
            let Some(previous) = early.filter(|_| file.is_absolute()) else {
                return load(&mut c, scope, file, selection, cwd);
            };
            let id = c.source(Source { scope, file: Some(file.clone()) });
            for (i, (source, key, value)) in previous.entries().enumerate() {
                if source.scope == scope && source.file.as_ref() == Some(&file) {
                    c.push_at(id, previous.entry_line(i).unwrap_or(0), key, value);
                }
            }
            Ok(())
        };
        if !env_bool("GIT_CONFIG_NOSYSTEM", false)? {
            let file = Self::system_path();
            if !file.as_os_str().is_empty() {
                read(Scope::System, file)?
            }
        }
        if let Some(p) = env::var_os("GIT_CONFIG_GLOBAL") {
            // An explicitly empty override suppresses both default sources.
            if !p.is_empty() {
                read(Scope::Global, p.into())?
            }
        } else {
            let home = env::var_os("HOME").map(PathBuf::from);
            if let Some(xdg) = env::var_os("XDG_CONFIG_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| home.as_ref().map(|h| owned_child(h, ".config")))
            {
                read(Scope::Global, owned_child(&xdg, "git/config"))?;
            }
            if let Some(home) = home {
                read(Scope::Global, owned_child(&home, ".gitconfig"))?
            }
        }
        Ok(c)
    }
}
impl Layout {
    /// Setup changes directory only when the caller is inside this worktree.
    pub fn config_base<'a>(&'a self, cwd: &'a Path) -> &'a Path {
        self.worktree.as_deref().filter(|root| cwd.starts_with(root)).unwrap_or(cwd)
    }
}

fn explicit_bare_only(config: &Config) -> Result<bool> {
    let mut explicit = false;
    for (source, key, value) in config.entries() {
        if key != b"safe.barerepository" {
            continue;
        }
        explicit = match value {
            Some(b"explicit") => true,
            Some(b"all") => false,
            None => return Err(Error::invalid("missing value for 'safe.barerepository'")),
            Some(_) => {
                let origin =
                    source.file.as_ref().map_or_else(|| "command-line config".to_owned(), |p| p.display().to_string());
                return Err(Error::invalid(format!("unable to parse 'safe.barerepository' from {origin}")));
            }
        };
    }
    Ok(explicit)
}
impl Layout {
    /// Configuration may select a dedicated local store, but only an explicit
    /// environment override may grant writes outside the repository.
    pub fn check_ref_writer(&self) -> Result<()> {
        let Some(payload) = &self.ref_payload else { return Ok(()) };
        let (_, root) = self.ref_dirs();
        let common = real(&self.common_dir)?;
        let explicit = env::var_os("GIT_REF_STORAGE_FORMAT").or_else(|| env::var_os("GIT_REFERENCE_BACKEND")).is_some();
        if root == common
            || common.join(payload) != root
            || (!explicit && root.parent() != Some(common.as_path()))
            || root.join("worktrees").is_symlink()
            || common.join("worktrees").is_symlink()
        {
            return Err(Error::unsupported("alternate reference writer location"));
        }
        self.check_store(root)?;
        let registrations = common.join("worktrees");
        if registrations.try_exists().map_err(|e| Error::io("inspect", &registrations, e))? {
            let list = |e| Error::io("list worktrees", &registrations, e);
            for entry in fs::read_dir(&registrations).map_err(list)? {
                let entry = entry.map_err(list)?;
                if !entry.file_type().map_err(list)?.is_dir() {
                    return Err(Error::unsupported("unexpected worktree registration"));
                }
                self.check_store(&root.join("worktrees").join(entry.file_name()))?;
            }
        }
        let private = root.join("worktrees");
        if private.try_exists().map_err(|e| Error::io("inspect", &private, e))? {
            let list = |e| Error::io("list alternate worktrees", &private, e);
            for entry in fs::read_dir(&private).map_err(list)? {
                if !registrations.join(entry.map_err(list)?.file_name()).is_dir() {
                    return Err(Error::unsupported("unregistered alternate worktree store"));
                }
            }
        }
        if self.git_dir != self.common_dir && self.git_dir.parent() != Some(&registrations) {
            return Err(Error::unsupported("nonstandard alternate worktree registration"));
        }
        Ok(())
    }

    fn check_store(&self, root: &Path) -> Result<()> {
        let marker = match self.ref_storage {
            RefStorage::Files => "HEAD",
            RefStorage::Reftable => "reftable/tables.list",
        };
        if root.is_symlink()
            || !root.join(marker).is_file()
            || root.join("objects").try_exists().map_err(|e| Error::io("inspect", root, e))?
            || (self.ref_storage == RefStorage::Files
                && (!root.join("refs").is_dir() || root.join("reftable").exists()))
            || ["HEAD", "refs", "logs", "packed-refs", "reftable", marker].iter().any(|p| root.join(p).is_symlink())
        {
            return Err(Error::unsupported("uninitialized or linked alternate reference store"));
        }
        Ok(())
    }

    pub fn ref_dirs(&self) -> (&Path, &Path) {
        match &self.ref_dirs {
            Some((git, common)) => (git, common),
            None => (&self.git_dir, &self.common_dir),
        }
    }
}

fn reference_backend(value: &[u8]) -> Result<(RefStorage, Option<&Path>)> {
    let (scheme, payload) = match value.windows(3).position(|v| v == b"://") {
        Some(at) => (&value[..at], Some(path(&value[at + 3..]))),
        None => (value, None),
    };
    let storage = match scheme {
        b"files" => RefStorage::Files,
        b"reftable" => RefStorage::Reftable,
        _ => {
            return Err(Error::invalid(format!(
                "invalid value for 'extensions.refstorage': '{}'",
                String::from_utf8_lossy(scheme)
            )));
        }
    };
    Ok((storage, payload))
}

fn alternate_dirs(git: &Path, common: &Path, payload: &Path) -> Result<(PathBuf, PathBuf)> {
    let root = real(&common.join(payload))?;
    // Keep administrative subtrees off limits, including through symlinks.
    if let Ok(child) = root.strip_prefix(real(common)?)
        && let Some(first) = child.iter().next()
        && matches!(
            first.as_bytes().to_ascii_lowercase().as_slice(),
            b"objects" | b"hooks" | b"refs" | b"logs" | b"worktrees" | b"info" | b"modules" | b"reftable"
        )
    {
        return Err(Error::unsupported("alternate reference directory"));
    }
    let private = if git == common {
        root.clone()
    } else {
        root.join("worktrees").join(git.file_name().ok_or_else(|| Error::invalid("invalid worktree directory"))?)
    };
    Ok((private, root))
}

#[test]
fn alternate_reference_stores_never_fall_back_to_local_refs() {
    for uri in [b"files://elsewhere".as_slice(), b"reftable://."] {
        assert!(matches!(reference_backend(uri), Ok((_, Some(_)))));
    }
    assert_eq!(
        reference_backend(b"broken").unwrap_err().to_string(),
        "invalid value for 'extensions.refstorage': 'broken'"
    );
    for uri in [b"unknown:".as_slice(), b"files:", b""] {
        assert!(reference_backend(uri).is_err());
    }
}

#[test]
fn files_payload_is_relative_to_common_directory() {
    assert_eq!(Repository::object_payload(b"files://objs").ok().flatten(), Some(Path::new("objs")));
    assert_eq!(Repository::object_payload(b"files").ok(), Some(None));
    for v in [b"files:///tmp".as_slice(), b"files://../objects", b"files://hooks", b"other://objs"] {
        assert!(Repository::object_payload(v).is_err());
    }
}

#[derive(PartialEq)]
enum Extensions {
    Standard,
    Trace,
    RefDirs,
    Bootstrap,
    CompatReader,
}

impl Repository {
    /// Independent read-side configuration for a walker that outlives a mutable output borrow.
    pub fn query_copy(&self) -> Self {
        Self {
            layout: self.layout.clone(),
            config: self.config.clone(),
            optional_locks: false,
            no_replace_objects: self.no_replace_objects,
            dot_git_here: self.dot_git_here,
            discovered_head: self.discovered_head.clone(),
            policies: Default::default(),
            hook_warnings: Default::default(),
            nested: self.nested,
            child_git_dir: self.child_git_dir.clone(),
            child_worktree: self.child_worktree,
            child_parameters: self.child_parameters.clone(),
        }
    }
    /// The default `objects` directory remains a discovery marker even for
    /// repositories using a separate, relative files object database.
    pub fn object_payload(format: &[u8]) -> Result<Option<&Path>> {
        if matches!(format, b"files" | b"files://") {
            return Ok(None);
        }
        let name = format.strip_prefix(b"files://").ok_or_else(|| Error::unsupported("object storage"))?;
        // Only an independent directory below the common directory. Never
        // let a payload name redirect object writes to administrative files.
        let first = name.split(|&c| c == b'/').next().unwrap_or_default();
        if name.split(|&c| c == b'/').any(|part| {
            part.is_empty()
                || part.starts_with(b".")
                || !part.iter().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(c))
        }) || matches!(
            first.to_ascii_lowercase().as_slice(),
            b"refs"
                | b"hooks"
                | b"config"
                | b"head"
                | b"logs"
                | b"reftable"
                | b"worktrees"
                | b"modules"
                | b"index"
                | b"info"
        ) {
            return Err(Error::unsupported("object storage path"));
        }
        Ok(Some(path(name)))
    }

    /// Probe only the supplied directory or gitfile, without reading config
    /// or searching parents. A literal directory retains its input spelling.
    pub fn resolve_git_dir(cwd: &Path, name: &Path) -> Result<Option<PathBuf>> {
        Ok(probe(cwd, &cwd.join(name), None)?.map(|f| if f.link.is_some() { f.git } else { name.to_owned() }))
    }

    /// Check a submodule's pointer before loading any config from it.
    pub fn resolve_child_git_dir(cwd: &Path) -> Result<Option<PathBuf>> {
        Ok(probe_from(None, &cwd.join(".git"), Some(cwd))?.map(|f| f.git))
    }

    /// Initial files HEAD for read-only queries. Never use this snapshot to
    /// validate a write. A full discovery buffer may be truncated.
    pub fn discovered_head(&self) -> Option<&[u8]> {
        (self.layout.ref_storage == RefStorage::Files && self.discovered_head.len() < 255)
            .then_some(&self.discovered_head)
    }
    /// The local .git directory retains its spelling for rev-parse, even
    /// when the directory is reached through a symlink.
    pub fn dot_git_here(&self) -> bool {
        self.dot_git_here
    }
    pub fn discover(cwd: &Path, args: &[OsString]) -> Result<Self> {
        Self::discover_with(cwd, &DiscoverOptions { overrides: args, ..Default::default() })
    }
    /// Read the existing store before applying a requested init or clone destination format.
    pub fn discover_before_init(cwd: &Path, options: &DiscoverOptions<'_>) -> Result<Self> {
        Self::open(cwd, options, false, Selection::default(), Extensions::Bootstrap)
    }
    /// Search above a child checkout without inheriting its repository paths or index.
    pub fn discover_superproject(cwd: &Path, args: &[OsString]) -> Result<Option<Self>> {
        let found = find_implicit(&real(cwd)?, None)?;
        found.root.map(|root| Self::discover_child(&root, args)).transpose()
    }
    /// A submodule has its own .git or gitfile. Never search its parents or
    /// borrow the superproject's paths, even when supplied via environment.
    pub fn discover_child(cwd: &Path, args: &[OsString]) -> Result<Self> {
        Self::open(
            cwd,
            &DiscoverOptions { overrides: args, ..Default::default() },
            true,
            Selection::default(),
            Extensions::Standard,
        )
    }
    /// Read a retained child gitdir after its checkout has gone away. The
    /// caller supplies a validated absolute directory below `modules`.
    pub fn discover_absorbed(dir: &Path, args: &[OsString]) -> Result<Self> {
        Self::open(
            dir,
            &DiscoverOptions { git_dir: Some(dir), overrides: args, ..Default::default() },
            true,
            Selection::default(),
            Extensions::Standard,
        )
    }
    /// Report the discovery before applying policy, including rejected bare repositories.
    pub fn observe_implicit_bare(observer: ImplicitBare) {
        let _ = IMPLICIT_BARE.set(observer);
    }
    pub fn discover_with(cwd: &Path, options: &DiscoverOptions<'_>) -> Result<Self> {
        Self::open(cwd, options, false, Selection::default(), Extensions::Standard)
    }

    /// Only for a prevalidated reader, never for general command dispatch.
    pub fn discover_compat_reader(cwd: &Path, options: &DiscoverOptions<'_>) -> Result<Self> {
        Self::open(cwd, options, false, Selection::default(), Extensions::CompatReader)
    }
    /// All reference accesses must use Layout::ref_dirs; writers must also pass Layout::check_ref_writer.
    pub fn discover_with_ref_dirs(cwd: &Path, options: &DiscoverOptions<'_>) -> Result<Self> {
        Self::open(cwd, options, false, Selection::default(), Extensions::RefDirs)
    }
    /// For read-only commands with a known configuration dependency set.
    /// `cwd` must be physical, from current_dir or canonicalized after -C.
    /// Never use the resulting partial configuration for mutations.
    pub fn discover_for_query(cwd: &Path, options: &DiscoverOptions<'_>, keep: &dyn Fn(&[u8]) -> bool) -> Result<Self> {
        Self::open(cwd, options, false, Selection(Some(keep)), Extensions::Standard)
    }
    fn open(
        cwd: &Path,
        options: &DiscoverOptions<'_>,
        nested: bool,
        selection: Selection<'_>,
        extensions: Extensions,
    ) -> Result<Self> {
        let compat_reader = extensions == Extensions::CompatReader;
        let args = options.overrides;
        let cwd = if selection.0.is_some() && cwd.is_absolute() { cwd.to_owned() } else { real(cwd)? };
        let absorbed = nested && options.git_dir.is_some();
        let (f, explicit) = if absorbed {
            if options.git_dir != Some(cwd.as_path()) || !cwd.is_dir() {
                return Err(Error::invalid("unexpected retained submodule directory"));
            }
            let common = cwd.join("commondir");
            match common.symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(Error::io("inspect", common, e)),
                Ok(_) => return Err(Error::invalid("redirected retained submodule")),
            }
            let child = probe_from(None, &cwd, None)?.ok_or_else(|| Error::invalid("invalid retained submodule"))?;
            if child.git != cwd || child.common != cwd || child.link.is_some() {
                return Err(Error::invalid("redirected retained submodule"));
            }
            (child, false)
        } else if nested {
            let child = probe_from(None, &cwd.join(".git"), Some(&cwd))?
                .ok_or_else(|| Error::invalid("invalid submodule repository"))?;
            (child, false)
        } else {
            find(&cwd, options.git_dir)?
        };
        let dot_git_here = f.root.as_ref() == Some(&cwd) && f.link.is_none();
        let command = crate::parameters::command(args)?;
        let mut includes = crate::includes::Includes::default();
        includes.selection = selection;
        let trusted = explicit || owned(&f)?;
        let mut early = None;
        if !trusted || (!explicit && f.root.is_none()) {
            // Never let a relative file at the discovered root authorize its own repository.
            includes.cwd = Some(&cwd);
            let files = Config::files(&cwd, selection, None)?;
            let protected = includes.protected(&files, &command)?;
            early = Some(files);
            if !nested
                && !explicit
                && f.root.is_none()
                && extensions != Extensions::Trace
                && let Some(report) = IMPLICIT_BARE.get()
            {
                report(&protected, &f.git);
            }
            if !trusted {
                check_owner(&cwd, &f, &protected)?;
            }
            if f.root.is_none()
                && explicit_bare_only(&protected)?
                && !f.git.ends_with(".git")
                && ![b"/.git/worktrees/".as_slice(), b"/.git/modules/"]
                    .iter()
                    .any(|p| memchr::memmem::find(f.git.as_os_str().as_bytes(), p).is_some())
            {
                return Err(Error::invalid(format!(
                    "cannot use bare repository '{}' (safe.bareRepository is 'explicit')",
                    f.git.display()
                )));
            }
        }
        let mut local = Config::default();
        load(&mut local, Scope::Local, owned_child(&f.common, "config"), selection, &cwd)?;
        let version = local.integer("core.repositoryformatversion", 0)?;
        if version > 1 {
            return Err(Error::unsupported("repository format version"));
        }
        let mut format = Format::Sha1;
        let mut compat = None;
        let mut ref_storage = RefStorage::Files;
        let mut ref_payload = None;
        let mut payload = None;
        let mut submodule_paths = false;
        if local.extensions {
            for (_, key, v) in local.entries() {
                if let Some(ext) = key.strip_prefix(b"extensions.") {
                    match ext {
                        b"noop" | b"worktreeconfig" | b"preciousobjects" => (),
                        b"partialclone" if v.is_some() => (),
                        b"partialclone" => return Err(Error::invalid("missing partial clone remote")),
                        b"objectformat" if version == 1 => {
                            format = Format::from_name(v.unwrap_or_default())
                                .ok_or_else(|| Error::unsupported("object format"))?
                        }
                        b"compatobjectformat" if compat_reader && version == 1 => {
                            let other = Format::from_name(v.unwrap_or_default())
                                .ok_or_else(|| Error::invalid("invalid compatibility object format"))?;
                            if compat.replace(other).is_some() {
                                return Err(Error::invalid("duplicate compatibility object format"));
                            }
                        }
                        b"refstorage" => {
                            let (storage, dir) = reference_backend(v.unwrap_or_default())?;
                            ref_storage = storage;
                            ref_payload = dir.map(Path::to_owned);
                            if version == 0 {
                                return Err(Error::invalid(
                                    "repo version is 0, but v1-only extension found: refstorage",
                                ));
                            }
                        }
                        b"noop-v1" if version == 1 => (),
                        b"relativeworktrees" if version == 1 => {
                            crate::config::boolean(v)?;
                        }
                        b"submodulepathconfig" if version == 1 => {
                            submodule_paths = crate::config::boolean(v)?;
                        }
                        b"objectstorage" if version == 1 => {
                            payload = Self::object_payload(v.unwrap_or_default())?.map(Path::to_owned);
                        }
                        b"noop-v1"
                        | b"objectformat"
                        | b"objectstorage"
                        | b"compatobjectformat"
                        | b"relativeworktrees"
                        | b"submodulepathconfig"
                            if version == 0 =>
                        {
                            return Err(Error::invalid(format!(
                                "repo version is 0, but v1-only extension found: {}",
                                String::from_utf8_lossy(ext)
                            )));
                        }
                        _ if version == 0 => (),
                        _ => return Err(Error::unsupported("repository extension")),
                    }
                }
            }
        }
        // A process override selects the payload, not the repository's format on disk.
        if !nested && let Some(value) = env::var_os("GIT_OBJECT_STORAGE_FORMAT") {
            let raw = value.as_bytes();
            if raw != b"files" && !raw.starts_with(b"files://") {
                return Err(Error::invalid(format!("unknown object storage format: '{}'", value.to_string_lossy())));
            }
            payload = Self::object_payload(raw)?.map(Path::to_owned);
        }
        // Never publish to the default stack when an alternate backend was requested.
        if !nested
            && extensions != Extensions::Bootstrap
            && let Some(value) = env::var_os("GIT_REF_STORAGE_FORMAT").or_else(|| env::var_os("GIT_REFERENCE_BACKEND"))
        {
            let (storage, dir) = reference_backend(value.as_bytes())?;
            if dir.is_none() && (storage != ref_storage || ref_payload.is_some()) {
                return Err(Error::unsupported("reference storage override"));
            }
            ref_storage = storage;
            ref_payload = dir.map(Path::to_owned);
        }
        let ref_dirs = match ref_payload.as_deref() {
            Some(dir) if matches!(extensions, Extensions::RefDirs | Extensions::Bootstrap) => {
                Some(alternate_dirs(&f.git, &f.common, dir)?)
            }
            Some(_) => return Err(Error::unsupported("reference storage URI or backend")),
            None => None,
        };
        let precious_objects = local.boolean("extensions.preciousobjects", false)?;
        let partial_clone = local.get("extensions.partialclone").map(Vec::from);
        let per_tree = extensions != Extensions::Trace && local.boolean("extensions.worktreeconfig", false)?;
        if per_tree {
            load(&mut local, Scope::Worktree, owned_child(&f.git, "config.worktree"), selection, &cwd)?
        }
        // setup.c takes layout only from repository format files, before
        // includes, -c and the rest of the command's configuration.
        let use_local = !f.common_override || per_tree;
        let env_path = |base: &Path, key: &str| if nested { None } else { setting(base, key) };
        let requested_tree = options.worktree.map(|p| cwd.join(p)).or_else(|| env_path(&cwd, "GIT_WORK_TREE"));
        let child_worktree = requested_tree.is_some();
        let worktree = if absorbed {
            None
        } else if let Some(p) = requested_tree {
            Some(worktree_path(&p)?)
        } else if use_local && local.boolean("core.bare", false)? {
            None
        } else if use_local && let Some(v) = local.get("core.worktree") {
            Some(real(&f.git.join(path(v)))?)
        } else if explicit {
            env_bool("GIT_IMPLICIT_WORK_TREE", true)?.then(|| cwd.clone())
        } else {
            f.root
        };
        let mut prefix = Vec::new();
        if let Some(relative) = worktree.as_ref().and_then(|p| cwd.strip_prefix(p).ok())
            && !relative.as_os_str().is_empty()
        {
            prefix.reserve(relative.as_os_str().len() + 1);
            prefix.extend_from_slice(relative.as_os_str().as_bytes());
            prefix.push(b'/');
        }
        let base = worktree.as_deref().filter(|p| cwd.starts_with(p)).unwrap_or(&cwd);
        // Ordinary configuration is read after setup, unlike the ownership check.
        let mut c = match early {
            Some(files) if base == cwd => files,
            files => Config::files(base, selection, files.as_ref())?,
        };
        c.append(local);
        c.append(command);
        includes.cwd = Some(base);
        includes.set_worktree(worktree.as_deref());
        let head = match &ref_dirs {
            Some((dir, _)) => head_bytes(&dir.join("HEAD"))?,
            None => f.head,
        };
        includes.ref_dir = ref_dirs.as_ref().map(|(git, _)| git.as_path());
        includes.set_head(&head, (ref_storage == RefStorage::Reftable).then_some(format), dot_git_here);
        includes.expand(&mut c, Some(&f.git), false)?;
        includes.expand(&mut c, Some(&f.git), true)?;
        #[cfg(target_os = "macos")]
        if !prefix.is_ascii() {
            let mut scratch = String::new();
            if crate::Precompose::new(&c)?.name(&prefix, &mut scratch) != prefix {
                prefix = scratch.into_bytes()
            }
        }
        // Command and global settings do not relocate the discovered root,
        // but Git still validates each core.bare assignment.
        for value in c.all("core.bare") {
            crate::config::boolean(value)?;
        }
        let index_file = env_path(base, "GIT_INDEX_FILE").unwrap_or_else(|| owned_child(&f.git, "index"));
        let objects_dir = if let Some(dir) = f.objects_override {
            anchored(base, dir.into())
        } else if let Some(payload) = payload {
            let mut dir = f.common.clone();
            for part in &payload {
                dir.push(part);
                if dir.is_symlink() {
                    return Err(Error::unsupported("symbolic link in object storage path"));
                }
            }
            dir
        } else {
            f.objects
        };
        let alternates = if nested { Vec::new() } else { alternates(base)? };
        let child_git_dir = if absorbed {
            Some(f.git.clone())
        } else if nested && f.link.is_none() {
            Some(PathBuf::from(".git"))
        } else if explicit || child_worktree || f.link.is_some() || f.git.strip_prefix(base) != Ok(Path::new(".git")) {
            let original = options.git_dir.map(Path::to_path_buf).or_else(|| env::var_os("GIT_DIR").map(PathBuf::from));
            if base == cwd && f.link.is_none() {
                Some(original.unwrap_or_else(|| f.git.strip_prefix(base).unwrap_or(&f.git).to_owned()))
            } else {
                Some(f.git.clone())
            }
        } else {
            None
        };
        if compat_reader
            && (compat.is_none()
                || compat == Some(format)
                || c.all("extensions.compatobjectformat").count() != 1
                || c.get("extensions.compatobjectformat").and_then(Format::from_name) != compat)
        {
            return Err(Error::invalid("inconsistent compatibility object format"));
        }
        Ok(Self {
            optional_locks: !absorbed && !compat_reader,
            no_replace_objects: false,
            dot_git_here,
            discovered_head: head,
            policies: Default::default(),
            hook_warnings: Default::default(),
            nested,
            child_git_dir,
            child_worktree,
            child_parameters: crate::child::parameters(args),
            layout: Layout {
                git_dir: f.git,
                common_dir: f.common,
                objects_dir,
                index_file,
                worktree,
                prefix,
                format,
                ref_storage,
                ref_payload,
                ref_dirs,
                precious_objects,
                submodule_paths,
                partial_clone,
                alternates,
            },
            config: c,
        })
    }
}
