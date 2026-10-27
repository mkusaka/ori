use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::{Mutex, OnceLock};

use crate::Error;
use crate::ObjectId;
use crate::Result;
use crate::config::{Config, write_lockfile};
use crate::hash::HashKind;
use crate::object::{GitObject, read_loose};
use crate::pack;

fn unique_abbreviation_length(ids: &BTreeSet<ObjectId>, minimum: usize) -> usize {
    let mut length = minimum;
    let mut previous: Option<String> = None;
    for oid in ids {
        let current = oid.to_hex();
        if let Some(previous) = previous.as_deref() {
            let common = previous
                .bytes()
                .zip(current.bytes())
                .take_while(|(left, right)| left == right)
                .count();
            length = length.max(common + 1);
        }
        previous = Some(current);
    }
    length
}

pub struct Repository {
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub worktree: Option<PathBuf>,
    pub hash: HashKind,
    fsync_policy: OnceLock<std::result::Result<crate::fsync::Policy, String>>,
    pack_lookup: Mutex<Option<Arc<pack::PackIndexLookup>>>,
    pack_object_cache: Mutex<PackObjectCache>,
    pack_info_cache: Mutex<PackInfoCache>,
    delta_cache_limit: OnceLock<usize>,
    commit_graph: OnceLock<std::result::Result<Option<crate::commit_graph::CommitGraph>, String>>,
    pack_data: Mutex<HashMap<PathBuf, Arc<crate::mapped_file::MappedFile>>>,
    verified_pack_objects: Mutex<HashSet<(PathBuf, usize)>>,
    replace_refs_present: OnceLock<bool>,
    object_directories: OnceLock<std::result::Result<Vec<PathBuf>, String>>,
    shallow: Mutex<Option<Arc<HashSet<ObjectId>>>>,
}

#[derive(Default)]
struct PackObjectCache {
    objects: HashMap<(PathBuf, usize), GitObject>,
    insertion_order: VecDeque<(PathBuf, usize)>,
    bytes: usize,
}

#[derive(Default)]
struct PackInfoCache {
    objects: HashMap<(PathBuf, usize), crate::object::ObjectInfo>,
    insertion_order: VecDeque<(PathBuf, usize)>,
    bytes: usize,
}

impl PackInfoCache {
    const MAX_BYTES: usize = 32 * 1024 * 1024;

    fn get(&self, path: &Path, offset: usize) -> Option<crate::object::ObjectInfo> {
        self.objects.get(&(path.to_path_buf(), offset)).copied()
    }

    fn insert(&mut self, path: &Path, offset: usize, info: crate::object::ObjectInfo) {
        let key = (path.to_path_buf(), offset);
        if self.objects.contains_key(&key) {
            return;
        }
        let size = key.0.as_os_str().len() + std::mem::size_of::<crate::object::ObjectInfo>() + 16;
        self.objects.insert(key.clone(), info);
        self.insertion_order.push_back(key);
        self.bytes += size;
        while self.bytes > Self::MAX_BYTES {
            let Some(oldest) = self.insertion_order.pop_front() else {
                break;
            };
            if self.objects.remove(&oldest).is_some() {
                self.bytes = self.bytes.saturating_sub(
                    oldest.0.as_os_str().len()
                        + std::mem::size_of::<crate::object::ObjectInfo>()
                        + 16,
                );
            }
        }
    }
}

impl PackObjectCache {
    fn get(&self, path: &Path, offset: usize) -> Option<GitObject> {
        self.objects.get(&(path.to_path_buf(), offset)).cloned()
    }

    fn insert(&mut self, path: &Path, offset: usize, object: &GitObject, max_bytes: usize) {
        if max_bytes == 0 || object.data.len() > max_bytes {
            return;
        }
        let key = (path.to_path_buf(), offset);
        if self.objects.contains_key(&key) {
            return;
        }
        let size = object.data.len();
        self.objects.insert(key.clone(), object.clone());
        self.insertion_order.push_back(key);
        self.bytes += size;
        while self.bytes > max_bytes {
            let Some(oldest) = self.insertion_order.pop_front() else {
                break;
            };
            if let Some(removed) = self.objects.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(removed.data.len());
            }
        }
    }
}

