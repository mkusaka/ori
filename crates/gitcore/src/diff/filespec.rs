//! The contents of files, textconv and external diff programs.

use super::*;
use crate::convert::{CheckoutMetadata, convert_to_git, convert_to_working_tree, would_convert_to_git};
use crate::diffcore::{DiffFilepair, FileData};
use crate::dir::path_in_sparse_checkout;
use crate::environment::{CONV_EOL_RNDTRP_DIE, CONV_EOL_RNDTRP_WARN, GLOBAL_CONV_FLAGS_EOL};
use crate::mmap::Mmap;
use crate::object::{S_IFLNK, s_isdir as s_isdir_mode, s_isgitlink};
use crate::object_file::index_path;
use crate::odb::*;
use crate::pager::setup_pager;
use crate::parse::git_env_bool;
use crate::read_cache::{CE_VALID, IndexState};
use crate::repository::the_repository;
use crate::run_command::{ChildProcess, finish_command, run_command, start_command};
use crate::strbuf;
use crate::tempfile::{Tempfile, mks_tempfile_dt};
use crate::usage::{b, errno};
use crate::userdiff::*;
use crate::wrapper::*;
use std::sync::OnceLock;

/// `external_diff()`
pub(super) fn external_diff() -> Option<&'static ExternalDiff> {
    static EXTERNAL_DIFF: OnceLock<Option<ExternalDiff>> = OnceLock::new();
    EXTERNAL_DIFF
        .get_or_init(|| {
            let env = ExternalDiff {
                cmd: getenv("GIT_EXTERNAL_DIFF"),
                trust_exit_code: git_env_bool("GIT_EXTERNAL_DIFF_TRUST_EXIT_CODE", false),
            };
            [env, external_diff_cfg()].into_iter().find(|e| e.cmd.is_some())
        })
        .as_ref()
}

/// `struct diff_populate_filespec_options`
#[derive(Clone, Copy, Default)]
pub struct PopulateOptions<'a> {
    pub check_size_only: bool,
    pub check_binary: bool,
    /// If an object is missing, `diff_populate_filespec()` will invoke this
    /// callback before attempting to read that object again.
    pub missing_object_cb: Option<&'a dyn Fn()>,
}

/// Given a name and object name pair, if the index tells us the file in
/// the work tree has that object contents, return true, so that
/// [`prepare_temp_file`] does not have to inflate and extract.
fn reuse_worktree_file(istate: &IndexState, name: &[u8], oid: &ObjectId, want_file: bool) -> bool {
    // We do not read the cache ourselves here, because the
    // benchmark with my previous version that always reads cache
    // shows that it makes things worse for diff-tree comparing
    // two linux-2.6 kernel trees in an already checked out work
    // tree. This is because most diff-tree comparisons deal with
    // only a small number of files, while reading the cache is
    // expensive for a large project, and its cost outweighs the
    // savings we get by not inflating the object to a temporary
    // file. Practically, this code only helps when we are used
    // by diff-cache --cached, which does read the cache before
    // calling us.
    if istate.nr() == 0 {
        return false;
    }
    // Similarly, if we'd have to convert the file contents anyway, that
    // makes the optimization not worthwhile.
    if !want_file && would_convert_to_git(Some(istate), name) {
        return false;
    }
    // If this path does not match our sparse-checkout definition,
    // then the file will not be in the working directory.
    if !path_in_sparse_checkout(name, istate) {
        return false;
    }
    let Ok(pos) = istate.name_pos(name) else { return false };
    let ce = istate.ce(pos);

    // This is not the sha1 we are looking for, or
    // unreusable because it is not a regular file.
    if *oid != ce.oid() || !ce.is_reg() {
        return false;
    }
    // If ce is marked as "assume unchanged", there is no
    // guarantee that work tree matches what we are looking for.
    if ce.has(CE_VALID) || ce.skip_worktree() {
        return false;
    }
    // If ce matches the file in the work tree, we can reuse it.
    ce.uptodate() || lstat(name).is_some_and(|st| istate.ie_match_stat(&ce, &st, 0) == 0)
}

fn diff_populate_gitlink(s: &DiffFilespec, size_only: bool) {
    // Are we looking at the work tree?
    let dirty = if s.dirty_submodule.get() != 0 { "-dirty" } else { "" };
    let buf = xstrfmt!("Subproject commit {}{}\n", s.oid.get(), dirty);
    s.size.set(buf.len() as u64);
    *s.data.borrow_mut() = (!size_only).then(|| Rc::new(FileData::Owned(buf)));
}

