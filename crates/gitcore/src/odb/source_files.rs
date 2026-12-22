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
    ODB_FSCK_PROGRESS, ODB_NEW_HONOR_ENV, ODB_PREPARE_FLUSH_CACHES, ObjectInfo, Odb, OptimizeOptions, PackGenerator,
    PackProgress, ReadError,
};
use crate::abspath::{absolute_path, is_absolute_path, is_directory, realpath, realpath_gently};
use crate::hash::ObjectId;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::object::ObjectType;
use crate::object_file::odb_transaction_files_begin;
use crate::path::{safe_create_dir, safe_create_leading_directories};
use crate::quote::unquote_c_style;
use crate::run_command::{ChildProcess, finish_command, run_command, start_command};
use crate::statinfo::StatValidity;
use crate::stdio::Stream;
use crate::strbuf;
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
        let path = match relative_base {
            Some(base) if !is_absolute_path(&path) => [&realpath(base)[..], b"/", &path].concat(),
            _ => path,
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
        let mut seen = HashSet::new();
        let out = lock.fdopen();
        // The alternates file may already exist, e.g. when it has been
        // seeded from a template directory. Read any preexisting
        // entries so that we don't end up writing duplicates.
        match fopen_read(&path) {
            Some(mut orig) => {
                let mut line = Vec::new();
                while strbuf::getline(&mut line, &mut orig) {
                    out.write(&line);
                    out.putc(b'\n');
                    seen.insert(line.clone());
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

    fn optimize(&'static self, _opts: &OptimizeOptions) -> i32 {
        die!("not ported: optimizing the object database")
    }

    fn optimize_required(&'static self, _opts: &OptimizeOptions) -> bool {
        die!("not ported: checking whether to optimize the object database")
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
