//! Reuse of recorded resolutions of conflicted merges. Ported from rerere.c.

use crate::abspath::is_directory;
use crate::copy::copy_file;
use crate::cstdlib::{c_str, strtol_checked};
use crate::dir::{match_pathspec, read_dir};
use crate::hash::{HashCtx, ObjectId};
use crate::hex::{get_oid_hex, parse_oid_hex};
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::merge_ll::*;
use crate::object_file::set_file_times;
use crate::parse_options::Opt;
use crate::parse_options_cb::opt_uyn;
use crate::path::{repo_git_path, safe_create_dir_in_gitdir};
use crate::pathspec::Pathspec;
use crate::read_cache::{COMMIT_LOCK, IndexState, SKIP_IF_UNCHANGED};
use crate::repository::{Repository, git_path_merge_rr};
use crate::stdio::{Stream, exit};
use crate::string_list::{StringList, StringListItem};
use crate::usage::{b, errno, set_errno, strerror};
use crate::wrapper::{fopen_or_warn, fopen_read, fopen_write, rmdir, stat, unlink, unlink_or_warn, write_in_full};
use crate::xdiff_interface::read_mmfile;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::SystemTime;

pub const RERERE_AUTOUPDATE: u32 = 0o1;
pub const RERERE_NOAUTOUPDATE: u32 = 0o2;
pub const RERERE_READONLY: u32 = 0o4;
/// If MERGE_RR.lock is taken, fail as if rerere were disabled
pub const RERERE_NOWAIT: u32 = 0o10;

const RR_HAS_POSTIMAGE: u8 = 1;
const RR_HAS_PREIMAGE: u8 = 2;
const RR_HAS_BOTH: u8 = RR_HAS_POSTIMAGE | RR_HAS_PREIMAGE;

/// The recorded files of one conflict, for each variant.
struct RerereDir {
    name: Vec<u8>,
    status: RefCell<Vec<u8>>,
}

impl RerereDir {
    fn fit_variant(&self, variant: i32) {
        let mut status = self.status.borrow_mut();
        let nr = usize::try_from(variant).map_or(0, |variant| variant + 1);
        if status.len() < nr {
            status.resize(nr, 0);
        }
    }

    fn status_nr(&self) -> i32 {
        self.status.borrow().len() as i32
    }
}

/// A conflict and one of the variants of it. The variant is -1 while it is not
/// known.
#[derive(Clone)]
pub struct RerereId {
    collection: Rc<RerereDir>,
    variant: i32,
}

impl RerereId {
    fn status(&self) -> u8 {
        let status = self.collection.status.borrow();
        usize::try_from(self.variant).ok().and_then(|variant| status.get(variant).copied()).unwrap_or(0)
    }

    fn set_status(&self, value: u8) {
        let mut status = self.collection.status.borrow_mut();
        if let Some(status) = usize::try_from(self.variant).ok().and_then(|variant| status.get_mut(variant)) {
            *status = value;
        }
    }

    fn assign_variant(&mut self) {
        if self.variant < 0 {
            let status = self.collection.status.borrow();
            self.variant = status.iter().position(|&status| status == 0).unwrap_or(status.len()) as i32;
        }
        self.collection.fit_variant(self.variant);
    }

    /// `rerere_path()`: given the conflict ID and the name of a "file" used for
    /// replaying the recorded resolution (e.g. "preimage", "postimage"), the path
    /// to that filesystem entity.
    pub fn path(&self, repo: &'static Repository, file: &str) -> Vec<u8> {
        let name = b(&self.collection.name);
        repo_git_path(
            repo,
            match self.variant {
                ..=0 => xstrfmt!("rr-cache/{}/{}", name, file),
                variant => xstrfmt!("rr-cache/{}/{}.{}", name, file, variant),
            },
        )
    }

    /// The directory that houses these files.
    pub fn dir(&self, repo: &'static Repository) -> Vec<u8> {
        repo_git_path(repo, xstrfmt!("rr-cache/{}", b(&self.collection.name)))
    }

    fn has_rerere_resolution(&self) -> bool {
        self.status() & RR_HAS_BOTH == RR_HAS_BOTH
    }

    fn remove_variant(&self, r: &'static Repository) {
        unlink_or_warn(&self.path(r, "postimage"));
        unlink_or_warn(&self.path(r, "preimage"));
        self.set_status(0);
    }

    /// Remove the recorded resolution for a given conflict ID
    fn unlink_rr_item(&self, r: &'static Repository) {
        unlink_or_warn(&self.path(r, "thisimage"));
        self.remove_variant(r);
    }
}

