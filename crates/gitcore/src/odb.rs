//! The object database. Ported from odb.c.
//!
//! Objects are stored in an [`OdbSource`]. All state is behind `Cell`s and may
//! be used by one thread at a time; see [`obj_read_lock`] for how several
//! threads can read objects.

pub mod source;
pub mod source_files;
pub mod source_inmemory;
pub mod source_loose;
pub mod source_packed;
pub mod streaming;
pub mod transaction;

use crate::environment::{LOCAL_REPO_ENV, fspatheq};
use crate::hash::ObjectId;
use crate::hex::get_oid_hex;
use crate::list_objects_filter_options::ListObjectsFilterOptions;
use crate::object::ObjectType;
use crate::object_file::hash_object_file;
use crate::object_file_convert::{convert_object_file, repo_oid_to_algop};
use crate::oid_array::OidArray;
use crate::oidmap::OidMap;
use crate::oidtree::OidPrefix;
use crate::replace_object::lookup_replace_object;
use crate::repository::{ObjectStorageFormat, Repository, leak};
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::usage::b;
use crate::wrapper::access;
use source::OdbSource;
use source_files::OdbFilesDir;
use source_inmemory::OdbSourceInmemory;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use streaming::OdbStream;
use transaction::OdbTransaction;

impl ObjectStorageFormat {
    pub fn by_name(name: &[u8]) -> Option<ObjectStorageFormat> {
        (name == b"files").then_some(ObjectStorageFormat::Files)
    }

    pub fn name(self) -> &'static str {
        match self {
            ObjectStorageFormat::Unknown => "unknown",
            ObjectStorageFormat::Files => "files",
        }
    }

    /// Splits `<format>[://<payload>]`; the format is `Unknown` if there is
    /// no such format.
    pub fn by_uri(uri: &[u8]) -> (ObjectStorageFormat, Option<Vec<u8>>) {
        let (name, payload) = split_uri(uri);
        // Unlike for references, an empty payload counts as none.
        (Self::by_name(name).unwrap_or_default(), payload.filter(|p| !p.is_empty()).map(<[u8]>::to_vec))
    }
}

pub(crate) fn split_uri(uri: &[u8]) -> (&[u8], Option<&[u8]>) {
    match uri.windows(3).position(|w| w == b"://") {
        Some(i) => (&uri[..i], Some(&uri[i + 3..])),
        None => (uri, None),
    }
}

/// `struct object_database`
pub struct Odb {
    pub repo: &'static Repository,
    source: Cell<Option<&'static dyn OdbSource>>,
    /// Only one transaction may be pending at a time.
    pub(crate) transaction: RefCell<Option<Rc<dyn OdbTransaction>>>,
    /// Objects that should be substituted by other objects; `None` until the
    /// replace references have been read.
    pub(crate) replace_map: RefCell<Option<OidMap<ObjectId>>>,
    /// A small number of objects that can be read without being stored.
    inmemory_objects: Cell<Option<&'static OdbSourceInmemory>>,
    /// The cached result of [`Odb::count_objects`] and its flags.
    object_count: Cell<Option<(u64, u32)>>,
    pub(crate) commit_graph: RefCell<Option<Rc<crate::commit_graph::CommitGraph>>>,
    /// If loading has been attempted.
    pub(crate) commit_graph_attempted: Cell<bool>,
}

/// Honor `GIT_OBJECT_DIRECTORY` and `GIT_ALTERNATE_OBJECT_DIRECTORIES`.
pub const ODB_NEW_HONOR_ENV: u32 = 1 << 0;

/// Flush caches, reload alternates and then re-prepare each object source so
/// that new objects may become accessible.
pub const ODB_PREPARE_FLUSH_CACHES: u32 = 1 << 0;

/// Invoke `lookup_replace_object()` on the given hash.
pub const OBJECT_INFO_LOOKUP_REPLACE: u32 = 1 << 0;
/// Do not reprepare object sources when the first lookup has failed.
pub const OBJECT_INFO_QUICK: u32 = 1 << 1;
/// Do not attempt to fetch the object if missing.
pub const OBJECT_INFO_SKIP_FETCH_OBJECT: u32 = 1 << 2;
/// Die if object corruption (not just an object being missing) was detected.
pub const OBJECT_INFO_DIE_IF_CORRUPT: u32 = 1 << 3;
/// For bulk prefetching of missing blobs in a partial clone.
pub const OBJECT_INFO_FOR_PREFETCH: u32 = OBJECT_INFO_SKIP_FETCH_OBJECT | OBJECT_INFO_QUICK;

