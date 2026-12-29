//! Git's files backend has no repository-wide writer lock. Like upstream,
//! migration requires exclusive use. Detect changes before switching and keep
//! the old image until the format change is durable in config.
use crate::{Context, ExitStatus, config, effects::refs};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_refs::RefName;
use fori_repo::{Hooks, RefStorage};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::DirBuilderExt},
    path::{Path, PathBuf},
};

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let (mut dry, mut logs, mut target) = (false, true, None);
    let mut args = args.iter().map(|a| a.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--dry-run" => dry = true,
            b"--no-reflog" => logs = false,
            b"--reflog" => logs = true,
            b"--ref-storage-format" | b"--ref-format" => target = args.next(),
            _ => {
                let Some(value) =
                    arg.strip_prefix(b"--ref-storage-format=").or_else(|| arg.strip_prefix(b"--ref-format="))
                else {
                    if arg.starts_with(b"-") {
                        return Err(Error::unsupported("reference migration option"));
                    }
                    eprintln!("usage: too many arguments");
                    return Ok(ExitStatus::Usage);
                };
                target = Some(value);
            }
        }
    }
    let Some(target) = target else {
        eprintln!("usage: missing --ref-storage-format=<format>");
        return Ok(ExitStatus::Usage);
    };
    if target.contains(&b':') {
        return Err(Error::unsupported("reference storage URI migration"));
    }
    let storage = match target {
        b"files" => RefStorage::Files,
        b"reftable" => RefStorage::Reftable,
        _ => {
            eprintln!("error: unknown ref storage format '{}'", String::from_utf8_lossy(target));
            return Ok(ExitStatus::Negative);
        }
    };
    if storage == ctx.repo.layout.ref_storage {
        eprintln!("error: repository already uses '{}' format", String::from_utf8_lossy(target));
        return Ok(ExitStatus::Negative);
    }
    if ctx.repo.layout.git_dir != ctx.repo.layout.common_dir || crate::worktree::registrations(ctx)?.len() > 1 {
        eprintln!("error: migrating repositories with worktrees is not supported yet");
        return Ok(ExitStatus::Negative);
    }
    let hooks = Hooks::new(&ctx.repo)?;
    if hooks.find("reference-transaction").is_some() || hooks.configured("reference-transaction")?.next().is_some() {
        return Err(Error::unsupported("migration with reference hooks"));
    }
    if ctx.storage()?.shared_repository != 0 {
        return Err(Error::unsupported("migration of shared repository"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => migrate::<Sha1>(ctx, storage, logs, dry),
        Format::Sha256 => migrate::<Sha256>(ctx, storage, logs, dry),
    }
}

fn migrate<H: HashKind>(ctx: &mut Context<'_>, storage: RefStorage, logs: bool, dry: bool) -> Result<ExitStatus> {
    let root = &ctx.repo.layout.common_dir;
    let tables = storage == RefStorage::Reftable;
    let old = inventory(root, !tables)?;
    let backend = refs::tables::<H>(ctx)?;
    let image = if tables { backend.from_files(&refs::files(ctx)?, logs)? } else { backend.to_files(logs)? };
    let mut new = BTreeSet::new();
    for path in image.keys() {
        let key =
            path.components().next().ok_or_else(|| Error::invalid("empty migration path"))?.as_os_str().to_owned();
        if !old.contains_key(Path::new(&key))
            && !old.keys().any(|p| p.starts_with(&key))
            && root.join(&key).try_exists().map_err(|e| Error::io("inspect migration target", root, e))?
        {
            return Err(Error::invalid("existing files in migration target"));
        }
        new.insert(key);
    }
    new.insert("refs".into());
    let version = tables
        || H::LEN != 20
        || ctx.repo.config.entries().any(|(_, k, _)| k.starts_with(b"extensions.") && k != b"extensions.refstorage");
    let lock = if dry { None } else { Some(config::edit::format_lock(&root.join("config"), tables, version)?) };
    let mut stage = Stage::new(root)?;
    if !tables {
        for sub in ["refs/heads", "refs/tags"] {
            mkdir(&stage.dir.join(sub))?;
        }
    }
    for (path, data) in image {
        let path = stage.dir.join(path);
        if let Some(parent) = path.parent() {
            mkdir(parent)?;
        }
        let mut file = fs::File::create_new(&path).map_err(|e| Error::io("create migrated reference", &path, e))?;
        file.write_all(&data).map_err(|e| Error::io("write migrated reference", &path, e))?;
        fori_core::close(file).map_err(|e| Error::io("close migrated reference", &path, e))?;
    }
    let Some(lock) = lock else {
        stage.keep = true;
        let display =
            if ctx.repo.dot_git_here() { stage.dir.strip_prefix(&ctx.cwd).unwrap_or(&stage.dir) } else { &stage.dir };
        ctx.line(
            format!("Finished dry-run migration of refs, the result can be found at '{}'", display.display())
                .as_bytes(),
        )?;
        return Ok(ExitStatus::Success);
    };
    if inventory(root, !tables)? != old {
        return Err(Error::invalid("reference store changed during migration"));
    }
    let backup = stage.dir.join("old");
    mkdir(&backup)?;
    let mut moved = Vec::new();
    let mut installed = Vec::new();
    stage.keep = true;
    let result = (|| {
        for key in old.keys().filter(|p| p.components().count() == 1) {
            rename(&root.join(key), &backup.join(key))?;
            moved.push(key);
        }
        if inventory(&backup, !tables)? != old {
            return Err(Error::invalid("reference store changed during migration"));
        }
        for key in &new {
            rename(&stage.dir.join(key), &root.join(key))?;
            installed.push(key);
        }
        lock.commit()
    })();
    if let Err(err) = result {
        for key in installed.into_iter().rev() {
            rename(&root.join(key), &stage.dir.join(key))?;
        }
        for key in moved.into_iter().rev() {
            rename(&backup.join(key), &root.join(key))?;
        }
        return Err(err);
    }
    stage.keep = false;
    Ok(ExitStatus::Success)
}

fn mkdir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).map_err(|e| Error::io("create migration directory", path, e))
}
fn rename(src: &Path, dst: &Path) -> Result<()> {
    fs::rename(src, dst).map_err(|e| Error::io("move reference storage", src, e))
}

