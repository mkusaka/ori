//! Listens to file system events with FSEvents. Ported from
//! compat/fsmonitor/fsm-listen-darwin.c, with the declarations of
//! fsm-darwin-gcc.h.

use crate::fsmonitor::TRACE_FSMONITOR;
use crate::fsmonitor_daemon::{Batch, DaemonState, PathType};
use crate::fsmonitor_path_utils::resolve_alias;
use crate::precompose_utf8::precompose_string;
use crate::repository::the_repository;
use crate::simple_ipc::IpcServerHandle;
use crate::usage::b;
use crate::wrapper::cstr;
use std::ffi::{CStr, c_char, c_void};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

const MUST_SCAN_SUB_DIRS: u32 = 0x1;
const USER_DROPPED: u32 = 0x2;
const KERNEL_DROPPED: u32 = 0x4;
const ROOT_CHANGED: u32 = 0x20;
const ITEM_CREATED: u32 = 0x100;
const ITEM_REMOVED: u32 = 0x200;
const ITEM_INODE_META_MOD: u32 = 0x400;
const ITEM_RENAMED: u32 = 0x800;
const ITEM_MODIFIED: u32 = 0x1000;
const ITEM_FINDER_INFO_MOD: u32 = 0x2000;
const ITEM_CHANGE_OWNER: u32 = 0x4000;
const ITEM_XATTR_MOD: u32 = 0x8000;
const ITEM_IS_FILE: u32 = 0x1_0000;
const ITEM_IS_DIR: u32 = 0x2_0000;
const ITEM_IS_SYMLINK: u32 = 0x4_0000;
const ITEM_CLONED: u32 = 0x40_0000;

/// `kFSEventStreamEventFlag...`, in the order in which they are logged.
const FLAG_NAMES: [(u32, &str); 23] = [
    (MUST_SCAN_SUB_DIRS, "MustScanSubDirs"),
    (USER_DROPPED, "UserDropped"),
    (KERNEL_DROPPED, "KernelDropped"),
    (0x8, "EventIdsWrapped"),
    (0x10, "HistoryDone"),
    (ROOT_CHANGED, "RootChanged"),
    (0x40, "Mount"),
    (0x80, "Unmount"),
    (ITEM_CHANGE_OWNER, "ItemChangeOwner"),
    (ITEM_CREATED, "ItemCreated"),
    (ITEM_FINDER_INFO_MOD, "ItemFinderInfoMod"),
    (ITEM_INODE_META_MOD, "ItemInodeMetaMod"),
    (ITEM_IS_DIR, "ItemIsDir"),
    (ITEM_IS_FILE, "ItemIsFile"),
    (0x10_0000, "ItemIsHardlink"),
    (0x20_0000, "ItemIsLastHardlink"),
    (ITEM_IS_SYMLINK, "ItemIsSymlink"),
    (ITEM_MODIFIED, "ItemModified"),
    (ITEM_REMOVED, "ItemRemoved"),
    (ITEM_RENAMED, "ItemRenamed"),
    (ITEM_XATTR_MOD, "ItemXattrMod"),
    (0x8_0000, "OwnEvent"),
    (ITEM_CLONED, "ItemCloned"),
];

const CREATE_FLAG_NO_DEFER: u32 = 0x2;
const CREATE_FLAG_WATCH_ROOT: u32 = 0x4;
const CREATE_FLAG_FILE_EVENTS: u32 = 0x10;
const EVENT_ID_SINCE_NOW: u64 = u64::MAX;
const ENCODING_UTF8: u32 = 0x0800_0100;

/// The frequency of calls to our callback with new FS events.  Too slow and
/// events get dropped; too fast and we burn CPU unnecessarily.
const LATENCY: f64 = 0.001;

type Callback = unsafe extern "C" fn(*const c_void, *mut c_void, usize, *mut c_void, *const u32, *const u64);