/// Retry packed storage after checking packed and loose storage.
pub const ODB_HAS_OBJECT_RECHECK_PACKED: u32 = 1 << 0;
/// Allow fetching the object in case the repository has a promisor remote.
pub const ODB_HAS_OBJECT_FETCH_PROMISOR: u32 = 1 << 1;

/// Iterate only over local objects, not alternates.
pub const ODB_FOR_EACH_OBJECT_LOCAL_ONLY: u32 = 1 << 0;
/// Only iterate over packs obtained from the promisor remote.
pub const ODB_FOR_EACH_OBJECT_PROMISOR_ONLY: u32 = 1 << 1;
/// Visit objects within a pack in packfile order rather than .idx order.
pub const ODB_FOR_EACH_OBJECT_PACK_ORDER: u32 = 1 << 2;
/// Only iterate over packs that are not marked as kept in-core.
pub const ODB_FOR_EACH_OBJECT_SKIP_IN_CORE_KEPT_PACKS: u32 = 1 << 3;
/// Only iterate over packs that do not have .keep files.
pub const ODB_FOR_EACH_OBJECT_SKIP_ON_DISK_KEPT_PACKS: u32 = 1 << 4;

/// Allow the number of objects to be approximated.
pub const ODB_COUNT_OBJECTS_APPROXIMATE: u32 = 1 << 0;

/// Write the object instead of only computing its name.
pub const ODB_WRITE_OBJECT_PERSIST: u32 = 1 << 0;
/// Do not print an error in case something goes wrong.
pub const ODB_WRITE_OBJECT_SILENT: u32 = 1 << 1;

/// Check all sources and the contents of their optimized formats.
pub const ODB_FSCK_FULL: u32 = 1 << 0;
/// Display a progress meter, if sensible.
pub const ODB_FSCK_PROGRESS: u32 = 1 << 1;
/// Be extra verbose when checking the database.
pub const ODB_FSCK_VERBOSE: u32 = 1 << 2;

/// Enable verbose logging and progress reporting.
pub const ODB_OPTIMIZE_VERBOSE: u32 = 1 << 0;
/// Perform auto-maintenance, only optimizing objects as required.
pub const ODB_OPTIMIZE_AUTO: u32 = 1 << 1;
/// Recompute existing deltas.
pub const ODB_OPTIMIZE_NO_REUSE_DELTAS: u32 = 1 << 2;

/// Set in [`ObjectInfo::want`] to ask for the field of the same name.
pub const WANT_TYPE: u32 = 1 << 0;
pub const WANT_SIZE: u32 = 1 << 1;
pub const WANT_DISK_SIZE: u32 = 1 << 2;
pub const WANT_DELTA_BASE: u32 = 1 << 3;
pub const WANT_CONTENT: u32 = 1 << 4;
pub const WANT_MTIME: u32 = 1 << 5;
pub const WANT_SOURCE: u32 = 1 << 6;

/// `struct object_info`: C passes pointers to what it wants to know; here
/// `want` selects the fields that a successful lookup must fill. Other fields
/// may be filled as well.
#[derive(Default, Clone)]
pub struct ObjectInfo {
    pub want: u32,
    /// `None` until filled.
    pub type_: ObjectType,
    /// The inflated size in bytes.
    pub size: usize,
    /// The size as stored on disk.
    pub disk_size: i64,
    /// The null name if the object is not stored as a delta.
    pub delta_base_oid: Option<ObjectId>,
    pub content: Option<Vec<u8>>,
    /// Ambiguous if the object exists multiple times.
    pub mtime: i64,
    pub source: Option<SourceInfo>,
    /// Set by the object-info protocol if the remote does not know the object.
    pub unrecognized: bool,
}

impl ObjectInfo {
    pub fn new(want: u32) -> ObjectInfo {
        ObjectInfo { want, ..Default::default() }
    }

    pub fn wants(&self, what: u32) -> bool {
        self.want & what != 0
    }

