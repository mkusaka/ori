//! The default storage: loose objects and packs in one or more object
//! directories. Ported from odb/source-files.c.

use super::source::{OdbSource, SourceBase};
use super::source_loose::OdbSourceLoose;
use super::source_packed::OdbSourcePacked;
use super::streaming::OdbStream;
use super::transaction::OdbTransaction;
use super::{
    ForEachObjectCb, ForEachObjectOptions, FsckOptions, GeneratePackOptions, OBJECT_INFO_QUICK,
    ODB_COUNT_OBJECTS_APPROXIMATE, ODB_FOR_EACH_OBJECT_LOCAL_ONLY, ODB_FOR_EACH_OBJECT_PROMISOR_ONLY, ODB_FSCK_FULL,
    ODB_FSCK_PROGRESS, ODB_NEW_HONOR_ENV, ODB_OPTIMIZE_AUTO, ODB_OPTIMIZE_NO_REUSE_DELTAS, ODB_OPTIMIZE_VERBOSE,
    ODB_PREPARE_FLUSH_CACHES, ObjectInfo, Odb, OptimizeOptions, OptimizeStrategy, PackGenerator, PackProgress,
    ReadError,
};
use crate::abspath::{absolute_path, is_absolute_path, is_directory, realpath, realpath_gently};
use crate::hash::ObjectId;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::object::ObjectType;
use crate::object_file::odb_transaction_files_begin;
use crate::pack_objects::DEFAULT_DELTA_CACHE_SIZE;
use crate::pack_write::DEFAULT_DELTA_BASE_CACHE_LIMIT;
use crate::packfile::PackedGit;
use crate::path::{safe_create_dir, safe_create_leading_directories};
use crate::promisor_remote::repo_has_promisor_remote;
use crate::quote::unquote_c_style;
use crate::repack::{ExistingPacks, PackObjectsArgs};
use crate::repack_geometry::PackGeometry;
use crate::repository::Repository;
use crate::run_command::{ChildProcess, finish_command, run_command, start_command};
use crate::statinfo::StatValidity;
use crate::stdio::Stream;
use crate::strbuf;
use crate::string_list::StringList;
use crate::usage::{b, errno};
use crate::wrapper::{close, fopen_read, getenv, open, warn_on_fopen_errors};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

/// `struct odb_files_dir`: a primary or alternate object directory.
pub struct OdbFilesDir {
    abspath: Vec<u8>,
    pub loose: &'static OdbSourceLoose,
    pub packed: &'static OdbSourcePacked,
    /// Whether this is the local object directory of the owning repository.
    pub local: bool,
}

