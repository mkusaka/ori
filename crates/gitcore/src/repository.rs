//! Per-repository state. Ported from repository.c and repo-settings.c.

use crate::config::{ConfigSet, git_config_perm};
use crate::cstdlib::StrCase;
use crate::environment::RepoConfigValues;
use crate::fsmonitor_settings::FsmonitorSettings;
use crate::hash::{HashAlgo, ObjectId};
use crate::hook::HookConfig;
use crate::lockfile::LockFile;
use crate::object::ParsedObjectPool;
use crate::odb::Odb;
use crate::parse::{git_env_bool, git_parse_maybe_bool};
use crate::read_cache::IndexState;
use crate::setup::{self, RepositoryFormat};
use crate::submodule::submodule_name_to_gitdir;
use crate::submodule_config::{SubmoduleCache, submodule_from_path};
use crate::usage::b;
use crate::wrapper::getenv;
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};

/// Keeps a value for the life of the process. Repository paths are set a
/// handful of times, and upstream hands out long-lived pointers to them.
pub fn leak(v: impl Into<Vec<u8>>) -> &'static [u8] {
    Box::leak(v.into().into_boxed_slice())
}

type PathCell = Cell<Option<&'static [u8]>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum RefStorageFormat {
    #[default]
    Unknown,
    Files,
    Reftable,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ObjectStorageFormat {
    #[default]
    Unknown,
    Files,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum UntrackedCacheSetting {
    #[default]
    Keep,
    Remove,
    Write,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum FetchNegotiation {
    #[default]
    Consecutive,
    Skipping,
    Noop,
}

#[derive(Clone, Debug)]
pub struct RepoSettings {
    initialized: bool,
    pub core_commit_graph: bool,
    pub commit_graph_generation_version: i32,
    pub commit_graph_changed_paths_version: i32,
    pub gc_write_commit_graph: bool,
    pub fetch_write_commit_graph: bool,
    pub command_requires_full_index: bool,
    pub sparse_index: bool,
    pub pack_read_reverse_index: bool,
    pub pack_use_bitmap_boundary_traversal: bool,
    pub pack_use_multi_pack_reuse: bool,
    pub read_replace_refs: bool,
    pub index_version: i32,
    pub index_skip_hash: bool,
    pub core_untracked_cache: UntrackedCacheSetting,
    pub pack_use_sparse: bool,
    pub pack_use_path_walk: bool,
    pub fetch_negotiation_algorithm: FetchNegotiation,
    pub core_multi_pack_index: bool,
    pub delta_base_cache_limit: usize,
    pub packed_git_window_size: usize,
    pub packed_git_limit: usize,
    pub max_allowed_tree_depth: i32,
}

impl Default for RepoSettings {
    fn default() -> RepoSettings {
        RepoSettings {
            initialized: false,
            core_commit_graph: false,
            commit_graph_generation_version: 0,
            commit_graph_changed_paths_version: 0,
            gc_write_commit_graph: false,
            fetch_write_commit_graph: false,
            command_requires_full_index: false,
            sparse_index: false,
            pack_read_reverse_index: false,
            pack_use_bitmap_boundary_traversal: false,
            pack_use_multi_pack_reuse: false,
            read_replace_refs: false,
            index_version: -1,
            index_skip_hash: false,
            core_untracked_cache: UntrackedCacheSetting::Keep,
            pack_use_sparse: false,
            pack_use_path_walk: false,
            fetch_negotiation_algorithm: FetchNegotiation::Consecutive,
            core_multi_pack_index: false,
            delta_base_cache_limit: 96 * 1024 * 1024,
            packed_git_window_size: if cfg!(target_pointer_width = "64") { 1 << 30 } else { 32 << 20 },
            packed_git_limit: if cfg!(target_pointer_width = "64") { 32 << 40 } else { 256 << 20 },
            max_allowed_tree_depth: 2048,
        }
    }
}

#[derive(Default)]
pub struct Repository {
    pub(crate) gitdir: PathCell,
    pub(crate) commondir: PathCell,
    /// Current directory relative to the work tree root, ending in `/`.
    pub prefix: PathCell,
    pub(crate) graft_file: PathCell,
    pub(crate) index_file: PathCell,
    pub(crate) worktree: PathCell,
    pub worktree_initialized: Cell<bool>,
    pub worktree_config_is_bogus: Cell<bool>,
    /// `core.bare`; `None` if unset.
    pub bare_cfg: Cell<Option<bool>>,
    pub submodule_prefix: PathCell,
    pub disable_ref_updates: Cell<bool>,

    settings: RefCell<RepoSettings>,
    /// `settings.fsmonitor`
    pub(crate) fsmonitor: RefCell<Option<FsmonitorSettings>>,
    /// Created when first asked for; see `index()`.
    pub(crate) index: RefCell<Option<Rc<IndexState>>>,
    big_file_threshold: Cell<u64>,
    warn_ambiguous_refs: Cell<Option<bool>>,
    hooks_path: PathCell,
    shared_repository: Cell<Option<i32>>,

    pub(crate) config: RefCell<Option<Rc<ConfigSet>>>,
    pub(crate) config_values: RepoConfigValues,
    pub check_deprecated_config: Cell<bool>,

    hash_algo: Cell<Option<HashAlgo>>,
    compat_hash_algo: Cell<Option<HashAlgo>>,
    pub ref_storage_format: Cell<RefStorageFormat>,
    pub ref_storage_payload: PathCell,
    pub object_storage_format: Cell<ObjectStorageFormat>,
    pub object_storage_payload: PathCell,
    pub parsed_objects: ParsedObjectPool,
    /// The object database, once the repository has been set up.
    pub(crate) objects: Cell<Option<&'static Odb>>,
    /// The stores of the current worktree, of submodules and of other
    /// worktrees; see `refs::get_main_ref_store()`.
    pub(crate) refs_private: Cell<Option<crate::refs::Refs>>,
    /// The submodules of .gitmodules files; see submodule_config.
    pub(crate) submodule_cache: SubmoduleCache,
    pub(crate) submodule_ref_stores: crate::refs::RefStoreMap,
    pub(crate) worktree_ref_stores: crate::refs::RefStoreMap,
    pub(crate) alternate_shallow_file: PathCell,
    cached_paths: [PathCell; 8],

    pub trace2_repo_id: AtomicI32,
    pub(crate) hook_config_cache: RefCell<Option<Rc<HookConfig>>>,
    pub commit_graph_disabled: Cell<bool>,
    pub rerere_cache_enabled: Cell<Option<bool>>,
    /// Whether missing objects may be fetched from promisor remotes.
    pub fetch_if_missing: Cell<bool>,

    pub(crate) remote_state: crate::remote::RemoteState,
    pub(crate) promisor_remote_config: crate::promisor_remote::PromisorRemoteConfig,
    pub repository_format_partial_clone: PathCell,
    pub repository_format_worktree_config: Cell<bool>,
    pub repository_format_relative_worktrees: Cell<bool>,
    pub repository_format_precious_objects: Cell<bool>,
    pub repository_format_submodule_path_cfg: Cell<bool>,
    pub different_commondir: Cell<bool>,
    initialized: Cell<bool>,
}

thread_local! {
    static THE_REPOSITORY: OnceCell<&'static Repository> = const { OnceCell::new() };
}

/// The repository of the running command. Only the main thread has one; other
/// threads must be given exactly the data they need.
pub fn the_repository() -> &'static Repository {
    THE_REPOSITORY.with(|r| *r.get_or_init(|| Box::leak(Box::default())))
}

fn required(v: &PathCell) -> &'static [u8] {
    v.get().unwrap_or_else(|| BUG!("repository hasn't been set up"))
}