/// What is known about a path of the merge_rr list. Conflicted paths that rerere
/// does not handle have neither.
pub enum RerereUtil {
    Id(RerereId),
    /// `RERERE_RESOLVED`: marks paths that have been hand-resolved and added to
    /// the index, after calling [`rerere_remaining`].
    Resolved,
}

pub type MergeRr = StringList<RerereUtil>;

/// `struct rerere_cache`
pub struct RerereCache {
    repo: &'static Repository,
    /// Automatically update cleanly resolved paths to the index.
    autoupdate: bool,
    dirs: RefCell<HashMap<Vec<u8>, Rc<RerereDir>>>,
    write_lock: LockFile,
}

fn is_rr_file(name: &[u8], filename: &[u8]) -> Option<i32> {
    let suffix = name.strip_prefix(filename)?;
    if suffix.is_empty() {
        return Some(0);
    }
    let suffix = suffix.strip_prefix(b".")?;
    let (variant, used) = strtol_checked(suffix)?;
    Some(variant as i32).filter(|variant| used == suffix.len() && (0..i32::MAX).contains(variant))
}

/// `rerere_cache_release()`
impl Drop for RerereCache {
    fn drop(&mut self) {
        self.write_lock.rollback();
    }
}

impl RerereCache {
    fn new(repo: &'static Repository) -> RerereCache {
        RerereCache { repo, autoupdate: false, dirs: RefCell::default(), write_lock: LockFile::new() }
    }

    fn scan_rerere_dir(&self, rr_dir: &RerereDir) {
        let path = repo_git_path(self.repo, xstrfmt!("rr-cache/{}", b(&rr_dir.name)));
        for de in read_dir(&path).into_iter().flatten() {
            for (filename, bit) in [(&b"postimage"[..], RR_HAS_POSTIMAGE), (b"preimage", RR_HAS_PREIMAGE)] {
                if let Some(variant) = is_rr_file(&de.name, filename) {
                    rr_dir.fit_variant(variant);
                    rr_dir.status.borrow_mut()[variant as usize] |= bit;
                }
            }
        }
    }

    fn find_rerere_dir(&self, hex: &[u8]) -> Rc<RerereDir> {
        if let Some(rr_dir) = self.dirs.borrow().get(hex) {
            return rr_dir.clone();
        }
        let rr_dir = Rc::new(RerereDir { name: hex.to_vec(), status: RefCell::default() });
        self.scan_rerere_dir(&rr_dir);
        self.dirs.borrow_mut().insert(hex.to_vec(), rr_dir.clone());
        rr_dir
    }

    fn new_rerere_id(&self, hash: &ObjectId) -> RerereId {
        RerereId { collection: self.find_rerere_dir(hash.to_string().as_bytes()), variant: -1 }
    }

    /// $GIT_DIR/MERGE_RR file is a collection of records, each of which is
    /// "conflict ID", a HT and pathname, terminated with a NUL, and is
    /// used to keep track of the set of paths that "rerere" may need to
    /// work on (i.e. what is left by the previous invocation of "git
    /// rerere" during the current conflict resolution session).
    fn read_rr(&self, rr: &mut MergeRr) {
        let Some(mut input) = fopen_or_warn(git_path_merge_rr(self.repo)) else { return };
        let algo = self.repo.hash_algo();
        let hexsz = algo.hexsz();
        let mut buf = Vec::new();
        while input.read_until(0, &mut buf) {
            // There has to be the hash, tab, path and then NUL
            if buf.len() < hexsz + 2 || get_oid_hex(&buf, algo).is_none() {
                die!("corrupt MERGE_RR");
            }
            let (hex, rest) = buf.split_at(hexsz);
            let (variant, path) = match rest.strip_prefix(b".") {
                None => (Some(0), rest),
                Some(rest) => {
                    let (variant, used) = strtol_checked(rest).unwrap_or_else(|| die!("corrupt MERGE_RR"));
                    // Also keep out of the way of i32::MAX + 1.
                    (Some(variant as i32).filter(|&variant| variant < i32::MAX), &rest[used..])
                }
            };
            let (Some(variant), Some(path)) = (variant, path.strip_prefix(b"\t")) else { die!("corrupt MERGE_RR") };
            let id = RerereId { collection: self.find_rerere_dir(hex), variant };
            // make sure the status has enough space for the variant we are
            // interested in
            id.collection.fit_variant(variant);
            rr.insert(c_str(path)).util = Some(RerereUtil::Id(id));
            buf.clear();
        }
    }

