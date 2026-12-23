//! What the daemon that watches the file system knows. Ported from
//! fsmonitor--daemon.h and the parts of builtin/fsmonitor--daemon.c that it
//! declares or that the clients are served with.

use crate::fsmonitor::TRACE_FSMONITOR;
use crate::fsmonitor_path_utils::AliasInfo;
use crate::parse::{git_env_bool, strtoumax};
use crate::pkt_line::LARGE_PACKET_DATA_MAX;
use crate::simple_ipc::{IpcServerReply, SIMPLE_IPC_QUIT};
use crate::strmap::StrMap;
use crate::trace::gettimeofday;
use crate::trace2;
use crate::trace2::utc_datetime;
use crate::usage::b;
use crate::wrapper::{close, open, unlink};
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

type Interned = Arc<[u8]>;

/// `struct fsmonitor_batch`, before it is published: paths that changed.
#[derive(Default)]
pub struct Batch(Vec<Interned>);

/// A batch that is part of the state. It is not changed anymore once it is
/// pinned, so that it can be sent without holding the lock.
#[derive(Default)]
struct PublishedBatch {
    seq_nr: u64,
    paths: Arc<Vec<Interned>>,
    /// Not zero once clients were told about the batch.
    pinned_time: i64,
}

/// `struct fsmonitor_token_data`
///
/// Requests to and from a FSMonitor Protocol V2 provider use an opaque
/// "token" as a virtual timestamp.  Clients can request a summary of all
/// created/deleted/modified files relative to a token.  In the response,
/// clients receive a new token for the next (relative) request.
///
/// For the built-in fsmonitor--daemon, a token is
/// `"builtin" ":" <token_id> ":" <sequence_nr>`.
///
/// The `<token_id>` is an arbitrary opaque string that groups all file system
/// events that happened while the daemon was in sync with the file system. A new
/// one is created each time the daemon is started, any time that it must re-sync
/// (such as when the kernel drops events), and in response to a client "flush".
/// Clients that present another token id get a trivial response.
///
/// The `<sequence_nr>` is incremented whenever the daemon needs to make its state
/// public; it is the boundary between the batches that a client has already seen
/// and the newer ones that it hasn't.
struct TokenData {
    token_id: Arc<str>,
    /// Newest first; never empty.
    batches: VecDeque<PublishedBatch>,
}

/// `enum fsmonitor_cookie_item_result`
#[derive(Clone, Copy, PartialEq, Eq)]
enum CookieResult {
    /// Could not create the cookie file?
    Error = -1,
    Init,
    Seen,
    Abort,
}

/// What C protects by `main_lock`.
struct Shared {
    current_token_data: TokenData,
    cookie_seq: i32,
    cookies: StrMap<CookieResult>,
    flush_count: u64,
    /// The number of the next token id if `GIT_TEST_FSMONITOR_TOKEN` is set.
    test_token: Option<u32>,
}

/// `struct fsmonitor_daemon_state`
pub struct DaemonState {
    shared: Mutex<Shared>,
    cookies_cond: Condvar,
    interned: Mutex<HashSet<Interned>>,
    pub path_worktree_watch: Vec<u8>,
    /// The git directory if it is not `.git` in the work tree and has to be
    /// watched, too.
    pub path_gitdir_watch: Option<Vec<u8>>,
    pub alias: AliasInfo,
    path_cookie_prefix: Vec<u8>,
    // What the threads cannot ask the repository for.
    ignore_case: bool,
    trace2_repo_id: Option<i32>,
}

/// `enum fsmonitor_path_type`: the daemon classifies the pathnames that it
/// receives from file system notification events into the following categories
/// and uses that to decide whether clients are told about them.  (And to watch
/// for file system synchronization events.)
///
/// The client only cares about paths within the working directory proper (inside
/// the working directory and not ".git" nor inside of ".git/"), which are
/// classified as `Workdir`.
///
/// "Gitdir" only means an external git directory referenced by a ".git" file. It
/// is watched because cookie files are put inside it to sync with the event
/// stream. If the daemon receives a delete event for `DotGit` or `Gitdir`, it
/// shuts down.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PathType {
    Workdir,
    DotGit,
    InsideDotGit,
    InsideDotGitWithCookiePrefix,
    Gitdir,
    InsideGitdir,
    InsideGitdirWithCookiePrefix,
    OutsideCone,
}

