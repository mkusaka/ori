//! The part of the index that remembers which files a file system monitor has not
//! seen changing. Ported from fsmonitor.c and fsmonitor.h.

use crate::dir::{add_untracked_cache, untracked_cache_invalidate_path, untracked_cache_invalidate_trimmed_path};
use crate::ewah::EwahBitmap;
use crate::fsmonitor_ipc;
use crate::fsmonitor_settings::{FsmonitorMode, FsmonitorReason};
use crate::object::s_isgitlink;
use crate::read_cache::*;
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, capture_command};
use crate::trace::{TraceKey, getnanotime, performance_fl};
use crate::trace2;
use crate::usage::b;
use std::cell::Cell;

const INDEX_EXTENSION_VERSION1: u32 = 1;
const INDEX_EXTENSION_VERSION2: u32 = 2;
const HOOK_INTERFACE_VERSION1: i32 = 1;
const HOOK_INTERFACE_VERSION2: i32 = 2;

pub static TRACE_FSMONITOR: TraceKey = TraceKey::new("GIT_TRACE_FSMONITOR");

/// The content of the "FSMN" extension; what follows an error is missing.
#[derive(Default)]
pub struct FsmonitorExtension {
    last_update: Option<Vec<u8>>,
    dirty: Option<EwahBitmap>,
}

/// Parses the "FSMN" extension; may be called by any thread.
pub fn read_fsmonitor_extension(data: &[u8]) -> FsmonitorExtension {
    let mut out = FsmonitorExtension::default();
    // Upstream only checks the size of the smallest extension.
    let too_short = || _ = error!("corrupt fsmonitor extension (too short)");
    let Some((version, rest)) = data.split_first_chunk().filter(|_| data.len() >= 4 + 1 + 4) else {
        too_short();
        return out;
    };
    let (last_update, rest) = match u32::from_be_bytes(*version) {
        INDEX_EXTENSION_VERSION1 => match rest.split_first_chunk() {
            Some((timestamp, rest)) => (u64::from_be_bytes(*timestamp).to_string().into_bytes(), rest),
            None => {
                too_short();
                return out;
            }
        },
        INDEX_EXTENSION_VERSION2 => match rest.iter().position(|&c| c == 0) {
            Some(len) => (rest[..len].to_vec(), &rest[len + 1..]),
            None => {
                too_short();
                return out;
            }
        },
        version => {
            error!("bad fsmonitor version {}", version as i32);
            return out;
        }
    };
    out.last_update = Some(last_update);
    let mut dirty = EwahBitmap::new();
    let parsed = rest.split_first_chunk().and_then(|(ewah_size, rest)| {
        let ewah_size = u32::from_be_bytes(*ewah_size) as usize;
        (dirty.read_mmap(rest.get(..ewah_size)?)? == ewah_size).then_some(())
    });
    match parsed {
        Some(()) => out.dirty = Some(dirty),
        None => _ = error!("failed to parse ewah bitmap reading fsmonitor index extension"),
    }
    out
}

fn fsmonitor_hook_version() -> Option<i32> {
    let hook_version = the_repository().config_get_int("core.fsmonitorhookversion")?;
    if matches!(hook_version, HOOK_INTERFACE_VERSION1 | HOOK_INTERFACE_VERSION2) {
        return Some(hook_version);
    }
    warning!("Invalid hook version '{}' in core.fsmonitorhookversion. Must be 1 or 2.", hook_version);
    None
}

/// Call the query-fsmonitor hook passing the last update token of the saved
/// results.
fn query_fsmonitor_hook(r: &'static Repository, version: i32, last_update: &[u8]) -> Option<Vec<u8>> {
    let hook_path = r.fsmonitor_hook_path().filter(|_| r.fsmonitor_mode() == FsmonitorMode::Hook)?;
    let mut cp = ChildProcess {
        args: vec![hook_path, version.to_string().into_bytes(), last_update.to_vec()],
        use_shell: true,
        dir: the_repository().work_tree().map(<[u8]>::to_vec),
        ..ChildProcess::default()
    };
    trace2::region_enter("fsm_hook", "query", None);
    let mut query_result = Vec::new();
    let result = capture_command(&mut cp, &mut query_result, 1024);
    if result != 0 {
        trace2::data_intmax("fsm_hook", None, "query/failed", result.into());
    } else {
        trace2::data_intmax("fsm_hook", None, "query/response-length", query_result.len() as i64);
    }
    trace2::region_leave("fsm_hook", "query", None);
    (result == 0).then_some(query_result)
}