    fn write_rr(&mut self, rr: &MergeRr) -> i32 {
        for item in rr {
            let Some(RerereUtil::Id(id)) = &item.util else { continue };
            assert!(id.variant >= 0, "a conflict without a variant");
            let hex = b(&id.collection.name);
            let buf = match id.variant {
                0 => xstrfmt!("{}\t{}\0", hex, b(&item.string)),
                variant => xstrfmt!("{}.{}\t{}\0", hex, variant, b(&item.string)),
            };
            if !write_in_full(self.write_lock.fd(), &buf) {
                die!("unable to write rerere record");
            }
        }
        if !self.write_lock.commit() {
            die!("unable to write rerere record");
        }
        0
    }
}

/// "rerere" interacts with conflicted file contents using this I/O
/// abstraction.  It reads a conflicted contents from one place via
/// "getline()" method, and optionally can write it out after
/// normalizing the conflicted hunks to the "output".
struct RerereIo<'a> {
    getline: &'a mut dyn FnMut(&mut Vec<u8>) -> bool,
    output: Option<Stream>,
    /// The first error of writing.
    wrerror: Option<i32>,
}

impl RerereIo<'_> {
    fn putmem(&mut self, mem: &[u8]) {
        if let Some(output) = self.output.as_mut().filter(|_| self.wrerror.is_none()) {
            output.write(mem);
            if output.error() {
                self.wrerror = Some(errno());
            }
        }
    }
}

/// A failure that has not been reported.
struct Unparsable;

fn putconflict(buf: &mut Vec<u8>, ch: u8, size: i32) {
    buf.resize(buf.len() + size.max(0) as usize, ch);
    buf.push(b'\n');
}

fn handle_conflict(
    out: &mut Vec<u8>,
    io: &mut RerereIo<'_>,
    marker_size: i32,
    ctx: Option<&mut HashCtx>,
) -> Result<(), Unparsable> {
    #[derive(PartialEq)]
    enum Hunk {
        Side1,
        Side2,
        Original,
    }
    let mut hunk = Hunk::Side1;
    let (mut one, mut two, mut buf) = (Vec::new(), Vec::new(), Vec::new());

    while (io.getline)(&mut buf) {
        match is_conflict_marker_line(&buf, marker_size) {
            Some(b'<') => {
                let side = if hunk == Hunk::Side1 { &mut one } else { &mut two };
                handle_conflict(side, io, marker_size, None)?;
            }
            Some(b'|') => {
                if hunk != Hunk::Side1 {
                    break;
                }
                hunk = Hunk::Original;
            }
            Some(b'=') => {
                if hunk != Hunk::Side1 && hunk != Hunk::Original {
                    break;
                }
                hunk = Hunk::Side2;
            }
            Some(b'>') => {
                if hunk != Hunk::Side2 {
                    break;
                }
                if one > two {
                    std::mem::swap(&mut one, &mut two);
                }
                putconflict(out, b'<', marker_size);
                out.extend_from_slice(&one);
                putconflict(out, b'=', marker_size);
                out.extend_from_slice(&two);
                putconflict(out, b'>', marker_size);
                if let Some(ctx) = ctx {
                    for side in [one, two] {
                        ctx.update(side);
                        ctx.update([0]);
                    }
                }
                return Ok(());
            }
            _ => match hunk {
                Hunk::Side1 => one.extend_from_slice(&buf),
                Hunk::Original => {} // discard
                Hunk::Side2 => two.extend_from_slice(&buf),
            },
        }
    }
    Err(Unparsable)
}

/// Read contents a file with conflicts, normalize the conflicts
/// by (1) discarding the common ancestor version in diff3-style,
/// (2) reordering our side and their side so that whichever sorts
/// alphabetically earlier comes before the other one, while
/// computing the "conflict ID", which is just a hash of
/// one side of the conflict, NUL, the other side of the conflict,
/// and NUL concatenated together.
///
/// Returns the conflict ID, or `None` if there are no conflict hunks.
fn handle_path(
    r: &'static Repository,
    io: &mut RerereIo<'_>,
    marker_size: i32,
) -> Result<Option<ObjectId>, Unparsable> {
    let mut ctx = HashCtx::new(r.hash_algo());
    let mut buf = Vec::new();
    let mut has_conflicts = false;
    while (io.getline)(&mut buf) {
        if is_conflict_marker_line(&buf, marker_size) == Some(b'<') {
            let mut out = Vec::new();
            handle_conflict(&mut out, io, marker_size, Some(&mut ctx))?;
            has_conflicts = true;
            io.putmem(&out);
        } else {
            // Upstream writes lines that contain a NUL only up to that.
            io.putmem(c_str(&buf));
        }
    }
    Ok(has_conflicts.then(|| ctx.finish()))
}