impl Repository {
    pub fn discover() -> Result<Self> {
        let cwd = env::current_dir().map_err(|e| e.to_string())?;
        if let Some(git_dir) = env::var_os("GIT_DIR") {
            let git_dir = resolve_gitfile(absolute_path(&cwd, Path::new(&git_dir)))?;
            let config = read_local_config(&git_dir);
            let configured_bare = config
                .as_ref()
                .and_then(|c| c.value("core.bare"))
                .is_some_and(crate::config::is_true);
            let worktree = env::var_os("GIT_WORK_TREE")
                .map(|v| absolute_path(&cwd, Path::new(&v)))
                .or_else(|| {
                    config.as_ref().and_then(|c| {
                        c.value("core.worktree")
                            .map(|v| absolute_path(&git_dir, Path::new(v)))
                    })
                })
                .or_else(|| {
                    if configured_bare || env::var("GIT_IMPLICIT_WORK_TREE").as_deref() == Ok("0") {
                        None
                    } else {
                        Some(cwd.clone())
                    }
                });
            return Self::open(git_dir, worktree);
        }
        let ceiling = ceiling_directories();
        for path in cwd.ancestors() {
            if path != cwd && ceiling.iter().any(|p| path == p) {
                break;
            }
            let dot_git = path.join(".git");
            if dot_git.is_dir() {
                let repo = Self::open(dot_git, Some(path.to_path_buf()))?;
                return Ok(repo);
            }
            if dot_git.is_file() {
                let git_dir = resolve_gitfile(dot_git)?;
                let config = read_local_config(&git_dir);
                let worktree = config
                    .as_ref()
                    .and_then(|c| {
                        c.value("core.worktree")
                            .map(|v| absolute_path(&git_dir, Path::new(v)))
                    })
                    .or(Some(path.to_path_buf()));
                return Self::open(git_dir, worktree);
            }
            if path.join("HEAD").is_file() && path.join("objects").is_dir() {
                return Self::open(path.to_path_buf(), None);
            }
        }
        Err("not a git repository (or any of the parent directories): .git".into())
    }