/// Invalidate the FSM bit on this CE.  This is like mark_fsmonitor_invalid() but
/// we've already handled the untracked-cache, so let's not repeat that work.  This
/// also lets us have a different trace message so that we can see everything that
/// was done as part of the refresh-callback.
fn invalidate_ce_fsm(ce: &CacheEntry) {
    if ce.has(CE_FSMONITOR_VALID) {
        trace_printf_key!(&TRACE_FSMONITOR, "fsmonitor_refresh_callback INV: '{}'", b(ce.name()));
        ce.clear_flags(CE_FSMONITOR_VALID);
    }
}

/// The string up to the first NUL.
fn first_string(data: &[u8]) -> &[u8] {
    &data[..data.iter().position(|&c| c == 0).unwrap_or(data.len())]
}

/// The number of pathnames that we need to receive from FSMonitor before we force
/// the index to be updated.
///
/// Note that any pathname within the set of received paths MAY cause cache-entry
/// or istate flag bits to be updated and thus cause the index to be updated on
/// disk.
///
/// However, the response may contain many paths (such as ignored paths) that will
/// not update any flag bits.  And thus not force the index to be updated.  (This
/// is fine and normal.)  It also means that the token will not be updated in the
/// FSMonitor index extension.  So the next Git command will find the same token in
/// the index, make the same token-relative request, and receive the same response
/// (plus any newly changed paths).  If this response is large (and continues to
/// grow), performance could be impacted.
///
/// The value chosen here does not need to be precise.  The index will be updated
/// automatically the first time the user touches a tracked file and causes a
/// command like `git status` to update an mtime to be updated and/or set a flag
/// bit.
const FSMONITOR_FORCE_UPDATE_THRESHOLD: usize = 100;

impl IndexState {
    fn assert_index_minimum(&self, pos: usize) {
        if pos > self.nr() {
            BUG!("fsmonitor_dirty has more entries than the index ({} > {})", pos, self.nr());
        }
    }

    pub(crate) fn apply_fsmonitor_extension(&self, fsmonitor: FsmonitorExtension) {
        if let Some(last_update) = &fsmonitor.last_update
            && let Some(dirty) = &fsmonitor.dirty
        {
            if self.split_index.borrow().is_none() {
                self.assert_index_minimum(dirty.bit_size());
            }
            trace2::data_string("index", None, "extension/fsmn/read/token", last_update);
            trace_printf_key!(&TRACE_FSMONITOR, "read fsmonitor extension successful '{}'", b(last_update));
        }
        *self.fsmonitor_last_update.borrow_mut() = fsmonitor.last_update;
        *self.fsmonitor_dirty.borrow_mut() = fsmonitor.dirty;
    }

    /// `fill_fsmonitor_bitmap()`: fill the fsmonitor_dirty ewah bits with their
    /// state from the index, before it is split during writing.
    pub(crate) fn fill_fsmonitor_bitmap(&self) {
        let mut dirty = EwahBitmap::new();
        for (i, ce) in self.entries().iter().filter(|ce| !ce.has(CE_REMOVE)).enumerate() {
            if !ce.has(CE_FSMONITOR_VALID) {
                dirty.set(i);
            }
        }
        *self.fsmonitor_dirty.borrow_mut() = Some(dirty);
    }