/// Scan the path for conflicts, do the [`handle_path`] thing above. `Err` after
/// an error message.
fn handle_file(istate: &IndexState, path: &[u8], output: Option<&[u8]>) -> Result<Option<ObjectId>, ()> {
    let marker_size = ll_merge_marker_size(Some(istate), path);
    let Some(mut input) = fopen_read(path) else {
        error_errno!("could not open '{}'", b(path));
        return Err(());
    };
    let mut getline = |buf: &mut Vec<u8>| {
        buf.clear();
        input.read_until(b'\n', buf)
    };
    let mut io = RerereIo { getline: &mut getline, output: None, wrerror: None };
    if let Some(output) = output {
        io.output = fopen_write(output, libc::O_TRUNC);
        if io.output.is_none() {
            error_errno!("could not write '{}'", b(output));
            return Err(());
        }
    }

    let has_conflicts = handle_path(istate.repo, &mut io, marker_size);

    if let Some(err) = io.wrerror {
        error!("there were errors while writing '{}' ({})", b(path), strerror(err));
    }
    if io.output.is_some_and(|output| !output.close()) {
        error_errno!("failed to flush '{}'", b(path));
        io.wrerror = Some(errno());
    }
    if let (Some(output), true) = (output, has_conflicts.is_err() || io.wrerror.is_some()) {
        unlink_or_warn(output);
    }
    let Ok(has_conflicts) = has_conflicts else {
        error!("could not parse conflict hunks in '{}'", b(path));
        return Err(());
    };
    if io.wrerror.is_some() { Err(()) } else { Ok(has_conflicts) }
}

#[derive(PartialEq)]
enum ConflictType {
    Resolved,
    Punted,
    ThreeStaged,
}

/// Look at a cache entry at "i" and see if it is not conflicting,
/// conflicting and we are willing to handle, or conflicting and
/// we are unable to handle.
/// Return the cache index to be looked at next, by skipping the
/// stages we have already looked at in this invocation of this
/// function.
fn check_one_conflict(istate: &IndexState, mut i: usize) -> (usize, ConflictType) {
    let e = istate.ce(i);
    if e.stage() == 0 {
        return (i + 1, ConflictType::Resolved);
    }
    while istate.get(i).is_some_and(|ce| ce.stage() == 1) {
        i += 1;
    }
    // Only handle regular files with both stages #2 and #3
    let mut type_ = ConflictType::Punted;
    if let (Some(e2), Some(e3)) = (istate.get(i), istate.get(i + 1))
        && e2.stage() == 2
        && e3.stage() == 3
        && e.same_name(&e3)
        && e2.is_reg()
        && e3.is_reg()
    {
        type_ = ConflictType::ThreeStaged;
    }
    // Skip the entries with the same name
    while istate.get(i).is_some_and(|ce| e.same_name(&ce)) {
        i += 1;
    }
    (i, type_)
}

fn for_each_conflict(istate: &IndexState, mut f: impl FnMut(&[u8], ConflictType)) {
    let mut i = 0;
    while i < istate.nr() {
        let (next, conflict_type) = check_one_conflict(istate, i);
        f(istate.ce(i).name(), conflict_type);
        i = next;
    }
}

/// Scan the index and find paths that have conflicts that rerere can
/// handle, i.e. the ones that have both stages #2 and #3.
///
/// NEEDSWORK: we do not record or replay a previous "resolve by
/// deletion" for a delete-modify conflict, as that is inherently risky
/// without knowing what modification is being discarded.  The only
/// safe case, i.e. both side doing the deletion and modification that
/// are identical to the previous round, might want to be handled,
/// though.
fn find_conflict(r: &'static Repository) -> StringList {
    let mut conflict = StringList::new();
    r.read_index();
    for_each_conflict(&r.index(), |name, conflict_type| {
        if conflict_type == ConflictType::ThreeStaged {
            conflict.insert(name);
        }
    });
    conflict
}

/// The merge_rr list is meant to hold outstanding conflicted paths
/// that rerere could handle.  Abuse the list by adding other types of
/// entries to allow the caller to show "rerere remaining".
///
/// - Conflicted paths that rerere does not handle are added
/// - Conflicted paths that have been resolved are marked as such.
///
/// Do *not* write MERGE_RR file out after calling this function.
///
/// NEEDSWORK: we may want to fix the caller that implements "rerere
/// remaining" to do this without abusing merge_rr.
pub fn rerere_remaining(r: &'static Repository, merge_rr: &mut MergeRr) {
    if rerere_cache_setup(r, merge_rr, RERERE_READONLY).is_none() {
        return;
    }
    r.read_index();
    for_each_conflict(&r.index(), |name, conflict_type| match conflict_type {
        ConflictType::Punted => {
            merge_rr.insert(name);
        }
        ConflictType::Resolved => {
            if let Some(it) = merge_rr.lookup_mut(name) {
                it.util = Some(RerereUtil::Resolved);
            }
        }
        ConflictType::ThreeStaged => {}
    });
}