    pub fn open(git_dir: PathBuf, worktree: Option<PathBuf>) -> Result<Self> {
        if !git_dir.join("HEAD").is_file() {
            return Err(format!("invalid git directory: {}", git_dir.display()).into());
        }
        let git_dir = fs::canonicalize(&git_dir).unwrap_or(git_dir);
        let commondir_path = git_dir.join("commondir");
        let mut common_dir = if let Some(value) = env::var_os("GIT_COMMON_DIR") {
            absolute_path(&env::current_dir().unwrap_or_default(), Path::new(&value))
        } else if commondir_path.is_file() {
            let contents = fs::read_to_string(&commondir_path).map_err(|e| e.to_string())?;
            absolute_path(&git_dir, Path::new(contents.trim()))
        } else {
            git_dir.clone()
        };
        if let Ok(path) = fs::canonicalize(&common_dir) {
            common_dir = path;
        }
        let config_path = common_dir.join("config");
        let config = Config::parse(
            &fs::read_to_string(&config_path).unwrap_or_default(),
            config_path.display().to_string(),
            "local",
        )?;
        let hash = match config
            .value("extensions.objectFormat")
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("sha256") => HashKind::Sha256,
            None | Some("sha1") => HashKind::Sha1,
            Some(other) => {
                return Err(format!("unsupported repository object format: {other}").into());
            }
        };
        let ref_format = config.value("extensions.refStorage");
        let version = config.value("core.repositoryFormatVersion").unwrap_or("0");
        if version != "0" && version != "1" {
            return Err(format!("unsupported repository format version: {version}").into());
        }
        let extensions = config
            .entries
            .iter()
            .filter(|e| e.section.eq_ignore_ascii_case("extensions"))
            .collect::<Vec<_>>();
        if version == "0"
            && let Some(entry) = extensions
                .iter()
                .find(|entry| !entry.key.eq_ignore_ascii_case("worktreeconfig"))
        {
            return Err(format!(
                "repo version is 0, but v1-only extension found: {}",
                entry.key.to_ascii_lowercase()
            )
            .into());
        }
        if version == "1" {
            for entry in extensions {
                let key = entry.key.to_ascii_lowercase();
                if !matches!(
                    key.as_str(),
                    "objectformat"
                        | "refstorage"
                        | "noop"
                        | "worktreeconfig"
                        | "preciousobjects"
                        | "partialclone"
                        | "compatobjectformat"
                ) {
                    return Err(format!("unsupported Git repository extension: {key}").into());
                }
            }
        }
        if let Some(value) = ref_format
            && value != "files"
        {
            return Err(format!("invalid value for 'extensions.refstorage': '{value}'").into());
        }
        let mut worktree = worktree;
        if worktree.is_none()
            && !config
                .value("core.bare")
                .is_some_and(crate::config::is_true)
        {
            worktree = config
                .value("core.worktree")
                .map(|p| absolute_path(&git_dir, Path::new(p)));
        }
        Ok(Self {
            git_dir,
            common_dir,
            worktree,
            hash,
            fsync_policy: OnceLock::new(),
            pack_lookup: Mutex::new(None),
            pack_object_cache: Mutex::new(PackObjectCache::default()),
            pack_info_cache: Mutex::new(PackInfoCache::default()),
            delta_cache_limit: OnceLock::new(),
            commit_graph: OnceLock::new(),
            pack_data: Mutex::new(HashMap::new()),
            verified_pack_objects: Mutex::new(HashSet::new()),
            replace_refs_present: OnceLock::new(),
            object_directories: OnceLock::new(),
            shallow: Mutex::new(None),
        })
    }

    /// Open the repository associated with a nested worktree directory.
    /// Submodules and linked worktrees may store `.git` as either a directory
    /// or a relative gitfile.
    pub fn open_worktree(path: &Path) -> Result<Self> {
        let dot_git = path.join(".git");
        let git_dir = resolve_gitfile(dot_git)?;
        Self::open(git_dir, Some(path.to_path_buf()))
    }

    pub fn is_bare(&self) -> bool {
        let configured = Config::read_all(Some(self))
            .ok()
            .and_then(|config| config.value("core.bare").map(str::to_owned));
        configured
            .map(|value| crate::config::is_true(&value))
            .unwrap_or(self.worktree.is_none())
    }

    pub fn objects_dir(&self) -> PathBuf {
        env::var_os("GIT_OBJECT_DIRECTORY")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.common_dir.join("objects"))
    }

    fn has_replace_refs(&self, base: &str) -> bool {
        *self.replace_refs_present.get_or_init(|| {
            if self.git_dir.join(base).is_dir() || self.common_dir.join(base).is_dir() {
                return true;
            }
            let packed_refs = self.common_dir.join("packed-refs");
            fs::read(packed_refs).is_ok_and(|contents| {
                contents.split(|byte| *byte == b'\n').any(|line| {
                    line.iter()
                        .position(|byte| *byte == b' ')
                        .is_some_and(|space| {
                            let name = &line[space + 1..];
                            name.starts_with(base.as_bytes()) && name.get(base.len()) == Some(&b'/')
                        })
                })
            })
        })
    }

    pub(crate) fn cached_pack_data(
        &self,
        path: &Path,
    ) -> Result<Arc<crate::mapped_file::MappedFile>> {
        let mut files = self
            .pack_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !files.contains_key(path) {
            files.insert(
                path.to_path_buf(),
                Arc::new(crate::mapped_file::MappedFile::open(path)?),
            );
        }
        files
            .get(path)
            .cloned()
            .ok_or_else(|| crate::Error::fatal("pack map cache insertion failed"))
    }

    pub(crate) fn is_pack_object_verified(&self, path: &Path, offset: usize) -> bool {
        self.verified_pack_objects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&(path.to_path_buf(), offset))
    }

    pub(crate) fn mark_pack_object_verified(&self, path: &Path, offset: usize) {
        self.verified_pack_objects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((path.to_path_buf(), offset));
    }

    pub(crate) fn cached_pack_info(
        &self,
        path: &Path,
        offset: usize,
    ) -> Option<crate::object::ObjectInfo> {
        self.pack_info_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(path, offset)
    }

    pub(crate) fn cache_pack_info(
        &self,
        path: &Path,
        offset: usize,
        info: crate::object::ObjectInfo,
    ) {
        self.pack_info_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(path, offset, info);
    }

    pub(crate) fn cached_pack_object(&self, path: &Path, offset: usize) -> Option<GitObject> {
        self.pack_object_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(path, offset)
    }

    pub(crate) fn cache_pack_object(&self, path: &Path, offset: usize, object: &GitObject) {
        let limit = *self.delta_cache_limit.get_or_init(|| {
            Config::read_all(Some(self))
                .ok()
                .and_then(|config| {
                    config
                        .value("core.deltaBaseCacheLimit")
                        .and_then(parse_size)
                })
                .unwrap_or(96 * 1024 * 1024)
        });
        self.pack_object_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(path, offset, object, limit);
    }

    pub(crate) fn cached_pack_lookup(&self) -> Result<Arc<pack::PackIndexLookup>> {
        let mut slot = self
            .pack_lookup
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(lookup) = slot.as_ref() {
            return Ok(Arc::clone(lookup));
        }
        let objects = self.objects_dir();
        let objects = fs::canonicalize(&objects).unwrap_or(objects);
        let lookup = Arc::new(pack::PackIndexLookup::load(&objects, self.hash)?);
        *slot = Some(Arc::clone(&lookup));
        Ok(lookup)
    }

    /// Commits listed in the shallow file. History stops at them: their
    /// parents are absent by design.
    pub fn shallow_commits(&self) -> Arc<HashSet<ObjectId>> {
        let mut slot = self
            .shallow
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(slot.get_or_insert_with(|| {
            Arc::new(
                fs::read_to_string(self.git_dir.join("shallow"))
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|line| ObjectId::from_hex(self.hash, line).ok())
                    .collect(),
            )
        }))
    }

    /// Forget the shallow list after the shallow file was rewritten.
    pub fn reload_shallow(&self) {
        *self
            .shallow
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// Forget the pack list so packs written since it was loaded are found.
    pub fn reprepare_packs(&self) {
        *self
            .pack_lookup
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    pub(crate) fn commit_graph_entry(
        &self,
        oid: &ObjectId,
    ) -> Option<&crate::commit_graph::CommitGraphEntry> {
        // As in Git, the commit-graph is not used in a shallow repository.
        if !self.shallow_commits().is_empty() {
            return None;
        }
        if env::var("GIT_NO_REPLACE_OBJECTS").as_deref() != Ok("1") {
            let base =
                env::var("GIT_REPLACE_REF_BASE").unwrap_or_else(|_| "refs/replace".to_owned());
            if self.has_replace_refs(&base) {
                return None;
            }
        }
        self.commit_graph
            .get_or_init(|| {
                crate::commit_graph::CommitGraph::load(&self.objects_dir(), self.hash)
                    .map_err(|error| error.to_string())
            })
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .and_then(|graph| graph.get(oid))
    }

    pub fn read_object(&self, oid: &ObjectId) -> Result<GitObject> {
        self.read_object_depth(oid, 0)
    }

    /// Read only an object's type and uncompressed size. Packed bodies are not
    /// inflated, except for delta instruction streams whose result size is needed.
    pub fn object_info(&self, oid: &ObjectId) -> Result<crate::object::ObjectInfo> {
        self.object_info_depth(oid, 0)
    }

    pub(crate) fn object_info_depth(
        &self,
        oid: &ObjectId,
        depth: usize,
    ) -> Result<crate::object::ObjectInfo> {
        if depth > 128 {
            return Err("delta chain depth limit exceeded".into());
        }
        if env::var("GIT_NO_REPLACE_OBJECTS").as_deref() != Ok("1") {
            let base =
                env::var("GIT_REPLACE_REF_BASE").unwrap_or_else(|_| "refs/replace".to_owned());
            if self.has_replace_refs(&base)
                && let Ok(replacement) = self.resolve_ref(&format!("{base}/{oid}"))
                && replacement != *oid
            {
                return self.object_info_depth(&replacement, depth + 1);
            }
        }
        if oid.kind() != self.hash {
            return Err("object id hash kind mismatch".into());
        }
        let hex = oid.to_hex();
        for objects in self.cached_object_directories()? {
            let loose = objects.join(&hex[..2]).join(&hex[2..]);
            if loose.is_file() {
                return crate::object::read_loose_info(&loose);
            }
            let location = if self.is_primary_objects_dir(objects)? {
                self.cached_pack_lookup()?.locate(oid)
            } else {
                pack::PackIndexLookup::load(objects, self.hash)?.locate(oid)
            };
            if let Some((path, offset)) = location {
                return pack::object_info_at(self, &path, offset, depth + 1);
            }
        }
        Err(format!("bad object {hex}").into())
    }

    pub(crate) fn read_object_depth(&self, oid: &ObjectId, depth: usize) -> Result<GitObject> {
        self.read_object_depth_inner(oid, depth, false)
    }

    pub(crate) fn read_delta_base_depth(&self, oid: &ObjectId, depth: usize) -> Result<GitObject> {
        self.read_object_depth_inner(oid, depth, true)
    }

    fn read_object_depth_inner(
        &self,
        oid: &ObjectId,
        depth: usize,
        is_delta_base: bool,
    ) -> Result<GitObject> {
        if env::var("GIT_NO_REPLACE_OBJECTS").as_deref() != Ok("1") {
            let base =
                env::var("GIT_REPLACE_REF_BASE").unwrap_or_else(|_| "refs/replace".to_owned());
            if self.has_replace_refs(&base)
                && let Ok(replacement) = self.resolve_ref(&format!("{base}/{oid}"))
                && replacement != *oid
            {
                if depth >= 128 {
                    return Err("replace object chain depth limit exceeded".into());
                }
                return self.read_object_depth_inner(&replacement, depth + 1, is_delta_base);
            }
        }
        if oid.kind() != self.hash {
            return Err("object id hash kind mismatch".into());
        }
        if depth > 128 {
            return Err("delta chain depth limit exceeded".into());
        }
        let oid_text = oid.to_hex();
        for objects in self.cached_object_directories()? {
            let path = objects.join(&oid_text[..2]).join(&oid_text[2..]);
            if path.exists() {
                return read_loose(&path, oid, self.hash);
            }
            if let Some(obj) =
                pack::find_packed_in_dir_with_cache(self, objects, oid, depth, is_delta_base)?
            {
                return Ok(obj);
            }
        }
        Err(format!("bad object {oid_text}").into())
    }

    /// Return the unique object whose hexadecimal name starts with `prefix`.
    pub fn resolve_object_prefix(&self, prefix: &str) -> Result<ObjectId> {
        if prefix.len() < 4
            || prefix.len() > self.hash.size() * 2
            || !prefix.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(format!("short object ID {prefix} is ambiguous or invalid").into());
        }
        let prefix = prefix.to_ascii_lowercase();
        let mut matches = self
            .all_object_ids()?
            .into_iter()
            .filter(|oid| oid.to_hex().starts_with(&prefix));
        let Some(found) = matches.next() else {
            return Err(format!("unknown object name: {prefix}").into());
        };
        if matches.next().is_some() {
            return Err(format!("short object ID {prefix} is ambiguous").into());
        }
        Ok(found)
    }

    /// Return the default object-name abbreviation length, honoring
    /// `core.abbrev` and deriving `auto` from the repository's object IDs.
    pub fn abbreviation_length(&self) -> Result<usize> {
        let full_length = self.hash.size() * 2;
        match Config::read_all(Some(self))?.value("core.abbrev") {
            Some("no") => Ok(full_length),
            Some("auto") | None => self.default_abbreviation_length(),
            Some(value) => value
                .parse::<usize>()
                .map(|length| length.clamp(4, full_length))
                .map_err(|_| Error::fatal(format!("bad config value for 'core.abbrev': {value}"))),
        }
    }

    /// Compute the shortest prefix length that uniquely names every object,
    /// with Git's seven-hex-digit default minimum.
    pub fn default_abbreviation_length(&self) -> Result<usize> {
        Ok(unique_abbreviation_length(&self.all_object_ids()?, 7))
    }

    /// Enumerate object IDs from loose objects and pack indexes in this object
    /// database and all configured alternates.
    pub fn all_object_ids(&self) -> Result<BTreeSet<ObjectId>> {
        let mut ids = BTreeSet::new();
        for objects in self.cached_object_directories()? {
            for entry in fs::read_dir(objects).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let prefix = entry.file_name();
                let Some(prefix) = prefix.to_str() else {
                    continue;
                };
                if prefix.len() != 2 || !prefix.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    continue;
                }
                if !entry.file_type().map_err(|e| e.to_string())?.is_dir() {
                    continue;
                }
                for object in fs::read_dir(entry.path()).map_err(|e| e.to_string())? {
                    let object = object.map_err(|e| e.to_string())?;
                    let Some(suffix) = object.file_name().to_str().map(str::to_owned) else {
                        continue;
                    };
                    let hex = format!("{prefix}{suffix}");
                    if hex.len() == self.hash.size() * 2
                        && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
                        && let Ok(oid) = ObjectId::from_hex(self.hash, &hex)
                    {
                        ids.insert(oid);
                    }
                }
            }
            if self.is_primary_objects_dir(objects)? {
                ids.extend(self.cached_pack_lookup()?.object_ids());
            } else {
                let lookup = pack::PackIndexLookup::load(objects, self.hash)?;
                ids.extend(lookup.object_ids());
            }
        }
        Ok(ids)
    }

    /// Object stores searched for object reads, in Git precedence order.
    pub fn object_directories(&self) -> Result<Vec<PathBuf>> {
        Ok(self.cached_object_directories()?.to_vec())
    }

    pub(crate) fn cached_object_directories(&self) -> Result<&[PathBuf]> {
        match self.object_directories.get_or_init(|| {
            self.discover_object_directories()
                .map_err(|error| error.to_string())
        }) {
            Ok(directories) => Ok(directories),
            Err(error) => Err(error.clone().into()),
        }
    }

    pub(crate) fn is_primary_objects_dir(&self, path: &Path) -> Result<bool> {
        Ok(self
            .cached_object_directories()?
            .first()
            .is_some_and(|primary| primary == path))
    }

    fn discover_object_directories(&self) -> Result<Vec<PathBuf>> {
        let primary = self.objects_dir();
        let mut dirs = Vec::new();
        let mut seen = BTreeSet::new();
        let mut pending = std::collections::VecDeque::from([primary.clone()]);
        if let Some(raw) = env::var_os("GIT_ALTERNATE_OBJECT_DIRECTORIES") {
            pending.extend(env::split_paths(&raw));
        }
        while let Some(directory) = pending.pop_front() {
            let directory = if directory.is_absolute() {
                directory
            } else {
                env::current_dir().unwrap_or_default().join(directory)
            };
            let canonical = fs::canonicalize(&directory).unwrap_or_else(|_| directory.clone());
            if !seen.insert(canonical.clone()) {
                continue;
            }
            if !canonical.is_dir() {
                continue;
            }
            dirs.push(canonical.clone());
            let alternates = canonical.join("info/alternates");
            let Ok(contents) = fs::read_to_string(alternates) else {
                continue;
            };
            for line in contents.lines().filter(|line| !line.is_empty()) {
                let path = PathBuf::from(line);
                pending.push_back(if path.is_absolute() {
                    path
                } else {
                    canonical.join(path)
                });
            }
        }
        Ok(dirs)
    }

    pub(crate) fn fsync_policy(&self) -> Result<&crate::fsync::Policy> {
        self.fsync_policy
            .get_or_init(|| {
                crate::fsync::Policy::load_validated(Some(self)).map_err(|error| error.to_string())
            })
            .as_ref()
            .map_err(|error| Error::fatal(error.clone()))
    }

    pub fn write_object(&self, object: &GitObject) -> Result<ObjectId> {
        crate::object::write_loose_with_policy(
            &self.objects_dir(),
            object,
            self.hash,
            self.fsync_policy()?,
        )
    }
}