    pub(crate) fn write_fsmonitor_extension(&self, sb: &mut Vec<u8>) {
        let Some(dirty) = self.fsmonitor_dirty.take() else { BUG!("fill_fsmonitor_bitmap() was not called") };
        if self.split_index.borrow().is_none() {
            self.assert_index_minimum(dirty.bit_size());
        }
        let last_update = self.fsmonitor_last_update.borrow();
        let last_update = last_update.as_deref().unwrap_or_default();
        sb.extend_from_slice(&INDEX_EXTENSION_VERSION2.to_be_bytes());
        sb.extend_from_slice(last_update);
        sb.push(0); // Want to keep a NUL

        let mut bitmap = Vec::new();
        dirty.serialize_strbuf(&mut bitmap);
        sb.extend_from_slice(&(bitmap.len() as u32).to_be_bytes());
        sb.extend_from_slice(&bitmap);

        trace2::data_string("index", None, "extension/fsmn/write/token", last_update);
        trace_printf_key!(&TRACE_FSMONITOR, "write fsmonitor extension successful '{}'", b(last_update));
    }

    /// Use the name-hash to do a case-insensitive cache-entry lookup with the
    /// pathname and invalidate the cache-entry.
    ///
    /// Returns the number of cache-entries that we invalidated.
    fn handle_using_name_hash_icase(&self, name: &[u8]) -> usize {
        let Some(ce) = self.file_exists(name, true) else { return 0 };
        // A case-insensitive search in the name-hash using the observed pathname
        // found a cache-entry, so the observed path is case-incorrect.
        // Invalidate the cache-entry and use the correct spelling from the
        // cache-entry to invalidate the untracked-cache.  Since we now have
        // sparse-directories in the index, the observed pathname may represent a
        // regular file or a sparse-index directory.
        //
        // Note that we should not have seen FSEvents for a sparse-index
        // directory, but we handle it just in case.
        //
        // Either way, we know that there are not any cache-entries for children
        // inside the cone of the directory, so we don't need to do the usual
        // scan.
        trace_printf_key!(&TRACE_FSMONITOR, "fsmonitor_refresh_callback MAP: '{}' '{}'", b(name), b(ce.name()));

        // NEEDSWORK: We used the name-hash to find the correct case-spelling of
        // the pathname in the cache-entry[], so technically this is a tracked
        // file or a sparse-directory. It should not have any entries in the
        // untracked-cache, so we should not need to use the case-corrected
        // spelling to invalidate the untracked-cache.  So we may not need to do
        // this.  For now, I'm going to be conservative and always do it; we can
        // revisit this later.
        untracked_cache_invalidate_trimmed_path(self, ce.name(), false);
        invalidate_ce_fsm(&ce);
        1
    }

    /// Use the dir-name-hash to find the correct-case spelling of the directory.
    /// Use the canonical spelling to invalidate all of the cache-entries within
    /// the matching cone.
    ///
    /// Returns the number of cache-entries that we invalidated.
    fn handle_using_dir_name_hash_icase(&self, name: &[u8]) -> usize {
        let Some(mut canonical_path) = self.dir_find(name.strip_suffix(b"/").unwrap_or(name)) else {
            return 0; // name is untracked
        };
        if name.starts_with(&canonical_path) {
            // Our caller already tried an exact match and failed to find one.
            BUG!("handle_using_dir_name_hash_icase({}) did not exact match", b(name));
        }
        trace_printf_key!(&TRACE_FSMONITOR, "fsmonitor_refresh_callback MAP: '{}' '{}'", b(name), b(&canonical_path));
        // The dir-name-hash only tells us the corrected spelling of the prefix.
        // We have to use this canonical path to do a lookup in the cache-entry
        // array so that we repeat the original search using the case-corrected
        // spelling.
        canonical_path.push(b'/');
        self.handle_path_with_trailing_slash(&canonical_path, self.name_pos(&canonical_path))
    }