    /// An empty result for the same request.
    pub fn fresh(&self) -> ObjectInfo {
        ObjectInfo::new(self.want)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PackedObjectType {
    Unknown,
    Full,
    OfsDelta,
    RefDelta,
}

/// `struct odb_source_info`: where an object was found.
#[derive(Clone, Copy)]
pub struct SourceInfo {
    pub source: &'static dyn OdbSource,
    /// The pack, offset and kind of entry, for a packed object.
    pub packed: Option<(&'static crate::packfile::PackedGit, i64, PackedObjectType)>,
}

/// The errors of `enum odb_read_status`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReadError {
    Error,
    NotFound,
}

/// Called with the name and, if requested, the info of each object; a nonzero
/// result stops the iteration and becomes its result.
pub type ForEachObjectCb<'a> = dyn FnMut(&ObjectId, Option<&mut ObjectInfo>) -> i32 + 'a;

/// `struct odb_for_each_object_options`
#[derive(Default, Clone, Copy)]
pub struct ForEachObjectOptions<'a> {
    pub flags: u32,
    /// Only objects whose names match.
    pub prefix: Option<OidPrefix>,
    /// Optional object filter that allows backends to skip yielding
    /// objects that are excluded by the filter as an optimization. The
    /// filter is a best-effort hint: backends may use it to skip
    /// excluded objects (e.g. by consulting a reachability bitmap), but
    /// are also free to ignore it entirely and yield every object. As a
    /// consequence, callers must re-apply the filter on yielded objects
    /// if they require strict filtering semantics.
    pub filter: Option<&'a ListObjectsFilterOptions>,
}

/// Called with the contents of each object, or `None` for a large blob that has
/// already been checked. Nonzero reports an error.
pub type FsckObjectCb<'a> = dyn FnMut(&ObjectId, ObjectType, usize, Option<Vec<u8>>) -> i32 + 'a;

/// `struct odb_fsck_options`
pub struct FsckOptions<'a> {
    pub flags: u32,
    pub object_cb: &'a mut FsckObjectCb<'a>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OptimizeStrategy {
    Incremental,
    Geometric,
}

/// `struct odb_optimize_options`
#[derive(Clone, Debug)]
pub struct OptimizeOptions {
    pub strategy: OptimizeStrategy,
    pub flags: u32,
    pub prune_expire: Option<Vec<u8>>,
    pub expire_to: Option<Vec<u8>>,
    pub depth: i32,
    pub window: i32,
    /// `None` leaves the decision to `gc.bigPackThreshold`.
    pub keep_largest_pack: Option<bool>,
    pub cruft_packs: bool,
    pub max_cruft_size: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PackProgress {
    #[default]
    None,
    /// Only while computing the pack.
    Standard,
    /// Also while writing the pack.
    Verbose,
}

/// `struct odb_generate_pack_options`
#[derive(Clone, Debug)]
pub struct GeneratePackOptions {
    /// Tips of the object graph that shall be packed.
    pub wants: OidArray,
    /// Objects reachable from these are already available to the consumer.
    pub haves: OidArray,
    /// If not empty, replaces the shallow information of the repository.
    pub shallows: OidArray,
    pub filter_spec: Option<Vec<u8>>,
    pub uri_protocols: Vec<Vec<u8>>,
    /// Executed instead of the internal machinery.
    pub pack_objects_hook: Option<Vec<u8>>,
    /// Where to write the pack: -1 for a new pipe, 0 for standard output, or a
    /// descriptor, which is consumed.
    pub pack_fd: i32,
    /// The same for progress output, with 0 meaning standard error.
    pub progress_fd: i32,
    pub progress: PackProgress,
    pub thin: bool,
    pub ofs_delta: bool,
    pub include_tag: bool,
    pub shallow: bool,
    pub missing_allow_promisor: bool,
    pub disable_bitmaps: bool,
}

impl Default for GeneratePackOptions {
    fn default() -> Self {
        GeneratePackOptions {
            wants: OidArray::default(),
            haves: OidArray::default(),
            shallows: OidArray::default(),
            filter_spec: None,
            uri_protocols: Vec::new(),
            pack_objects_hook: None,
            pack_fd: -1,
            progress_fd: 0,
            progress: PackProgress::None,
            thin: false,
            ofs_delta: false,
            include_tag: false,
            shallow: false,
            missing_allow_promisor: false,
            disable_bitmaps: false,
        }
    }
}

/// `struct odb_pack_generator`: a pack that is being generated.
pub struct PackGenerator {
    /// Where to read the pack and the progress from if they go to a pipe, or -1.
    /// The caller closes them.
    pub out: i32,
    pub err: i32,
    pub(crate) finish: Box<dyn FnOnce() -> i32>,
}

impl PackGenerator {
    /// `odb_pack_generator_finish()`: waits for the completion.
    pub fn finish(self) -> i32 {
        (self.finish)()
    }
}

// The object read lock.

static OBJ_READ_USE_LOCK: AtomicBool = AtomicBool::new(false);

struct RecursiveMutex(std::cell::UnsafeCell<std::mem::MaybeUninit<libc::pthread_mutex_t>>);
// SAFETY: a pthread mutex may be used by all threads.
unsafe impl Sync for RecursiveMutex {}
// SAFETY: it is only moved before its initialization.
unsafe impl Send for RecursiveMutex {}

fn obj_read_mutex() -> *mut libc::pthread_mutex_t {
    static MUTEX: OnceLock<&'static RecursiveMutex> = OnceLock::new();
    let m = MUTEX.get_or_init(|| {
        let m: &'static RecursiveMutex =
            Box::leak(Box::new(RecursiveMutex(std::cell::UnsafeCell::new(std::mem::MaybeUninit::uninit()))));
        let mut attr = std::mem::MaybeUninit::uninit();
        // SAFETY: the mutex is uninitialized at its final address. As in init_recursive_mutex(),
        // only use and destroy the attributes after successful initialization.
        let ret = unsafe {
            let mut ret = libc::pthread_mutexattr_init(attr.as_mut_ptr());
            if ret == 0 {
                ret = libc::pthread_mutexattr_settype(attr.as_mut_ptr(), libc::PTHREAD_MUTEX_RECURSIVE);
                if ret == 0 {
                    ret = libc::pthread_mutex_init(m.0.get().cast(), attr.as_ptr());
                }
                libc::pthread_mutexattr_destroy(attr.as_mut_ptr());
            }
            ret
        };
        if ret != 0 {
            die!("unable to initialize the object read lock");
        }
        m
    });
    m.0.get().cast()
}

/// `enable_obj_read_lock()`: call before starting threads that read objects.
pub fn enable_obj_read_lock() {
    obj_read_mutex();
    OBJ_READ_USE_LOCK.store(true, SeqCst);
}

pub fn disable_obj_read_lock() {
    OBJ_READ_USE_LOCK.store(false, SeqCst);
}

/// Protects the object database while several threads read objects. The lock is
/// recursive. The reading functions release it while they inflate data, so no
/// `RefCell` borrow and no partial update may be alive at that point. Nothing
/// below [`Odb::read_object_info`] may use `the_repository()`, which is bound
/// to the main thread; use [`Odb::repo`].
pub fn obj_read_lock() {
    if OBJ_READ_USE_LOCK.load(SeqCst) {
        // SAFETY: the mutex is initialized.
        unsafe { libc::pthread_mutex_lock(obj_read_mutex()) };
    }
}

pub fn obj_read_unlock() {
    if OBJ_READ_USE_LOCK.load(SeqCst) {
        // SAFETY: the mutex is initialized and held by this thread.
        unsafe { libc::pthread_mutex_unlock(obj_read_mutex()) };
    }
}

/// `odb_new()`
pub fn odb_new(repo: &'static Repository, flags: u32) -> &'static Odb {
    let odb: &'static Odb = Box::leak(Box::new(Odb {
        repo,
        source: Cell::new(None),
        transaction: RefCell::new(None),
        replace_map: RefCell::new(None),
        inmemory_objects: Cell::new(None),
        object_count: Cell::new(None),
        commit_graph: RefCell::new(None),
        commit_graph_attempted: Cell::new(false),
    }));
    odb.source.set(Some(source::odb_source_new(
        odb,
        repo.object_storage_format.get(),
        repo.object_storage_payload.get(),
        flags,
    )));
    odb.inmemory_objects.set(Some(OdbSourceInmemory::new(odb)));
    odb
}