/// Try using the given conflict resolution "ID" to see
/// if that recorded conflict resolves cleanly what we
/// got in the "cur".
fn try_merge(istate: &IndexState, id: &RerereId, path: &[u8], cur: Vec<u8>) -> Option<Vec<u8>> {
    let base = read_mmfile(&id.path(istate.repo, "preimage"))?;
    let other = read_mmfile(&id.path(istate.repo, "postimage"))?;
    // A three-way merge. Note that this honors user-customizable
    // low-level merge driver settings.
    let side = |content| LlMergeFile { content, label: Some(b"") };
    let base = LlMergeFile { content: base, label: None };
    let (ret, result) = ll_merge(path, base, side(cur), side(other), Some(istate), &LlMergeOptions::default());
    (ret == LlMergeResult::Ok).then_some(result)
}

/// Find the conflict identified by "id"; the change between its
/// "preimage" (i.e. a previous contents with conflict markers) and its
/// "postimage" (i.e. the corresponding contents with conflicts
/// resolved) may apply cleanly to the contents stored in "path", i.e.
/// the conflict this time around.
///
/// Returns whether the recorded resolution has been replayed.
fn merge(istate: &IndexState, id: &RerereId, path: &[u8]) -> bool {
    let repo = istate.repo;
    // Normalize the conflicts in path and write it out to
    // "thisimage" temporary file.
    let thisimage = id.path(repo, "thisimage");
    if handle_file(istate, path, Some(&thisimage)).is_err() {
        return false;
    }
    let Some(result) = read_mmfile(&thisimage).and_then(|cur| try_merge(istate, id, path, cur)) else { return false };

    // A successful replay of recorded resolution.
    // Mark that "postimage" was used to help gc.
    let postimage = id.path(repo, "postimage");
    if !set_file_times(&postimage, None) {
        warning_errno!("failed utime() on '{}'", b(&postimage));
    }

    // Update "path" with the resolution
    let Some(mut f) = fopen_write(path, libc::O_TRUNC) else {
        error_errno!("could not open '{}'", b(path));
        return false;
    };
    set_errno(0);
    f.write(&result);
    // Upstream takes the result of fwrite() for an empty file for an error.
    if f.error() || result.is_empty() {
        error_errno!("could not write '{}'", b(path));
    }
    if !f.close() {
        error_errno!("writing '{}' failed", b(path));
        return false;
    }
    true
}

fn update_paths(r: &'static Repository, update: &StringList) {
    let mut index_lock = LockFile::new();
    r.hold_locked_index(&mut index_lock, LOCK_DIE_ON_ERROR);
    let index = r.index();
    for item in update {
        if !index.add_file_to_index(&item.string, 0) {
            exit(128);
        }
        eprintf!("{}\n", tr!("Staged '{}' using previous resolution.", b(&item.string)));
    }
    if !index.write_locked(&mut index_lock, COMMIT_LOCK | SKIP_IF_UNCHANGED) {
        die!("unable to write new index file");
    }
}

/// The path indicated by rr_item may still have conflict for which we
/// have a recorded resolution, in which case replay it and optionally
/// update it.  Or it may have been resolved by the user and we may
/// only have the preimage for that conflict, in which case the result
/// needs to be recorded as a resolution in a postimage file.
fn do_rerere_one_path(cache: &RerereCache, rr_item: &mut StringListItem<RerereUtil>, update: &mut StringList) {
    let repo = cache.repo;
    let istate = &*repo.index();
    let path = &rr_item.string;
    let Some(RerereUtil::Id(id)) = &mut rr_item.util else { return };

    // Has the user resolved it already?
    if id.variant >= 0 {
        let Ok(conflicts) = handle_file(istate, path, None) else { return };
        if conflicts.is_none() {
            let postimage = id.path(repo, "postimage");
            if !copy_file(repo, &postimage, path, 0o666) {
                if id.status() & RR_HAS_POSTIMAGE == 0 {
                    unlink_or_warn(&postimage);
                }
                error_errno!("could not copy resolution for '{}'", b(path));
                return;
            }
            id.set_status(id.status() | RR_HAS_POSTIMAGE);
            eprintf!("{}\n", tr!("Recorded resolution for '{}'.", b(path)));
            rr_item.util = None;
            return;
        }
        // There may be other variants that can cleanly
        // replay.  Try them and update the variant number for
        // this one.
    }

    // Does any existing resolution apply cleanly?
    for variant in 0..id.collection.status_nr() {
        let vid = RerereId { variant, ..id.clone() };
        if !vid.has_rerere_resolution() || !merge(istate, &vid, path) {
            continue; // failed to replay
        }
        // If there already is a different variant that applies
        // cleanly, there is no point maintaining our own variant.
        if 0 <= id.variant && id.variant != variant {
            id.remove_variant(repo);
        }
        if cache.autoupdate {
            update.insert(path.as_slice());
        } else {
            eprintf!("{}\n", tr!("Resolved '{}' using previous resolution.", b(path)));
        }
        rr_item.util = None;
        return;
    }

    // None of the existing one applies; we need a new variant
    id.assign_variant();
    if handle_file(istate, path, Some(&id.path(repo, "preimage"))).is_err() {
        return;
    }
    if id.status() & RR_HAS_POSTIMAGE != 0 {
        let path = id.path(repo, "postimage");
        if unlink(&path) != 0 {
            die_errno!("cannot unlink stray '{}'", b(&path));
        }
    }
    id.set_status(RR_HAS_PREIMAGE);
    eprintf!("{}\n", tr!("Recorded preimage for '{}'", b(path)));
}