    /// The daemon sent an observed pathname without a trailing slash. (This is the
    /// normal case.)  We do not know if it is a tracked or untracked file, a
    /// sparse-directory, or a populated directory (on a platform such as Windows
    /// where FSEvents are not qualified).
    ///
    /// The pathname contains the observed case reported by the FS. We do not know
    /// it is case-correct or -incorrect.
    ///
    /// Assume it is case-correct and try an exact match.
    ///
    /// Return the number of cache-entries that we invalidated.
    fn handle_path_without_trailing_slash(&self, name: &[u8], pos: Result<usize, usize>) -> usize {
        // Mark the untracked cache dirty for this path (regardless of whether or
        // not we find an exact match for it in the index). Since the path is
        // unqualified (no trailing slash hint in the FSEvent), it may refer to a
        // file or directory. So we should not assume one or the other and should
        // always let the untracked cache decide what needs to invalidated.
        untracked_cache_invalidate_trimmed_path(self, name, false);

        if let Ok(pos) = pos {
            // An exact match on a tracked file. We assume that we do not need to
            // scan forward for a sparse-directory cache-entry with the same
            // pathname, nor for a cone at that directory. (That is, assume no D/F
            // conflicts.)
            invalidate_ce_fsm(&self.ce(pos));
            return 1;
        }
        // The negative "pos" gives us the suggested insertion point for the
        // pathname (without the trailing slash). We need to see if there is a
        // directory with that prefix, but there can be lots of pathnames between
        // "foo" and "foo/" like "foo-" or "foo-bar", so we don't want to do our
        // own scan.
        let work_path = [name, b"/"].concat();
        self.handle_path_with_trailing_slash(&work_path, self.name_pos(&work_path))
    }

    /// The daemon can decorate directory events, such as a move or rename, by
    /// adding a trailing slash to the observed name.  Use this to explicitly
    /// invalidate the entire cone under that directory.
    ///
    /// The daemon can only reliably do that if the OS FSEvent contains sufficient
    /// information in the event.
    ///
    /// macOS FSEvents have enough information.
    ///
    /// Other platforms may or may not be able to do it (and it might depend on the
    /// type of event (for example, a daemon could lstat() an observed pathname
    /// after a rename, but not after a delete)).
    ///
    /// If we find an exact match in the index for a path with a trailing slash, it
    /// means that we matched a sparse-index directory in a cone-mode
    /// sparse-checkout (since that's the only time we have directories in the
    /// index).  We should never see this in practice (because sparse directories
    /// should not be present and therefore not generating FS events).  Either way,
    /// we can treat them in the same way and just invalidate the cache-entry and
    /// the untracked cache (and in this case, the forward cache-entry scan won't
    /// find anything and it doesn't hurt to let it run).
    ///
    /// Return the number of cache-entries that we invalidated.  We will use this
    /// later to determine if we need to attempt a second case-insensitive search
    /// on case-insensitive file systems.  That is, if the search using the
    /// observed-case in the FSEvent yields any results, we assume the prefix is
    /// case-correct.  If there are no matches, we still don't know if the observed
    /// path is simply untracked or case-incorrect.
    fn handle_path_with_trailing_slash(&self, name: &[u8], pos: Result<usize, usize>) -> usize {
        // Mark the untracked cache dirty for this directory path (regardless of
        // whether or not we find an exact match for it in the index or find it to
        // be proper prefix of one or more files in the index), since the FSEvent
        // is hinting that there may be changes on or within the directory.
        untracked_cache_invalidate_trimmed_path(self, name, false);

        // Mark all entries for the folder invalid
        let (Ok(pos) | Err(pos)) = pos;
        let mut nr_in_cone = 0;
        for ce in self.entries()[pos..].iter().take_while(|ce| ce.name().starts_with(name)) {
            invalidate_ce_fsm(ce);
            nr_in_cone += 1;
        }
        nr_in_cone
    }

    fn fsmonitor_refresh_callback(&self, name: &[u8]) {
        let pos = self.name_pos(name);
        trace_printf_key!(
            &TRACE_FSMONITOR,
            "fsmonitor_refresh_callback '{}' (pos {})",
            b(name),
            pos.map_or_else(|pos| -1 - pos as i64, |pos| pos as i64)
        );
        let mut nr_in_cone = if name.ends_with(b"/") {
            self.handle_path_with_trailing_slash(name, pos)
        } else {
            self.handle_path_without_trailing_slash(name, pos)
        };
        // If we did not find an exact match for this pathname or any cache-entries
        // with this directory prefix and we're on a case-insensitive file system,
        // try again using the name-hash and dir-name-hash.
        if nr_in_cone == 0 && the_repository().ignore_case() {
            nr_in_cone = self.handle_using_name_hash_icase(name);
            if nr_in_cone == 0 {
                nr_in_cone = self.handle_using_dir_name_hash_icase(name);
            }
        }
        if nr_in_cone != 0 {
            trace_printf_key!(&TRACE_FSMONITOR, "fsmonitor_refresh_callback CNT: {}", nr_in_cone);
        }
    }

