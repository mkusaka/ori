use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::ObjectId;
use crate::Result;
use crate::config::{Config, is_true};
use crate::fsync::{self, Component as FsyncComponent, Policy as FsyncPolicy};
use crate::ident::{IdentityRole, build_reflog_identity};
use crate::repo::Repository;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefValue {
    Oid(ObjectId),
    Symbolic(String),
}

impl RefValue {
    fn encode(&self) -> Vec<u8> {
        match self {
            Self::Oid(oid) => format!("{oid}\n").into_bytes(),
            Self::Symbolic(target) => format!("ref: {target}\n").into_bytes(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExpectedValue {
    Any,
    Exists,
    Missing,
    Oid(ObjectId),
    Symbolic(String),
}

#[derive(Clone, Debug)]
pub struct RefChange {
    pub name: String,
    pub new_value: Option<RefValue>,
    pub expected: ExpectedValue,
    pub verify_only: bool,
    pub no_deref: bool,
    pub create_reflog: bool,
}

impl RefChange {
    pub fn update(name: impl Into<String>, new_value: RefValue) -> Self {
        Self {
            name: name.into(),
            new_value: Some(new_value),
            expected: ExpectedValue::Any,
            verify_only: false,
            no_deref: false,
            create_reflog: false,
        }
    }
}

impl Repository {
    /// Resolve a revision/ref name to an object id. Ref names are searched in
    /// Git's DWIM order after exact fully-qualified names.
    pub fn resolve_ref(&self, name: &str) -> Result<ObjectId> {
        self.resolve_ref_with_depth(name, 0)
    }

    fn resolve_ref_with_depth(&self, name: &str, depth: usize) -> Result<ObjectId> {
        self.resolve_ref_with_namespace(name, depth, true)
    }

    fn resolve_ref_with_namespace(
        &self,
        name: &str,
        depth: usize,
        namespace: bool,
    ) -> Result<ObjectId> {
        if depth > 16 {
            return Err("symbolic ref cycle".into());
        }
        if name.len() == self.hash.size() * 2 && name.bytes().all(|b| b.is_ascii_hexdigit()) {
            return ObjectId::from_hex(self.hash, name);
        }
        // DWIM order from gitrevisions(7).
        let candidates = if name == "HEAD" || name.starts_with("refs/") {
            vec![name.to_owned()]
        } else {
            vec![
                name.to_owned(),
                format!("refs/{name}"),
                format!("refs/tags/{name}"),
                format!("refs/heads/{name}"),
                format!("refs/remotes/{name}"),
                format!("refs/remotes/{name}/HEAD"),
            ]
        };
        for candidate in candidates {
            if candidate.starts_with('/')
                || candidate
                    .split('/')
                    .any(|component| component == ".." || component.is_empty())
            {
                continue;
            }
            let Some(value) = self.read_ref_value_with_namespace(&candidate, namespace)? else {
                continue;
            };
            match value {
                RefValue::Oid(oid) => return Ok(oid),
                RefValue::Symbolic(target) => {
                    let follow_namespace = namespace && candidate != "HEAD";
                    return self.resolve_ref_with_namespace(&target, depth + 1, follow_namespace);
                }
            }
        }
        if (4..self.hash.size() * 2).contains(&name.len())
            && name.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return self.resolve_object_prefix(name);
        }
        Err(format!("unknown revision or path not in the working tree: '{name}'").into())
    }

    /// Read a loose or packed ref without recursively following symbolic refs.
    pub fn read_ref_value(&self, name: &str) -> Result<Option<RefValue>> {
        self.read_ref_value_with_namespace(name, true)
    }

    fn read_ref_value_with_namespace(
        &self,
        name: &str,
        namespace: bool,
    ) -> Result<Option<RefValue>> {
        if let Some(path) = self.ref_path_with_namespace(name, namespace)?
            && let Ok(data) = fs::read(&path)
        {
            return parse_ref_value(&data, self.hash).map(Some);
        }
        if name == "HEAD" || !name.starts_with("refs/") {
            return Ok(None);
        }
        let packed = self.packed_refs_path_with_namespace(namespace);
        if !packed.exists() {
            return Ok(None);
        }
        for line in fs::read(&packed)
            .map_err(|e| e.to_string())?
            .split(|b| *b == b'\n')
        {
            if line.starts_with(b"#") || line.starts_with(b"^") || line.is_empty() {
                continue;
            }
            let Some(space) = line.iter().position(|byte| *byte == b' ') else {
                continue;
            };
            if line[space + 1..] == *name.as_bytes() {
                let oid = std::str::from_utf8(&line[..space]).map_err(|e| e.to_string())?;
                return ObjectId::from_hex(self.hash, oid)
                    .map(RefValue::Oid)
                    .map(Some);
            }
        }
        Ok(None)
    }

    /// Resolve a ref and return the terminal name and object id. This is used
    /// by writers to implement the default symbolic-ref dereference behavior.
    pub fn resolve_ref_target(&self, name: &str) -> Result<(String, ObjectId)> {
        self.resolve_ref_target_depth(name, 0)
    }

    fn resolve_ref_target_depth(&self, name: &str, depth: usize) -> Result<(String, ObjectId)> {
        if depth > 16 {
            return Err("symbolic ref cycle".into());
        }
        match self.read_ref_value(name)? {
            Some(RefValue::Oid(oid)) => Ok((name.to_owned(), oid)),
            Some(RefValue::Symbolic(target)) => self.resolve_ref_target_depth(&target, depth + 1),
            None => {
                Err(format!("unknown revision or path not in the working tree: '{name}'").into())
            }
        }
    }

    /// Enumerate all refs below the active ref namespace, resolving symbolic
    /// refs and preferring loose refs over packed refs.
    pub fn enumerate_refs(&self) -> Result<BTreeMap<String, ObjectId>> {
        let mut refs = BTreeMap::<String, ObjectId>::new();
        let packed = self.packed_refs_path();
        if packed.exists() {
            for line in fs::read(&packed)
                .map_err(|e| e.to_string())?
                .split(|b| *b == b'\n')
            {
                if line.starts_with(b"#") || line.starts_with(b"^") || line.is_empty() {
                    continue;
                }
                let Some(space) = line.iter().position(|byte| *byte == b' ') else {
                    continue;
                };
                let (Ok(oid), Ok(name)) = (
                    std::str::from_utf8(&line[..space]),
                    std::str::from_utf8(&line[space + 1..]),
                ) else {
                    continue;
                };
                if valid_refname(name, false, false)
                    && let Ok(id) = ObjectId::from_hex(self.hash, oid)
                {
                    refs.insert(name.to_owned(), id);
                }
            }
        }
        let root = self.refs_root();
        self.walk_ref_tree(&root, "refs", &mut refs)?;
        Ok(refs)
    }

    /// Return all raw reference values, including symbolic refs.
    pub fn enumerate_ref_values(&self) -> Result<BTreeMap<String, RefValue>> {
        let mut values = BTreeMap::new();
        for (name, oid) in self.enumerate_refs()? {
            values.insert(name, RefValue::Oid(oid));
        }
        let root = self.refs_root();
        self.walk_raw_refs(&root, "refs", &mut values)?;
        Ok(values)
    }

    fn walk_ref_tree(
        &self,
        folder: &Path,
        prefix: &str,
        output: &mut BTreeMap<String, ObjectId>,
    ) -> Result<()> {
        if !folder.exists() {
            return Ok(());
        }
        for entry in fs::read_dir(folder).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name.ends_with(".lock") {
                continue;
            }
            let key = format!("{prefix}/{name}");
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_dir() {
                self.walk_ref_tree(&entry.path(), &key, output)?;
            } else if kind.is_file()
                && valid_refname(&key, false, false)
                && let Ok(value) = self.read_ref_value(&key)
            {
                if let Some(RefValue::Oid(oid)) = value {
                    output.insert(key, oid);
                } else if let Some(RefValue::Symbolic(target)) = value
                    && let Ok(oid) = self.resolve_ref(&target)
                {
                    output.insert(key, oid);
                }
            }
        }
        Ok(())
    }

    fn walk_raw_refs(
        &self,
        folder: &Path,
        prefix: &str,
        output: &mut BTreeMap<String, RefValue>,
    ) -> Result<()> {
        if !folder.exists() {
            return Ok(());
        }
        for entry in fs::read_dir(folder).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name.ends_with(".lock") {
                continue;
            }
            let key = format!("{prefix}/{name}");
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_dir() {
                self.walk_raw_refs(&entry.path(), &key, output)?;
            } else if kind.is_file()
                && valid_refname(&key, false, false)
                && let Ok(Some(value)) = self.read_ref_value(&key)
            {
                output.insert(key, value);
            }
        }
        Ok(())
    }

    /// Apply ref changes using exclusive per-ref lockfiles. All expected values
    /// are checked before any lock is renamed into place.
    pub fn apply_ref_transaction(
        &self,
        changes: &[RefChange],
        message: Option<&str>,
    ) -> Result<()> {
        self.apply_ref_transaction_mode(changes, message, false)
    }

    /// Apply a ref transaction while suppressing automatic reflog creation.
    /// Existing reflogs and explicitly requested reflogs are still updated.
    pub fn apply_ref_transaction_mode(
        &self,
        changes: &[RefChange],
        message: Option<&str>,
        suppress_auto_reflog: bool,
    ) -> Result<()> {
        let mut transaction = RefTransaction::new(self, message, suppress_auto_reflog);
        for change in changes {
            transaction.queue(change.clone())?;
        }
        transaction.prepare()?;
        transaction.commit()
    }

    pub fn ref_path(&self, name: &str) -> Result<Option<PathBuf>> {
        self.ref_path_with_namespace(name, true)
    }

    fn ref_path_with_namespace(&self, name: &str, namespace: bool) -> Result<Option<PathBuf>> {
        if name.is_empty() || name.contains('\0') || name.contains("..") {
            return Ok(None);
        }
        if name == "HEAD"
            || is_pseudoref(name)
            || (!name.contains('/') && valid_refname(name, true, false))
        {
            return Ok(Some(self.git_dir.join(name)));
        }
        if !name.starts_with("refs/") || !valid_refname(name, false, false) {
            return Ok(None);
        }
        let relative = name.strip_prefix("refs/").ok_or("invalid refname")?;
        let path = if is_worktree_ref(name) {
            self.git_dir.join("refs").join(relative)
        } else if namespace {
            self.refs_root().join(relative)
        } else {
            self.common_dir.join("refs").join(relative)
        };
        Ok(Some(path))
    }

    fn refs_root(&self) -> PathBuf {
        let mut root = self.common_dir.join("refs");
        if let Some(namespace) = env::var_os("GIT_NAMESPACE") {
            let namespace = namespace.to_string_lossy();
            for part in namespace.split('/').filter(|part| !part.is_empty()) {
                root = root.join("namespaces").join(part).join("refs");
            }
        }
        root
    }

    fn packed_refs_path(&self) -> PathBuf {
        self.packed_refs_path_with_namespace(true)
    }

    fn packed_refs_path_with_namespace(&self, namespace: bool) -> PathBuf {
        let root = if namespace {
            self.refs_root()
        } else {
            self.common_dir.join("refs")
        };
        root.parent()
            .unwrap_or(&self.common_dir)
            .join("packed-refs")
    }

    fn packed_ref_snapshot(&self) -> Result<HashMap<String, ObjectId>> {
        let data = match fs::read(self.packed_refs_path()) {
            Ok(data) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
            Err(error) => return Err(error.to_string().into()),
        };
        let mut refs = HashMap::new();
        for line in data.split(|b| *b == b'\n') {
            if line.starts_with(b"#") || line.starts_with(b"^") || line.is_empty() {
                continue;
            }
            let Some(space) = line.iter().position(|byte| *byte == b' ') else {
                continue;
            };
            let (Ok(oid), Ok(name)) = (
                std::str::from_utf8(&line[..space]),
                std::str::from_utf8(&line[space + 1..]),
            ) else {
                continue;
            };
            if valid_refname(name, false, false)
                && let Ok(oid) = ObjectId::from_hex(self.hash, oid)
            {
                refs.insert(name.to_owned(), oid);
            }
        }
        Ok(refs)
    }

    fn lock_packed_refs_removing<'a>(
        &self,
        names: impl Iterator<Item = &'a str>,
        policy: &FsyncPolicy,
    ) -> Result<LockFile> {
        let path = self.packed_refs_path();
        let wanted = names.collect::<HashSet<_>>();
        let data = fs::read(&path).unwrap_or_default();
        let mut result = Vec::new();
        for line in data.split_inclusive(|b| *b == b'\n') {
            if line.starts_with(b"^") {
                result.extend_from_slice(line);
                continue;
            }
            let keep = line
                .iter()
                .position(|b| *b == b' ')
                .and_then(|at| std::str::from_utf8(&line[at + 1..]).ok())
                .map(str::trim_end)
                .is_none_or(|name| !wanted.contains(name));
            if keep {
                result.extend_from_slice(line);
            }
        }
        let lock_path = suffix_path(&path, ".lock");
        let mut lock = acquire_lock(&lock_path)?;
        let file = lock.file.as_mut().expect("new packed-refs lock has a file");
        file.write_all(&result).map_err(|e| e.to_string())?;
        fsync::sync(file, FsyncComponent::Reference, policy)?;
        Ok(lock)
    }