#[repr(C)]
struct FSEventStreamContext {
    version: isize,
    info: *const c_void,
    retain: *const c_void,
    release: Option<unsafe extern "C" fn(*const c_void)>,
    copy_description: *const c_void,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithCString(allocator: *const c_void, string: *const c_char, encoding: u32) -> *const c_void;
    fn CFArrayCreate(
        allocator: *const c_void,
        items: *const *const c_void,
        count: isize,
        callbacks: *const c_void,
    ) -> *const c_void;
    fn CFRelease(object: *const c_void);
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn FSEventStreamCreate(
        allocator: *const c_void,
        callback: Callback,
        context: *const FSEventStreamContext,
        paths_to_watch: *const c_void,
        since_when: u64,
        latency: f64,
        flags: u32,
    ) -> *mut c_void;
    fn FSEventStreamSetDispatchQueue(stream: *mut c_void, queue: *mut c_void);
    fn FSEventStreamStart(stream: *mut c_void) -> u8;
    fn FSEventStreamStop(stream: *mut c_void);
    fn FSEventStreamInvalidate(stream: *mut c_void);
    fn FSEventStreamRelease(stream: *mut c_void);
}

unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
    fn dispatch_sync_f(queue: *mut c_void, context: *mut c_void, work: unsafe extern "C" fn(*mut c_void));
    fn dispatch_release(object: *mut c_void);
}

/// `enum shutdown_style`, without the unused `FORCE_ERROR_STOP`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ShutdownStyle {
    Event,
    Force,
}

#[derive(Default)]
struct Shutdown {
    style: Mutex<Option<ShutdownStyle>>,
    dq_finished: Condvar,
}

impl Shutdown {
    fn request(&self, style: ShutdownStyle) {
        *self.style.lock().unwrap_or_else(PoisonError::into_inner) = Some(style);
        self.dq_finished.notify_all();
    }