impl OdbFilesDir {
    pub fn new(odb: &'static Odb, path: &[u8], local: bool) -> &'static OdbFilesDir {
        Box::leak(Box::new(OdbFilesDir {
            abspath: absolute_path(path),
            loose: OdbSourceLoose::new(odb, path),
            packed: OdbSourcePacked::new(odb, path, local),
            local,
        }))
    }

    pub fn abspath(&self) -> &[u8] {
        &self.abspath
    }
}

/// `struct odb_source_files`
pub struct OdbSourceFiles {
    base: SourceBase,
    /// The main directory is first; the others are alternates.
    dirs: RefCell<Vec<&'static OdbFilesDir>>,
    /// Paths that are already in `dirs`, to detect duplicates.
    dir_paths: RefCell<HashSet<Vec<u8>>>,
    dir_paths_icase: Cell<bool>,
    /// Stat data of the "info/alternates" file.
    alternates_validity: RefCell<StatValidity>,
}

fn parse_alternates(mut string: &[u8], sep: u8, relative_base: Option<&[u8]>, out: &mut Vec<Vec<u8>>) {
    while !string.is_empty() {
        let end = string.iter().position(|&c| c == sep).unwrap_or(string.len());
        let (path, rest) = if string[0] == b'#' {
            // comment; consume up to next separator
            (Vec::new(), &string[end..])
        } else if let Some((path, rest)) = unquote_c_style(string) {
            (path, rest)
        } else {
            // normal, unquoted path; also for broken quoting
            (string[..end].to_vec(), &string[end..])
        };
        string = rest.get(1..).unwrap_or_default();
        if path.is_empty() {
            continue;
        }
        let path = strbuf::until_nul(&path);
        let path = match relative_base {
            Some(base) if !is_absolute_path(path) => [&realpath(base)[..], b"/", path].concat(),
            _ => path.to_vec(),
        };
        let Some(mut real) = realpath_gently(&path) else {
            error!("unable to normalize alternate object path: {}", b(&path));
            continue;
        };
        // The trailing slash after the directory name is given by
        // this function at the end. Remove duplicates.
        while real.last() == Some(&b'/') {
            real.pop();
        }
        out.push(real);
    }
}

fn read_alternates(object_dir: &[u8], out: &mut Vec<Vec<u8>>, mut validity: Option<&mut StatValidity>) {
    let path = xstrfmt!("{}/info/alternates", b(object_dir));
    if validity.as_ref().is_some_and(|v| v.check(&path)) {
        return;
    }
    let mut successful = false;
    let fd = open(&path, libc::O_RDONLY, 0);
    if fd < 0 {
        warn_on_fopen_errors(&path);
    } else {
        if let Some(v) = &mut validity {
            v.update(fd);
        }
        let mut buf = Vec::new();
        if strbuf::read(&mut buf, fd, 1024) < 0 {
            warning_errno!("unable to read alternates file '{}'", b(&path));
        } else {
            let text = buf.split(|&c| c == 0).next().unwrap_or_default();
            parse_alternates(text, b'\n', Some(object_dir), out);
            successful = true;
        }
        close(fd);
    }
    if let Some(v) = validity
        && !successful
    {
        v.clear();
    }
}

impl OdbSourceFiles {
    /// `odb_source_files_new()`
    pub fn new(odb: &'static Odb, payload: Option<&[u8]>, flags: u32) -> &'static OdbSourceFiles {
        let env = |name| if flags & ODB_NEW_HONOR_ENV != 0 { getenv(name) } else { None };
        let commondir = odb.repo.common_dir();
        let object_dir = env("GIT_OBJECT_DIRECTORY").unwrap_or_else(|| match payload {
            Some(payload) if is_absolute_path(payload) => payload.to_vec(),
            Some(payload) => xstrfmt!("{}/{}", b(commondir), b(payload)),
            None => xstrfmt!("{}/objects", b(commondir)),
        });
        let files: &'static OdbSourceFiles = Box::leak(Box::new(OdbSourceFiles {
            base: SourceBase::new(odb, &object_dir),
            dirs: RefCell::new(vec![OdbFilesDir::new(odb, &object_dir, true)]),
            dir_paths: RefCell::default(),
            dir_paths_icase: Cell::new(false),
            alternates_validity: RefCell::default(),
        }));
        // Ideally, we would only ever store absolute paths in the source. This
        // is not (yet) possible though because we access and assume relative
        // paths in the primary ODB source in some user-facing functionality.
        files.base.track_path();
        files.prepare_alternates(env("GIT_ALTERNATE_OBJECT_DIRECTORIES").as_deref());
        files
    }

    /// The object directories, starting with the primary one.
    pub fn dirs(&self) -> Vec<&'static OdbFilesDir> {
        self.dirs.borrow().clone()
    }

    /// The primary object directory; `files->dirs`.
    pub fn primary(&self) -> &'static OdbFilesDir {
        self.dirs.borrow()[0]
    }

    /// Makes `dir` the primary object directory, and the old one an alternate.
    pub fn push_primary(&self, dir: &'static OdbFilesDir) {
        self.dirs.borrow_mut().insert(0, dir);
    }

    /// Undoes [`OdbSourceFiles::push_primary`].
    pub fn pop_primary(&self) -> &'static OdbFilesDir {
        self.dirs.borrow_mut().remove(0)
    }

    /// `odb_source_files_find_dir()`
    pub fn find_dir(&self, obj_dir: &[u8]) -> Option<&'static OdbFilesDir> {
        let real = realpath(obj_dir);
        self.dirs().into_iter().find(|dir| realpath(dir.abspath()) == real)
    }

    fn dir_key(&self, path: &[u8]) -> Vec<u8> {
        if self.dir_paths_icase.get() { path.to_ascii_lowercase() } else { path.to_vec() }
    }

    /// `odb_files_dir_is_usable()`
    fn is_usable(&self, path: &[u8]) -> bool {
        // Prevent the common mistake of listing the same thing twice,
        // or object directory itself.
        if self.dir_paths.borrow().is_empty() {
            let icase = self.base.odb.repo.config_get_bool("core.ignorecase").unwrap_or(false);
            self.dir_paths_icase.set(icase);
            let mut paths = self.dir_paths.borrow_mut();
            paths.insert(self.dir_key(&realpath(self.base.path())));
            paths.extend(self.dirs.borrow().iter().map(|dir| self.dir_key(dir.abspath())));
        }
        if self.dir_paths.borrow().contains(&self.dir_key(path)) {
            return false;
        }
        // Detect cases where alternate disappeared
        if !is_directory(path) {
            error!("object directory {} does not exist; check .git/objects/info/alternates", b(path));
            return false;
        }
        true
    }

    fn add_alternate_recursively(&self, path: &[u8], depth: usize) {
        if !self.is_usable(path) {
            return;
        }
        // add the alternate entry
        let alternate = OdbFilesDir::new(self.base.odb, path, false);
        self.dirs.borrow_mut().push(alternate);
        self.dir_paths.borrow_mut().insert(self.dir_key(alternate.abspath()));

        // recursively add alternates
        let mut alternates = Vec::new();
        read_alternates(alternate.abspath(), &mut alternates, None);
        if !alternates.is_empty() && depth + 1 > 5 {
            error!("{}: ignoring alternate object stores, nesting too deep", b(path));
        } else {
            for a in &alternates {
                self.add_alternate_recursively(a, depth + 1);
            }
        }
    }

    fn prepare_alternates(&self, alternate_db: Option<&[u8]>) {
        let mut alternates = Vec::new();
        parse_alternates(alternate_db.unwrap_or_default(), b':', None, &mut alternates);
        read_alternates(self.base.path(), &mut alternates, Some(&mut self.alternates_validity.borrow_mut()));
        for a in &alternates {
            self.add_alternate_recursively(a, 0);
        }
    }

    fn write_alternates(&self, alternates: &[Vec<u8>]) -> i32 {
        let path = xstrfmt!("{}/info/alternates", b(self.base.path()));
        let mut lock = LockFile::default();
        lock.hold(self.base.odb.repo, &path, LOCK_DIE_ON_ERROR);
        let ret = (|| {
            let mut seen = HashSet::new();
            let out = lock.fdopen();
            // The alternates file may already exist, e.g. when it has been
            // seeded from a template directory. Read any preexisting
            // entries so that we don't end up writing duplicates.
            match fopen_read(&path) {
                Some(mut orig) => {
                    let mut line = Vec::new();
                    while strbuf::getline(&mut line, &mut orig) {
                        let line = strbuf::until_nul(&line);
                        out.write(line);
                        out.putc(b'\n');
                        seen.insert(line.to_vec());
                    }
                    if orig.error() {
                        return error_errno!("unable to read alternates file");
                    }
                }
                None if errno() != libc::ENOENT => return error_errno!("unable to read alternates file"),
                None => {}
            }
            for alternate in alternates {
                if seen.insert(alternate.clone()) {
                    out.write(alternate);
                    out.putc(b'\n');
                }
            }
            if out.error() {
                return error_errno!("unable to write alternates file");
            }
            if !lock.commit() {
                return error_errno!("unable to commit alternates file");
            }
            0
        })();
        lock.rollback();
        ret
    }

    fn fsck_commit_graph(&self, dir: &OdbFilesDir, opts: &FsckOptions<'_>) -> i32 {
        if !self.base.odb.repo.settings().core_commit_graph {
            return 0;
        }
        let mut cmd = ChildProcess::new();
        cmd.git_cmd = true;
        cmd.args(["commit-graph", "verify", "--object-dir"]).arg(dir.abspath());
        cmd.arg(if opts.flags & ODB_FSCK_PROGRESS != 0 { "--progress" } else { "--no-progress" });
        if run_command(&mut cmd) != 0 { -1 } else { 0 }
    }
}

