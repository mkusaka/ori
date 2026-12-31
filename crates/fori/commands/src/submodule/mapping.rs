//! Parse the untrusted manifest as data only: never resolve includes, run
//! update commands or feed its keys to the repository config loader.
use crate::{Context, index_pack, stage::Snapshot};
use fori_core::{Error, HashKind, ObjectKind, RepoPath, Result};
use fori_repo::{Config, Repository, Scope, Source};
use rustix::fs::{Mode, OFlags, open};
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs,
    io::Read,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

const MAX_SIZE: u64 = 16 * 1024 * 1024;

pub(super) fn load<H: HashKind>(ctx: &Context<'_>, image: &Snapshot<H>) -> Result<Config> {
    load_from(Some(ctx.root()?), image, || ctx.objects::<H>())
}

pub(super) fn load_from<H: HashKind>(
    root: Option<&Path>,
    image: &Snapshot<H>,
    objects: impl FnOnce() -> Result<fori_odb::ObjectStore<H>>,
) -> Result<Config> {
    let mut cursor = image.index.cursor();
    let entry = cursor.get(b".gitmodules", 0)?;
    if entry.is_some_and(|e| e.mode & 0o170000 != 0o100000) {
        return Err(Error::invalid("non-regular .gitmodules index entry"));
    }
    if entry.is_none() {
        for stage in 1..=3 {
            if cursor.get(b".gitmodules", stage)?.is_some() {
                return Err(Error::invalid("unmerged .gitmodules"));
            }
        }
    }
    if let Some(root) = root
        && let Some(config) = read(root)?
    {
        return Ok(config);
    }
    let Some(entry) = entry else { return Ok(Config::default()) };
    let store = objects()?;
    let (kind, size) = store.header(&entry.id)?;
    if kind != ObjectKind::Blob || size > MAX_SIZE {
        return Err(Error::invalid("invalid .gitmodules blob"));
    }
    let mut bytes = Vec::new();
    if store.read(&entry.id, &mut bytes)? != kind || bytes.len() as u64 != size {
        return Err(Error::corrupt("changed .gitmodules blob"));
    }
    parse(&bytes)
}

pub(super) fn read(root: &Path) -> Result<Option<Config>> {
    contents(root)?.map(|(bytes, _)| parse(&bytes)).transpose()
}

pub(crate) fn contents(root: &Path) -> Result<Option<(Vec<u8>, fs::Permissions)>> {
    let path = root.join(".gitmodules");
    let fd = match open(&path, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(e) => return Err(Error::io("open", &path, e.into())),
    };
    let file = fs::File::from(fd);
    let metadata = file.metadata().map_err(|e| Error::io("inspect", &path, e))?;
    if !metadata.is_file() {
        return Err(Error::invalid("expected a regular .gitmodules file"));
    }
    let mut bytes = Vec::new();
    if file.take(MAX_SIZE + 1).read_to_end(&mut bytes).map_err(|e| Error::io("read", &path, e))? as u64 > MAX_SIZE {
        return Err(Error::invalid(".gitmodules too large"));
    }
    Ok(Some((bytes, metadata.permissions())))
}

pub(super) fn parse(bytes: &[u8]) -> Result<Config> {
    parse_with(bytes, &fori_odb::Fsck::default())
}

// Add only checks for collisions with existing mappings. Their URLs are
// never resolved or copied to local config; validate the new URL separately.
pub(super) fn for_add(bytes: &[u8]) -> Result<Config> {
    let mut policy = fori_odb::Fsck::default();
    policy.set("gitmodulesurl", "ignore")?;
    parse_with(bytes, &policy)
}

fn parse_with(bytes: &[u8], policy: &fori_odb::Fsck) -> Result<Config> {
    if bytes.contains(&0) {
        return Err(Error::invalid("NUL in .gitmodules"));
    }
    index_pack::modules(bytes, policy)?;
    let mut cfg = Config::default();
    cfg.parse(Source { scope: Scope::Local, file: None }, bytes)?;
    Ok(cfg)
}

