//! Parse the untrusted manifest as data only: never resolve includes, run
//! update commands or feed its keys to the repository config loader.
use crate::{Context, index_pack, stage::Snapshot};
use fori_core::{Error, HashKind, ObjectKind, RepoPath, Result};
use fori_repo::{Config, Scope, Source};
use rustix::fs::{Mode, OFlags, open};
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs,
    io::Read,
    os::unix::ffi::OsStrExt,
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

// A configured directory is a hint, not authority to open another repository.
pub(super) fn configured<H: HashKind>(ctx: &Context<'_>, name: &str) -> Result<PathBuf> {
    use super::children::{Check, Child};
    let root = ctx.root()?;
    let layout = &ctx.repo.layout;
    let config = &ctx.repo.config;
    let invalid = || Error::invalid("unverified configured submodule gitdir");
    if layout.git_dir != root.join(".git")
        || layout.common_dir != layout.git_dir
        || !config.boolean("extensions.submodulepathconfig", false)?
    {
        return Err(Error::unsupported("configured submodule storage layout"));
    }
    let key = format!("submodule.{name}.gitdir");
    let raw = config.get(&key).ok_or_else(invalid)?;
    let modules = directory(&layout.git_dir, b"modules")?;
    let prefix = [modules.as_os_str().as_bytes(), b"/"].concat();
    let leaf = raw
        .strip_prefix(b".git/modules/")
        .or_else(|| raw.strip_prefix(prefix.as_slice()))
        .filter(|s| !s.contains(&b'/'))
        .ok_or_else(invalid)?;
    let admin = directory(&modules, leaf)?;
    if config.all(&key).count() != 1
        || config.entries().any(|(source, k, value)| {
            if k == key.as_bytes() {
                source.file.as_ref() != Some(&layout.git_dir.join("config"))
            } else {
                k.starts_with(b"submodule.")
                    && k.ends_with(b".gitdir")
                    && value.is_some_and(|v| {
                        root.join(OsStr::from_bytes(v))
                            .as_os_str()
                            .as_bytes()
                            .eq_ignore_ascii_case(admin.as_os_str().as_bytes())
                    })
            }
        })
    {
        return Err(invalid());
    }
    let image = Snapshot::<H>::read(&layout.index_file)?;
    let manifest = load_from(None, &image, || ctx.objects::<H>())?;
    let (path, _) = by_path(&manifest)?.into_iter().find(|(_, m)| m.name == name.as_bytes()).ok_or_else(invalid)?;
    if !image.index.cursor().get(path, 0)?.is_some_and(|e| e.mode == 0o160000) {
        return Err(invalid());
    }
    let dir = directory(root, path)?;
    if !dir.join(".git").symlink_metadata().is_ok_and(|m| m.is_file())
        || fori_repo::Repository::resolve_child_git_dir(&dir)?.as_ref() != Some(&admin)
        || !admin.join("config").symlink_metadata().is_ok_and(|m| m.is_file())
        || ["commondir", "worktrees"]
            .iter()
            .any(|key| !admin.join(key).symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound))
    {
        return Err(invalid());
    }
    let child = Child::open(&dir, H::FORMAT, &ctx.overrides, Check::Exclusive)?;
    if child.repo.layout.git_dir != admin || child.repo.config.all("core.worktree").count() != 1 {
        return Err(invalid());
    }
    Ok(PathBuf::from(OsStr::from_bytes(raw)))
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