const COOKIE_PREFIX: &[u8] = b"fsmonitor--daemon/cookies/";

/// To keep the batch list from growing unbounded in response to filesystem
/// activity, we try to truncate old batches from the end of the list as they
/// become irrelevant.
///
/// We assume that the .git/index will be updated with the most recent token any
/// time the index is updated.  And future commands will only ask for recent
/// changes *since* that new token.
///
/// However, multiple commands may be talking to the daemon concurrently or
/// perform a slow command, so a little "token skew" is possible.  Therefore, we
/// want this to be a little bit lazy and have a generous delay.
const TIME_DELAY_SECONDS: i64 = 5 * 60;

/// We try to combine small batches at the front of the batch-list to avoid having
/// a long list.  However, we don't want the paths array to just keep growing and
/// growing, so we insert an arbitrary limit.
const COMBINE_LIMIT: usize = 1024;

fn time() -> i64 {
    gettimeofday().0
}

impl TokenData {
    fn new(flush_count: &mut u64, test_token: &mut Option<u32>) -> TokenData {
        let token_id = match test_token {
            None => {
                *flush_count += 1;
                format!("{}.{}.{}", *flush_count - 1, std::process::id(), utc_datetime())
            }
            Some(nr) => {
                *nr += 1;
                format!("test_{:08x}", *nr - 1)
            }
        };
        // Since clients cannot guess our new (non test) <token_id> they will
        // always receive a trivial response. This implies that it is a waste to
        // accumulate paths in the initial batch (because they will never be
        // transmitted). However, it is very useful for testing to always have a
        // reference point set.  Pin batch 0 to force early file system events to
        // accumulate.
        let pinned_time = if test_token.is_some() { time() } else { 0 };
        let batch = PublishedBatch { pinned_time, ..PublishedBatch::default() };
        TokenData { token_id: token_id.into(), batches: VecDeque::from([batch]) }
    }

    /// `with_lock__truncate_old_batches()`: returns the obsolete portion of the
    /// list so that the caller can free it after leaving the lock.
    fn truncate_old_batches(&mut self, marker: usize) -> VecDeque<PublishedBatch> {
        let marker_time = self.batches[marker].pinned_time;
        trace_printf_key!(&TRACE_FSMONITOR, "Truncate: mark ({},{})", self.batches[marker].seq_nr, marker_time);
        // Zero is an overflow batch; the others may be too close to the marker.
        let obsolete =
            |batch: &PublishedBatch| batch.pinned_time != 0 && batch.pinned_time + TIME_DELAY_SECONDS <= marker_time;
        match self.batches.range(marker..).position(obsolete) {
            Some(pos) => self.batches.split_off(marker + pos + 1),
            None => VecDeque::new(),
        }
    }
}

impl Shared {
    /// `with_lock__do_force_resync()`: if we are missing events, then we no longer
    /// have a complete history of the directory (relative to our current start
    /// token). We create a new token and start fresh.
    ///
    /// Some of those lost events may have been for cookie files.  We assume the
    /// worst and abort them rather than letting them starve.
    fn do_force_resync(&mut self, cookies_cond: &Condvar) {
        self.current_token_data = TokenData::new(&mut self.flush_count, &mut self.test_token);
        self.cookies.for_each_mut(|name, result| {
            trace_printf_key!(&TRACE_FSMONITOR, "cookie-abort: '{}'", b(name));
            *result = CookieResult::Abort;
        });
        cookies_cond.notify_all();
    }

    fn mark_cookies_seen(&mut self, cookie_names: &[Vec<u8>], cookies_cond: &Condvar) {
        for name in cookie_names {
            if let Some(result) = self.cookies.get_mut(name) {
                trace_printf_key!(&TRACE_FSMONITOR, "cookie-seen: '{}'", b(name));
                *result = CookieResult::Seen;
                cookies_cond.notify_all();
            }
        }
    }
}

/// `fsmonitor_parse_client_token()`, after the "builtin:": the token id and the
/// sequence number.
fn parse_client_token(token: &[u8]) -> Option<(&[u8], u64)> {
    let colon = token.iter().position(|&c| c == b':')?;
    let (seq_nr, len) = strtoumax(&token[colon + 1..], 10);
    (colon + 1 + len == token.len()).then_some((&token[..colon], seq_nr))
}