    /// Asks the hook. Returns the new token, the answer if there is one, and
    /// where the paths start in it.
    fn query_hook(&self) -> (Vec<u8>, Option<Vec<u8>>, usize) {
        let r = self.repo;
        let mut hook_version = fsmonitor_hook_version();
        // This could be racy so save the date/time now and query_fsmonitor_hook
        // should be inclusive to ensure we don't miss potential changes.
        let last_update = getnanotime();
        let mut token = Vec::new();
        if hook_version == Some(HOOK_INTERFACE_VERSION1) {
            token = last_update.to_string().into_bytes();
        }

        // If we have a last update token, call query_fsmonitor_hook for the set of
        // changes since that token, else assume everything is possibly dirty and
        // check it all.
        let Some(since) = self.fsmonitor_last_update.borrow().clone() else { return (token, None, 0) };
        let mut query_result = None;
        let mut bol = 0;
        if hook_version != Some(HOOK_INTERFACE_VERSION1) {
            query_result = query_fsmonitor_hook(r, HOOK_INTERFACE_VERSION2, &since);
            if let Some(result) = &query_result {
                hook_version = Some(HOOK_INTERFACE_VERSION2);
                // First entry will be the last update token
                token = first_string(result).to_vec();
                if token.is_empty() {
                    warning!("Empty last update token.");
                    query_result = None;
                } else {
                    bol = token.len() + 1;
                }
            } else if hook_version.is_none() {
                hook_version = Some(HOOK_INTERFACE_VERSION1);
                token = last_update.to_string().into_bytes();
            }
        }
        if hook_version == Some(HOOK_INTERFACE_VERSION1) {
            query_result = query_fsmonitor_hook(r, HOOK_INTERFACE_VERSION1, &since);
        }
        if query_result.as_ref().is_some_and(|result| result.get(bol) == Some(&b'/')) {
            trace2::data_intmax("fsm_hook", None, "query/trivial-response", 1);
        }
        let hook_path = r.fsmonitor_hook_path().unwrap_or_default();
        let nanos = getnanotime().wrapping_sub(last_update);
        performance_fl(file!(), line!(), nanos, Some(format_args!("fsmonitor process '{}'", b(&hook_path))));
        trace_printf_key!(
            &TRACE_FSMONITOR,
            "fsmonitor process '{}' returned {}",
            b(&hook_path),
            if query_result.is_some() { "success" } else { "failure" }
        );
        (token, query_result, bol)
    }

    fn query_ipc(&self) -> (Vec<u8>, Option<Vec<u8>>, usize) {
        let since = self.fsmonitor_last_update.borrow().clone();
        // The response contains a series of nul terminated strings.  The first is
        // the new token.
        match fsmonitor_ipc::send_query(since.as_deref().unwrap_or(b"builtin:fake")) {
            Some(query_result) => {
                let token = first_string(&query_result).to_vec();
                let bol = token.len() + 1;
                if query_result.get(bol) == Some(&b'/') {
                    trace2::data_intmax("fsm_client", None, "query/trivial-response", 1);
                }
                (token, Some(query_result), bol)
            }
            // The builtin daemon is not available on this platform -OR- we failed
            // to get a response.
            //
            // Generate a fake token (rather than a V1 timestamp) for the index
            // extension.  (If they switch back to the hook API, we don't want
            // ambiguous state.)
            None => (b"builtin:fake".to_vec(), None, 0),
        }
    }