fn do_plain_rerere(cache: &mut RerereCache, rr: &mut MergeRr) -> i32 {
    let r = cache.repo;
    let mut update = StringList::new();

    // MERGE_RR records paths with conflicts immediately after
    // merge failed.  Some of the conflicted paths might have been
    // hand resolved in the working tree since then, but the
    // initial run would catch all and register their preimages.
    for path in find_conflict(r).strings() {
        // Ask handle_file() to scan and assign a
        // conflict ID.  No need to write anything out
        // yet.
        let ret = handle_file(&r.index(), path, None);
        if !matches!(ret, Ok(None))
            && let Some(StringListItem { util: Some(RerereUtil::Id(id)), .. }) = rr.remove(path)
        {
            id.remove_variant(r);
        }
        let Ok(Some(hash)) = ret else { continue };

        let id = cache.new_rerere_id(&hash);
        // Ensure that the directory exists.
        safe_create_dir_in_gitdir(r, &id.dir(r));
        rr.insert(path).util = Some(RerereUtil::Id(id));
    }

    rr.for_each(|item| {
        do_rerere_one_path(cache, item, &mut update);
        0
    });

    if !update.is_empty() {
        update_paths(r, &update);
    }
    cache.write_rr(rr)
}

fn is_rerere_enabled(r: &'static Repository) -> bool {
    if let Some(enabled) = r.rerere_cache_enabled.get() {
        return enabled;
    }
    let configured = r.config_get_bool("rerere.enabled");
    let enabled = configured != Some(false) && {
        let dir = repo_git_path(r, "rr-cache");
        let rr_cache_exists = is_directory(&dir);
        if configured.is_some() && !rr_cache_exists && safe_create_dir_in_gitdir(r, &dir) != 0 {
            die!("could not create directory '{}'", b(&dir));
        }
        configured.is_some() || rr_cache_exists
    };
    r.rerere_cache_enabled.set(Some(enabled));
    enabled
}

/// Reads MERGE_RR, and locks it unless the flags have `RERERE_READONLY`. `None`
/// if rerere is disabled.
pub fn rerere_cache_setup(r: &'static Repository, merge_rr: &mut MergeRr, flags: u32) -> Option<RerereCache> {
    if !is_rerere_enabled(r) {
        return None;
    }
    let mut cache = RerereCache::new(r);
    cache.autoupdate = r.config_get_bool("rerere.autoupdate").unwrap_or(false);
    let mut lock_timeout_ms = r.config_get_int("rerere.locktimeout").unwrap_or(1000);

    if flags & (RERERE_AUTOUPDATE | RERERE_NOAUTOUPDATE) != 0 {
        cache.autoupdate = flags & RERERE_AUTOUPDATE != 0;
    }
    if flags & RERERE_READONLY != 0 && flags & RERERE_NOWAIT != 0 {
        BUG!("RERERE_NOWAIT does not apply with RERERE_READONLY");
    }
    if flags & RERERE_READONLY == 0 {
        let mut lock_flags = LOCK_DIE_ON_ERROR;
        if flags & RERERE_NOWAIT != 0 {
            lock_flags = 0;
            lock_timeout_ms = 0;
        }
        // Another process may hold the lock for a while, e.g.
        // "git rerere gc" while it prunes rr-cache, so by default
        // wait for it instead of dying right away.
        if cache.write_lock.hold_timeout(r, git_path_merge_rr(r), lock_flags, lock_timeout_ms.into()) < 0 {
            return None;
        }
    }
    cache.read_rr(merge_rr);
    Some(cache)
}

