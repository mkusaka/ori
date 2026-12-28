use crate::{Config, Scope, Source};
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
#[derive(Debug)]
pub struct Layout {
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub objects_dir: PathBuf,
    pub index_file: PathBuf,
    pub worktree: Option<PathBuf>,
    pub prefix: Vec<u8>,
    pub format: Format,
    pub ref_storage: RefStorage,
    pub precious_objects: bool,
    pub partial_clone: Option<Vec<u8>>,
    pub alternates: Vec<PathBuf>,
}
#[derive(Debug)]
pub struct Repository {
    pub layout: Layout,
    pub config: Config,
}
fn path(bytes: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(bytes))
}
fn real(p: &Path) -> Result<PathBuf> {
    p.canonicalize().map_err(|e| Error::io("resolve", p, e))
}
fn optional(p: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(p) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("read", p, e)),
    }
}
fn setting(cwd: &Path, name: &str) -> Option<PathBuf> {
    env::var_os(name).map(|p| cwd.join(p))
}
pub(crate) fn env_bool(key: &str, default: bool) -> Result<bool> {
    env::var_os(key).map_or(Ok(default), |v| crate::config::boolean(Some(v.as_bytes())))
}
fn bounded(file: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    fs::File::open(file).and_then(|f| f.take(limit).read_to_end(&mut data)).map_err(|e| Error::io("read", file, e))?;
    Ok(data)
}
pub(crate) fn head_bytes(head: &Path) -> Result<Vec<u8>> {
    if head.is_symlink() {
        let target = fs::read_link(head).map_err(|e| Error::io("readlink", head, e))?;
        let raw = target.as_os_str().as_bytes();
        if raw.starts_with(b"refs/") {
            return Ok([b"ref: ".as_slice(), raw].concat());
        }
    }
    if !head.is_file() {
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
    common: PathBuf,
    objects: PathBuf,
    root: Option<PathBuf>,
    link: Option<PathBuf>,
}
fn probe(cwd: &Path, dir: &Path, root: Option<&Path>) -> Result<Option<Found>> {
    let (git, link) = if dir.is_file() {
        let bytes = bounded(dir, (1 << 20) + 1)?;
        if bytes.len() > 1 << 20 {
            return Err(Error::invalid("oversized gitfile"));
        }
        let dest = line(&bytes)
            .strip_prefix(b"gitdir: ")
            .filter(|v| !v.is_empty())
            .ok_or_else(|| Error::invalid("invalid gitfile"))?;
        (real(&dir.with_file_name(path(dest)))?, Some(dir.to_owned()))
    } else if dir.is_dir() {
        (real(dir)?, None)
    } else {
        return Ok(None);
    };
    let head = git.join("HEAD");
    let data = head_bytes(&head)?;
    let h = line(&data);
    if !h.strip_prefix(b"ref:").is_some_and(|v| v.trim_ascii_start().starts_with(b"refs/"))
        && !(matches!(h.len(), 40 | 64) && h.iter().all(u8::is_ascii_hexdigit))
    {
        return Ok(None);
    }
    let common = if let Some(p) = setting(cwd, "GIT_COMMON_DIR") {
        real(&p)?
    } else if let Some(p) = optional(&git.join("commondir"))? {
        real(&git.join(path(line(&p))))?
    } else {
        git.clone()
    };
    let objects = setting(cwd, "GIT_OBJECT_DIRECTORY").unwrap_or_else(|| common.join("objects"));
    if !objects.is_dir() || !common.join("refs").is_dir() {
        return Ok(None);
    }
    Ok(Some(Found { git, common, objects, root: root.map(Path::to_owned), link }))
}
#[derive(Debug, Default, Clone, Copy)]
pub struct DiscoverOptions<'a> {
    pub git_dir: Option<&'a Path>,
    pub worktree: Option<&'a Path>,
    pub overrides: &'a [OsString],
}
fn find(cwd: &Path, git_dir: Option<&Path>) -> Result<(Found, bool)> {
    if let Some(dir) = git_dir.map(|p| cwd.join(p)).or_else(|| setting(cwd, "GIT_DIR")) {
        return probe(cwd, &dir, None)?.map(|f| (f, true)).ok_or_else(|| Error::invalid("invalid GIT_DIR"));
    }
    let ceilings = env::var_os("GIT_CEILING_DIRECTORIES")
        .map(|v| {
            env::split_paths(&v).filter(|p| p.is_absolute()).filter_map(|p| p.canonicalize().ok()).collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let across = env::var_os("GIT_DISCOVERY_ACROSS_FILESYSTEM")
        .map(|v| crate::config::boolean(Some(v.as_bytes())))
        .transpose()?
        .unwrap_or(false);
    let mut device = None;
    for root in cwd.ancestors() {
        if root != cwd && ceilings.iter().any(|p| p == root) {
            break;
        }
        if !across {
            let d = root.metadata().map_err(|e| Error::io("stat", root, e))?.dev();
            if device.replace(d).is_some_and(|old| old != d) {
                break;
            }
        }
        let candidate = root.join(".git");
        if let Some(f) = probe(cwd, &candidate, Some(root))? {
            return Ok((f, false));
        }
        if candidate.is_file() {
            return Err(Error::invalid("invalid gitfile destination"));
        }
        if let Some(f) = probe(cwd, root, None)? {
            return Ok((f, false));
        }
    }
    Err(Error::invalid("not a git repository"))
}
fn check_owner(f: &Found, c: &Config, command: &Config) -> Result<()> {
    let uid = rustix::process::geteuid().as_raw();
    let sudo = if uid == 0 { env::var("SUDO_UID").ok().and_then(|v| v.parse::<u32>().ok()) } else { None };
    if !env::var_os("GIT_TEST_ASSUME_DIFFERENT_OWNER").is_some_and(|v| v == "1")
        && f.root
            .iter()
            .chain(&f.link)
            .chain([&f.git])
            .all(|p| p.symlink_metadata().is_ok_and(|m| m.uid() == uid || Some(m.uid()) == sudo))
    {
        return Ok(());
    }
    let target = f.root.as_ref().unwrap_or(&f.git);
    let mut safe = false;
    for value in c.all("safe.directory").chain(command.all("safe.directory")).flatten() {
        match value {
            b"" => safe = false,
            b"*" => safe = true,
            v => {
                let base = v.strip_suffix(b"/*");
                let p = path(base.unwrap_or(v));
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
    if safe { Ok(()) } else { Err(Error::invalid("dubious repository ownership")) }
}
fn load(c: &mut Config, scope: Scope, p: PathBuf) -> Result<()> {
    if let Some(b) = optional(&p)? {
        c.parse(Source { scope, file: Some(p) }, &b)?
    }
    Ok(())
}
impl Repository {
    pub fn discover(cwd: &Path, args: &[OsString]) -> Result<Self> {
        Self::discover_with(cwd, &DiscoverOptions { overrides: args, ..Default::default() })
    }
    pub fn discover_with(cwd: &Path, options: &DiscoverOptions<'_>) -> Result<Self> {
        let args = options.overrides;
        let cwd = real(cwd)?;
        let (f, explicit) = find(&cwd, options.git_dir)?;
        let mut c = Config::default();
        if !env_bool("GIT_CONFIG_NOSYSTEM", false)? {
            load(
                &mut c,
                Scope::System,
                setting(&cwd, "GIT_CONFIG_SYSTEM").unwrap_or_else(|| PathBuf::from("/etc/gitconfig")),
            )?
        }
        if let Some(p) = setting(&cwd, "GIT_CONFIG_GLOBAL") {
            load(&mut c, Scope::Global, p)?
        } else if let Some(home) = setting(&cwd, "HOME") {
            load(
                &mut c,
                Scope::Global,
                setting(&cwd, "XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config")).join("git/config"),
            )?;
            load(&mut c, Scope::Global, home.join(".gitconfig"))?
        }
        let mut command = crate::parameters::command(args)?;
        crate::includes::expand(&mut c, &f.git, false)?;
        crate::includes::expand(&mut command, &f.git, false)?;
        check_owner(&f, &c, &command)?;
        if !explicit
            && f.root.is_none()
            && command.get("safe.barerepository").or_else(|| c.get("safe.barerepository")) == Some(b"explicit")
            && !f.git.ends_with(".git")
        {
            return Err(Error::invalid("bare repository discovery disabled"));
        }
        let mut local = Config::default();
        load(&mut local, Scope::Local, f.common.join("config"))?;
        let version = local.integer("core.repositoryformatversion", 0)?;
        if version > 1 {
            return Err(Error::unsupported("repository format version"));
        }
        let mut format = Format::Sha1;
        let mut ref_storage = RefStorage::Files;
        for (_, key, v) in local.entries() {
            if let Some(ext) = key.strip_prefix(b"extensions.") {
                match ext {
                    b"noop" | b"worktreeconfig" | b"preciousobjects" => (),
                    b"partialclone" if v.is_some() => (),
                    b"objectformat" if version == 1 => {
                        format = Format::from_name(v.unwrap_or_default())
                            .ok_or_else(|| Error::unsupported("object format"))?
                    }
                    b"refstorage" if version == 1 => {
                        ref_storage = match v {
                            Some(b"files") => RefStorage::Files,
                            Some(b"reftable") => RefStorage::Reftable,
                            _ => return Err(Error::unsupported("reference storage")),
                        }
                    }
                    b"noop-v1" if version == 1 => (),
                    b"noop-v1" | b"objectformat" | b"refstorage" => {
                        return Err(Error::invalid("extension requires version 1"));
                    }
                    _ if version == 0 => (),
                    _ => return Err(Error::unsupported("repository extension")),
                }
            }
        }
        let precious_objects = local.boolean("extensions.preciousobjects", false)?;
        let partial_clone = local.get("extensions.partialclone").map(Vec::from);
        let per_tree = local.boolean("extensions.worktreeconfig", false)?;
        if per_tree {
            load(&mut local, Scope::Worktree, f.git.join("config.worktree"))?
        }
        crate::includes::expand(&mut local, &f.git, false)?;
        c.append(local);
        c.append(command);
        crate::includes::expand(&mut c, &f.git, true)?;
        let worktree = if let Some(p) = options.worktree.map(|p| cwd.join(p)).or_else(|| setting(&cwd, "GIT_WORK_TREE"))
        {
            Some(real(&p)?)
        } else if f.common != f.git && !per_tree {
            f.root
        } else if c.boolean("core.bare", false)? {
            None
        } else if let Some(v) = c.get("core.worktree") {
            Some(real(&f.git.join(path(v)))?)
        } else if explicit {
            env_bool("GIT_IMPLICIT_WORK_TREE", true)?.then(|| cwd.clone())
        } else {
            f.root
        };
        let mut prefix = worktree
            .as_ref()
            .and_then(|p| cwd.strip_prefix(p).ok())
            .map(|p| p.as_os_str().as_bytes().to_vec())
            .unwrap_or_default();
        if !prefix.is_empty() {
            prefix.push(b'/')
        }
        let index_file = setting(&cwd, "GIT_INDEX_FILE").unwrap_or_else(|| f.git.join("index"));
        let alternates = env::var_os("GIT_ALTERNATE_OBJECT_DIRECTORIES")
            .map(|v| env::split_paths(&v).filter(|p| !p.as_os_str().is_empty()).map(|p| cwd.join(p)).collect())
            .unwrap_or_default();
        Ok(Self {
            layout: Layout {
                git_dir: f.git,
                common_dir: f.common,
                objects_dir: f.objects,
                index_file,
                worktree,
                prefix,
                format,
                ref_storage,
                precious_objects,
                partial_clone,
                alternates,
            },
            config: c,
        })
    }
}