/// Most significant bit set in `val`.
fn msb(val: u64) -> u32 {
    val.checked_ilog2().unwrap_or(0)
}

pub const FALLBACK_DEFAULT_ABBREV: u32 = 7;

impl Odb {
    pub fn source(&self) -> &'static dyn OdbSource {
        self.source.get().expect("set by odb_new()")
    }

    /// The directory of the primary source; `repo_get_object_directory()`.
    pub fn source_path(&self) -> &'static [u8] {
        self.source().base().path()
    }

    fn inmemory(&self) -> &'static OdbSourceInmemory {
        self.inmemory_objects.get().expect("set by odb_new()")
    }

    /// `odb_mkstemp()`: returns the descriptor and the path.
    pub fn mkstemp(&'static self, pattern: &str) -> (i32, Vec<u8>) {
        // we let the umask do its job, don't try to be more
        // restrictive except to remove write permission.
        let mode = 0o444;
        let template = crate::path::repo_git_path(self.repo, xstrfmt!("objects/{}", pattern));
        let mut path = template.clone();
        let fd = crate::wrapper::git_mkstemps_mode(&mut path, 0, mode);
        if fd >= 0 {
            return (fd, path);
        }
        // slow path
        path = template;
        let _ = crate::path::safe_create_leading_directories(Some(self.repo), &path);
        let fd = crate::wrapper::xmkstemp_mode(&mut path, mode);
        (fd, path)
    }

    /// `odb_for_each_alternate()`
    pub fn for_each_alternate(&self, mut cb: impl FnMut(&'static OdbFilesDir) -> i32) -> i32 {
        self.source().files().dirs().into_iter().skip(1).map(&mut cb).find(|&r| r != 0).unwrap_or(0)
    }

    /// `odb_has_alternates()`
    pub fn has_alternates(&self) -> bool {
        self.source().as_files().is_some_and(|f| f.dirs().len() > 1)
    }

    /// `odb_for_each_alternate_ref()`
    pub fn for_each_alternate_ref(&'static self, cb: &mut dyn FnMut(&ObjectId)) {
        self.for_each_alternate(|dir| {
            self.refs_from_alternate(dir, cb);
            0
        });
    }

    fn refs_from_alternate(&'static self, alternate: &OdbFilesDir, cb: &mut dyn FnMut(&ObjectId)) {
        let Some(path) = crate::abspath::realpath_gently(alternate.abspath()) else { return };
        let Some(path) = path.strip_suffix(b"/objects") else { return };
        // Is this a git repository with refs?
        if !crate::abspath::is_directory(&xstrfmt!("{}/refs", b(path))) {
            return;
        }
        // A shallow or grafted repository may lack the history behind its refs.
        if access(&xstrfmt!("{}/shallow", b(path)), libc::F_OK) == 0
            || access(&xstrfmt!("{}/info/grafts", b(path)), libc::F_OK) == 0
        {
            return;
        }
        // Our own repository is not a source of alternate refs.
        if crate::abspath::realpath_gently(self.repo.common_dir()).is_some_and(|own| fspatheq(path, &own)) {
            return;
        }
        self.read_alternate_refs(path, cb);
    }

    fn read_alternate_refs(&'static self, path: &[u8], cb: &mut dyn FnMut(&ObjectId)) {
        let mut cmd = ChildProcess::new();
        if let Some(command) = self.repo.config_get_string("core.alternateRefsCommand") {
            cmd.use_shell = true;
            cmd.args.push(command);
            cmd.args.push(path.to_vec());
        } else {
            cmd.git_cmd = true;
            cmd.args.push(xstrfmt!("--git-dir={}", b(path)));
            cmd.args.push(b"for-each-ref".to_vec());
            cmd.args.push(b"--format=%(objectname)".to_vec());
            if let Some(prefixes) = self.repo.config_get_string("core.alternateRefsPrefixes") {
                cmd.args.push(b"--".to_vec());
                let words = prefixes.split(|c| crate::ctype::isspace(*c)).filter(|w| !w.is_empty());
                cmd.args.extend(words.map(<[u8]>::to_vec));
            }
        }
        cmd.env.extend(LOCAL_REPO_ENV.iter().map(|v| v.as_bytes().to_vec()));
        cmd.out = -1;
        if start_command(&mut cmd) != 0 {
            return;
        }
        let mut fh = crate::stdio::Stream::from_fd(cmd.out);
        let mut line = Vec::new();
        while crate::strbuf::getdelim(&mut line, &mut fh, b'\n') {
            match crate::hex::parse_oid_hex(&line, self.repo.hash_algo()) {
                Some((oid, b"")) => cb(&oid),
                _ => {
                    warning!("invalid line while parsing alternate refs: {}", b(&line));
                    break;
                }
            }
        }
        fh.close();
        finish_command(&mut cmd);
    }

    fn do_read_object_info(
        &'static self,
        oid: &ObjectId,
        mut oi: Option<&mut ObjectInfo>,
        flags: u32,
    ) -> Result<(), ReadError> {
        let mut corrupt_err = Vec::new();
        let real = if flags & OBJECT_INFO_LOOKUP_REPLACE != 0 { lookup_replace_object(self.repo, oid) } else { *oid };
        if real.is_null() {
            return Err(ReadError::Error);
        }
        if self.inmemory().read_object_info(oid, oi.as_deref_mut(), flags, None).is_ok() {
            return Ok(());
        }

        let source = self.source();
        let mut ret = source.read_object_info(&real, oi.as_deref_mut(), flags, Some(&mut corrupt_err));
        if ret == Err(ReadError::NotFound)
            && self.repo.fetch_if_missing.get()
            && flags & OBJECT_INFO_SKIP_FETCH_OBJECT == 0
            && crate::promisor_remote::repo_has_promisor_remote(self.repo)
        {
            // Try to fetch the missing object from a promisor remote.
            crate::promisor_remote::promisor_remote_get_direct(self.repo, &[real]);
            ret = source.read_object_info(&real, oi, flags, Some(&mut corrupt_err));
        }

        if let Err(err) = ret
            && flags & OBJECT_INFO_DIE_IF_CORRUPT != 0
        {
            if flags & OBJECT_INFO_LOOKUP_REPLACE != 0 && real != *oid {
                die!("replacement {} not found for {}", real, oid);
            }
            if err != ReadError::NotFound {
                if !corrupt_err.is_empty() {
                    die!("{}", b(&corrupt_err));
                }
                die!("object {} is corrupt", real);
            }
        }
        ret
    }

    /// `oid_object_info_convert()`: reads an object by its name in the
    /// compatibility hash algorithm.
    fn read_object_info_convert(
        &'static self,
        input_oid: &ObjectId,
        input_oi: Option<&mut ObjectInfo>,
        flags: u32,
    ) -> Result<(), ReadError> {
        let r = self.repo;
        let input_algo = input_oid.algo();
        let do_die = flags & OBJECT_INFO_DIE_IF_CORRUPT != 0;
        let Some(oid) = repo_oid_to_algop(r, input_oid, r.hash_algo()) else {
            if do_die {
                die!("missing mapping of {} to {}", input_oid, r.hash_algo().name());
            }
            return Err(ReadError::Error);
        };
        let Some(input_oi) = input_oi else {
            return self.read_object_info(&oid, None, flags).map_err(|_| ReadError::Error);
        };

        // Will the attributes differ when converted?
        let mut oi = input_oi.fresh();
        if oi.wants(WANT_SIZE | WANT_CONTENT) {
            oi.want |= WANT_TYPE | WANT_SIZE | WANT_CONTENT;
        }
        self.read_object_info(&oid, Some(&mut oi), flags).map_err(|_| ReadError::Error)?;
        if oi.wants(WANT_CONTENT) && oi.type_ != ObjectType::Blob {
            let content = oi.content.take().unwrap_or_default();
            let converted = convert_object_file(r, r.hash_algo(), input_algo, &content, oi.type_, !do_die);
            let converted = converted.ok_or(ReadError::Error)?;
            oi.size = converted.len();
            oi.content = Some(converted);
        }
        if input_oi.wants(WANT_DELTA_BASE)
            && let Some(base) = &oi.delta_base_oid
        {
            let Some(converted) = repo_oid_to_algop(r, base, input_algo) else {
                if do_die {
                    die!("missing mapping of {} to {}", base, input_algo.name());
                }
                return Err(ReadError::Error);
            };
            oi.delta_base_oid = Some(converted);
        }
        oi.want = input_oi.want;
        if !oi.wants(WANT_CONTENT) {
            oi.content = None;
        }
        *input_oi = oi;
        Ok(())
    }

    /// `odb_read_object_info_extended()`
    pub fn read_object_info(
        &'static self,
        oid: &ObjectId,
        oi: Option<&mut ObjectInfo>,
        flags: u32,
    ) -> Result<(), ReadError> {
        if self.repo.hash_algo() != oid.algo() {
            return self.read_object_info_convert(oid, oi, flags);
        }
        obj_read_lock();
        let ret = self.do_read_object_info(oid, oi, flags);
        obj_read_unlock();
        ret
    }

    /// `odb_read_object_info()`: the type and size.
    pub fn object_info(&'static self, oid: &ObjectId) -> Option<(ObjectType, usize)> {
        let mut oi = ObjectInfo::new(WANT_TYPE | WANT_SIZE);
        self.read_object_info(oid, Some(&mut oi), OBJECT_INFO_LOOKUP_REPLACE).ok()?;
        Some((oi.type_, oi.size))
    }

    /// `odb_read_object_info()` without a size, which may be cheaper.
    pub fn object_type(&'static self, oid: &ObjectId) -> Option<ObjectType> {
        let mut oi = ObjectInfo::new(WANT_TYPE);
        self.read_object_info(oid, Some(&mut oi), OBJECT_INFO_LOOKUP_REPLACE).ok()?;
        Some(oi.type_)
    }

    /// `odb_pretend_object()`: makes an object readable without storing it.
    pub fn pretend_object(&'static self, buf: &[u8], ty: ObjectType) -> ObjectId {
        let oid = hash_object_file(self.repo.hash_algo(), buf, ty);
        if !self.has_object(&oid, 0) {
            self.inmemory().write_object(buf, ty, &oid, None, None, 0);
        }
        oid
    }

    /// `odb_read_object()`: `None` if the object does not exist; dies if it is
    /// corrupt.
    pub fn read_object(&'static self, oid: &ObjectId) -> Option<(ObjectType, Vec<u8>)> {
        let mut oi = ObjectInfo::new(WANT_TYPE | WANT_SIZE | WANT_CONTENT);
        self.read_object_info(oid, Some(&mut oi), OBJECT_INFO_DIE_IF_CORRUPT | OBJECT_INFO_LOOKUP_REPLACE).ok()?;
        Some((oi.type_, oi.content.expect("requested")))
    }

    /// `odb_read_object_peeled()`: follows tags, and commits to their tree.
    pub fn read_object_peeled(&'static self, oid: &ObjectId, required: ObjectType) -> Option<(ObjectId, Vec<u8>)> {
        let mut actual = *oid;
        loop {
            let (ty, buffer) = self.read_object(&actual)?;
            if ty == required {
                return Some((actual, buffer));
            }
            // Handle references
            let prefix: &[u8] = match ty {
                ObjectType::Commit => b"tree ",
                ObjectType::Tag => b"object ",
                _ => return None,
            };
            actual = get_oid_hex(buffer.strip_prefix(prefix)?, self.repo.hash_algo())?;
        }
    }

    /// `odb_has_object()`: does not fetch missing objects by default.
    pub fn has_object(&'static self, oid: &ObjectId, flags: u32) -> bool {
        if !crate::setup::have_repository() {
            return false;
        }
        let mut info_flags = 0;
        if flags & ODB_HAS_OBJECT_RECHECK_PACKED == 0 {
            info_flags |= OBJECT_INFO_QUICK;
        }
        if flags & ODB_HAS_OBJECT_FETCH_PROMISOR == 0 {
            info_flags |= OBJECT_INFO_SKIP_FETCH_OBJECT;
        }
        self.read_object_info(oid, None, info_flags).is_ok()
    }

    /// `odb_freshen_object()`
    pub fn freshen_object(&self, oid: &ObjectId) -> bool {
        self.source().freshen_object(oid, None)
    }

    /// `odb_for_each_object_ext()`
    pub fn for_each_object(
        &self,
        request: Option<&ObjectInfo>,
        opts: &ForEachObjectOptions<'_>,
        cb: &mut ForEachObjectCb<'_>,
    ) -> i32 {
        self.source().for_each_object(request, cb, opts)
    }

    /// `odb_count_objects()`
    pub fn count_objects(&self, flags: u32) -> Option<u64> {
        if let Some((count, f)) = self.object_count.get()
            && f == flags
        {
            return Some(count);
        }
        let count = self.source().count_objects(flags)?;
        self.object_count.set(Some((count, flags)));
        Some(count)
    }

    /// `odb_find_abbrev_len()`: how many digits make the name unique, but at
    /// least `min_len`, or a sensible default if that is `None`.
    pub fn find_abbrev_len(&self, oid: &ObjectId, min_len: Option<u32>) -> Option<u32> {
        let hexsz = oid.algo().hexsz() as u32;
        let len = min_len.unwrap_or_else(|| {
            let count = self.count_objects(ODB_COUNT_OBJECTS_APPROXIMATE).unwrap_or(0);
            // Add one because the MSB only tells us the highest bit set,
            // not including the value of all the _other_ bits (so "15"
            // is only one off of 2^4, but the MSB is the 3rd bit.
            let len = msb(count) + 1;
            // We now know we have on the order of 2^len objects, which
            // expects a collision at 2^(len/2). But we also care about hex
            // chars, not bits, and there are 4 bits per hex. So all
            // together we need to divide by 2 and round up.
            //
            // For very small repos, we stick with our regular fallback.
            len.div_ceil(2).max(FALLBACK_DEFAULT_ABBREV)
        });
        if len >= hexsz || len == 0 {
            return Some(hexsz);
        }
        self.source().find_abbrev_len(oid, len)
    }

    /// `odb_assert_oid_type()`
    pub fn assert_oid_type(&'static self, oid: &ObjectId, expect: ObjectType) {
        match self.object_type(oid) {
            None => die!("{} is not a valid object", oid),
            Some(ty) if ty != expect => die!("{} is not a valid '{}' object", oid, expect.name()),
            Some(_) => {}
        }
    }

    /// `odb_write_object()`: the name of the stored object, or `None` after
    /// reporting an error.
    pub fn write_object(&'static self, buf: &[u8], ty: ObjectType) -> Option<ObjectId> {
        self.write_object_ext(buf, ty, None, 0)
    }

    /// `odb_write_object_ext()`
    pub fn write_object_ext(
        &'static self,
        buf: &[u8],
        ty: ObjectType,
        compat_oid: Option<&ObjectId>,
        flags: u32,
    ) -> Option<ObjectId> {
        let algo = self.repo.hash_algo();
        let oid = hash_object_file(algo, buf, ty);
        // We can skip the write in case we already have the object available.
        // In that case, we only freshen its mtime.
        if self.freshen_object(&oid) {
            return Some(oid);
        }
        let compat_oid = self.repo.compat_hash_algo().map(|compat| match compat_oid {
            Some(oid) => *oid,
            None if ty == ObjectType::Blob => hash_object_file(compat, buf, ty),
            None => {
                let converted = convert_object_file(self.repo, algo, compat, buf, ty, false).unwrap_or_default();
                hash_object_file(compat, &converted, ty)
            }
        });
        (self.source().write_object(buf, ty, &oid, compat_oid.as_ref(), None, flags) == 0).then_some(oid)
    }

    /// `odb_write_object_stream()`
    pub fn write_object_stream(&self, stream: &mut OdbStream) -> Option<ObjectId> {
        self.source().write_object_stream(stream)
    }

    pub fn optimize(&self, opts: &OptimizeOptions) -> i32 {
        self.source().optimize(opts)
    }

    pub fn optimize_required(&self, opts: &OptimizeOptions) -> bool {
        self.source().optimize_required(opts)
    }

    /// `odb_generate_pack()`
    pub fn generate_pack(&self, opts: &GeneratePackOptions) -> Option<PackGenerator> {
        self.source().generate_pack(opts)
    }

    /// `odb_close()`: the database can still be used, but reopens its files.
    pub fn close(&self) {
        self.source().close();
        crate::commit_graph::commit_graph_close(self);
    }

    /// `odb_prepare()`
    pub fn prepare(&self, flags: u32) {
        obj_read_lock();
        if flags & ODB_PREPARE_FLUSH_CACHES != 0 {
            self.object_count.set(None);
        }
        self.source().prepare(flags);
        obj_read_unlock();
    }

    /// `odb_reprepare()`
    pub fn reprepare(&self) {
        self.prepare(ODB_PREPARE_FLUSH_CACHES);
    }

    /// `odb_fsck()`
    pub fn fsck(&self, opts: &mut FsckOptions<'_>) -> i32 {
        self.source().fsck(opts)
    }
}