impl OdbSourceFiles {
    fn too_many_loose_objects(&'static self, limit: i32) -> bool {
        if limit <= 0 {
            return false;
        }
        // This is weird, but stems from legacy behaviour: the GC auto
        // threshold was always essentially interpreted as if it was rounded up
        // to the next multiple 256 of, so we retain this behaviour for now.
        let count = self.primary().loose.count_objects(ODB_COUNT_OBJECTS_APPROXIMATE);
        count.is_some_and(|count| count > (limit as u64).next_multiple_of(256))
    }

    /// The packs of at least the size `limit`, or the largest pack if it is 0.
    fn find_base_packs(&'static self, limit: u64) -> Vec<&'static PackedGit> {
        let packs = self.primary().packed.get_packs().into_iter().filter(|p| !p.is_cruft.get());
        if limit != 0 {
            return packs.filter(|p| p.pack_size.get() as u64 >= limit).collect();
        }
        let largest = |a: &'static PackedGit, b: &'static PackedGit| {
            if a.pack_size.get() < b.pack_size.get() { b } else { a }
        };
        packs.reduce(largest).into_iter().collect()
    }

    fn too_many_packs(&'static self, gc_auto_pack_limit: i32) -> bool {
        // Perhaps check the size of the pack and count only
        // very small ones here?
        gc_auto_pack_limit > 0
            && self.primary().packed.get_packs().iter().filter(|p| !p.pack_keep.get()).count()
                > gc_auto_pack_limit as usize
    }

    /// The sizes are those of the structures of C, so that the same packs are kept.
    fn estimate_repack_memory(&'static self, pack: Option<&'static PackedGit>) -> u64 {
        const SIZEOF_OBJECT_ENTRY: u64 = 80;
        const SIZEOF_BLOB: u64 = 40;
        const SIZEOF_TREE: u64 = 56;
        let nr_objects = self.count_objects(ODB_COUNT_OBJECTS_APPROXIMATE).unwrap_or(0);
        let Some(pack) = pack.filter(|_| nr_objects != 0) else { return 0 };
        let repo = self.base.odb.repo;
        let limit = |key: &str, default: usize| repo.config_get_ulong(key).unwrap_or(default as u64);

        // First we have to scan through at least one pack.
        // Assume enough room in OS file cache to keep the entire pack
        // or we may accidentally evict data of other processes from
        // the cache.
        let os_cache = pack.pack_size.get() as u64 + pack.with_index(|idx| idx.len() as u64).unwrap_or(0);
        // then pack-objects needs lots more for book keeping
        let mut heap = SIZEOF_OBJECT_ENTRY * nr_objects;
        // internal rev-list --all --objects takes up some memory too,
        // let's say half of it is for blobs
        heap += SIZEOF_BLOB * nr_objects / 2;
        // and the other half is for trees (commits and tags are
        // usually insignificant)
        heap += SIZEOF_TREE * nr_objects / 2;
        // and then obj_hash[], underestimated in fact
        heap += 8 * nr_objects;
        // revindex is used also
        heap += (8 + 4) * nr_objects;
        // and of course pack-objects has its own delta cache
        let delta_cache = limit("pack.deltacachesize", DEFAULT_DELTA_CACHE_SIZE);
        // read_sha1_file() (either at delta calculation phase, or
        // writing phase) also fills up the delta base cache
        heap = heap.wrapping_add(limit("core.deltabasecachelimit", DEFAULT_DELTA_BASE_CACHE_LIMIT));
        heap = heap.wrapping_add(delta_cache);

        os_cache.wrapping_add(heap)
    }
}

fn total_ram() -> u64 {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `si` is plain data that sysinfo() fills in.
        let (ret, si) = unsafe {
            let mut si: libc::sysinfo = std::mem::zeroed();
            (libc::sysinfo(&mut si), si)
        };
        if ret == 0 {
            return si.totalram as u64 * u64::from(si.mem_unit.max(1));
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut mib = [libc::CTL_HW, libc::HW_MEMSIZE];
        let mut physical_memory = 0u64;
        let mut len = size_of::<u64>();
        // SAFETY: `physical_memory` is valid for `len` bytes and `mib` has two entries.
        let ret = unsafe {
            let out = (&raw mut physical_memory).cast();
            libc::sysctl(mib.as_mut_ptr(), 2, out, &mut len, std::ptr::null_mut(), 0)
        };
        if ret == 0 {
            return physical_memory;
        }
    }
    0
}

fn add_repack_all_option(
    repo: &'static Repository,
    opts: &OptimizeOptions,
    keep_pack: &[&'static PackedGit],
    cmd: &mut ChildProcess,
) {
    let repack_filter = repo.config_get_string("gc.repackfilter");
    let repack_filter_to = repo.config_get_string("gc.repackfilterto");
    let prune_expire = opts.prune_expire.as_deref();
    let mut arg = |name: &str, value: &[u8]| _ = cmd.arg([name.as_bytes(), value].concat());

    if prune_expire == Some(b"now") && !(opts.cruft_packs && opts.expire_to.is_some()) {
        arg("-a", b"");
    } else if opts.cruft_packs {
        arg("--cruft", b"");
        if let Some(expire) = prune_expire {
            arg("--cruft-expiration=", expire);
        }
        if opts.max_cruft_size != 0 {
            arg("--max-cruft-size=", opts.max_cruft_size.to_string().as_bytes());
        }
        if let Some(expire_to) = &opts.expire_to {
            arg("--expire-to=", expire_to);
        }
    } else {
        arg("-A", b"");
        if let Some(expire) = prune_expire {
            arg("--unpack-unreachable=", expire);
        }
    }

    keep_pack.iter().for_each(|p| arg("--keep-pack=", p.basename()));

    for (name, value) in [("--filter=", repack_filter), ("--filter-to=", repack_filter_to)] {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            arg(name, &value);
        }
    }
}

/// The geometry of the local packs that are not kept.
fn local_geometry(repo: &'static Repository) -> PackGeometry {
    let split_factor = repo.config_get_int("maintenance.geometric-repack.splitFactor").unwrap_or(2);
    let mut geometry = PackGeometry { split_factor, ..Default::default() };
    let po_args = PackObjectsArgs { local: true, pack_kept_objects: Some(false), ..Default::default() };
    geometry.init(&ExistingPacks::collect(repo, &StringList::new()), &po_args);
    geometry.split();
    geometry
}

impl OdbSource for OdbSourceFiles {
    fn base(&self) -> &SourceBase {
        &self.base
    }