    /// `refresh_fsmonitor()`: run the configured fsmonitor integration script and
    /// clear the CE_FSMONITOR_VALID bit for any files returned as dirty.  Also
    /// invalidate any corresponding untracked cache directory structures.
    /// Optimized to only run the first time it is called.
    pub fn refresh_fsmonitor(&self) {
        thread_local! {
            static WARN_ONCE: Cell<bool> = const { Cell::new(false) };
        }
        let r = self.repo;
        let fsm_mode = r.fsmonitor_mode();
        let reason = r.fsmonitor_reason();
        if reason > FsmonitorReason::Ok && !WARN_ONCE.replace(true) {
            warning!("{}", b(&r.fsmonitor_incompatible_msg(reason)));
        }
        if fsm_mode <= FsmonitorMode::Disabled || self.fsmonitor_has_run_once.replace(true) {
            return;
        }
        trace_printf_key!(&TRACE_FSMONITOR, "refresh fsmonitor");
        let (token, query_result, bol) =
            if fsm_mode == FsmonitorMode::Ipc { self.query_ipc() } else { self.query_hook() };

        // The response from FSMonitor (excluding the header token) is either:
        //
        // [a] a (possibly empty) list of NUL delimited relative pathnames of
        //     changed paths.  This list can contain files and directories.
        //     Directories have a trailing slash.
        //
        // [b] a single '/' to indicate the provider had no information and that we
        //     should consider everything invalid.  We call this a trivial response.
        trace2::region_enter("fsmonitor", "apply_results", Some(r));
        let use_results = match query_result.as_deref().map(|result| result.get(bol..).unwrap_or_default()) {
            Some(paths) if !paths.starts_with(b"/") => {
                // Mark all pathnames returned by the monitor as dirty.
                //
                // This updates both the cache-entries and the untracked-cache.
                let mut count = 0;
                let mut names = paths.split(|&c| c == 0).peekable();
                while let Some(name) = names.next() {
                    if names.peek().is_some() || !name.is_empty() {
                        self.fsmonitor_refresh_callback(name);
                        count += 1;
                    }
                }
                if count > FSMONITOR_FORCE_UPDATE_THRESHOLD {
                    self.mark_changed(FSMONITOR_CHANGED);
                }
                trace2::data_intmax("fsmonitor", Some(r), "apply_count", count as i64);
                true
            }
            _ => {
                // We failed to get a response or received a trivial response, so
                // invalidate everything.
                //
                // We only want to run the post index changed hook if we've
                // actually changed entries, so keep track if we actually changed
                // entries or not.
                //
                // If we're going to check every file, ensure we save the results.
                for ce in self.entries().iter().filter(|ce| ce.has(CE_FSMONITOR_VALID)) {
                    ce.clear_flags(CE_FSMONITOR_VALID);
                    self.mark_changed(FSMONITOR_CHANGED);
                }
                false
            }
        };
        // Now mark the untracked cache for fsmonitor usage
        if let Some(untracked) = &*self.untracked.borrow() {
            untracked.use_fsmonitor.set(use_results);
        }
        trace2::region_leave("fsmonitor", "apply_results", Some(r));

        // Now that we've updated istate, save the last_update_token
        *self.fsmonitor_last_update.borrow_mut() = Some(token);
    }

    /// `add_fsmonitor()`
    ///
    /// The caller wants to turn on FSMonitor.  And when the caller writes the
    /// index to disk, a FSMonitor extension should be included.  This requires
    /// that `istate->fsmonitor_last_update` not be NULL.  But we have not actually
    /// talked to a FSMonitor process yet, so we don't have an initial value for
    /// this field.
    ///
    /// For a protocol V1 FSMonitor process, this field is a formatted "nanoseconds
    /// since epoch" field.  However, for a protocol V2 FSMonitor process, this
    /// field is an opaque token.
    ///
    /// Historically, `add_fsmonitor()` has initialized this field to the current
    /// time for protocol V1 processes.  There are lots of race conditions here, but
    /// that code has shipped...
    ///
    /// The only true solution is to use a V2 FSMonitor and get a current or default
    /// token value (that it understands), but we cannot do that until we have
    /// actually talked to an instance of the FSMonitor process (but the protocol
    /// requires that we send a token first...).
    ///
    /// For simplicity, just initialize like we have a V1 process and require that
    /// V2 processes adapt.
    pub fn add_fsmonitor(&self) {
        if self.fsmonitor_last_update.borrow().is_some() {
            return;
        }
        trace_printf_key!(&TRACE_FSMONITOR, "add fsmonitor");
        self.mark_changed(FSMONITOR_CHANGED);
        *self.fsmonitor_last_update.borrow_mut() = Some(getnanotime().to_string().into_bytes());

        // reset the fsmonitor state
        for ce in self.entries().iter() {
            ce.clear_flags(CE_FSMONITOR_VALID);
        }
        // reset the untracked cache
        if self.untracked.borrow().is_some() {
            add_untracked_cache(self);
            if let Some(untracked) = &*self.untracked.borrow() {
                untracked.use_fsmonitor.set(true);
            }
        }
        // Update the fsmonitor state
        self.refresh_fsmonitor();
    }