/// The main entry point that is called internally from codepaths that
/// perform mergy operations, possibly leaving conflicted index entries
/// and working tree files.
pub fn repo_rerere(r: &'static Repository, flags: u32) -> i32 {
    let mut merge_rr = MergeRr::new();
    let Some(mut cache) = rerere_cache_setup(r, &mut merge_rr, flags) else { return 0 };
    do_plain_rerere(&mut cache, &mut merge_rr)
}

/// Like [`handle_file`] for the stages in the index, but without messages. Also
/// fails if the path is not conflicted.
fn handle_cache(istate: &IndexState, path: &[u8], output: Option<&[u8]>) -> Result<Option<ObjectId>, Unparsable> {
    let marker_size = ll_merge_marker_size(Some(istate), path);

    // Reproduce the conflicted merge in-core
    let Err(mut pos) = istate.name_pos(path) else { return Err(Unparsable) };
    let mut mmfile: [Option<Vec<u8>>; 3] = Default::default();
    while let Some(ce) = istate.get(pos).filter(|ce| ce.name() == path) {
        pos += 1;
        // An entry of stage 0 would have been found above.
        let mmfile = &mut mmfile[ce.stage() as usize - 1];
        if mmfile.is_none() {
            let object = istate.repo.objects().read_object(&ce.oid());
            *mmfile = Some(object.unwrap_or_else(|| die!("unable to read {}", ce.oid())).1);
        }
    }
    let [base, ours, theirs] = mmfile.map(Option::unwrap_or_default);

    // NEEDSWORK: handle conflicts from merges with
    // merge.renormalize set, too?
    let (_, result) = ll_merge(
        path,
        LlMergeFile { content: base, label: None },
        LlMergeFile { content: ours, label: Some(b"ours") },
        LlMergeFile { content: theirs, label: Some(b"theirs") },
        Some(istate),
        &LlMergeOptions::default(),
    );

    let mut lines = result.split_inclusive(|&c| c == b'\n');
    let mut getline = |buf: &mut Vec<u8>| {
        buf.clear();
        lines.next().is_some_and(|line| {
            buf.extend_from_slice(line);
            true
        })
    };
    let output = output.and_then(|output| fopen_write(output, libc::O_TRUNC));
    let mut io = RerereIo { getline: &mut getline, output, wrerror: None };

    // Grab the conflict ID and optionally write the original
    // contents with conflict markers out.
    let has_conflicts = handle_path(istate.repo, &mut io, marker_size);
    if let Some(output) = io.output {
        output.close();
    }
    has_conflicts
}

fn rerere_forget_one_path(cache: &RerereCache, path: &[u8], rr: &mut MergeRr) -> i32 {
    let repo = cache.repo;
    let istate = &*repo.index();

    // Recreate the original conflict from the stages in the
    // index and compute the conflict ID
    let Ok(Some(hash)) = handle_cache(istate, path, None) else {
        return error!("could not parse conflict hunks in '{}'", b(path));
    };

    // Nuke the recorded resolution for the conflict
    let mut id = cache.new_rerere_id(&hash);
    id.variant = 0;
    while id.variant < id.collection.status_nr() {
        if id.has_rerere_resolution() {
            let thisimage = id.path(repo, "thisimage");
            _ = handle_cache(istate, path, Some(&thisimage));
            let Some(cur) = read_mmfile(&thisimage) else {
                return error!("failed to update conflicted state in '{}'", b(path));
            };
            if try_merge(istate, &id, path, cur).is_some() {
                break;
            }
        }
        id.variant += 1;
    }
    if id.collection.status_nr() <= id.variant {
        return error!("no remembered resolution for '{}'", b(path));
    }

    let filename = id.path(repo, "postimage");
    if unlink(&filename) != 0 {
        if errno() == libc::ENOENT {
            return error!("no remembered resolution for '{}'", b(path));
        }
        return error_errno!("cannot unlink '{}'", b(&filename));
    }

    // Update the preimage so that the user can resolve the
    // conflict in the working tree, run us again to record
    // the postimage.
    _ = handle_cache(istate, path, Some(&id.path(repo, "preimage")));
    eprintf!("{}\n", tr!("Updated preimage for '{}'", b(path)));

    // And remember that we can record resolution for this
    // conflict when the user is done.
    rr.insert(path).util = Some(RerereUtil::Id(id));
    eprintf!(_("Forgot resolution for '{}'\n"), b(path));
    0
}

pub fn rerere_forget(r: &'static Repository, pathspec: &Pathspec) -> i32 {
    r.read_index();
    let mut merge_rr = MergeRr::new();
    let Some(mut cache) = rerere_cache_setup(r, &mut merge_rr, RERERE_NOAUTOUPDATE) else { return 0 };

    // The paths may have been resolved (incorrectly);
    // recover the original conflicted state and then
    // find the conflicted paths.
    r.index().unmerge(pathspec, 0);
    for path in find_conflict(r).strings() {
        if match_pathspec(Some(&r.index()), pathspec, path, 0, None, false) != 0 {
            rerere_forget_one_path(&cache, path, &mut merge_rr);
        }
    }
    cache.write_rr(&merge_rr)
}