// A colon in an ordinary filename is not transport syntax. Permit only
// single-component, literal local names here; URLs use a separate parser.
pub(super) fn literal_colon(raw: &[u8]) -> bool {
    let mut parts = raw.split(|&c| c == b':');
    let (Some(left), Some(right), None) = (parts.next(), parts.next(), parts.next()) else { return false };
    left.len() > 1
        && !right.is_empty()
        && left.iter().chain(right).all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(super) fn validate(raw: &[u8]) -> Result<()> {
    RepoPath::checked(raw, true, true)?;
    if raw.starts_with(b"-")
        || raw.contains(&b'\\')
            && raw.split(|&b| b == b'\\').any(|part| {
                part.is_empty() || !part.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
        || raw.contains(&b':') && !literal_colon(raw)
        || raw.iter().any(u8::is_ascii_control)
    {
        return Err(Error::invalid("invalid submodule name or path"));
    }
    Ok(())
}

pub(super) fn directory(root: &Path, raw: &[u8]) -> Result<PathBuf> {
    let (path, replaced) = status_path(root, raw)?;
    if replaced {
        return Err(Error::invalid("submodule path is not a directory"));
    }
    Ok(path)
}

// Only status may report a regular replacement file as an unpopulated gitlink.
pub(super) fn status_path(root: &Path, raw: &[u8]) -> Result<(PathBuf, bool)> {
    validate(raw)?;
    let mut path = root.to_owned();
    let mut parts = raw.split(|&c| c == b'/').peekable();
    while let Some(part) = parts.next() {
        path.push(OsStr::from_bytes(part));
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() => (),
            Ok(m) if m.is_file() && parts.peek().is_none() => return Ok((path, true)),
            Ok(_) => return Err(Error::invalid("submodule path is not a directory")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(Error::io("inspect", &path, e)),
        }
    }
    Ok((path, false))
}

// With the path extension, only `submodule.<name>.gitdir` locates a repository.
// Follow it only to a flat directory in this superproject's own modules.
fn configured(repo: &Repository, name: &[u8]) -> Result<Option<Vec<u8>>> {
    let layout = &repo.layout;
    if layout.git_dir != layout.common_dir {
        return Err(Error::unsupported("configured submodule gitdir in a linked worktree"));
    }
    let name = std::str::from_utf8(name).map_err(|_| Error::unsupported("non-UTF-8 module name"))?;
    let mut values = repo.config.all(&format!("submodule.{name}.gitdir"));
    let Some(value) = values.next() else { return Ok(None) };
    if values.next().is_some() {
        return Err(Error::unsupported("multiple gitdirs for one submodule"));
    }
    let path = resolve(repo, value.ok_or_else(|| Error::invalid("missing submodule gitdir"))?);
    let modules = layout.git_dir.join("modules");
    let leaf = path
        .strip_prefix(&modules)
        .ok()
        .filter(|leaf| leaf.components().count() == 1)
        .ok_or_else(|| Error::unsupported("submodule gitdir outside the modules directory"))?;
    directory(&modules, leaf.as_os_str().as_bytes())?;
    Ok(Some(leaf.as_os_str().as_bytes().to_vec()))
}

// Git resolves a relative gitdir against the top of the worktree.
fn resolve(repo: &Repository, value: &[u8]) -> PathBuf {
    let base = repo.layout.worktree.as_deref().unwrap_or(&repo.layout.git_dir);
    base.join(OsStr::from_bytes(value))
}

fn missing(name: &[u8]) -> Error {
    let name = String::from_utf8_lossy(name);
    Error::invalid(format!("the 'submodule.{name}.gitdir' config does not exist for module '{name}'"))
}

/// The directory of a module's repository, whether or not it exists.
pub(crate) fn admin(repo: &Repository, name: &[u8]) -> Result<PathBuf> {
    let storage = Gitdirs::new(repo)?.existing(name)?;
    directory(&directory(&repo.layout.git_dir, b"modules")?, &storage)
}

/// Where the gitfile of a populated checkout must point. As in Git, a checkout
/// from before the extension stays readable until its gitdir is recorded.
pub(super) fn attached(repo: &Repository, name: &[u8]) -> Result<PathBuf> {
    let storage = if repo.layout.submodule_paths { configured(repo, name)? } else { None };
    directory(&directory(&repo.layout.git_dir, b"modules")?, storage.as_deref().unwrap_or(name))
}

pub(crate) struct Gitdir {
    /// Relative to the modules directory: the module name without the extension.
    pub storage: Vec<u8>,
    /// The setting that registration still has to record.
    pub value: Option<Vec<u8>>,
}

/// Git's choice of gitdirs for new modules (submodule--helper.c), including
/// those planned by the same command. Two modules never share a directory.
pub(crate) struct Gitdirs<'a> {
    repo: &'a Repository,
    fold: bool,
    owners: HashMap<Vec<u8>, Vec<Vec<u8>>>,
    // Read only when a new module needs a directory.
    present: Option<Vec<Vec<u8>>>,
}

impl<'a> Gitdirs<'a> {
    pub(crate) fn new(repo: &'a Repository) -> Result<Self> {
        let mut gitdirs = Self { repo, fold: false, owners: HashMap::new(), present: None };
        if !repo.layout.submodule_paths {
            return Ok(gitdirs);
        }
        gitdirs.fold = repo.config.boolean("core.ignorecase", false)?;
        for (_, key, value) in repo.config.entries() {
            if let Some(name) = key.strip_prefix(b"submodule.").and_then(|k| k.strip_suffix(b".gitdir"))
                && let Some(value) = value
            {
                gitdirs.own(&resolve(repo, value), name);
            }
        }
        Ok(gitdirs)
    }

    // Other spellings of one directory must not hide that it is shared.
    fn key(&self, path: &Path) -> Vec<u8> {
        let mut plain = PathBuf::new();
        for part in path.components() {
            if part == std::path::Component::ParentDir {
                plain.pop();
            } else {
                plain.push(part);
            }
        }
        let raw = plain.into_os_string().into_vec();
        if self.fold { raw.to_ascii_lowercase() } else { raw }
    }

    fn own(&mut self, path: &Path, name: &[u8]) {
        self.owners.entry(self.key(path)).or_default().push(name.to_vec());
    }

    fn shared(&self, path: &Path, name: &[u8]) -> bool {
        self.owners.get(&self.key(path)).is_some_and(|owners| owners.iter().any(|owner| owner != name))
    }

    fn path(&self, storage: &[u8]) -> PathBuf {
        self.repo.layout.git_dir.join("modules").join(OsStr::from_bytes(storage))
    }

    /// Fails for a module without a recorded gitdir, as Git does outside init and add.
    pub(crate) fn existing(&self, name: &[u8]) -> Result<Vec<u8>> {
        if !self.repo.layout.submodule_paths {
            return Ok(name.to_vec());
        }
        let storage = configured(self.repo, name)?.ok_or_else(|| missing(name))?;
        self.exclusive(&storage, name)?;
        Ok(storage)
    }

    fn exclusive(&self, storage: &[u8], name: &[u8]) -> Result<()> {
        if self.shared(&self.path(storage), name) {
            return Err(Error::invalid(format!(
                "refusing to use '{}' in another submodule's git dir",
                self.path(storage).display()
            )));
        }
        Ok(())
    }

    pub(crate) fn plan(&mut self, name: &[u8]) -> Result<Gitdir> {
        let layout = &self.repo.layout;
        if !layout.submodule_paths || configured(self.repo, name)?.is_some() {
            return Ok(Gitdir { storage: self.existing(name)?, value: None });
        }
        if self.fold && self.present.is_none() {
            self.present = Some(entries(&directory(&layout.git_dir, b"modules")?)?);
        }
        // Git picks another directory but then refuses to use it, too.
        if self.present.iter().flatten().any(|entry| entry != name && entry.eq_ignore_ascii_case(name)) {
            return Err(Error::invalid(format!(
                "submodule name '{}' differs only in case from an existing git dir",
                String::from_utf8_lossy(name)
            )));
        }
        let mut storage = initial_storage(name)?;
        let path = self.path(&storage);
        if storage == name && path.join("HEAD").symlink_metadata().is_ok() && self.shared(&path, name) {
            storage = encode(name);
        }
        // Git records a directory twice if neither module has been cloned yet.
        self.exclusive(&storage, name)?;
        let path = directory(&layout.git_dir.join("modules"), &storage)?;
        self.own(&path, name);
        let embedded = layout.worktree.as_ref().is_some_and(|root| root.join(".git") == layout.git_dir);
        let value = if embedded {
            [b".git/modules/".as_slice(), &storage].concat()
        } else {
            path.as_os_str().as_bytes().to_vec()
        };
        Ok(Gitdir { storage, value: Some(value) })
    }
}

fn entries(dir: &Path) -> Result<Vec<Vec<u8>>> {
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries.map_err(|e| Error::io("read", dir, e))?,
    };
    entries.map(|e| e.map(|e| e.file_name().into_vec()).map_err(|e| Error::io("read", dir, e))).collect()
}

fn encode(name: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(name.len());
    for &byte in name {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(byte);
        } else {
            out.extend_from_slice(format!("%{byte:02x}").as_bytes());
        }
    }
    out
}