fn parse_size(value: &str) -> Option<usize> {
    let value = value.trim();
    let split = value
        .bytes()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap_or(value.len());
    let number = value[..split].parse::<usize>().ok()?;
    let suffix = value[split..].trim().to_ascii_lowercase();
    let multiplier = match suffix.as_str() {
        "" | "b" => 1,
        "k" | "kb" => 1024,
        "m" | "mb" => 1024 * 1024,
        "g" | "gb" => 1024 * 1024 * 1024,
        _ => return None,
    };
    number.checked_mul(multiplier)
}

pub fn absolute_path(base: &Path, target: &Path) -> PathBuf {
    if target.is_absolute() {
        target.to_path_buf()
    } else {
        base.join(target)
    }
}

fn resolve_gitfile(path: PathBuf) -> Result<PathBuf> {
    if path.is_dir() {
        return Ok(path);
    }
    let contents = fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let target = contents
        .trim()
        .strip_prefix("gitdir:")
        .ok_or("invalid .git gitdir file")?
        .trim();
    let resolved = absolute_path(path.parent().unwrap_or(Path::new(".")), Path::new(target));
    if !resolved.join("HEAD").is_file() {
        return Err(format!("invalid gitfile: {}", path.display()).into());
    }
    Ok(resolved)
}