// Never discard an unrelated file, symlink, outstanding lock or stale table.
fn inventory(root: &Path, tables: bool) -> Result<BTreeMap<PathBuf, Option<Vec<u8>>>> {
    let mut result = BTreeMap::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).map_err(|e| Error::io("list reference storage", &dir, e))? {
            let path = entry.map_err(|e| Error::io("list reference storage", &dir, e))?.path();
            let rel = path.strip_prefix(root).map_err(|_| Error::invalid("reference outside repository"))?;
            let bytes = rel.as_os_str().as_bytes();
            if dir == root
                && let Some(key) = bytes.strip_suffix(b".lock")
                && (key == b"packed-refs" || RefName::new(key).is_ok_and(RefName::is_root))
            {
                return Err(fori_core::Reason::Locked(path).into());
            }
            if dir == root
                && !(matches!(bytes, b"HEAD" | b"refs")
                    || if tables {
                        bytes == b"reftable"
                    } else {
                        matches!(bytes, b"packed-refs" | b"logs") || RefName::new(bytes).is_ok_and(RefName::is_root)
                    })
            {
                continue;
            }
            let meta = fs::symlink_metadata(&path).map_err(|e| Error::io("stat reference storage", &path, e))?;
            if meta.is_dir() {
                if !(matches!(bytes, b"refs" | b"logs" | b"reftable")
                    || !tables && (rel.starts_with("logs") || rel.starts_with("refs")))
                {
                    return Err(Error::invalid("unexpected directory in reference store"));
                }
                result.insert(rel.to_owned(), None);
                dirs.push(path);
                continue;
            }
            if !meta.is_file() {
                return Err(Error::invalid("non-regular file in reference store"));
            }
            let data = fs::read(&path).map_err(|e| Error::io("read reference storage", &path, e))?;
            if tables {
                match bytes {
                    b"HEAD" if data == b"ref: refs/heads/.invalid\n" => (),
                    b"refs/heads" if data == b"this repository uses the reftable format\n" => (),
                    b"reftable/tables.list" => (),
                    _ if rel.starts_with("reftable") && bytes.ends_with(b".ref") => (),
                    _ => return Err(Error::invalid("unexpected file in reftable store")),
                }
            } else if bytes != b"packed-refs" {
                let key = RefName::new(bytes.strip_prefix(b"logs/").unwrap_or(bytes))?;
                if !key.is_root() && !key.as_bytes().starts_with(b"refs/") {
                    return Err(Error::invalid("unexpected file in reference store"));
                }
            }
            result.insert(rel.to_owned(), Some(data));
        }
    }
    if tables {
        let list = result
            .get(Path::new("reftable/tables.list"))
            .and_then(Option::as_deref)
            .ok_or_else(|| Error::corrupt("missing reftable list"))?;
        let members: BTreeSet<_> = list.split(|&b| b == b'\n').collect();
        for path in result.keys().filter(|p| p.extension().is_some_and(|e| e == "ref")) {
            if !path.file_name().is_some_and(|n| members.contains(n.as_bytes())) {
                return Err(Error::invalid("unlisted reftable in migration"));
            }
        }
    }
    Ok(result)
}

struct Stage {
    dir: PathBuf,
    keep: bool,
}
impl Stage {
    fn new(root: &Path) -> Result<Self> {
        for n in 0..128 {
            let dir = root.join(format!("ref_migration.{}-{n}", std::process::id()));
            match fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return Ok(Self { dir, keep: false }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(Error::io("create reference migration", dir, e)),
            }
        }
        Err(Error::invalid("no available migration directory"))
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}