    fn type_name(&self) -> &'static str {
        "files"
    }

    fn as_files(&'static self) -> Option<&'static OdbSourceFiles> {
        Some(self)
    }

    fn close(&'static self) {
        for dir in self.dirs() {
            dir.loose.close();
            dir.packed.close();
        }
    }

    fn create_on_disk(&'static self, alternates: &[Vec<u8>]) -> i32 {
        let (repo, path) = (self.base.odb.repo, self.base.path());
        let _ = safe_create_leading_directories(None, path);
        safe_create_dir(repo, path, true);
        safe_create_dir(repo, &xstrfmt!("{}/pack", b(path)), true);
        safe_create_dir(repo, &xstrfmt!("{}/info", b(path)), true);
        if !alternates.is_empty() && self.write_alternates(alternates) != 0 {
            return -1;
        }
        // Reprepare the object database to activate alternates.
        self.base.odb.reprepare();
        0
    }

    fn prepare(&'static self, flags: u32) {
        // Reprepare alternates, in case the alternates file was modified
        // during the course of this process. This only _adds_ directories to
        // the list, so existing directories will continue to exist
        // for the lifetime of the process.
        if flags & ODB_PREPARE_FLUSH_CACHES != 0 {
            self.prepare_alternates(None);
        }
        for dir in self.dirs() {
            dir.loose.prepare(flags);
            dir.packed.prepare(flags);
        }
    }

    fn read_object_info(
        &'static self,
        oid: &ObjectId,
        mut oi: Option<&mut ObjectInfo>,
        flags: u32,
        mut errmsg: Option<&mut Vec<u8>>,
    ) -> Result<(), ReadError> {
        // Reading an object may fail even though the object exists, for
        // example because it is corrupt. Report this failure to the caller in
        // case none of the directories was able to read the object, and
        // prefer the first such error in case multiple reads have failed.
        let mut status = ReadError::NotFound;
        let mut try_source = |source: &'static dyn OdbSource| {
            let errmsg = if status == ReadError::NotFound { errmsg.as_deref_mut() } else { None };
            match source.read_object_info(oid, oi.as_deref_mut(), flags, errmsg) {
                Ok(()) => true,
                Err(e) => {
                    if status == ReadError::NotFound {
                        status = e;
                    }
                    false
                }
            }
        };
        // The number of directories whose loose objects were looked at.
        let mut scanned = 0;
        let mut retry = false;
        loop {
            // The lock may be released while reading, so index anew each time.
            let mut i = 0;
            while let Some(dir) = self.dir(i) {
                if retry {
                    dir.packed.prepare(ODB_PREPARE_FLUSH_CACHES);
                }
                if try_source(dir.packed) {
                    return Ok(());
                }
                i += 1;
            }
            // When we have reprepared alternates then we only re-scan
            // directories that were newly added.
            while let Some(dir) = self.dir(scanned) {
                if try_source(dir.loose) {
                    return Ok(());
                }
                scanned += 1;
            }
            if retry || flags & OBJECT_INFO_QUICK != 0 {
                return Err(status);
            }
            self.prepare_alternates(None);
            retry = true;
        }
    }