/// While doing rename detection and pickaxe operation, we may need to
/// grab the data for the blob (or file) for our own in-core comparison.
/// `DiffFilespec` has data and size fields for this purpose.
///
/// Returns whether that was possible.
pub fn diff_populate_filespec(r: &'static Repository, s: &DiffFilespec, options: &PopulateOptions<'_>) -> bool {
    let size_only = options.check_size_only;
    let check_binary = options.check_binary;
    let set = |data: FileData| *s.data.borrow_mut() = Some(Rc::new(data));
    let empty = || {
        set(FileData::Empty);
        s.size.set(0);
    };
    let is_big = || s.size.get() > the_repository().big_file_threshold() && s.is_binary.get() == -1;

    if !s.valid() {
        die!("internal error: asking to populate invalid file.");
    }
    if s_isdir_mode(s.mode.get()) {
        return false;
    }
    if s.data.borrow().is_some() || size_only && s.size.get() > 0 {
        return true;
    }
    if s_isgitlink(s.mode.get()) {
        diff_populate_gitlink(s, size_only);
        return true;
    }

    let index = r.index();
    let istate = Some(&*index);
    let path = s.path();
    let oid = s.oid.get();
    if !s.oid_valid.get() || reuse_worktree_file(&index, &path, &oid, false) {
        let Some(st) = lstat(&path) else {
            empty();
            return false;
        };
        let size = st.st_size as usize;
        s.size.set(size as u64);
        if size == 0 {
            empty();
            return true;
        }
        if s_islnk(st.st_mode) {
            let Some(target) = strbuf::readlink(&path) else {
                empty();
                return false;
            };
            s.size.set(target.len() as u64);
            set(FileData::Owned(target));
            return true;
        }

        // Even if the caller would be happy with getting
        // only the size, we cannot return early at this
        // point if the path requires us to run the content
        // conversion.
        if size_only && !would_convert_to_git(istate, &path) {
            return true;
        }

        // Note: this check uses the size of the file that may
        // not be the true size of the blob after it goes
        // through convert_to_git(). This may not strictly be
        // correct, but the whole point of big_file_threshold
        // and is_binary check being that we want to avoid
        // opening the file and inspecting the contents, this
        // is probably fine.
        if check_binary && is_big() {
            s.is_binary.set(1);
            return true;
        }
        let fd = open(&path, libc::O_RDONLY, 0);
        if fd < 0 {
            empty();
            return false;
        }
        let map = Mmap::map_or_die(fd, 0, size);
        close(fd);

        // Demote FAIL to WARN to allow inspecting the situation
        // instead of refusing.
        let mut conv_flags = GLOBAL_CONV_FLAGS_EOL.get();
        if conv_flags & CONV_EOL_RNDTRP_DIE != 0 {
            conv_flags = CONV_EOL_RNDTRP_WARN;
        }
        // Convert from working tree format to canonical git format
        match convert_to_git(istate, &path, &map, conv_flags) {
            Some(converted) => {
                s.size.set(converted.len() as u64);
                set(FileData::Owned(converted));
            }
            None => set(FileData::Mapped(map)),
        }
        return true;
    }

    // Ask for the contents, unless there is a chance that merely the size is
    // sufficient.
    let want = if size_only || check_binary { WANT_SIZE } else { WANT_SIZE | WANT_CONTENT };
    let mut info = ObjectInfo::new(want);
    let found = options.missing_object_cb.is_some_and(|callback| {
        let flags = OBJECT_INFO_LOOKUP_REPLACE | OBJECT_INFO_SKIP_FETCH_OBJECT;
        let found = r.objects().read_object_info(&oid, Some(&mut info), flags).is_ok();
        if !found {
            callback();
            info = info.fresh();
        }
        found
    });
    if !found && r.objects().read_object_info(&oid, Some(&mut info), OBJECT_INFO_LOOKUP_REPLACE).is_err() {
        die!(raw "unable to read {}", oid);
    }
    s.size.set(info.size as u64);
    if size_only {
        return true;
    }
    if check_binary {
        if is_big() {
            s.is_binary.set(1);
            return true;
        }
        info = ObjectInfo::new(WANT_SIZE | WANT_CONTENT);
        if r.objects().read_object_info(&oid, Some(&mut info), OBJECT_INFO_LOOKUP_REPLACE).is_err() {
            die!(raw "unable to read {}", oid);
        }
        s.size.set(info.size as u64);
    }
    set(FileData::Owned(info.content.expect("requested")));
    true
}