/// The first choice of init, and the only one in a clone that does not exist yet.
pub(super) fn initial_storage(name: &[u8]) -> Result<Vec<u8>> {
    // Git looks for the last such component and would accept a nested directory.
    if memchr::memmem::find(&[b"/", name].concat(), b"/modules/").is_some() {
        return Err(Error::unsupported("submodule name containing a modules directory"));
    }
    Ok(if name.contains(&b'/') { encode(name) } else { name.to_vec() })
}

#[derive(Default)]
pub(super) struct Mapping<'a> {
    pub name: &'a [u8],
    pub path: Option<&'a [u8]>,
    pub url: Option<&'a [u8]>,
    pub update: Option<&'a [u8]>,
}

pub(super) fn by_path(cfg: &Config) -> Result<HashMap<&[u8], Mapping<'_>>> {
    let mut entries = HashMap::new();
    for (_, key, value) in cfg.entries() {
        let Some(rest) = key.strip_prefix(b"submodule.") else { continue };
        let Some(dot) = rest.iter().rposition(|&c| c == b'.') else { continue };
        let (name, field) = rest.split_at(dot);
        validate(name)?;
        let entry = entries.entry(name).or_insert_with(|| Mapping { name, ..Default::default() });
        let dest = match field {
            b".path" => &mut entry.path,
            b".url" => &mut entry.url,
            b".update" => &mut entry.update,
            _ => continue,
        };
        let value = value.ok_or_else(|| Error::invalid("missing submodule value"))?;
        if value.is_empty() || value.iter().any(u8::is_ascii_control) || dest.replace(value).is_some() {
            return Err(Error::invalid("invalid or duplicate submodule value"));
        }
    }
    let mut paths = HashMap::new();
    for entry in entries.into_values() {
        let Some(path) = entry.path else { continue };
        validate(path)?;
        if !matches!(entry.update, None | Some(b"checkout" | b"merge" | b"rebase" | b"none")) {
            return Err(Error::invalid("invalid submodule update strategy"));
        }
        if paths.insert(path, entry).is_some() {
            return Err(Error::invalid("ambiguous submodule path"));
        }
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn untrusted_manifest() {
        assert!(validate(b"su:b").is_ok());
        assert!(validate(br"sub\with\backslash").is_ok());
        for raw in [
            b"C:dir".as_slice(),
            br"sub\..\escape",
            br"\server\share",
            b":(glob)unsafe",
            b"ssh://host",
            b"user@host:repo",
            b"file:/repo",
            b"foo::bar",
            b".git:config",
            b"../escape".as_slice(),
            b".GiT/x",
            b"/absolute",
            b"nested/../sibling",
            b"-option",
            b"C:\\dir",
            b"a//b",
            b"x\narg",
        ] {
            assert!(validate(raw).is_err());
        }
        for line in [
            "update = !echo unsafe",
            "url = -option",
            "path = ../outside",
            "url = https://host/%0afoo",
            "path = .git/config",
        ] {
            let text = format!("[submodule \"m\"]\n{line}\n");
            assert!(parse(text.as_bytes()).and_then(|cfg| by_path(&cfg).map(drop)).is_err(), "{line}");
        }
    }
}