    fn read_object_stream(&'static self, oid: &ObjectId) -> Option<OdbStream> {
        let dirs = self.dirs();
        let packed = dirs.iter().find_map(|dir| dir.packed.read_object_stream(oid));
        packed.or_else(|| dirs.iter().find_map(|dir| dir.loose.read_object_stream(oid)))
    }

    fn for_each_object(
        &'static self,
        request: Option<&ObjectInfo>,
        cb: &mut ForEachObjectCb<'_>,
        opts: &ForEachObjectOptions<'_>,
    ) -> i32 {
        for dir in self.dirs() {
            if opts.flags & ODB_FOR_EACH_OBJECT_LOCAL_ONLY != 0 && !dir.local {
                continue;
            }
            if opts.flags & ODB_FOR_EACH_OBJECT_PROMISOR_ONLY == 0 {
                let ret = dir.loose.for_each_object(request, cb, opts);
                if ret != 0 {
                    return ret;
                }
            }
            let ret = dir.packed.for_each_object(request, cb, opts);
            if ret != 0 {
                return ret;
            }
        }
        0
    }

    fn count_objects(&'static self, flags: u32) -> Option<u64> {
        let mut count = 0;
        for dir in self.dirs() {
            count += dir.packed.count_objects(flags)?;
            if flags & ODB_COUNT_OBJECTS_APPROXIMATE == 0 {
                count += dir.loose.count_objects(flags)?;
            }
        }
        Some(count)
    }