    fn wait(&self) -> Option<ShutdownStyle> {
        let style = self.style.lock().unwrap_or_else(PoisonError::into_inner);
        *self.dq_finished.wait_while(style, |style| style.is_none()).unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the callback gets.
struct Context {
    state: Arc<DaemonState>,
    shutdown: Arc<Shutdown>,
    /// `core.precomposeUnicode`
    precompose: bool,
}

/// `struct fsm_listen_data`
pub struct Listener {
    paths: Vec<*const c_void>,
    paths_to_watch: *const c_void,
    stream: *mut c_void,
    queue: *mut c_void,
    stream_started: bool,
    shutdown: Arc<Shutdown>,
}

// SAFETY: the listener owns its objects, none of which is tied to a thread.
unsafe impl Send for Listener {}

/// Asks a listener to stop, from another thread.
pub struct ListenerStopper(Arc<Shutdown>);

impl ListenerStopper {
    /// `fsm_listen__stop_async()`
    pub fn stop_async(&self) {
        self.0.request(ShutdownStyle::Event);
    }
}

fn log_flags_set(path: &[u8], flag: u32) {
    let msg: String = FLAG_NAMES.iter().filter(|(bit, _)| flag & bit != 0).flat_map(|(_, name)| [*name, "|"]).collect();
    trace_printf_key!(&TRACE_FSMONITOR, "fsevent: '{}', flags=0x{flag:x} {msg}", b(path));
}

/// If an `xattr` change is the only reason we received this event, then silently
/// ignore it.  Git doesn't care about xattr's.  We have to be careful here because
/// the kernel can combine multiple events for a single path.  And because events
/// always have certain bits set, such as `ItemIsFile` or `ItemIsDir`.
fn ef_ignore_xattr(ef: u32) -> bool {
    const MASK: u32 = ITEM_CHANGE_OWNER
        | ITEM_CREATED
        | ITEM_FINDER_INFO_MOD
        | ITEM_INODE_META_MOD
        | ITEM_MODIFIED
        | ITEM_REMOVED
        | ITEM_RENAMED
        | ITEM_XATTR_MOD
        | ITEM_CLONED;
    ef & MASK == ITEM_XATTR_MOD
}

impl Context {
    /// On MacOS we have to adjust for Unicode composition insensitivity (where NFC
    /// and NFD spellings are not respected).  The different spellings are
    /// essentially aliases regardless of how the path is actually stored on the
    /// disk.
    ///
    /// This is related to "core.precomposeUnicode" (which wants to try to hide NFD
    /// completely and treat everything as NFC).  Here, we don't know what the value
    /// the client has (or will have) for this config setting when they make a query,
    /// so assume the worst and emit both when the OS gives us an NFD path.
    fn add_path(&self, batch: &mut Batch, path: &[u8]) {
        self.state.batch_add_path(batch, path);
        if self.precompose
            && !path.is_ascii()
            && let Some(composed) = precompose_string(path).filter(|composed| composed != path)
        {
            self.state.batch_add_path(batch, &composed);
        }
    }

    /// `fsevent_callback()`; false to force a shutdown.
    fn handle_events<'a>(&self, events: impl Iterator<Item = (&'a [u8], u32)>) -> bool {
        // Build a list of all filesystem changes into a private/local list and
        // without holding any locks.
        let mut batch: Option<Batch> = None;
        let mut cookie_list: Vec<Vec<u8>> = Vec::new();
        for (path, flags) in events {
            // On Mac, we receive an array of absolute paths.
            let resolved = resolve_alias(path, &self.state.alias);
            let path = resolved.as_deref().unwrap_or(path);

            // If the event is marked as dropped, we assume that we have lost sync
            // with the filesystem and should flush our cached data, and discard the
            // batch that we were locally building.
            if flags & (MUST_SCAN_SUB_DIRS | KERNEL_DROPPED | USER_DROPPED) != 0 {
                log_flags_set(path, flags);
                self.state.force_resync();
                batch = None;
                cookie_list.clear();
                // We assume that any events that we received in this callback after
                // this dropped event may still be valid, so we continue rather than
                // break.  (And just in case there is a delete of ".git" hiding in
                // there.)
                continue;
            }

            if flags & ROOT_CHANGED != 0 {
                // The spelling of the pathname of the root directory has changed.
                // This includes the name of the root directory itself or of any
                // parent directory in the path.
                //
                // Force a shutdown now and avoid things getting out of sync.  The
                // Unix domain socket is inside the .git directory and a spelling
                // change will make it hard for clients to rendezvous with us.
                trace_printf_key!(&TRACE_FSMONITOR, "event: root changed");
                return false;
            }

            if ef_ignore_xattr(flags) {
                trace_printf_key!(&TRACE_FSMONITOR, "ignore-xattr: '{}', flags=0x{flags:x}", b(path));
                continue;
            }

            match self.state.classify_path_absolute(path) {
                PathType::InsideDotGitWithCookiePrefix | PathType::InsideGitdirWithCookiePrefix => {
                    // Use just the filename of the cookie file.
                    cookie_list.push(path.rsplit(|&c| c == b'/').next().unwrap_or(path).to_vec());
                }
                // ignore all other paths inside of .git or gitdir
                PathType::InsideDotGit | PathType::InsideGitdir => (),
                PathType::DotGit | PathType::Gitdir => {
                    // If .git directory is deleted or renamed away, we have to quit.
                    if flags & ITEM_IS_DIR != 0 && flags & ITEM_REMOVED != 0 {
                        trace_printf_key!(&TRACE_FSMONITOR, "event: gitdir removed");
                        return false;
                    }
                    if flags & ITEM_IS_DIR != 0 && flags & ITEM_RENAMED != 0 {
                        trace_printf_key!(&TRACE_FSMONITOR, "event: gitdir renamed");
                        return false;
                    }
                }
                PathType::Workdir => {
                    log_flags_set(path, flags);
                    // Because of the implicit "binning" (the kernel calls us at a
                    // given frequency) and de-duping (the kernel is free to combine
                    // multiple events for a given pathname), an individual fsevent
                    // could be marked as both a file and directory.  Add it to the
                    // queue with both spellings so that the client will know how
                    // much to invalidate/refresh.
                    // C reads a byte beyond the end of the name of the top directory,
                    // which makes this "/": everything may have changed.
                    let rel = self.state.workdir_path(path).unwrap_or_default();
                    if !rel.is_empty() && flags & (ITEM_IS_FILE | ITEM_IS_SYMLINK) != 0 {
                        self.add_path(batch.get_or_insert_default(), rel);
                    }
                    if flags & ITEM_IS_DIR != 0 {
                        self.add_path(batch.get_or_insert_default(), &[rel, b"/"].concat());
                    }
                }
                PathType::OutsideCone => trace_printf_key!(&TRACE_FSMONITOR, "ignoring '{}'", b(path)),
            }
        }
        self.state.publish(batch, &cookie_list);
        true
    }
}

unsafe extern "C" fn fsevent_callback(
    _stream: *const c_void,
    context: *mut c_void,
    num_of_events: usize,
    event_paths: *mut c_void,
    event_flags: *const u32,
    _event_ids: *const u64,
) {
    // SAFETY: the stream owns a `Context` until it calls `release_context()`, and
    // passes as many C strings and flags as it says.
    let (context, paths, flags) = unsafe {
        (
            &*context.cast::<Context>(),
            std::slice::from_raw_parts(event_paths.cast::<*const c_char>(), num_of_events),
            std::slice::from_raw_parts(event_flags, num_of_events),
        )
    };
    // SAFETY: as above.
    let events = paths.iter().zip(flags).map(|(&path, &flags)| (unsafe { CStr::from_ptr(path) }.to_bytes(), flags));
    if !context.handle_events(events) {
        context.shutdown.request(ShutdownStyle::Force);
    }
}