    /// Where the reflog of `name` lives, for names that can have one.
    fn reflog_path(&self, name: &str) -> Option<PathBuf> {
        if name != "HEAD" && !name.starts_with("refs/") {
            return None;
        }
        Some(if name == "HEAD" || is_pseudoref(name) {
            self.git_dir.join("logs").join(name)
        } else {
            let relative = name.strip_prefix("refs/").unwrap_or(name);
            let base = if is_worktree_ref(name) {
                self.git_dir.join("logs/refs")
            } else {
                self.common_dir.join("logs/refs")
            };
            base.join(relative)
        })
    }

    #[allow(clippy::too_many_arguments)] // Carries per-ref values plus the transaction's cached policy.
    fn maybe_log_ref(
        &self,
        name: &str,
        old: Option<&RefValue>,
        new: Option<&RefValue>,
        message: Option<&str>,
        force: bool,
        suppress_auto: bool,
        config: &Config,
        policy: &FsyncPolicy,
    ) -> Result<()> {
        let Some(log_path) = self.reflog_path(name) else {
            return Ok(());
        };
        let log_name = name;
        let log_all = config.value("core.logAllRefUpdates").is_some_and(is_true);
        let eligible = log_name == "HEAD"
            || log_name.starts_with("refs/heads/")
            || log_name.starts_with("refs/remotes/")
            || log_name.starts_with("refs/notes/");
        if !force && !log_path.exists() && !(!suppress_auto && log_all && eligible) {
            return Ok(());
        }
        if let Some(parent) = log_path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let identity = build_reflog_identity(
            IdentityRole::Committer,
            |key| env::var(key).ok(),
            |key| config.value(key).map(str::to_owned),
            || {
                env::var("HOSTNAME")
                    .ok()
                    .or_else(|| Some("localhost".to_owned()))
            },
        )?;
        let old_id = ref_oid(old, self.hash).unwrap_or_else(|| ObjectId::null(self.hash));
        let new_id = ref_oid(new, self.hash).unwrap_or_else(|| ObjectId::null(self.hash));
        let mut line = format!("{old_id} {new_id} {}", identity.to_string_lossy());
        if let Some(message) = message {
            line.push('\t');
            line.push_str(&message.replace(['\n', '\r'], " "));
        }
        line.push('\n');
        let mut contents = fs::read(&log_path).unwrap_or_default();
        contents.extend_from_slice(line.as_bytes());
        write_ref_lockfile_with_policy(&log_path, &contents, FsyncComponent::Reference, policy)
    }