    fn find_abbrev_len(&'static self, oid: &ObjectId, min_len: u32) -> Option<u32> {
        self.dirs().into_iter().try_fold(min_len, |len, dir| {
            let len = dir.packed.find_abbrev_len(oid, len)?;
            dir.loose.find_abbrev_len(oid, len)
        })
    }

    fn freshen_object(&'static self, oid: &ObjectId, mtime: Option<i64>) -> bool {
        self.dirs().iter().any(|dir| dir.packed.freshen_object(oid, mtime) || dir.loose.freshen_object(oid, mtime))
    }

    fn write_object(
        &'static self,
        buf: &[u8],
        ty: ObjectType,
        oid: &ObjectId,
        compat_oid: Option<&ObjectId>,
        mtime: Option<i64>,
        flags: u32,
    ) -> i32 {
        self.primary().loose.write_object(buf, ty, oid, compat_oid, mtime, flags)
    }

    fn write_object_stream(&'static self, stream: &mut OdbStream) -> Option<ObjectId> {
        self.primary().loose.write_object_stream(stream)
    }

    fn begin_transaction(&'static self, flags: u32) -> Option<Rc<dyn OdbTransaction>> {
        odb_transaction_files_begin(self, flags)
    }

    fn optimize(&'static self, opts: &OptimizeOptions) -> i32 {
        let repo = self.base.odb.repo;
        let gc_auto_threshold = repo.config_get_int("gc.auto").unwrap_or(6700);
        let gc_auto_pack_limit = repo.config_get_int("gc.autopacklimit").unwrap_or(50);
        let big_pack_threshold = repo.config_get_ulong("gc.bigpackthreshold").unwrap_or(0);
        let auto = opts.flags & ODB_OPTIMIZE_AUTO != 0;
        let verbose = opts.flags & ODB_OPTIMIZE_VERBOSE != 0;

        if repo.repository_format_precious_objects.get() {
            return 0;
        }

        let mut repack_cmd = ChildProcess::new();
        repack_cmd.git_cmd = true;
        repack_cmd.close_odb = Some(repo);
        repack_cmd.args(["repack", "-d", "-l"]);
        if opts.flags & ODB_OPTIMIZE_NO_REUSE_DELTAS != 0 {
            repack_cmd.arg("-f");
        }
        if opts.depth > 0 {
            repack_cmd.arg(format!("--depth={}", opts.depth));
        }
        if opts.window > 0 {
            repack_cmd.arg(format!("--window={}", opts.window));
        }
        if !verbose {
            repack_cmd.arg("-q");
        }

        // There's three cases we need to consider:
        //
        //   - If we're invoked without `--auto` we'll need to perform a full
        //     repack.
        //
        //   - If we're invoked with `--auto` and there's too many packs, then
        //     we perform a full repack, as well.
        //
        //   - Otherwise we perform an incremental repack.
        match opts.strategy {
            OptimizeStrategy::Incremental if !auto => {
                let keep_pack = match opts.keep_largest_pack {
                    Some(true) => self.find_base_packs(0),
                    None if big_pack_threshold != 0 => self.find_base_packs(big_pack_threshold),
                    _ => Vec::new(),
                };
                add_repack_all_option(repo, opts, &keep_pack, &mut repack_cmd);
            }
            OptimizeStrategy::Incremental if self.too_many_packs(gc_auto_pack_limit) => {
                let mut keep_pack = self.find_base_packs(big_pack_threshold);
                if big_pack_threshold != 0 {
                    if keep_pack.len() as u64 >= gc_auto_pack_limit as u64 {
                        keep_pack = self.find_base_packs(0);
                    }
                } else {
                    let mem_have = total_ram();
                    let mem_want = self.estimate_repack_memory(keep_pack.first().copied());

                    // Only allow 1/2 of memory for pack-objects, leave
                    // the rest for the OS and other processes in the
                    // system.
                    if mem_have == 0 || mem_want < mem_have / 2 {
                        keep_pack.clear();
                    }
                }
                add_repack_all_option(repo, opts, &keep_pack, &mut repack_cmd);
            }
            // add_repack_incremental_option()
            OptimizeStrategy::Incremental => _ = repack_cmd.arg("--no-write-bitmap-index"),
            OptimizeStrategy::Geometric => {
                let geometry = local_geometry(repo);
                if geometry.split < geometry.pack.len() {
                    repack_cmd.arg(format!("--geometric={}", geometry.split_factor));
                } else {
                    add_repack_all_option(repo, opts, &[], &mut repack_cmd);
                }
                if repo.settings().core_multi_pack_index {
                    repack_cmd.arg("--write-midx");
                }
            }
        }

        // The arguments are gone after the command has run.
        if run_command(&mut repack_cmd) != 0 {
            return error!(raw "failed to run {}", "repack");
        }

        // Geometric repacking uses cruft packs, so we don't have to prune separately.
        if opts.strategy != OptimizeStrategy::Geometric
            && let Some(prune_expire) = &opts.prune_expire
        {
            let mut prune_cmd = ChildProcess::new();
            prune_cmd.git_cmd = true;
            // run `git prune` even if using cruft packs
            prune_cmd.args(["prune", "--expire"]).arg(prune_expire);
            if !verbose {
                prune_cmd.arg("--no-progress");
            }
            if repo_has_promisor_remote(repo) {
                prune_cmd.arg("--exclude-promisor-objects");
            }
            if run_command(&mut prune_cmd) != 0 {
                return error!(raw "failed to run {}", "prune");
            }
        }

        if auto && self.too_many_loose_objects(gc_auto_threshold) {
            warning!("There are too many unreachable loose objects; run 'git prune' to remove them.");
        }
        0
    }