unsafe extern "C" fn release_context(context: *const c_void) {
    // SAFETY: gives back what `Listener::new()` handed to the stream.
    drop(unsafe { Box::from_raw(context.cast::<Context>().cast_mut()) });
}

unsafe extern "C" fn nothing(_: *mut c_void) {}

impl Listener {
    /// `fsm_listen__ctor()`
    pub fn new(state: &Arc<DaemonState>) -> Option<Listener> {
        let shutdown = Arc::new(Shutdown::default());
        let mut listener = Listener {
            paths: Vec::new(),
            paths_to_watch: null(),
            stream: null_mut(),
            queue: null_mut(),
            stream_started: false,
            shutdown: shutdown.clone(),
        };
        for path in [Some(&state.path_worktree_watch), state.path_gitdir_watch.as_ref()].into_iter().flatten() {
            // SAFETY: the path is NUL-terminated.
            let path = unsafe { CFStringCreateWithCString(null(), cstr(path).as_ptr(), ENCODING_UTF8) };
            if path.is_null() {
                error!("Unable to create FSEventStream.");
                return None;
            }
            listener.paths.push(path);
        }
        let precompose = the_repository().config_get_bool("core.precomposeunicode") == Some(true);
        let context = FSEventStreamContext {
            version: 0,
            info: Box::into_raw(Box::new(Context { state: state.clone(), shutdown, precompose })).cast(),
            retain: null(),
            release: Some(release_context),
            copy_description: null(),
        };
        // SAFETY: the array does not retain the strings, which the listener keeps
        // until it has released the stream and the array. The stream owns the
        // context, which can be used on any thread.
        unsafe {
            listener.paths_to_watch =
                CFArrayCreate(null(), listener.paths.as_ptr(), listener.paths.len() as isize, null());
            listener.stream = FSEventStreamCreate(
                null(),
                fsevent_callback,
                &context,
                listener.paths_to_watch,
                EVENT_ID_SINCE_NOW,
                LATENCY,
                CREATE_FLAG_NO_DEFER | CREATE_FLAG_WATCH_ROOT | CREATE_FLAG_FILE_EVENTS,
            );
        }
        if listener.stream.is_null() {
            error!("Unable to create FSEventStream.");
            return None;
        }
        Some(listener)
    }

    pub fn stopper(&self) -> ListenerStopper {
        ListenerStopper(self.shutdown.clone())
    }

    /// `fsm_listen__loop()`: returns `listen_error_code`.
    pub fn run(&mut self, ipc_server: &IpcServerHandle) -> i32 {
        // SAFETY: the stream is valid, and scheduled and started once.
        self.stream_started = unsafe {
            self.queue = dispatch_queue_create(c"FSMonitor".as_ptr(), null());
            FSEventStreamSetDispatchQueue(self.stream, self.queue);
            FSEventStreamStart(self.stream) != 0
        };
        if !self.stream_started {
            error!("Failed to start the FSEventStream");
            ipc_server.stop_async();
            return -1;
        }

        // Our fs event listener is now running, so it's safe to start serving
        // client requests.
        ipc_server.start_async();
        if self.shutdown.wait() == Some(ShutdownStyle::Force) {
            ipc_server.stop_async();
        }
        0
    }
}

impl Drop for Listener {
    /// `fsm_listen__dtor()`
    fn drop(&mut self) {
        // SAFETY: everything is released once, in the order of its use. A callback
        // may be running until the queue has handled what we add to it.
        unsafe {
            if !self.stream.is_null() {
                if self.stream_started {
                    FSEventStreamStop(self.stream);
                }
                if !self.queue.is_null() {
                    FSEventStreamInvalidate(self.stream);
                    dispatch_sync_f(self.queue, null_mut(), nothing);
                }
                FSEventStreamRelease(self.stream);
            }
            if !self.queue.is_null() {
                dispatch_release(self.queue);
            }
            for &object in [&self.paths_to_watch].into_iter().chain(&self.paths).filter(|object| !object.is_null()) {
                CFRelease(object);
            }
        }
    }
}