    fn run_reference_hook(&self, phase: &str, changes: &[ResolvedChange]) -> Result<()> {
        let hooks_path = Config::read_all(Some(self))?
            .value("core.hooksPath")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.common_dir.join("hooks"));
        let hook = hooks_path.join("reference-transaction");
        if !hook.is_file() {
            return Ok(());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if fs::metadata(&hook)
                .map_err(|e| e.to_string())?
                .permissions()
                .mode()
                & 0o111
                == 0
            {
                return Ok(());
            }
        }
        let mut input = Vec::new();
        for change in changes {
            let old = ref_oid(change.old.as_ref(), self.hash)
                .unwrap_or_else(|| ObjectId::null(self.hash));
            let new = ref_oid(change.original.new_value.as_ref(), self.hash)
                .unwrap_or_else(|| ObjectId::null(self.hash));
            input.extend_from_slice(format!("{old} {new} {}\n", change.name).as_bytes());
        }
        let mut child = Command::new(&hook)
            .arg(phase)
            .stdin(Stdio::piped())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .env("GIT_DIR", &self.git_dir)
            .spawn()
            .map_err(|error| format!("cannot run reference-transaction hook: {error}"))?;
        if let Some(stdin) = child.stdin.as_mut() {
            stdin.write_all(&input).map_err(|e| e.to_string())?;
        }
        let status = child.wait().map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(format!("reference-transaction hook declined ({phase})").into());
        }
        Ok(())
    }

    /// Atomically pack eligible loose refs into packed-refs.
    pub fn pack_refs(&self, all: bool, no_prune: bool) -> Result<()> {
        let mut refs = self.enumerate_ref_values()?;
        let mut packed = fs::read(self.packed_refs_path()).unwrap_or_default();
        let existing = packed
            .split(|b| *b == b'\n')
            .filter_map(|line| {
                let space = line.iter().position(|b| *b == b' ')?;
                Some(
                    String::from_utf8_lossy(&line[space + 1..])
                        .trim()
                        .to_owned(),
                )
            })
            .collect::<HashSet<_>>();
        let mut new_lines = Vec::new();
        let mut remove_loose = Vec::new();
        for (name, value) in refs.iter_mut() {
            let is_tag = name.starts_with("refs/tags/");
            let eligible = all || is_tag || existing.contains(name);
            if !eligible || matches!(value, RefValue::Symbolic(_)) {
                continue;
            }
            let RefValue::Oid(oid) = value else { continue };
            if !existing.contains(name) {
                new_lines.push((name.clone(), oid.to_hex()));
            }
            if !no_prune && let Some(path) = self.ref_path(name)? {
                remove_loose.push(path);
            }
        }
        if new_lines.is_empty() && remove_loose.is_empty() {
            return Ok(());
        }
        if !packed.starts_with(b"# pack-refs with:") {
            let mut with_header = b"# pack-refs with: peeled\n".to_vec();
            with_header.extend_from_slice(&packed);
            packed = with_header;
        }
        for (name, oid) in new_lines {
            packed.extend_from_slice(format!("{oid} {name}\n").as_bytes());
        }
        let mut lines = packed
            .split(|b| *b == b'\n')
            .map(Vec::from)
            .collect::<Vec<_>>();
        lines.sort_by(|a, b| {
            let an = a.split(|x| *x == b' ').nth(1).unwrap_or(a);
            let bn = b.split(|x| *x == b' ').nth(1).unwrap_or(b);
            an.cmp(bn)
        });
        let mut normalized = Vec::new();
        for line in lines {
            if line.is_empty() || line.starts_with(b"#") {
                continue;
            }
            normalized.extend_from_slice(&line);
            normalized.push(b'\n');
        }
        let mut final_data = b"# pack-refs with: peeled\n".to_vec();
        final_data.extend_from_slice(&normalized);
        write_ref_lockfile(&self.packed_refs_path(), &final_data)?;
        for path in remove_loose {
            let _ = fs::remove_file(path);
        }
        Ok(())
    }

    /// Check whether a ref exists without requiring its object to be present.
    pub fn ref_exists(&self, name: &str) -> Result<bool> {
        Ok(self.read_ref_value(name)?.is_some())
    }
}