impl DaemonState {
    /// `path_gitdir` is the directory for the cookie files.
    pub fn new(
        path_worktree_watch: Vec<u8>,
        path_gitdir: &[u8],
        watch_gitdir: bool,
        alias: AliasInfo,
        ignore_case: bool,
        trace2_repo_id: Option<i32>,
    ) -> DaemonState {
        let mut test_token = git_env_bool("GIT_TEST_FSMONITOR_TOKEN", false).then_some(1);
        let mut flush_count = 0;
        let current_token_data = TokenData::new(&mut flush_count, &mut test_token);
        DaemonState {
            shared: Mutex::new(Shared {
                current_token_data,
                cookie_seq: 0,
                cookies: StrMap::new(),
                flush_count,
                test_token,
            }),
            cookies_cond: Condvar::new(),
            interned: Mutex::default(),
            path_worktree_watch,
            path_gitdir_watch: watch_gitdir.then(|| path_gitdir.to_vec()),
            alias,
            path_cookie_prefix: [path_gitdir, b"/", COOKIE_PREFIX].concat(),
            ignore_case,
            trace2_repo_id,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `fsmonitor_batch__add_path()`
    pub fn batch_add_path(&self, batch: &mut Batch, path: &[u8]) {
        trace_printf_key!(&TRACE_FSMONITOR, "event: {}", b(path));
        let mut interned = self.interned.lock().unwrap_or_else(PoisonError::into_inner);
        let path = interned.get(path).cloned().unwrap_or_else(|| {
            let path = Interned::from(path);
            interned.insert(path.clone());
            path
        });
        batch.0.push(path);
    }

    /// `fsmonitor_publish()`: prepends this batch of paths onto the list of
    /// batches associated with the current token, which makes it visible to the
    /// worker threads, and wakes up the client threads waiting on these cookies.
    pub fn publish(&self, batch: Option<Batch>, cookie_names: &[Vec<u8>]) {
        if batch.is_none() && cookie_names.is_empty() {
            return;
        }
        let mut shared = self.lock();
        if let Some(Batch(mut paths)) = batch {
            let batches = &mut shared.current_token_data.batches;
            let head = &mut batches[0];
            if head.pinned_time == 0 && head.seq_nr == 0 {
                // Batch 0 is unpinned.  See the note in `TokenData::new()` about
                // why we don't need to accumulate these paths.
            } else if head.pinned_time != 0 || head.paths.len() + paths.len() > COMBINE_LIMIT {
                // A pinned batch is being transmitted to a client, or future
                // requests are relative to it.
                let seq_nr = head.seq_nr + 1;
                batches.push_front(PublishedBatch { seq_nr, paths: Arc::new(paths), pinned_time: 0 });
            } else {
                Arc::make_mut(&mut head.paths).append(&mut paths);
            }
        }
        shared.mark_cookies_seen(cookie_names, &self.cookies_cond);
    }

    /// `fsmonitor_force_resync()`: if the platform-specific layer loses sync with
    /// the filesystem, it should call this to invalidate cached data and abort
    /// waiting threads.
    pub fn force_resync(&self) {
        self.lock().do_force_resync(&self.cookies_cond);
    }

    /// `with_lock__wait_for_cookie()`
    fn wait_for_cookie<'a>(&'a self, mut shared: MutexGuard<'a, Shared>) -> (MutexGuard<'a, Shared>, CookieResult) {
        let name = format!("{}-{}", std::process::id(), shared.cookie_seq).into_bytes();
        shared.cookie_seq += 1;
        let pathname = [&self.path_cookie_prefix[..], &name].concat();
        shared.cookies.put(&name, CookieResult::Init);
        trace_printf_key!(&TRACE_FSMONITOR, "cookie-wait: '{}' '{}'", b(&name), b(&pathname));

        // Create the cookie file on disk and then wait for a notification that
        // the listener thread has seen it.
        let fd = open(&pathname, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o600);
        if fd < 0 {
            error_errno!("could not create fsmonitor cookie '{}'", b(&name));
            shared.cookies.remove(&name);
            return (shared, CookieResult::Error);
        }

        // Technically, close() and unlink() can fail, but we don't care here.  We
        // only created the file to trigger a watch event from the FS to know that
        // when we're up to date.
        close(fd);
        unlink(&pathname);

        // Time out after a short interval so that the client does not hang forever
        // if the filesystem does not deliver events (e.g., on certain
        // container/overlay filesystems where inotify watches succeed but events
        // never arrive).
        let waiting = |shared: &mut Shared| shared.cookies.get(&name) == Some(&CookieResult::Init);
        let (mut shared, _) = self
            .cookies_cond
            .wait_timeout_while(shared, Duration::from_secs(1), waiting)
            .unwrap_or_else(PoisonError::into_inner);
        let mut result = shared.cookies.remove(&name).unwrap_or(CookieResult::Error);
        if result == CookieResult::Init {
            trace_printf_key!(&TRACE_FSMONITOR, "cookie_wait timed out");
            result = CookieResult::Error;
        }
        (shared, result)
    }

    /// `do_handle_client()`
    fn do_handle_client(&self, command: &[u8], reply: &IpcServerReply) -> i32 {
        // <command> := quit | flush | <V1-time-since-epoch-ns> |
        //              <V2-opaque-fsmonitor-token>
        if command == b"quit" {
            // Tell the IPC thread pool to shutdown (which completes the await in
            // the main thread (which can stop the fsmonitor listener thread)).
            // There is no reply to the client.
            return SIMPLE_IPC_QUIT;
        }
        // Flush all of our cached data and generate a new token just like if we
        // lost sync with the filesystem. Then send a trivial response using the
        // new token.
        let do_flush = command == b"flush";
        let mut requested = None;
        if do_flush {
        } else if let Some(token) = command.strip_prefix(b"builtin:") {
            requested = parse_client_token(token);
            if requested.is_none() {
                trace_printf_key!(&TRACE_FSMONITOR, "fsmonitor: invalid V2 protocol token '{}'", b(command));
            }
        } else if strtoumax(command, 10).1 == command.len() {
            trace_printf_key!(&TRACE_FSMONITOR, "fsmonitor: unsupported V1 protocol '{}'", b(command));
        } else {
            trace_printf_key!(&TRACE_FSMONITOR, "fsmonitor: invalid command line '{}'", b(command));
        }

        let mut shared = self.lock();
        if do_flush {
            shared.do_force_resync(&self.cookies_cond);
        } else {
            // Write a cookie file inside the directory being watched in an effort
            // to flush out existing filesystem events that we actually care about.
            // Suspend this client thread until we see the filesystem events for
            // this cookie file.
            //
            // If we cannot create the cookie (or otherwise guarantee that we are
            // caught up), we send a trivial response.  We have to assume that
            // there might be some very, very recent activity on the FS still in
            // flight.
            let cookie_result;
            (shared, cookie_result) = self.wait_for_cookie(shared);
            if cookie_result != CookieResult::Seen {
                error!("fsmonitor: cookie_result '{}' != SEEN", cookie_result as i32);
                requested = None;
            }
        }

        // We mark the current head of the batch list as "pinned" so that the
        // listener thread will treat this item as read-only (and prevent any more
        // paths from being added to it) from now on.
        let token_data = &mut shared.current_token_data;
        let head = &mut token_data.batches[0];
        head.pinned_time = time();

        // FSMonitor Protocol V2 requires that we send a response header with a
        // "new current token" and then all of the paths that changed since the
        // "requested token".
        let response_token = format!("builtin:{}:{}", token_data.token_id, head.seq_nr);
        let mut response = response_token.clone().into_bytes();
        response.push(0);
        reply.send(&response);
        let mut total_response_len = response.len();
        trace2::data_string_id("fsmonitor", self.trace2_repo_id, "response/token", &response_token);
        trace_printf_key!(&TRACE_FSMONITOR, "response token: {response_token}");

        let requested = requested.filter(|&(token_id, seq_nr)| {
            if token_id != token_data.token_id.as_bytes() {
                // The client last spoke to a different daemon instance -OR- the
                // daemon had to resync with the filesystem (and lost events), so
                // reject.
                trace2::data_string_id("fsmonitor", self.trace2_repo_id, "response/token", "different");
                return false;
            }
            // The client may want older events than we have for this token_id.
            // This means that the end of our batch list was truncated and we
            // cannot give the client a complete snapshot relative to their
            // request.
            let complete = token_data.batches.back().is_some_and(|tail| seq_nr >= tail.seq_nr);
            if !complete {
                trace_printf_key!(&TRACE_FSMONITOR, "client requested truncated data");
            }
            complete
        });
        let Some((_, requested_oldest_seq_nr)) = requested else {
            drop(shared);
            reply.send(b"/\0");
            trace2::data_intmax_id("fsmonitor", self.trace2_repo_id, "response/trivial", 1);
            return 0;
        };

        // The client request is relative to the token that they sent, so walk the
        // batch list backwards from the current head back to the batch (sequence
        // number) they named. We hold onto the lists of paths while we will NOT be
        // under the lock. This allows the listener thread to continue prepending
        // new batches (which we'll ignore), and to do a token-reset.
        let token_id = token_data.token_id.clone();
        let batches: Vec<_> = token_data
            .batches
            .iter()
            .take_while(|batch| batch.seq_nr > requested_oldest_seq_nr)
            .map(|batch| batch.paths.clone())
            .collect();
        drop(shared);

        let mut shown = HashSet::new();
        let mut payload = Vec::new();
        let (mut count, mut duplicates) = (0, 0);
        for path in batches.iter().flat_map(|paths| paths.iter()) {
            if !shown.insert(path) {
                duplicates += 1;
                continue;
            }
            trace_printf_key!(&TRACE_FSMONITOR, "send[{count}]: {}", b(path));
            // Each path gets written with a trailing NUL
            if payload.len() + path.len() + 1 >= LARGE_PACKET_DATA_MAX {
                reply.send(&payload);
                total_response_len += payload.len();
                payload.clear();
            }
            payload.extend_from_slice(path);
            payload.push(0);
            count += 1;
        }
        if !payload.is_empty() {
            reply.send(&payload);
            total_response_len += payload.len();
        }

        // The batch that the client named, or the first one that is older, is
        // where to look for the obsolete end of the list.
        let mut shared = self.lock();
        let token_data = &mut shared.current_token_data;
        let marker = token_data.batches.iter().position(|batch| batch.seq_nr <= requested_oldest_seq_nr);
        let remainder = marker
            .filter(|_| Arc::ptr_eq(&token_data.token_id, &token_id))
            .map(|marker| token_data.truncate_old_batches(marker));
        drop(shared);
        drop(remainder);

        let data_intmax =
            |key: &str, value: usize| trace2::data_intmax_id("fsmonitor", self.trace2_repo_id, key, value as i64);
        data_intmax("response/length", total_response_len);
        data_intmax("response/count/files", count);
        data_intmax("response/count/duplicates", duplicates);
        0
    }

    /// `handle_client()`
    pub fn handle_client(&self, command: &[u8], reply: &IpcServerReply) -> i32 {
        // FSMonitor always uses proper null-terminated strings.  (Trust, but
        // verify.)
        if command.contains(&0) {
            BUG!("FSMonitor assumes text messages");
        }
        trace_printf_key!(&TRACE_FSMONITOR, "requested token: {}", b(command));
        trace2::region_enter_id("fsmonitor", "handle_client", self.trace2_repo_id);
        trace2::data_string_id("fsmonitor", self.trace2_repo_id, "request", command);
        let result = self.do_handle_client(command, reply);
        trace2::region_leave_id("fsmonitor", "handle_client", self.trace2_repo_id);
        result
    }

    /// `path` without `prefix`, by `fspathncmp()`.
    fn skip_prefix<'a>(&self, path: &'a [u8], prefix: &[u8]) -> Option<&'a [u8]> {
        let (head, rest) = path.split_at_checked(prefix.len())?;
        (head == prefix || self.ignore_case && head.eq_ignore_ascii_case(prefix)).then_some(rest)
    }

    /// `fsmonitor_classify_path_workdir_relative()`: classifies a pathname
    /// relative to the root of the working directory.
    pub fn classify_path_workdir_relative(&self, rel: &[u8]) -> PathType {
        match self.skip_prefix(rel, b".git") {
            Some([]) => PathType::DotGit,
            Some([b'/', rel @ ..]) if self.skip_prefix(rel, COOKIE_PREFIX).is_some() => {
                PathType::InsideDotGitWithCookiePrefix
            }
            Some([b'/', ..]) => PathType::InsideDotGit,
            _ => PathType::Workdir, // e.g. .gitignore
        }
    }

    /// `fsmonitor_classify_path_gitdir_relative()`: classifies a pathname relative
    /// to a git directory that is external to the worktree directory.
    pub fn classify_path_gitdir_relative(&self, rel: &[u8]) -> PathType {
        match self.skip_prefix(rel, COOKIE_PREFIX) {
            Some(_) => PathType::InsideGitdirWithCookiePrefix,
            None => PathType::InsideGitdir,
        }
    }

    /// `fsmonitor_classify_path_absolute()`: classifies an absolute pathname
    /// received from a filesystem event.
    pub fn classify_path_absolute(&self, path: &[u8]) -> PathType {
        match self.skip_prefix(path, &self.path_worktree_watch) {
            Some([]) => return PathType::Workdir, // it is the root dir exactly
            Some([b'/', rel @ ..]) => return self.classify_path_workdir_relative(rel),
            _ => (),
        }
        match self.path_gitdir_watch.as_ref().and_then(|gitdir| self.skip_prefix(path, gitdir)) {
            Some([]) => PathType::Gitdir,
            Some([b'/', rel @ ..]) => self.classify_path_gitdir_relative(rel),
            _ => PathType::OutsideCone,
        }
    }

    /// The path in the working directory of a path in it; `None` for the working
    /// directory itself, which clients are not told about.
    pub fn workdir_path<'a>(&self, path: &'a [u8]) -> Option<&'a [u8]> {
        path.get(self.path_worktree_watch.len() + 1..).filter(|rel| !rel.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(gitdir: Option<&[u8]>, ignore_case: bool) -> DaemonState {
        let alias = AliasInfo::default();
        DaemonState::new(b"/w".into(), gitdir.unwrap_or(b"/w/.git"), gitdir.is_some(), alias, ignore_case, None)
    }

    #[test]
    fn classifies_paths() {
        let s = state(Some(b"/g"), false);
        for (path, expect) in [
            (&b"/w"[..], PathType::Workdir),
            (b"/w/a", PathType::Workdir),
            (b"/w/.gitignore", PathType::Workdir),
            (b"/w/.GIT", PathType::Workdir),
            (b"/w/.git", PathType::DotGit),
            (b"/w/.git/x", PathType::InsideDotGit),
            (b"/w/.git/fsmonitor--daemon/cookies/1-0", PathType::InsideDotGitWithCookiePrefix),
            (b"/g", PathType::Gitdir),
            (b"/g/x", PathType::InsideGitdir),
            (b"/g/fsmonitor--daemon/cookies/1-0", PathType::InsideGitdirWithCookiePrefix),
            (b"/w2", PathType::OutsideCone),
            (b"/g2", PathType::OutsideCone),
        ] {
            assert_eq!(s.classify_path_absolute(path), expect, "{}", b(path));
        }
        assert_eq!(state(None, true).classify_path_absolute(b"/W/.GIT"), PathType::DotGit);
        assert_eq!(state(None, true).classify_path_absolute(b"/g/x"), PathType::OutsideCone);
    }

    #[test]
    fn collects_and_truncates_batches() {
        let s = state(None, false);
        let publish = |path: &[u8]| {
            let mut batch = Batch::default();
            s.batch_add_path(&mut batch, path);
            s.publish(Some(batch), &[]);
        };
        let seqs = || s.lock().current_token_data.batches.iter().map(|b| (b.seq_nr, b.paths.len())).collect::<Vec<_>>();
        publish(b"dropped");
        assert_eq!(seqs(), [(0, 0)]);
        for (time, paths) in [(1000, 2), (1100, 1), (1450, 1)] {
            s.lock().current_token_data.batches[0].pinned_time = time;
            (0..paths).for_each(|_| publish(b"a"));
        }
        assert_eq!(seqs(), [(3, 1), (2, 1), (1, 2), (0, 0)]);
        let truncate = |marker| s.lock().current_token_data.truncate_old_batches(marker).len();
        assert_eq!((truncate(2), truncate(0), truncate(1)), (0, 0, 1));
        assert_eq!(seqs(), [(3, 1), (2, 1), (1, 2)]);
        s.force_resync();
        assert_eq!(seqs(), [(0, 0)]);
    }

    #[test]
    fn parses_tokens() {
        assert_eq!(parse_client_token(b"id:12"), Some((&b"id"[..], 12)));
        assert_eq!(parse_client_token(b"id:"), Some((&b"id"[..], 0)));
        assert_eq!(parse_client_token(b"id"), None);
        assert_eq!(parse_client_token(b"id:1x"), None);
        assert_eq!(parse_client_token(b"id:1:2"), None);
    }
}