fn read_local_config(git_dir: &Path) -> Option<Config> {
    let common = if let Ok(raw) = fs::read_to_string(git_dir.join("commondir")) {
        absolute_path(git_dir, Path::new(raw.trim()))
    } else {
        git_dir.to_path_buf()
    };
    let path = common.join("config");
    Config::parse(
        &fs::read_to_string(&path).ok()?,
        path.display().to_string(),
        "local",
    )
    .ok()
}

#[derive(Default)]
pub struct InitOptions {
    pub quiet: bool,
    pub bare: bool,
    pub branch: Option<String>,
    pub object_format: Option<HashKind>,
    pub ref_format: Option<String>,
    pub template: Option<PathBuf>,
    pub separate_git_dir: Option<PathBuf>,
    pub git_dir: Option<PathBuf>,
    pub worktree: Option<PathBuf>,
    pub shared: Option<String>,
}

pub fn init_at(path: &Path, opt: &InitOptions) -> Result<PathBuf> {
    if opt.bare && opt.separate_git_dir.is_some() {
        return Err("--bare and --separate-git-dir cannot be used together".into());
    }
    if opt.git_dir.is_some() && opt.separate_git_dir.is_some() {
        return Err("--separate-git-dir is incompatible with GIT_DIR".into());
    }
    if let Some(format) = opt.ref_format.as_deref()
        && format != "files"
    {
        return Err(format!(
            "reference format '{format}' is not supported by ori (only 'files' is supported)"
        )
        .into());
    }
    fs::create_dir_all(path).map_err(|e| e.to_string())?;
    if !opt.bare
        && let Some(separate) = &opt.separate_git_dir
    {
        let marker = path.join(".git");
        let old_git_dir = if fs::symlink_metadata(&marker).is_ok_and(|m| m.file_type().is_symlink())
        {
            fs::read_link(&marker)
                .ok()
                .map(|link| absolute_path(marker.parent().unwrap_or(path), &link))
        } else if marker.is_dir() {
            Some(marker.clone())
        } else if marker.is_file() {
            fs::read_to_string(&marker).ok().and_then(|text| {
                text.trim().strip_prefix("gitdir:").map(|target| {
                    absolute_path(marker.parent().unwrap_or(path), Path::new(target.trim()))
                })
            })
        } else {
            None
        };
        let new_git_dir = absolute_path(&env::current_dir().unwrap_or_default(), separate);
        if let Some(old_git_dir) = old_git_dir
            && old_git_dir != new_git_dir
            && old_git_dir.join("HEAD").exists()
        {
            if new_git_dir.exists() {
                return Err(format!(
                    "cannot move existing git directory to {}: destination exists",
                    new_git_dir.display()
                )
                .into());
            }
            if let Some(parent) = new_git_dir.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            fs::rename(old_git_dir, &new_git_dir).map_err(|e| e.to_string())?;
        }
    }
    let mut git_dir = opt
        .separate_git_dir
        .as_ref()
        .map(|p| absolute_path(&env::current_dir().unwrap_or_default(), p))
        .or_else(|| opt.git_dir.clone())
        .unwrap_or_else(|| {
            if opt.bare {
                path.to_path_buf()
            } else {
                path.join(".git")
            }
        });
    if git_dir.is_file() {
        let marker = git_dir.clone();
        let text = fs::read_to_string(&marker).map_err(|e| e.to_string())?;
        let target = text
            .trim()
            .strip_prefix("gitdir:")
            .ok_or("invalid .git gitdir file")?
            .trim();
        git_dir = absolute_path(marker.parent().unwrap_or(path), Path::new(target));
    }
    fs::create_dir_all(&git_dir).map_err(|e| e.to_string())?;
    let common_dir = if let Ok(contents) = fs::read_to_string(git_dir.join("commondir")) {
        absolute_path(&git_dir, Path::new(contents.trim()))
    } else {
        git_dir.clone()
    };
    let config_path = common_dir.join("config");
    let old_config = fs::read_to_string(&config_path).unwrap_or_default();
    let existing_repo = git_dir.join("HEAD").exists();
    let configured = Config::parse(&old_config, config_path.display().to_string(), "local")?;
    let old_hash = configured.value("extensions.objectFormat");
    let requested_hash = opt.object_format.map(|h| {
        if h == HashKind::Sha1 {
            "sha1"
        } else {
            "sha256"
        }
    });
    if existing_repo
        && let (Some(old), Some(new)) = (old_hash, requested_hash)
        && old != new
    {
        return Err("attempt to reinitialize repository with different object format".into());
    }
    if existing_repo {
        if let Some(separate) = &opt.separate_git_dir {
            let marker = path.join(".git");
            if !marker.is_dir() {
                let target = absolute_path(&env::current_dir().unwrap_or_default(), separate);
                write_git_marker(path, &target)?;
            }
        }
        return Ok(git_dir);
    }
    let object_dir = env::var_os("GIT_OBJECT_DIRECTORY")
        .map(PathBuf::from)
        .unwrap_or_else(|| git_dir.join("objects"));
    for dir in ["refs", "refs/heads", "refs/tags"] {
        fs::create_dir_all(git_dir.join(dir)).map_err(|e| e.to_string())?;
    }
    fs::create_dir_all(object_dir.join("info")).map_err(|e| e.to_string())?;
    fs::create_dir_all(object_dir.join("pack")).map_err(|e| e.to_string())?;
    let template = effective_template(opt)?;
    let template_was_explicit = opt.template.is_some()
        || env::var_os("GIT_TEMPLATE_DIR").is_some()
        || Config::read_all(None)?.value("init.templateDir").is_some();
    if let Some(template) = &template {
        copy_template(template, &git_dir)?;
    }
    let head_path = git_dir.join("HEAD");
    if !head_path.exists() {
        let branch = opt
            .branch
            .clone()
            .or_else(|| {
                env::var("GIT_TEST_DEFAULT_INITIAL_BRANCH_NAME")
                    .ok()
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                Config::read_all(None)
                    .ok()
                    .and_then(|c| c.value("init.defaultBranch").map(str::to_owned))
            })
            .unwrap_or_else(|| "master".to_owned());
        validate_branch(&branch)?;
        write_lockfile(&head_path, format!("ref: refs/heads/{branch}\n").as_bytes())?;
    }
    if !config_path.exists() {
        let global = Config::read_all(None)?;
        let hash = opt
            .object_format
            .or_else(|| {
                env::var("GIT_DEFAULT_HASH")
                    .ok()
                    .and_then(|v| match v.as_str() {
                        "sha1" => Some(HashKind::Sha1),
                        "sha256" => Some(HashKind::Sha256),
                        _ => None,
                    })
            })
            .or_else(|| {
                global
                    .value("init.defaultObjectFormat")
                    .and_then(|v| match v {
                        "sha1" => Some(HashKind::Sha1),
                        "sha256" => Some(HashKind::Sha256),
                        _ => None,
                    })
            })
            .unwrap_or(HashKind::Sha1);
        let version = if hash == HashKind::Sha256 { 1 } else { 0 };
        let mut contents = format!(
            "[core]\n\trepositoryformatversion = {version}\n\tfilemode = true\n\tbare = {}\n",
            opt.bare
        );
        if !opt.bare {
            contents.push_str("\tlogallrefupdates = true\n");
        }
        #[cfg(target_os = "macos")]
        contents.push_str("\tignorecase = true\n\tprecomposeunicode = true\n");
        #[cfg(not(target_os = "macos"))]
        contents.push_str("\tignorecase = false\n");
        if hash == HashKind::Sha256 {
            contents.push_str("[extensions]\n\tobjectFormat = sha256\n");
        }
        if let Some(worktree) = &opt.worktree {
            contents.push_str(&format!("\tworktree = {}\n", worktree.display()));
        }
        let shared = opt.shared.clone().or_else(|| {
            Config::read_all(None)
                .ok()
                .and_then(|c| c.value("core.sharedRepository").map(str::to_owned))
        });
        if let Some(shared) = shared {
            contents.push_str(&format!("[core]\n\tsharedRepository = {shared}\n"));
        }
        write_lockfile(&config_path, contents.as_bytes())?;
    }
    let desc = git_dir.join("description");
    let exclude = git_dir.join("info/exclude");
    if !template_was_explicit {
        for dir in ["hooks", "info"] {
            fs::create_dir_all(git_dir.join(dir)).map_err(|e| e.to_string())?;
        }
        if !desc.exists() {
            write_lockfile(
                &desc,
                b"Unnamed repository; edit this file 'description' to name the repository.\n",
            )?;
        }
        if !exclude.exists() {
            write_lockfile(
                &exclude,
                b"# git ls-files --others --exclude-from=.git/info/exclude\n",
            )?;
        }
    }
    if let Some(separate) = &opt.separate_git_dir {
        let target = absolute_path(&env::current_dir().unwrap_or_default(), separate);
        write_git_marker(path, &target)?;
    }
    let shared = opt.shared.clone().or_else(|| {
        Config::read_all(None)
            .ok()
            .and_then(|c| c.value("core.sharedRepository").map(str::to_owned))
    });
    if let Some(shared) = shared {
        apply_shared_permissions(&git_dir, &shared)?;
    }
    Ok(git_dir)
}