impl Repository {
    /// Closes packs before another process may remove them.
    pub fn close_object_files(&self) {
        if let Some(odb) = self.objects.get() {
            odb.close();
        }
    }
}

/// `compute_alternate_path()`: the git directory of a reference repository.
pub fn compute_alternate_path(path: &[u8]) -> Result<Vec<u8>, Vec<u8>> {
    use crate::abspath::is_directory;
    let Some(mut ref_git) = crate::abspath::realpath_gently(path) else {
        return Err(xstrfmt!(_("path '{}' does not exist"), b(path)));
    };
    let repo =
        crate::setup::read_gitfile(&ref_git).or_else(|| crate::setup::read_gitfile(&xstrfmt!("{}/.git", b(&ref_git))));
    if let Some(repo) = repo {
        ref_git = repo;
        if !is_directory(&xstrfmt!("{}/objects", b(&ref_git))) {
            return Err(not_local(path, &ref_git));
        }
    } else if is_directory(&xstrfmt!("{}/.git/objects", b(&ref_git))) {
        ref_git.extend_from_slice(b"/.git");
    } else if !is_directory(&xstrfmt!("{}/objects", b(&ref_git))) {
        return Err(not_local(path, &ref_git));
    }
    if access(&xstrfmt!("{}/shallow", b(&ref_git)), libc::F_OK) == 0 {
        return Err(xstrfmt!(_("reference repository '{}' is shallow"), b(path)));
    }
    if access(&xstrfmt!("{}/info/grafts", b(&ref_git)), libc::F_OK) == 0 {
        return Err(xstrfmt!(_("reference repository '{}' is grafted"), b(path)));
    }
    Ok(ref_git)
}

fn not_local(path: &[u8], ref_git: &[u8]) -> Vec<u8> {
    if crate::setup::get_common_dir(ref_git).1 {
        return xstrfmt!(_("reference repository '{}' as a linked checkout is not supported yet."), b(path));
    }
    xstrfmt!(_("reference repository '{}' is not a local repository."), b(path))
}

/// A path that is adjusted when the current directory changes.
pub(crate) struct SourcePath(Cell<&'static [u8]>);

impl SourcePath {
    pub(crate) fn new(path: &[u8]) -> SourcePath {
        SourcePath(Cell::new(leak(path.to_vec())))
    }

    pub(crate) fn get(&self) -> &'static [u8] {
        self.0.get()
    }

    /// Registers for `chdir_notify()` if the path is relative.
    pub(crate) fn track(&'static self) {
        if !crate::abspath::is_absolute_path(self.get()) {
            crate::chdir_notify::register(|old, new| {
                self.0.set(leak(crate::chdir_notify::reparent_relative_path(old, new, self.get())));
            });
        }
    }
}