struct ResolvedChange {
    original: RefChange,
    name: String,
    path: PathBuf,
    old: Option<RefValue>,
    lock: Option<LockFile>,
}

struct RefLookup<'repo, 'packed> {
    repo: &'repo Repository,
    packed: &'packed HashMap<String, ObjectId>,
    directories: HashMap<PathBuf, Option<HashSet<OsString>>>,
}

impl<'repo, 'packed> RefLookup<'repo, 'packed> {
    fn new(repo: &'repo Repository, packed: &'packed HashMap<String, ObjectId>) -> Self {
        Self {
            repo,
            packed,
            directories: HashMap::new(),
        }
    }

    fn read_ref_value(&mut self, name: &str) -> Result<Option<RefValue>> {
        if let Some(path) = self.repo.ref_path(name)? {
            let present = if let (Some(parent), Some(file_name)) = (path.parent(), path.file_name())
            {
                let parent = parent.to_path_buf();
                if !self.directories.contains_key(&parent) {
                    let entries = match fs::read_dir(&parent) {
                        Ok(entries) => Some(
                            entries
                                .flatten()
                                .map(|entry| entry.file_name())
                                .collect::<HashSet<_>>(),
                        ),
                        Err(error)
                            if matches!(
                                error.kind(),
                                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                            ) =>
                        {
                            Some(HashSet::new())
                        }
                        Err(_) => None,
                    };
                    self.directories.insert(parent.clone(), entries);
                }
                self.directories
                    .get(&parent)
                    .and_then(|entries| entries.as_ref())
                    .map(|entries| entries.contains(file_name))
            } else {
                None
            };
            if present.unwrap_or(true)
                && let Ok(data) = fs::read(&path)
            {
                return parse_ref_value(&data, self.repo.hash).map(Some);
            }
        }
        if name == "HEAD" || !name.starts_with("refs/") {
            return Ok(None);
        }
        Ok(self.packed.get(name).copied().map(RefValue::Oid))
    }