fn write_git_marker(worktree: &Path, git_dir: &Path) -> Result<()> {
    let git_dir = fs::canonicalize(git_dir).unwrap_or_else(|_| git_dir.to_path_buf());
    let marker = worktree.join(".git");
    let marker = if fs::symlink_metadata(&marker).is_ok_and(|m| m.file_type().is_symlink()) {
        fs::read_link(&marker)
            .map(|link| absolute_path(worktree, &link))
            .map_err(|e| e.to_string())?
    } else {
        marker
    };
    write_lockfile(
        &marker,
        format!("gitdir: {}\n", git_dir.display()).as_bytes(),
    )
}

#[cfg(unix)]
fn apply_shared_permissions(git_dir: &Path, shared: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let value = shared.trim();
    if matches!(value, "false" | "no" | "off" | "umask" | "0") {
        return Ok(());
    }
    let requested = match value {
        "true" | "yes" | "on" | "group" => 0o664,
        "all" | "world" | "everybody" => 0o666,
        _ => u32::from_str_radix(value.trim_start_matches('0'), 8).unwrap_or(0o664),
    } & 0o777;
    let directory_mode = (requested | ((requested & 0o444) >> 2)) | 0o2000;
    for path in [
        git_dir.to_path_buf(),
        git_dir.join("refs"),
        git_dir.join("refs/heads"),
        git_dir.join("refs/tags"),
        git_dir.join("hooks"),
        git_dir.join("info"),
        git_dir.join("objects"),
        git_dir.join("objects/info"),
        git_dir.join("objects/pack"),
    ] {
        if path.is_dir() {
            fs::set_permissions(path, fs::Permissions::from_mode(directory_mode))
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
#[cfg(not(unix))]
fn apply_shared_permissions(_git_dir: &Path, _shared: &str) -> Result<()> {
    Ok(())
}

fn validate_branch(branch: &str) -> Result<()> {
    if branch.is_empty()
        || branch.starts_with('.')
        || branch.starts_with('-')
        || branch.ends_with('/')
        || branch.ends_with(".lock")
        || branch.contains("..")
        || branch.contains("//")
        || branch
            .chars()
            .any(|c| c.is_whitespace() || "~^:?*[\\\\".contains(c))
    {
        return Err(format!("invalid branch name: {branch}").into());
    }
    Ok(())
}

fn effective_template(opt: &InitOptions) -> Result<Option<PathBuf>> {
    if let Some(path) = &opt.template {
        return Ok((!path.as_os_str().is_empty()).then(|| path.clone()));
    }
    if let Some(path) = env::var_os("GIT_TEMPLATE_DIR") {
        return Ok((!path.is_empty()).then(|| PathBuf::from(path)));
    }
    let config = Config::read_all(None)?;
    Ok(config.value("init.templateDir").map(expand_home))
}
fn expand_home(value: &str) -> PathBuf {
    if let Some(home) = env::var_os("HOME") {
        if value == "~" {
            return PathBuf::from(home);
        }
        if let Some(rest) = value.strip_prefix("~/") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(value)
}
fn copy_template(source: &Path, destination: &Path) -> Result<()> {
    if !source.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(source).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let src = entry.path();
        let dst = destination.join(name);
        if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            fs::create_dir_all(&dst).map_err(|e| e.to_string())?;
            copy_template(&src, &dst)?;
        } else if entry.file_type().map_err(|e| e.to_string())?.is_file() {
            fs::copy(src, dst).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// `GIT_CEILING_DIRECTORIES` entries as real paths. Relative entries are
/// ignored; entries after an empty one are trusted not to be symlinks and are
/// only normalized lexically, as git(1) documents.
fn ceiling_directories() -> Vec<PathBuf> {
    let Some(value) = env::var_os("GIT_CEILING_DIRECTORIES") else {
        return Vec::new();
    };
    let mut resolve = true;
    let mut dirs = Vec::new();
    for entry in env::split_paths(&value) {
        if entry.as_os_str().is_empty() {
            resolve = false;
            continue;
        }
        if !entry.is_absolute() {
            continue;
        }
        let normalized = if resolve {
            fs::canonicalize(&entry).unwrap_or_else(|_| lexical_normalize(&entry))
        } else {
            lexical_normalize(&entry)
        };
        dirs.push(normalized);
    }
    dirs
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod abbreviation_tests {
    use super::*;

    #[test]
    fn auto_abbreviation_is_long_enough_to_make_all_ids_unique() {
        let ids = [
            ObjectId::from_hex(HashKind::Sha1, "1234567890000000000000000000000000000000").unwrap(),
            ObjectId::from_hex(HashKind::Sha1, "12345678a0000000000000000000000000000000").unwrap(),
            ObjectId::from_hex(HashKind::Sha1, "abcdef0000000000000000000000000000000000").unwrap(),
        ]
        .into_iter()
        .collect();
        assert_eq!(unique_abbreviation_length(&ids, 7), 9);
    }
}