#[derive(Default)]
pub struct SetGitdirArgs<'a> {
    pub commondir: Option<&'a [u8]>,
    pub graft_file: Option<&'a [u8]>,
    pub index_file: Option<&'a [u8]>,
    pub disable_ref_updates: bool,
}

impl Repository {
    /// An empty, uninitialized repository that lives until exit.
    pub fn alloc() -> &'static Repository {
        Box::leak(Box::default())
    }

    pub fn is_the_repository(&self) -> bool {
        std::ptr::eq(self, the_repository())
    }

    pub fn is_initialized(&self) -> bool {
        self.initialized.get()
    }

    /// `initialize_repository()`.
    pub fn initialize(&self) {
        if self.initialized.replace(true) {
            BUG!("repository initialized already");
        }
        self.check_deprecated_config.set(true);
        self.fetch_if_missing.set(true);
        self.trace2_repo_id.store(0, Relaxed);
        if self.is_the_repository() {
            // Undocumented escape hatch for commands run outside a repository.
            if let Some(algo) = getenv("GIT_TEST_DEFAULT_HASH_ALGO").and_then(|n| HashAlgo::by_name(&n)) {
                self.set_hash_algo(algo);
            }
        }
    }

    pub fn has_git_dir(&self) -> bool {
        self.gitdir.get().is_some()
    }

    pub fn git_dir(&self) -> &'static [u8] {
        required(&self.gitdir)
    }

    pub fn common_dir(&self) -> &'static [u8] {
        required(&self.commondir)
    }

    pub fn index_file(&self) -> &'static [u8] {
        required(&self.index_file)
    }

    pub fn graft_file(&self) -> &'static [u8] {
        required(&self.graft_file)
    }

    pub fn work_tree(&self) -> Option<&'static [u8]> {
        self.worktree.get()
    }

    pub fn is_bare(&self) -> bool {
        self.bare_cfg.get() != Some(false) && self.work_tree().is_none()
    }

    pub fn hash_algo(&self) -> HashAlgo {
        self.hash_algo.get().unwrap_or_else(|| BUG!("hash algorithm is not known outside a repository"))
    }

    pub fn hash_algo_opt(&self) -> Option<HashAlgo> {
        self.hash_algo.get()
    }

    /// `null_oid(repo->hash_algo)`: also usable outside a repository, where the
    /// algorithm is unknown.
    pub fn null_oid(&self) -> ObjectId {
        self.hash_algo_opt().unwrap_or(HashAlgo::Sha1).null_oid()
    }

    pub fn objects(&self) -> &'static Odb {
        self.objects.get().unwrap_or_else(|| BUG!("repository hasn't been set up"))
    }

    pub fn set_objects(&self, odb: &'static Odb) {
        self.objects.set(Some(odb));
    }

    fn set_commondir(&self, commondir: Option<&[u8]>) {
        let (dir, different) = match commondir {
            Some(dir) => (dir.to_vec(), true),
            None => setup::get_common_dir_noenv(self.git_dir()),
        };
        self.different_commondir.set(different);
        self.commondir.set(Some(leak(dir)));
    }

    /// `repo_set_gitdir()`.
    pub fn set_gitdir(&self, root: &[u8], o: &SetGitdirArgs<'_>) {
        let gitfile = setup::read_gitfile(root);
        self.gitdir.set(Some(leak(gitfile.unwrap_or_else(|| root.to_vec()))));
        self.set_commondir(o.commondir);
        self.disable_ref_updates.set(o.disable_ref_updates);
        let expand = |given: Option<&[u8]>, base: &[u8], name: &str| {
            leak(given.map_or_else(|| xstrfmt!("{}/{}", b(base), name), <[u8]>::to_vec))
        };
        self.graft_file.set(Some(expand(o.graft_file, self.common_dir(), "info/grafts")));
        self.index_file.set(Some(expand(o.index_file, self.git_dir(), "index")));
    }

    /// `repo_set_worktree()`.
    pub fn set_worktree(&self, path: &[u8]) {
        self.worktree.set(Some(leak(crate::abspath::realpath(path))));
        crate::trace2::def_repo(self);
    }

    /// `repo_init()`: sets up a repository other than the current one.
    pub fn open(gitdir: &[u8], worktree: Option<&[u8]>) -> Option<&'static Repository> {
        let repo = Repository::alloc();
        repo.init(gitdir, worktree).then_some(repo)
    }

    /// `repo_init()`: sets up a new or cleared repository.
    pub fn init(&'static self, gitdir: &[u8], worktree: Option<&[u8]>) -> bool {
        self.initialize();
        let Some(abspath) = crate::abspath::realpath_gently(gitdir) else { return false };
        // It must reference the git directory directly.
        let Ok(resolved) = setup::resolve_gitdir_gently(&abspath) else { return false };
        self.set_gitdir(&resolved, &SetGitdirArgs::default());
        let mut format = RepositoryFormat::default();
        format.read(&xstrfmt!("{}/config", b(self.common_dir())));
        if let Err(err) = setup::apply_repository_format(self, &format, false) {
            warning!("{}", b(&err));
            return false;
        }
        self.set_objects(crate::odb::odb_new(self, 0));
        if let Some(worktree) = worktree {
            self.set_worktree(worktree);
        }
        true
    }

    /// `repo_submodule_init()`: sets up the repository of the submodule at
    /// `path`, given relative to the root of the superproject, in the named tree
    /// or, without one, in the work tree.
    pub fn submodule_init(
        superproject: &'static Repository,
        path: &[u8],
        treeish_name: Option<&ObjectId>,
    ) -> Option<&'static Repository> {
        let in_worktree = |rel: &[u8]| crate::path::repo_worktree_path(superproject, rel);
        let populated = in_worktree(&[path, b"/.git"].concat())
            .and_then(|gitdir| Repository::open(&gitdir, in_worktree(path).as_deref()));
        let subrepo = populated.or_else(|| {
            // If initialization fails then it may be due to the submodule
            // not being populated in the superproject's worktree.  Instead
            // we can try to initialize the submodule by finding it's gitdir
            // in the superproject's 'modules' directory.  In this case the
            // submodule would not have a worktree.
            let sub = submodule_from_path(superproject, treeish_name, path)?;
            Repository::open(&submodule_name_to_gitdir(superproject, &sub.name), None)
        })?;
        let prefix = superproject.submodule_prefix.get().unwrap_or_default();
        subrepo.submodule_prefix.set(Some(leak([prefix, path, b"/"].concat())));
        Some(subrepo)
    }

    /// `repo_clear()` for a repository that is about to be set up again.
    pub fn clear(&self) {
        crate::refs::repo_release_ref_stores(self);
        for path in [
            &self.gitdir,
            &self.commondir,
            &self.prefix,
            &self.graft_file,
            &self.index_file,
            &self.worktree,
            &self.submodule_prefix,
            &self.ref_storage_payload,
            &self.object_storage_payload,
            &self.alternate_shallow_file,
            &self.repository_format_partial_clone,
        ] {
            path.set(None);
        }
        self.clear_settings();
        self.config_values.reset();
        self.config_clear();
        self.submodule_cache.clear();
        self.promisor_remote_config.take();
        self.remote_state.clear();
        self.objects.set(None);
        *self.index.borrow_mut() = None;
        self.hash_algo.set(None);
        self.compat_hash_algo.set(None);
        self.ref_storage_format.set(RefStorageFormat::default());
        self.object_storage_format.set(ObjectStorageFormat::default());
        self.bare_cfg.set(None);
        self.rerere_cache_enabled.set(None);
        self.trace2_repo_id.store(0, Relaxed);
        *self.hook_config_cache.borrow_mut() = None;
        for flag in [
            &self.worktree_initialized,
            &self.worktree_config_is_bogus,
            &self.disable_ref_updates,
            &self.commit_graph_disabled,
            &self.repository_format_worktree_config,
            &self.repository_format_relative_worktrees,
            &self.repository_format_precious_objects,
            &self.repository_format_submodule_path_cfg,
            &self.different_commondir,
            &self.initialized,
        ] {
            flag.set(false);
        }
        self.cached_paths.iter().for_each(|p| p.set(None));
    }

    /// `repo_hold_locked_index()`.
    pub fn hold_locked_index(&'static self, lock: &mut LockFile, flags: u32) -> i32 {
        lock.hold(self, self.index_file(), flags)
    }

    fn cached_path(&'static self, slot: usize, name: &str) -> &'static [u8] {
        let cell = &self.cached_paths[slot];
        if cell.get().is_none() {
            cell.set(Some(leak(crate::path::repo_git_path(self, name.as_bytes()))));
        }
        cell.get().unwrap_or_default()
    }

    pub fn set_hash_algo(&self, algo: HashAlgo) {
        self.hash_algo.set(Some(algo));
    }

    pub fn compat_hash_algo(&self) -> Option<HashAlgo> {
        self.compat_hash_algo.get()
    }

    pub fn set_compat_hash_algo(&self, algo: Option<HashAlgo>) {
        if let (Some(a), Some(b)) = (algo, self.hash_algo.get())
            && a == b
        {
            BUG!("hash_algo and compat_hash_algo match");
        }
        self.compat_hash_algo.set(algo);
    }

    pub fn set_ref_storage_format(&self, format: RefStorageFormat, payload: Option<&[u8]>) {
        self.ref_storage_format.set(format);
        self.ref_storage_payload.set(payload.map(leak));
    }

    pub fn set_object_storage_format(&self, format: ObjectStorageFormat, payload: Option<&[u8]>) {
        self.object_storage_format.set(format);
        self.object_storage_payload.set(payload.map(leak));
    }

    // Settings.

    /// `prepare_repo_settings()`; also gives access to the result.
    pub fn settings(&'static self) -> std::cell::Ref<'static, RepoSettings> {
        if !self.settings.borrow().initialized {
            // As upstream, this also forgets values that were set before.
            self.clear_settings();
            let s = self.read_settings();
            *self.settings.borrow_mut() = s;
        }
        self.settings.borrow()
    }

    /// Whether `prepare_repo_settings()` has run.
    pub fn settings_prepared(&self) -> bool {
        self.settings.borrow().initialized
    }

    pub fn settings_mut(&'static self) -> std::cell::RefMut<'static, RepoSettings> {
        drop(self.settings());
        self.settings.borrow_mut()
    }

    pub fn clear_settings(&self) {
        *self.settings.borrow_mut() = RepoSettings::default();
        *self.fsmonitor.borrow_mut() = None;
        self.warn_ambiguous_refs.set(None);
        self.big_file_threshold.set(0);
        self.shared_repository.set(None);
        self.hooks_path.set(None);
    }

    fn read_settings(&'static self) -> RepoSettings {
        if self.gitdir.get().is_none() {
            BUG!("Cannot add settings for uninitialized repository");
        }
        let flag = |key: &str, def: bool| self.config_get_bool(key).unwrap_or(def);
        let int = |key: &str, def: i32| self.config_get_int(key).unwrap_or(def);
        let mut s = RepoSettings { initialized: true, ..RepoSettings::default() };
        let manyfiles = flag("feature.manyfiles", false);
        let experimental = flag("feature.experimental", false);
        if experimental {
            s.fetch_negotiation_algorithm = FetchNegotiation::Skipping;
            s.pack_use_bitmap_boundary_traversal = true;
            s.pack_use_multi_pack_reuse = true;
            s.pack_use_path_walk = true;
        }
        if manyfiles {
            s.index_version = 4;
            s.index_skip_hash = true;
            s.core_untracked_cache = UntrackedCacheSetting::Write;
            s.pack_use_path_walk = true;
        }
        s.core_commit_graph = flag("core.commitgraph", true);
        s.commit_graph_generation_version = int("commitgraph.generationversion", 2);
        let read_changed_paths = flag("commitgraph.readchangedpaths", true);
        s.commit_graph_changed_paths_version =
            int("commitgraph.changedpathsversion", if read_changed_paths { -1 } else { 0 });
        s.gc_write_commit_graph = flag("gc.writecommitgraph", true);
        s.fetch_write_commit_graph = flag("fetch.writecommitgraph", false);
        s.pack_use_sparse = flag("pack.usesparse", true);
        // Upstream passes a fixed default here, overriding feature.*.
        s.pack_use_path_walk = flag("pack.usepathwalk", false);
        s.core_multi_pack_index = flag("core.multipackindex", true);
        s.sparse_index = flag("index.sparse", false);
        s.index_skip_hash = flag("index.skiphash", s.index_skip_hash);
        s.pack_read_reverse_index = flag("pack.readreverseindex", true);
        s.pack_use_bitmap_boundary_traversal =
            flag("pack.usebitmapboundarytraversal", s.pack_use_bitmap_boundary_traversal);
        s.read_replace_refs = flag("core.usereplacerefs", true);
        if git_env_bool("GIT_TEST_MULTI_PACK_INDEX", false) {
            s.core_multi_pack_index = true;
        }
        if let Some(v) = self.config_get_int("index.version") {
            s.index_version = v;
        }
        s.max_allowed_tree_depth = int("core.maxtreedepth", 2048);
        if let Some(v) = self.config_get_string_tmp("core.untrackedcache") {
            match git_parse_maybe_bool(Some(&v)) {
                Some(true) => s.core_untracked_cache = UntrackedCacheSetting::Write,
                Some(false) => s.core_untracked_cache = UntrackedCacheSetting::Remove,
                None => {}
            }
        }
        if let Some(v) = self.config_get_string_tmp("fetch.negotiationalgorithm") {
            s.fetch_negotiation_algorithm = match &v[..] {
                v if v.strcaseeq(b"skipping") => FetchNegotiation::Skipping,
                v if v.strcaseeq(b"noop") => FetchNegotiation::Noop,
                v if v.strcaseeq(b"consecutive") => FetchNegotiation::Consecutive,
                v if v.strcaseeq(b"default") => s.fetch_negotiation_algorithm,
                _ => die!("unknown fetch negotiation algorithm '{}'", b(&v)),
            };
        }
        s.command_requires_full_index = true;
        if let Some(v) = self.config_get_ulong("core.deltabasecachelimit") {
            s.delta_base_cache_limit = v as usize;
        }
        if let Some(v) = self.config_get_ulong("core.packedgitwindowsize") {
            // SAFETY: plain query.
            let pgsz_x2 = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize * 2;
            s.packed_git_window_size = (v as usize / pgsz_x2).max(1) * pgsz_x2;
        }
        if let Some(v) = self.config_get_ulong("core.packedgitlimit") {
            s.packed_git_limit = v as usize;
        }
        s
    }

    pub fn big_file_threshold(&'static self) -> u64 {
        if self.big_file_threshold.get() == 0 {
            let v = self.config_get_ulong("core.bigfilethreshold").unwrap_or(512 * 1024 * 1024);
            self.big_file_threshold.set(v);
        }
        self.big_file_threshold.get()
    }

    pub fn set_big_file_threshold(&self, value: u64) {
        self.big_file_threshold.set(value);
    }

    pub fn warn_ambiguous_refs(&'static self) -> bool {
        drop(self.settings());
        if let Some(v) = self.warn_ambiguous_refs.get() {
            return v;
        }
        let v = self.config_get_bool("core.warnambiguousrefs").unwrap_or(true);
        self.warn_ambiguous_refs.set(Some(v));
        v
    }

    pub fn hooks_path(&'static self) -> Option<&'static [u8]> {
        // As upstream, look again while the value is unset.
        if self.hooks_path.get().is_none() {
            self.hooks_path.set(self.config_get_pathname("core.hookspath").map(leak));
        }
        self.hooks_path.get()
    }

    pub fn shared_repository(&'static self) -> i32 {
        if let Some(v) = self.shared_repository.get() {
            return v;
        }
        let var = "core.sharedrepository";
        let v = self.config_get_value(var).map_or(PERM_UMASK, |v| git_config_perm(var.as_bytes(), v.as_deref()));
        self.shared_repository.set(Some(v));
        v
    }

    pub fn set_shared_repository(&self, value: i32) {
        self.shared_repository.set(Some(value));
    }

    pub fn reset_shared_repository(&self) {
        self.shared_repository.set(None);
    }
}

pub const PERM_UMASK: i32 = 0;
pub const OLD_PERM_GROUP: i32 = 1;
pub const OLD_PERM_EVERYBODY: i32 = 2;
pub const PERM_GROUP: i32 = 0o660;
pub const PERM_EVERYBODY: i32 = 0o664;

/// `REPO_GIT_PATH_FUNC()`: memoized paths below the git directory.
macro_rules! git_path_funcs {
    ($($slot:literal $func:ident $name:literal,)*) => {
        $(pub fn $func(r: &'static Repository) -> &'static [u8] {
            r.cached_path($slot, $name)
        })*
    };
}
git_path_funcs! {
    0 git_path_squash_msg "SQUASH_MSG",
    1 git_path_merge_msg "MERGE_MSG",
    2 git_path_merge_rr "MERGE_RR",
    3 git_path_merge_mode "MERGE_MODE",
    4 git_path_merge_head "MERGE_HEAD",
    5 git_path_fetch_head "FETCH_HEAD",
    6 git_path_shallow "shallow",
    7 git_path_merge_labels "MERGE_LABELS",
}