/// `fill_mmfile()`
pub(crate) fn fill_mmfile(r: &'static Repository, one: &DiffFilespec) -> Option<Rc<FileData>> {
    if !one.valid() {
        return Some(Rc::new(FileData::Empty)); // does not matter
    }
    diff_populate_filespec(r, one, &PopulateOptions::default()).then(|| one.data())
}

/// like [`fill_mmfile`], but only for size, so we can avoid retrieving blob
pub(super) fn diff_filespec_size(r: &'static Repository, one: &DiffFilespec) -> u64 {
    if !one.valid() {
        return 0;
    }
    diff_populate_filespec(r, one, &PopulateOptions { check_size_only: true, ..Default::default() });
    one.size.get()
}

/// `diff_filespec_load_driver()`: also returns the driver.
pub(super) fn load_driver(one: &DiffFilespec, istate: Option<&IndexState>) -> Rc<UserdiffDriver> {
    // Use already-loaded driver
    if let Some(driver) = &*one.driver.borrow() {
        return driver.clone();
    }
    let mut driver = None;
    if one.mode.get() & crate::object::S_IFMT == crate::object::S_IFREG {
        driver = userdiff_find_by_path(istate, &one.path());
    }
    // Fallback to default settings
    let driver =
        driver.or_else(|| userdiff_find_by_name(b"default")).unwrap_or_else(|| BUG!("there is no default diff driver"));
    *one.driver.borrow_mut() = Some(driver.clone());
    driver
}

pub fn diff_filespec_is_binary(r: &'static Repository, one: &DiffFilespec) -> bool {
    if one.is_binary.get() == -1 {
        let driver = load_driver(one, Some(&r.index()));
        if driver.binary != -1 {
            one.is_binary.set(driver.binary);
        } else {
            if one.data.borrow().is_none() && one.valid() {
                diff_populate_filespec(r, one, &PopulateOptions { check_binary: true, ..Default::default() });
            }
            if one.is_binary.get() == -1
                && let Some(data) = &*one.data.borrow()
            {
                one.is_binary.set(crate::xdiff_interface::buffer_is_binary(data).into());
            }
            if one.is_binary.get() == -1 {
                one.is_binary.set(0);
            }
        }
    }
    one.is_binary.get() != 0
}

/// A file for a program to read: a temporary one, one in the work tree or
/// "/dev/null". A temporary file is removed when this is dropped.
struct DiffTempfile {
    name: Vec<u8>,
    hex: String,
    mode: String,
    _tempfile: Option<Tempfile>,
}

fn prep_temp_blob(istate: Option<&IndexState>, path: &[u8], blob: &[u8], oid: &ObjectId, mode: u32) -> DiffTempfile {
    let base = path.rsplit(|&c| c == b'/').find(|name| !name.is_empty()).unwrap_or(b"/");
    let meta = CheckoutMetadata::new(None, None, Some(oid));

    let Some(mut tempfile) = mks_tempfile_dt(b"git-blob-XXXXXX", base) else {
        die_errno!("unable to create temp-file");
    };
    let converted = convert_to_working_tree(istate, path, blob, Some(&meta));
    if !write_in_full(tempfile.fd(), converted.as_deref().unwrap_or(blob)) || !tempfile.close() {
        die_errno!("unable to write temp-file");
    }
    DiffTempfile {
        name: tempfile.path().to_vec(),
        hex: oid.to_string(),
        mode: format!("{mode:06o}"),
        _tempfile: Some(tempfile),
    }
}