    /// `remove_fsmonitor()`
    pub fn remove_fsmonitor(&self) {
        if self.fsmonitor_last_update.borrow().is_some() {
            trace_printf_key!(&TRACE_FSMONITOR, "remove fsmonitor");
            self.mark_changed(FSMONITOR_CHANGED);
            *self.fsmonitor_last_update.borrow_mut() = None;
        }
    }

    /// `tweak_fsmonitor()`: add/remove the fsmonitor index extension as necessary
    /// based on the current core.fsmonitor setting.
    pub(crate) fn tweak_fsmonitor(&self) {
        let fsmonitor_enabled = self.repo.fsmonitor_mode() > FsmonitorMode::Disabled;
        if let Some(dirty) = self.fsmonitor_dirty.take().filter(|_| fsmonitor_enabled) {
            // Mark all entries valid
            for ce in self.entries().iter().filter(|ce| !ce.is_gitlink()) {
                ce.set_flags(CE_FSMONITOR_VALID);
            }
            // Mark all previously saved entries as dirty
            self.assert_index_minimum(dirty.bit_size());
            dirty.each_bit(|pos| {
                self.assert_index_minimum(pos + 1);
                self.entries()[pos].clear_flags(CE_FSMONITOR_VALID);
            });
            self.refresh_fsmonitor();
        }
        if fsmonitor_enabled {
            self.add_fsmonitor();
        } else {
            self.remove_fsmonitor();
        }
    }

    /// `is_fsmonitor_refreshed()`: true if fsmonitor is not enabled (since the
    /// state will be "fresh" w/ CE_FSMONITOR_VALID unset). This is useful for
    /// assertions.
    pub fn is_fsmonitor_refreshed(&self) -> bool {
        self.repo.fsmonitor_mode() <= FsmonitorMode::Disabled || self.fsmonitor_has_run_once.get()
    }

    /// `mark_fsmonitor_valid()`: set the given cache entries CE_FSMONITOR_VALID
    /// bit. This should be called any time the cache entry has been updated to
    /// reflect the current state of the file on disk.
    ///
    /// However, never mark submodules as valid.  When commands like "git status"
    /// run they might need to recurse into the submodule (using a child process) to
    /// get a summary of the submodule state.  We don't have (and don't want to
    /// create) the facility to translate every FS event that we receive and that
    /// happens to be deep inside of a submodule back to the submodule root, so we
    /// cannot correctly keep track of this bit on the gitlink directory.
    /// Therefore, we never set it on submodules.
    pub fn mark_fsmonitor_valid(&self, ce: &CacheEntry) {
        if self.repo.fsmonitor_mode() > FsmonitorMode::Disabled
            && !ce.has(CE_FSMONITOR_VALID)
            && !s_isgitlink(ce.mode())
        {
            self.mark_changed(FSMONITOR_CHANGED);
            ce.set_flags(CE_FSMONITOR_VALID);
            trace_printf_key!(&TRACE_FSMONITOR, "mark_fsmonitor_clean '{}'", b(ce.name()));
        }
    }

    /// `mark_fsmonitor_invalid()`: clear the given cache entry's
    /// CE_FSMONITOR_VALID bit and invalidate any corresponding untracked cache
    /// directory structures. This should be called any time git creates or modifies
    /// a file that should trigger an lstat() or invalidate the untracked cache for
    /// the corresponding directory.
    pub fn mark_fsmonitor_invalid(&self, ce: &CacheEntry) {
        if self.repo.fsmonitor_mode() > FsmonitorMode::Disabled {
            ce.clear_flags(CE_FSMONITOR_VALID);
            untracked_cache_invalidate_path(self, ce.name(), true);
            trace_printf_key!(&TRACE_FSMONITOR, "mark_fsmonitor_invalid '{}'", b(ce.name()));
        }
    }
}