    fn resolve_ref_name(&mut self, name: &str, depth: usize) -> Result<String> {
        if depth > 16 {
            return Err("symbolic ref cycle".into());
        }
        match self.read_ref_value(name)? {
            Some(RefValue::Symbolic(target)) => self.resolve_ref_name(&target, depth + 1),
            Some(RefValue::Oid(_)) | None => Ok(name.to_owned()),
        }
    }
}

fn transaction_worker_count(len: usize) -> usize {
    if len < 32 {
        return 1;
    }
    std::thread::available_parallelism()
        .map_or(4, std::num::NonZero::get)
        .min(16)
        .min(len)
}

fn acquire_transaction_locks(changes: &mut [ResolvedChange]) -> Result<()> {
    let workers = transaction_worker_count(changes.len());
    if workers == 1 {
        for change in changes {
            change.lock = Some(acquire_ref_lock(
                &change.name,
                &suffix_path(&change.path, ".lock"),
            )?);
        }
        return Ok(());
    }
    let chunk_size = changes.len().div_ceil(workers);
    std::thread::scope(|scope| -> Result<()> {
        let handles = changes
            .chunks_mut(chunk_size)
            .map(|chunk| {
                scope.spawn(move || -> Result<()> {
                    for change in chunk {
                        change.lock = Some(acquire_ref_lock(
                            &change.name,
                            &suffix_path(&change.path, ".lock"),
                        )?);
                    }
                    Ok(())
                })
            })
            .collect::<Vec<_>>();
        for handle in handles {
            handle
                .join()
                .map_err(|_| "reference lock worker panicked")??;
        }
        Ok(())
    })
}

fn write_transaction_values(changes: &mut [ResolvedChange], policy: &FsyncPolicy) -> Result<()> {
    let workers = transaction_worker_count(changes.len());
    if workers == 1 {
        for change in changes {
            write_transaction_value(change, policy)?;
        }
        return Ok(());
    }
    let chunk_size = changes.len().div_ceil(workers);
    std::thread::scope(|scope| -> Result<()> {
        let handles = changes
            .chunks_mut(chunk_size)
            .map(|chunk| {
                scope.spawn(move || -> Result<()> {
                    for change in chunk {
                        write_transaction_value(change, policy)?;
                    }
                    Ok(())
                })
            })
            .collect::<Vec<_>>();
        for handle in handles {
            handle
                .join()
                .map_err(|_| "reference write worker panicked")??;
        }
        Ok(())
    })
}