    fn optimize_required(&'static self, opts: &OptimizeOptions) -> bool {
        let repo = self.base.odb.repo;
        match opts.strategy {
            OptimizeStrategy::Incremental => {
                let gc_auto_threshold = repo.config_get_int("gc.auto").unwrap_or(6700);
                let gc_auto_pack_limit = repo.config_get_int("gc.autopacklimit").unwrap_or(50);

                // Setting gc.auto to 0 or negative can disable the
                // automatic gc.
                gc_auto_threshold > 0
                    && (self.too_many_packs(gc_auto_pack_limit) || self.too_many_loose_objects(gc_auto_threshold))
            }
            OptimizeStrategy::Geometric => {
                match repo.config_get_int("maintenance.geometric-repack.auto").unwrap_or(6700) {
                    0 => false,
                    ..0 => true,
                    // When we'd merge at least two packs with one another we always
                    // perform the repack.
                    //
                    // Otherwise, we estimate the number of loose objects to determine
                    // whether we want to create a new packfile or not.
                    auto_value => local_geometry(repo).split != 0 || self.too_many_loose_objects(auto_value),
                }
            }
        }
    }

    fn generate_pack(&'static self, opts: &GeneratePackOptions) -> Option<PackGenerator> {
        let mut cp = ChildProcess::new();
        // The hook is expected to spawn "$hook git pack-objects <args...>"
        // and to behave like git-pack-objects(1) would have. This can for
        // example be used to serve precomputed packfiles.
        if let Some(hook) = &opts.pack_objects_hook {
            cp.arg(hook).arg("git");
            cp.use_shell = true;
        } else {
            cp.git_cmd = true;
        }
        // The caller-provided shallow boundary overrides any shallow state
        // that the repository itself may have, so the shallow file needs to
        // be neutralized.
        if !opts.shallows.is_empty() {
            cp.args(["--shallow-file", ""]);
        }
        cp.args(["pack-objects", "--revs", "--stdout"]);
        for (set, arg) in [
            (opts.thin, "--thin"),
            (opts.shallow, "--shallow"),
            (opts.ofs_delta, "--delta-base-offset"),
            (opts.include_tag, "--include-tag"),
            (opts.missing_allow_promisor, "--missing=allow-promisor"),
            (opts.disable_bitmaps, "--no-use-bitmap-index"),
        ] {
            if set {
                cp.arg(arg);
            }
        }
        cp.arg(match opts.progress {
            PackProgress::None => "--quiet",
            PackProgress::Standard => "--progress",
            PackProgress::Verbose => "--all-progress",
        });
        if let Some(spec) = &opts.filter_spec {
            cp.arg(xstrfmt!("--filter={}", b(spec)));
        }
        for protocol in &opts.uri_protocols {
            cp.arg(xstrfmt!("--uri-protocol={}", b(protocol)));
        }
        cp.in_ = -1;
        cp.out = opts.pack_fd;
        cp.err = opts.progress_fd;
        cp.clean_on_exit = true;
        if start_command(&mut cp) != 0 {
            error!("could not spawn pack-objects");
            return None;
        }

        // Feed the objects to pack-objects. This is safe to do synchronously
        // because pack-objects consumes all of its standard input before it
        // starts to generate the pack.
        let mut input = Stream::from_fd(cp.in_);
        for oid in &opts.shallows.oid {
            input.printf(format_args!("--shallow {oid}\n"));
        }
        for oid in &opts.wants.oid {
            input.printf(format_args!("{oid}\n"));
        }
        input.write(b"--not\n");
        for oid in &opts.haves.oid {
            input.printf(format_args!("{oid}\n"));
        }
        input.putc(b'\n');
        input.flush();
        let failed = input.error();
        if failed {
            error!("error writing to pack-objects");
        }
        input.close();
        let (out, err) = (if opts.pack_fd < 0 { cp.out } else { -1 }, if opts.progress_fd < 0 { cp.err } else { -1 });
        if failed {
            for fd in [out, err] {
                if fd >= 0 {
                    close(fd);
                }
            }
            finish_command(&mut cp);
            return None;
        }
        let finish = Box::new(move || {
            let ret = finish_command(&mut cp);
            // On failure, pack-objects is expected to have written a
            // useful error message to its standard error stream already.
            // Death by signal is worth mentioning, though, with the
            // exception of SIGPIPE: that is a normal occurrence when the
            // consumer of the pack hangs up.
            if ret > 128 && ret - 128 != libc::SIGPIPE {
                error!("pack-objects died of signal {}", ret - 128);
            }
            if ret != 0 { -1 } else { 0 }
        });
        Some(PackGenerator { out, err, finish })
    }

    fn fsck(&'static self, opts: &mut FsckOptions<'_>) -> i32 {
        let mut ret = 0;
        for dir in self.dirs() {
            if opts.flags & ODB_FSCK_FULL == 0 && !dir.local {
                continue;
            }
            ret |= dir.loose.fsck(opts);
            ret |= dir.packed.fsck(opts);
            ret |= self.fsck_commit_graph(dir, opts);
        }
        ret
    }
}

impl OdbSourceFiles {
    fn dir(&self, i: usize) -> Option<&'static OdbFilesDir> {
        self.dirs.borrow().get(i).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternates_syntax() {
        let mut out = Vec::new();
        parse_alternates(b"# c\n/tmp//\n\"/usr/b\\151n\"\n\n/\n", b'\n', None, &mut out);
        assert_eq!(out, [realpath(b"/tmp"), b"/usr/bin".to_vec(), Vec::new()]);
    }
}