// Garbage collection support

/// Before when to prune resolved and unresolved conflicts.
struct Cutoffs {
    resolve: u64,
    noresolve: u64,
}

impl Cutoffs {
    fn new(r: &'static Repository) -> Cutoffs {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |now| now.as_secs());
        let cutoff = |key, days: u64| match r.config_get_expiry_in_days(key, now) {
            Some(Some(cutoff)) => cutoff,
            _ => now.wrapping_sub(days * 86400),
        };
        Cutoffs { resolve: cutoff("gc.rerereresolved", 60), noresolve: cutoff("gc.rerereunresolved", 15) }
    }

    fn rerere_id_is_stale(&self, r: &'static Repository, id: &RerereId) -> bool {
        let mtime = |file| stat(&id.path(r, file)).map_or(0, |st| st.st_mtime as u64);
        let last_used_at = mtime("postimage");
        if last_used_at != 0 {
            return last_used_at < self.resolve;
        }
        let created_at = mtime("preimage");
        created_at != 0 && created_at < self.noresolve
    }
}

/// Does the basename in "path" look plausibly like an rr-cache entry?
fn is_rr_cache_dirname(r: &'static Repository, path: &[u8]) -> bool {
    parse_oid_hex(path, r.hash_algo()).is_some_and(|(_, end)| end.is_empty())
}

/// Check whether garbage collection for rerere entries is needed, which is
/// the case when there's at least `limit` stale entries that would be pruned.
pub fn rerere_gc_needed(r: &'static Repository, limit: usize) -> bool {
    let cache = RerereCache::new(r);
    let Some(dir) = read_dir(&repo_git_path(r, "rr-cache")) else { return false };
    let cutoffs = Cutoffs::new(r);
    let mut count = 0;
    // We estimate the number of stale entries by only considering
    // those starting with "17". This is the same strategy that we
    // use for estimating the number of loose objects.
    for e in dir.filter(|e| e.name.starts_with(b"17") && is_rr_cache_dirname(r, &e.name)) {
        let collection = cache.find_rerere_dir(&e.name);
        for variant in 0..collection.status_nr() {
            if cutoffs.rerere_id_is_stale(r, &RerereId { collection: collection.clone(), variant }) {
                count += 256;
                if count >= limit {
                    return true;
                }
            }
        }
    }
    false
}

pub fn rerere_gc(r: &'static Repository, rr: &mut MergeRr, flags: u32) {
    let Some(cache) = rerere_cache_setup(r, rr, flags) else { return };
    let cutoffs = Cutoffs::new(r);
    let Some(dir) = read_dir(&repo_git_path(r, "rr-cache")) else {
        die_errno!("unable to open rr-cache directory");
    };
    let mut to_remove = Vec::new();
    // Collect stale conflict IDs ...
    for e in dir.filter(|e| is_rr_cache_dirname(r, &e.name)) {
        let collection = cache.find_rerere_dir(&e.name);
        for variant in 0..collection.status_nr() {
            let id = RerereId { collection: collection.clone(), variant };
            if cutoffs.rerere_id_is_stale(r, &id) {
                id.unlink_rr_item(r);
            }
        }
        if collection.status.borrow().iter().all(|&status| status == 0) {
            to_remove.push(e.name);
        }
    }
    // ... and then remove the empty directories
    for name in to_remove {
        rmdir(&repo_git_path(r, xstrfmt!("rr-cache/{}", b(&name))));
    }
}

/// During a conflict resolution, after "rerere" recorded the
/// preimages, abandon them if the user did not resolve them or
/// record their resolutions.  And drop $GIT_DIR/MERGE_RR.
///
/// NEEDSWORK: shouldn't we be calling this from "reset --hard"?
pub fn rerere_clear(r: &'static Repository, merge_rr: &mut MergeRr) {
    let Some(_cache) = rerere_cache_setup(r, merge_rr, 0) else { return };
    for item in &*merge_rr {
        if let Some(RerereUtil::Id(id)) = &item.util
            && !id.has_rerere_resolution()
        {
            id.unlink_rr_item(r);
            rmdir(&id.dir(r));
        }
    }
    unlink_or_warn(git_path_merge_rr(r));
}

/// `OPT_RERERE_AUTOUPDATE()`
pub fn opt_rerere_autoupdate(v: &Cell<i32>) -> Opt<'_> {
    opt_uyn(0, "rerere-autoupdate", v, "update the index with reused conflict resolution if possible")
}