fn write_transaction_value(change: &mut ResolvedChange, policy: &FsyncPolicy) -> Result<()> {
    if change.original.verify_only {
        return Ok(());
    }
    if let Some(value) = &change.original.new_value {
        let file = change
            .lock
            .as_mut()
            .and_then(|lock| lock.file.as_mut())
            .expect("prepared reference lock has a file");
        file.write_all(&value.encode())
            .map_err(|error| error.to_string())?;
        fsync::sync(file, FsyncComponent::Reference, policy)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefTransactionPhase {
    Open,
    Prepared,
    Committed,
    Aborted,
}

/// A reference transaction whose prepared phase owns all per-ref lockfiles.
pub struct RefTransaction<'repo> {
    repo: &'repo Repository,
    phase: RefTransactionPhase,
    changes: Vec<RefChange>,
    resolved: Vec<ResolvedChange>,
    packed_lock: Option<LockFile>,
    config: Option<Config>,
    fsync_policy: Option<FsyncPolicy>,
    message: Option<String>,
    suppress_auto_reflog: bool,
}

impl<'repo> RefTransaction<'repo> {
    pub fn new(repo: &'repo Repository, message: Option<&str>, suppress_auto_reflog: bool) -> Self {
        Self {
            repo,
            phase: RefTransactionPhase::Open,
            changes: Vec::new(),
            resolved: Vec::new(),
            packed_lock: None,
            config: None,
            fsync_policy: None,
            message: message.map(str::to_owned),
            suppress_auto_reflog,
        }
    }

    pub fn phase(&self) -> RefTransactionPhase {
        self.phase
    }

    pub fn queue(&mut self, change: RefChange) -> Result<()> {
        if self.phase != RefTransactionPhase::Open {
            return Err("reference transaction is not open".into());
        }
        self.changes.push(change);
        Ok(())
    }

    pub fn prepare(&mut self) -> Result<()> {
        if self.phase != RefTransactionPhase::Open {
            return Err("reference transaction is not open".into());
        }
        match self.prepare_inner() {
            Ok((resolved, packed_lock, config, fsync_policy)) => {
                self.resolved = resolved;
                self.packed_lock = packed_lock;
                self.config = Some(config);
                self.fsync_policy = Some(fsync_policy);
                self.phase = RefTransactionPhase::Prepared;
                Ok(())
            }
            Err(error) => {
                self.phase = RefTransactionPhase::Aborted;
                Err(error)
            }
        }
    }

    fn prepare_inner(
        &self,
    ) -> Result<(Vec<ResolvedChange>, Option<LockFile>, Config, FsyncPolicy)> {
        let config = Config::read_all(Some(self.repo))?;
        FsyncPolicy::validate_config(&config)?;
        let fsync_policy = FsyncPolicy::from_config(&config, Some(self.repo));
        let packed = self.repo.packed_ref_snapshot()?;
        let mut resolve_lookup = RefLookup::new(self.repo, &packed);
        let mut resolved = Vec::with_capacity(self.changes.len());
        let mut unique = HashSet::new();
        let mut created_parents = HashSet::new();
        for change in &self.changes {
            validate_refname_for_update(&change.name)?;
            let actual_name = if change.no_deref {
                change.name.clone()
            } else if matches!(
                resolve_lookup.read_ref_value(&change.name)?,
                Some(RefValue::Symbolic(_))
            ) {
                resolve_lookup.resolve_ref_name(&change.name, 0)?
            } else {
                change.name.clone()
            };
            if !unique.insert(actual_name.clone()) {
                return Err(
                    format!("multiple updates for ref '{}': cannot lock", actual_name).into(),
                );
            }
            let path = self
                .repo
                .ref_path(&actual_name)?
                .ok_or("invalid ref path")?;
            if let Some(parent) = path.parent()
                && created_parents.insert(parent.to_path_buf())
            {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            resolved.push(ResolvedChange {
                original: change.clone(),
                name: actual_name,
                path,
                old: None,
                lock: None,
            });
        }

        acquire_transaction_locks(&mut resolved)?;
        let mut current_lookup = RefLookup::new(self.repo, &packed);
        for item in &mut resolved {
            let current = current_lookup.read_ref_value(&item.name)?;
            check_expected(&item.name, &current, &item.original.expected)?;
            item.old = current;
        }
        write_transaction_values(&mut resolved, &fsync_policy)?;

        let mut packed_changed = false;
        for item in &resolved {
            if item.original.new_value.is_none() && !item.original.verify_only {
                packed_changed |= packed.contains_key(&item.name);
            }
        }
        let packed_lock = if packed_changed {
            Some(
                self.repo.lock_packed_refs_removing(
                    resolved
                        .iter()
                        .filter(|r| r.original.new_value.is_none() && !r.original.verify_only)
                        .map(|r| r.name.as_str()),
                    &fsync_policy,
                )?,
            )
        } else {
            None
        };

        if !resolved.iter().all(|r| r.original.verify_only) {
            self.repo.run_reference_hook("prepared", &resolved)?;
        }
        Ok((resolved, packed_lock, config, fsync_policy))
    }

    pub fn commit(&mut self) -> Result<()> {
        if self.phase != RefTransactionPhase::Prepared {
            return Err("reference transaction is not prepared".into());
        }
        match self.commit_inner() {
            Ok(()) => {
                self.phase = RefTransactionPhase::Committed;
                Ok(())
            }
            Err(error) => {
                self.phase = RefTransactionPhase::Aborted;
                self.resolved.clear();
                self.packed_lock.take();
                Err(error)
            }
        }
    }

    fn commit_inner(&mut self) -> Result<()> {
        if self.resolved.is_empty() {
            return Ok(());
        }
        for item in &mut self.resolved {
            if let Some(mut lock) = item.lock.take() {
                if item.original.verify_only {
                    lock.remove()?;
                } else if item.original.new_value.is_some() {
                    lock.publish(&item.path)?;
                } else {
                    lock.remove()?;
                    match fs::remove_file(&item.path) {
                        Ok(()) => (),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                        Err(error) => return Err(error.to_string().into()),
                    }
                }
            }
        }
        if let Some(mut lock) = self.packed_lock.take() {
            lock.publish(&self.repo.packed_refs_path())?;
        }
        for item in &self.resolved {
            if item.original.verify_only {
                continue;
            }
            // A deleted ref takes its reflog with it, as in Git.
            if item.original.new_value.is_none() && item.name != "HEAD" {
                if let Some(path) = self.repo.reflog_path(&item.name) {
                    match fs::remove_file(path) {
                        Ok(()) => (),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                        Err(error) => return Err(error.to_string().into()),
                    }
                }
                continue;
            }
            self.repo.maybe_log_ref(
                &item.name,
                item.old.as_ref(),
                item.original.new_value.as_ref(),
                self.message.as_deref(),
                item.original.create_reflog,
                self.suppress_auto_reflog,
                self.config.as_ref().expect("prepared config"),
                self.fsync_policy.as_ref().expect("prepared fsync policy"),
            )?;
        }
        self.repo.run_reference_hook("committed", &self.resolved)
    }

    pub fn abort(&mut self) -> Result<()> {
        if matches!(
            self.phase,
            RefTransactionPhase::Committed | RefTransactionPhase::Aborted
        ) {
            return Err("reference transaction is closed".into());
        }
        self.resolved.clear();
        self.packed_lock.take();
        self.phase = RefTransactionPhase::Aborted;
        Ok(())
    }
}

impl Drop for RefTransaction<'_> {
    fn drop(&mut self) {
        if self.phase != RefTransactionPhase::Committed {
            self.resolved.clear();
            self.packed_lock.take();
        }
    }
}

fn parse_ref_value(data: &[u8], hash: crate::hash::HashKind) -> Result<RefValue> {
    let text = std::str::from_utf8(data).map_err(|_| "invalid ref contents")?;
    let value = text.trim();
    if let Some(target) = value.strip_prefix("ref: ") {
        if !valid_refname(target, false, false) {
            return Err("bad symbolic ref target".into());
        }
        Ok(RefValue::Symbolic(target.to_owned()))
    } else {
        ObjectId::from_hex(hash, value).map(RefValue::Oid)
    }
}

pub fn valid_refname(name: &str, allow_onelevel: bool, refspec_pattern: bool) -> bool {
    let bytes = name.as_bytes();
    if name.is_empty()
        || name == "@"
        || name.starts_with('/')
        || name.ends_with('/')
        || name.ends_with('.')
        || name.contains("..")
        || name.contains("@{")
        || name.contains("//")
        || bytes
            .iter()
            .any(|b| *b <= 0x20 || *b == 0x7f || b"~^:\\".contains(b))
    {
        return false;
    }
    let stars = bytes.iter().filter(|b| **b == b'*').count();
    if name.contains(['?', '[']) || (stars > 0 && (!refspec_pattern || stars > 1)) {
        return false;
    }
    if !allow_onelevel && !name.contains('/') {
        return false;
    }
    name.split('/').all(|component| {
        !component.is_empty() && !component.starts_with('.') && !component.ends_with(".lock")
    })
}

fn validate_refname_for_update(name: &str) -> Result<()> {
    if name != "HEAD" && !valid_refname(name, true, false) {
        return Err(format!("'{name}' is not a valid refname").into());
    }
    Ok(())
}

fn check_expected(name: &str, current: &Option<RefValue>, expected: &ExpectedValue) -> Result<()> {
    let matches = match expected {
        ExpectedValue::Any => true,
        ExpectedValue::Exists => current.is_some(),
        ExpectedValue::Missing => current.is_none(),
        ExpectedValue::Oid(want) => current.as_ref() == Some(&RefValue::Oid(*want)),
        ExpectedValue::Symbolic(want) => {
            current.as_ref() == Some(&RefValue::Symbolic(want.clone()))
        }
    };
    if matches {
        Ok(())
    } else {
        Err(format!(
            "cannot lock ref '{name}': is at {}, but expected {}",
            show_value(current),
            show_expected(expected)
        )
        .into())
    }
}

fn show_value(value: &Option<RefValue>) -> String {
    match value {
        None => "(missing)".to_owned(),
        Some(RefValue::Oid(oid)) => oid.to_string(),
        Some(RefValue::Symbolic(target)) => format!("ref: {target}"),
    }
}

fn show_expected(value: &ExpectedValue) -> String {
    match value {
        ExpectedValue::Any => "(any value)".into(),
        ExpectedValue::Exists => "(existing value)".into(),
        ExpectedValue::Missing => "(missing)".into(),
        ExpectedValue::Oid(oid) => oid.to_string(),
        ExpectedValue::Symbolic(target) => format!("ref: {target}"),
    }
}

fn ref_oid(value: Option<&RefValue>, hash: crate::hash::HashKind) -> Option<ObjectId> {
    match value {
        Some(RefValue::Oid(oid)) => Some(*oid),
        _ => value.is_none().then_some(ObjectId::null(hash)),
    }
}

fn is_pseudoref(name: &str) -> bool {
    matches!(
        name,
        "ORIG_HEAD"
            | "FETCH_HEAD"
            | "MERGE_HEAD"
            | "CHERRY_PICK_HEAD"
            | "REVERT_HEAD"
            | "BISECT_HEAD"
            | "BISECT_EXPECTED_REV"
            | "AUTO_MERGE"
    )
}

fn is_worktree_ref(name: &str) -> bool {
    name.starts_with("refs/bisect/") || name.starts_with("refs/worktree/")
}

fn suffix_path(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

struct LockFile {
    path: PathBuf,
    file: Option<File>,
    active: bool,
}

impl LockFile {
    fn publish(&mut self, target: &Path) -> Result<()> {
        self.file.take();
        self.active = false;
        if let Err(error) = fs::rename(&self.path, target) {
            self.active = true;
            return Err(error.to_string().into());
        }
        Ok(())
    }

    fn remove(&mut self) -> Result<()> {
        self.file.take();
        self.active = false;
        if let Err(error) = fs::remove_file(&self.path) {
            self.active = true;
            return Err(error.to_string().into());
        }
        Ok(())
    }
}

impl Drop for LockFile {
    fn drop(&mut self) {
        self.file.take();
        if self.active {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn acquire_lock(path: &Path) -> Result<LockFile> {
    acquire_lock_with(path, |error| {
        format!("cannot lock ref '{}': {error}", path.display())
    })
}

fn acquire_ref_lock(name: &str, path: &Path) -> Result<LockFile> {
    acquire_lock_with(path, |error| {
        let reason = if error.kind() == std::io::ErrorKind::AlreadyExists {
            format!(
                "Unable to create '{}': File exists.\n\nAnother git process seems to be running in this repository, or the lock file may be stale",
                path.display()
            )
        } else {
            format!("Unable to create '{}': {error}", path.display())
        };
        format!("cannot lock ref '{name}': {reason}")
    })
}

fn acquire_lock_with(
    path: &Path,
    error_message: impl Fn(&std::io::Error) -> String,
) -> Result<LockFile> {
    let timeout = env::var("ORI_REFS_LOCK_TIMEOUT")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let start = Instant::now();
    loop {
        match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(file) => {
                return Ok(LockFile {
                    path: path.to_path_buf(),
                    file: Some(file),
                    active: true,
                });
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::AlreadyExists
                    && start.elapsed() < Duration::from_millis(timeout) =>
            {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => return Err(error_message(&error).into()),
        }
    }
}

/// Atomically replace a ref-adjacent file through an exclusive lockfile.
pub fn write_ref_lockfile(path: &Path, contents: &[u8]) -> Result<()> {
    let repo = Repository::discover().ok();
    let policy = FsyncPolicy::load_validated(repo.as_ref())?;
    write_ref_lockfile_with_policy(path, contents, FsyncComponent::Reference, &policy)
}

pub fn write_ref_lockfile_with_policy(
    path: &Path,
    contents: &[u8],
    component: FsyncComponent,
    policy: &FsyncPolicy,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let lock_path = suffix_path(path, ".lock");
    let mut lock = acquire_lock(&lock_path)?;
    (|| -> Result<()> {
        let file = lock.file.as_mut().expect("new lockfile has a file");
        file.write_all(contents).map_err(|e| e.to_string())?;
        fsync::sync(file, component, policy)?;
        lock.publish(path)
    })()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refname_validation_matches_format_rules() {
        for name in ["refs/heads/main", "refs/tags/a.b", "refs/remotes/origin/x"] {
            assert!(valid_refname(name, false, false), "{name}");
        }
        for name in [
            "",
            "@",
            "main",
            "/refs/heads/x",
            "refs//heads/x",
            "refs/heads/.hidden",
            "refs/heads/x.lock",
            "refs/heads/a..b",
            "refs/heads/a@{b",
            "refs/heads/a b",
            "refs/heads/a\\b",
            "refs/heads/a?b",
        ] {
            assert!(!valid_refname(name, false, false), "{name}");
        }
        assert!(valid_refname("one", true, false));
        assert!(valid_refname("refs/heads/*", false, true));
        assert!(!valid_refname("refs/heads/*/*", false, true));
    }
}