fn prepare_temp_file(r: &'static Repository, one: &DiffFilespec) -> DiffTempfile {
    // A '-' entry produces this for file-2, and
    // a '+' entry produces this for file-1.
    let not_a_valid_file =
        || DiffTempfile { name: b"/dev/null".to_vec(), hex: ".".into(), mode: ".".into(), _tempfile: None };
    if !one.valid() {
        return not_a_valid_file();
    }

    let index = r.index();
    let istate = Some(&*index);
    let path = one.path();
    let mode = one.mode.get();
    let valid = one.oid_valid.get();
    let oid = if valid { one.oid.get() } else { r.hash_algo().null_oid() };
    if !s_isgitlink(mode) && (!valid || reuse_worktree_file(&index, &path, &oid, true)) {
        let Some(st) = lstat(&path) else {
            if errno() == libc::ENOENT {
                return not_a_valid_file();
            }
            die_errno!("stat({})", b(&path));
        };
        if s_islnk(st.st_mode) {
            let Some(target) = strbuf::readlink(&path) else { die_errno!("readlink({})", b(&path)) };
            return prep_temp_blob(istate, &path, &target, &oid, if valid { mode } else { S_IFLNK });
        }
        // we can borrow from the file in the work tree
        //
        // Even though we may sometimes borrow the
        // contents from the work tree, we always want
        // one->mode. mode is trustworthy even when
        // !(one->oid_valid), as long as
        // DIFF_FILE_VALID(one).
        return DiffTempfile {
            name: path.to_vec(),
            hex: oid.to_string(),
            mode: format!("{mode:06o}"),
            _tempfile: None,
        };
    }
    if !diff_populate_filespec(r, one, &PopulateOptions::default()) {
        die!("cannot read data blob for {}", b(&path));
    }
    prep_temp_blob(istate, &path, &one.data(), &one.oid.get(), mode)
}

/// An external diff command takes:
///
/// ```text
/// diff-cmd name infile1 infile1-sha1 infile1-mode \
///               infile2 infile2-sha1 infile2-mode [ rename-to ]
/// ```
pub(super) fn run_external_diff(
    pgm: &ExternalDiff,
    name: &[u8],
    other: Option<&[u8]>,
    specs: Option<(&DiffFilespec, &DiffFilespec)>,
    xfrm_msg: Option<&[u8]>,
    o: &mut DiffOptions,
) {
    // Trivial equality is handled by diff_unmodified_pair() before
    // we get here. If we don't need to show the diff and the
    // external diff program lacks the ability to tell us whether
    // it's empty then we consider it non-empty without even asking.
    if !pgm.trust_exit_code && !o.has_file() {
        o.found_changes = true;
        return;
    }

    let mut cmd = ChildProcess::new();
    cmd.arg(pgm.cmd.as_deref().unwrap_or(b"")).arg(name);

    let mut temps = Vec::new();
    if let Some((one, two)) = specs {
        for spec in [one, two] {
            let temp = prepare_temp_file(o.repo, spec);
            cmd.arg(&temp.name).arg(&temp.hex).arg(&temp.mode);
            temps.push(temp);
        }
        if let Some(other) = other {
            cmd.arg(other);
            if let Some(xfrm_msg) = xfrm_msg {
                cmd.arg(xfrm_msg);
            }
        }
    }

    o.diff_path_counter += 1;
    cmd.env(format!("GIT_DIFF_PATH_COUNTER={}", o.diff_path_counter));
    cmd.env(format!("GIT_DIFF_PATH_TOTAL={}", o.queue.len()));

    if let Some((one, two)) = specs {
        one.free_data();
        two.free_data();
    }
    cmd.use_shell = true;
    match &o.file {
        DiffFile::None => cmd.no_stdout = true,
        DiffFile::Stdout => {}
        DiffFile::Stream(stream) => {
            let mut stream = stream.borrow_mut();
            stream.flush();
            // SAFETY: duplicates an open descriptor.
            cmd.out = unsafe { libc::dup(stream.fd()) };
            if cmd.out < 0 {
                die_errno!("dup failed");
            }
        }
    }
    match (run_command(&mut cmd), pgm.trust_exit_code) {
        (0, false) | (1, true) => o.found_changes = true,
        (0, true) => {}
        _ => die!("external diff died, stopping at {}", b(name)),
    }
}

/// Look up the userdiff driver for the given filespec, and return it if
/// and only if it has textconv enabled. The result can be passed to
/// [`fill_textconv`].
pub fn get_textconv(r: &'static Repository, one: &DiffFilespec) -> Option<Rc<UserdiffDriver>> {
    if !one.valid() {
        return None;
    }
    userdiff_get_textconv(r, &load_driver(one, Some(&r.index())))
}

fn run_textconv(r: &'static Repository, pgm: &[u8], spec: &DiffFilespec) -> Option<Vec<u8>> {
    let temp = prepare_temp_file(r, spec);
    let mut child = ChildProcess::new();
    child.arg(pgm).arg(&temp.name);
    child.use_shell = true;
    child.out = -1;
    if start_command(&mut child) != 0 {
        return None;
    }

    let mut buf = Vec::new();
    let ok = strbuf::read(&mut buf, child.out, 0) >= 0;
    if !ok {
        error!("error reading from textconv command '{}'", b(pgm));
    }
    close(child.out);
    (finish_command(&mut child) == 0 && ok).then_some(buf)
}

/// Fill the contents of the filespec "df", respecting any textconv defined by
/// its userdiff driver. The "driver" parameter must come from a
/// previous call to [`get_textconv`].
pub fn fill_textconv(r: &'static Repository, driver: Option<&UserdiffDriver>, df: &DiffFilespec) -> Rc<FileData> {
    let Some(driver) = driver else {
        return fill_mmfile(r, df).unwrap_or_else(|| die!("unable to read files to diff"));
    };
    let Some(textconv) = &driver.textconv else {
        BUG!("fill_textconv called with non-textconv driver");
    };
    let cache = driver.textconv_cache.get().filter(|_| df.oid_valid.get());
    if let Some(cached) = cache.and_then(|cache| cache.borrow_mut().get(&df.oid.get())) {
        return Rc::new(FileData::Owned(cached));
    }
    let Some(out) = run_textconv(r, textconv, df) else {
        die!("unable to read files to diff");
    };
    if let Some(cache) = cache {
        let mut cache = cache.borrow_mut();
        // ignore errors, as we might be in a readonly repository
        cache.put(&df.oid.get(), &out);
        // we could save up changes and flush them all at the end,
        // but we would need an extra call after all diffing is done.
        // Since generating a cache entry is the slow path anyway,
        // this extra overhead probably isn't a big deal.
        cache.write();
    }
    Rc::new(FileData::Owned(out))
}

/// Prepare a filespec and convert it using diff textconv API
/// if the textconv driver exists.
pub fn textconv_object(
    r: &'static Repository,
    path: &[u8],
    mode: u32,
    oid: &ObjectId,
    oid_valid: bool,
) -> Option<Rc<FileData>> {
    let df = DiffFilespec::new(path);
    df.fill(oid, oid_valid, mode);
    let textconv = get_textconv(r, &df)?;
    Some(fill_textconv(r, Some(&textconv), &df))
}

pub fn setup_diff_pager(opt: &DiffOptions) {
    // If the user asked for our exit code, then either they want --quiet
    // or --exit-code. We should definitely not bother with a pager in the
    // former case, as we will generate no output. Since we still properly
    // report our exit code even when a pager is run, we _could_ run a
    // pager with --exit-code. But since we have not done so historically,
    // and because it is easy to find people oneline advising "git diff
    // --exit-code" in hooks and other scripts, we do not do so.
    if !opt.flags.exit_with_status && crate::pager::check_pager_config(the_repository(), b"diff") != Some(false) {
        setup_pager(the_repository());
    }
}

pub(super) fn diff_fill_oid_info(one: &DiffFilespec) {
    let null_oid = the_repository().hash_algo().null_oid();
    if !one.valid() {
        one.oid.set(null_oid);
    } else if !one.oid_valid.get() {
        if one.is_stdin.get() {
            one.oid.set(null_oid);
            return;
        }
        let path = one.path();
        let Some(st) = lstat(&path) else { die_errno!("stat '{}'", b(&path)) };
        let Some(oid) = index_path(&the_repository().index(), &path, &st, 0) else {
            die!("cannot hash {}", b(&path));
        };
        one.oid.set(oid);
    }
}

/// If filespec contains an OID and if that object is missing from the given
/// repository, add that OID to to_fetch.
pub(crate) fn diff_add_if_missing(r: &'static Repository, to_fetch: &mut Vec<ObjectId>, filespec: &DiffFilespec) {
    if filespec.oid_valid.get() && !s_isgitlink(filespec.mode.get()) {
        let oid = filespec.oid.get();
        if r.objects().read_object_info(&oid, None, OBJECT_INFO_FOR_PREFETCH).is_err() {
            to_fetch.push(oid);
        }
    }
}

/// `diff_queued_diff_prefetch()`: prefetches the entries of a queue.
pub(crate) fn diff_queued_diff_prefetch(r: &'static Repository, queue: &[Rc<DiffFilepair>]) {
    let mut to_fetch = Vec::new();
    for p in queue {
        diff_add_if_missing(r, &mut to_fetch, &p.one);
        diff_add_if_missing(r, &mut to_fetch, &p.two);
    }
    // NEEDSWORK: Consider deduplicating the OIDs sent.
    if !to_fetch.is_empty() {
        crate::promisor_remote::promisor_remote_get_direct(r, &to_fetch);
    }
}
