//! Simple inter-process communication: requests and responses over a Unix domain
//! socket. Ported from simple-ipc.h, compat/simple-ipc/ipc-shared.c and
//! compat/simple-ipc/ipc-unix-socket.c.

use crate::pkt_line::{
    PACKET_READ_GENTLE_ON_EOF, PACKET_READ_GENTLE_ON_READ_ERROR, packet_flush_gently, read_packetized_to_strbuf,
    write_packetized_from_buf_no_flush,
};
use crate::trace2;
use crate::unix_socket::{UnixStreamListenOpts, unix_stream_connect};
use crate::unix_stream_server::{UnixSsSocket, unix_ss_create};
use crate::usage::{b, errno, set_errno};
use crate::wrapper::{close, lstat, sleep_millisec};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

/// `enum ipc_active_state`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IpcActiveState {
    /// The pipe/socket exists and the daemon is waiting for connections.
    Listening = 0,
    /// The pipe/socket exists, but the daemon is not listening. Perhaps it is
    /// very busy, died without deleting the path, or is shutting down and
    /// draining existing clients. Perhaps it is dead, but other clients are
    /// lingering and still holding a reference to the pathname.
    NotListening,
    /// The requested pathname is bogus and no amount of retries will fix that.
    InvalidPath,
    /// The requested pathname is not found.  This usually means that there is no
    /// daemon present.
    PathNotFound,
    OtherError,
}

#[derive(Clone, Copy, Default)]
pub struct IpcClientConnectOptions {
    /// Spin under timeout if the server is running but can't accept our
    /// connection yet.  This should always be set unless you just want to poke
    /// the server and see if it is alive.
    pub wait_if_busy: bool,
    /// Spin under timeout if the pipe/socket is not yet present on the file
    /// system.  This is useful if we just started the service and need to wait
    /// for it to become ready.
    pub wait_if_not_found: bool,
    /// Disallow chdir() when creating a Unix domain socket.
    pub uds_disallow_chdir: bool,
}

/// `struct ipc_client_connection`; closed when dropped.
pub struct IpcClientConnection {
    fd: i32,
}

impl Drop for IpcClientConnection {
    fn drop(&mut self) {
        close(self.fd);
    }
}

/// Determine if a server is listening on this path using simple-ipc.
pub fn ipc_get_active_state(path: &[u8]) -> IpcActiveState {
    let Some(st) = lstat(path) else {
        return match errno() {
            libc::ENOENT | libc::ENOTDIR => IpcActiveState::NotListening,
            _ => IpcActiveState::InvalidPath,
        };
    };
    // also complain if a plain file is in the way
    if st.st_mode & libc::S_IFMT != libc::S_IFSOCK {
        return IpcActiveState::InvalidPath;
    }
    // Just because the filesystem has a S_IFSOCK type inode at `path`, doesn't
    // mean it that there is a server listening. Ping it to be sure.
    match ipc_client_try_connect(path, &IpcClientConnectOptions::default()) {
        Ok(_) => IpcActiveState::Listening,
        Err(state) => state,
    }
}

/// Retry frequency when trying to connect to a server.
///
/// This value should be short enough that we don't seriously delay our caller,
/// but not fast enough that our spinning puts pressure on the system.
const WAIT_STEP_MS: i32 = 50;

/// Try to connect to the server.  If the server is just starting up or is very
/// busy, we may not get a connection the first time.
fn connect_to_server(
    path: &[u8],
    timeout_ms: i32,
    options: &IpcClientConnectOptions,
) -> Result<IpcClientConnection, IpcActiveState> {
    for _ in (0..timeout_ms).step_by(WAIT_STEP_MS as usize) {
        let fd = unix_stream_connect(path, options.uds_disallow_chdir);
        if fd != -1 {
            return Ok(IpcClientConnection { fd });
        }
        match errno() {
            libc::ENOENT if !options.wait_if_not_found => return Err(IpcActiveState::PathNotFound),
            libc::ETIMEDOUT | libc::ECONNREFUSED if !options.wait_if_busy => return Err(IpcActiveState::NotListening),
            libc::ENOENT | libc::ETIMEDOUT | libc::ECONNREFUSED => sleep_millisec(WAIT_STEP_MS),
            _ => return Err(IpcActiveState::OtherError),
        }
    }
    Err(IpcActiveState::NotListening)
}

/// The total amount of time that we are willing to wait when trying to connect
/// to a server.
///
/// When the server is first started, it might take a little while for it to
/// become ready to service requests.  Likewise, the server may be very
/// (temporarily) busy and not respond to our connections.
///
/// We should gracefully and silently handle those conditions and try again for a
/// reasonable time period.
const MY_CONNECTION_TIMEOUT_MS: i32 = 1000;

/// Try to connect to the daemon on the named pipe or socket.
pub fn ipc_client_try_connect(
    path: &[u8],
    options: &IpcClientConnectOptions,
) -> Result<IpcClientConnection, IpcActiveState> {
    trace2::region_enter("ipc-client", "try-connect", None);
    trace2::data_string("ipc-client", None, "try-connect/path", path);
    let res = connect_to_server(path, MY_CONNECTION_TIMEOUT_MS, options);
    let state = res.as_ref().err().copied().unwrap_or(IpcActiveState::Listening);
    trace2::data_intmax("ipc-client", None, "try-connect/state", state as i64);
    trace2::region_leave("ipc-client", "try-connect", None);
    res
}

impl IpcClientConnection {
    /// `ipc_client_send_command_to_connection()`: synchronously sends the message
    /// and receives the response. `None` on error, which has been reported.
    pub fn send_command(&self, message: &[u8]) -> Option<Vec<u8>> {
        trace2::region_enter("ipc-client", "send-command", None);
        let mut answer = Vec::new();
        let options = PACKET_READ_GENTLE_ON_EOF | PACKET_READ_GENTLE_ON_READ_ERROR;
        let ok = if write_packetized_from_buf_no_flush(message, self.fd, None) < 0 || packet_flush_gently(self.fd) < 0 {
            error!("could not send IPC command");
            false
        } else if read_packetized_to_strbuf(self.fd, &mut answer, options).is_none() {
            error!("could not read IPC response");
            false
        } else {
            true
        };
        trace2::region_leave("ipc-client", "send-command", None);
        ok.then_some(answer)
    }
}

/// Used by the client to synchronously connect and send and receive a message to
/// the server listening at the given path.
pub fn ipc_client_send_command(path: &[u8], options: &IpcClientConnectOptions, message: &[u8]) -> Option<Vec<u8>> {
    ipc_client_try_connect(path, options).ok()?.send_command(message)
}

fn set_socket_blocking_flag(fd: i32, make_nonblocking: bool) -> bool {
    // SAFETY: takes no pointers.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        let changed = if make_nonblocking { flags | libc::O_NONBLOCK } else { flags & !libc::O_NONBLOCK };
        flags >= 0 && libc::fcntl(fd, libc::F_SETFL, changed) >= 0
    }
}

/// `struct ipc_server_reply_data`: how the application responds to a client.
pub struct IpcServerReply {
    fd: i32,
}

impl IpcServerReply {
    /// `ipc_server_reply_cb`: relays a part of the response to the client; returns
    /// 0 or a negative number. It is not flushed at this point because the caller
    /// may send the response in chunks.
    pub fn send(&self, response: &[u8]) -> i32 {
        write_packetized_from_buf_no_flush(response, self.fd, None)
    }
}

/// `ipc_server_application_cb`: handles the request of a client in one of the
/// worker threads. SIGPIPE is blocked, which it should not change.
pub type IpcServerApplicationCb = dyn Fn(&[u8], &IpcServerReply) -> i32 + Send + Sync;

/// Returned by the application to shut the server down. No response is sent.
pub const SIMPLE_IPC_QUIT: i32 = -2;

#[derive(Clone, Copy)]
pub struct IpcServerOpts {
    pub nr_threads: i32,
    /// Disallow chdir() when creating a Unix domain socket.
    pub uds_disallow_chdir: bool,
}

struct ServerState {
    /// Accepted but not yet processed client connections.
    fifo_fds: VecDeque<i32>,
    started: bool,
    shutdown_requested: bool,
}

struct ServerShared {
    application_cb: Box<IpcServerApplicationCb>,
    server_socket: UnixSsSocket,
    fd_send_shutdown: i32,
    fd_wait_shutdown: i32,
    queue_size: usize,
    state: Mutex<ServerState>,
    work_available: Condvar,
}

impl Drop for ServerShared {
    fn drop(&mut self) {
        close(self.fd_send_shutdown);
        close(self.fd_wait_shutdown);
    }
}

/// `struct ipc_server_data`. With unix-sockets, the conceptual "ipc-server" is
/// implemented as a single controller "accept-thread" thread and a pool of
/// "worker-thread" threads. The former does the usual `accept()` loop and
/// dispatches connections to an idle worker thread.  The worker threads wait in
/// an idle loop for a new connection, communicate with the client and relay data
/// to/from the application and then wait for another connection from the server
/// thread.  This avoids the overhead of constantly creating and destroying
/// threads.
pub struct IpcServer {
    shared: Arc<ServerShared>,
    accept_thread: Option<JoinHandle<()>>,
    worker_threads: Vec<JoinHandle<()>>,
}

/// Starts and stops a server from any thread.
#[derive(Clone)]
pub struct IpcServerHandle(Arc<ServerShared>);

impl IpcServerHandle {
    /// `ipc_server_start_async()`: lets the threads process connections.
    pub fn start_async(&self) {
        self.0.start_async();
    }

    /// `ipc_server_stop_async()`
    pub fn stop_async(&self) {
        self.0.stop_async();
    }
}

/// A randomly chosen value.
const MY_WAIT_POLL_TIMEOUT_MS: i32 = 10;

/// A randomly chosen value.
const MY_ACCEPT_POLL_TIMEOUT_MS: i32 = 60 * 1000;

impl ServerShared {
    fn lock(&self) -> MutexGuard<'_, ServerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Nothing is processed before the server has started.
    fn lock_started(&self) -> MutexGuard<'_, ServerState> {
        let waiting = |s: &mut ServerState| !s.started && !s.shutdown_requested;
        self.work_available.wait_while(self.lock(), waiting).unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait for a connection to be queued to the FIFO and return it.
    ///
    /// Returns `None` if someone has already requested a shutdown.
    fn wait_for_connection(&self) -> Option<i32> {
        let mut state = self.lock_started();
        loop {
            if state.shutdown_requested {
                return None;
            }
            if let Some(fd) = state.fifo_fds.pop_front() {
                return Some(fd);
            }
            state = self.work_available.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// If the client hangs up without sending any data on the wire, just quietly
    /// close the socket and ignore this client.
    ///
    /// This worker thread is committed to reading the IPC request data from the
    /// client at the other end of this fd.  Wait here for the client to actually
    /// put something on the wire -- because if the client just does a ping
    /// (connect and hangup without sending any data), our use of the pkt-line read
    /// routines will spew an error message.
    ///
    /// Return false if the client hung up, and true if data (possibly incomplete)
    /// is ready.
    fn wait_for_io_start(&self, fd: i32) -> bool {
        loop {
            let mut pollfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: passes one structure.
            let result = unsafe { libc::poll(&mut pollfd, 1, MY_WAIT_POLL_TIMEOUT_MS) };
            if result < 0 && errno() == libc::EINTR {
                continue;
            }
            // If a shutdown is already in progress and this client has not started
            // talking yet, just drop it.
            if result == 0 && !self.lock().shutdown_requested {
                continue;
            }
            if result > 0 && pollfd.revents & libc::POLLHUP == 0 && pollfd.revents & libc::POLLIN != 0 {
                return true;
            }
            close(fd);
            return false;
        }
    }

    /// Receive the request/command from the client and pass it to the application,
    /// which will compose a response and send it to the client.
    fn do_io(&self, fd: i32) -> i32 {
        let mut buf = Vec::new();
        let options = PACKET_READ_GENTLE_ON_EOF | PACKET_READ_GENTLE_ON_READ_ERROR;
        // The client probably disconnected/shutdown before it could send a
        // well-formed message if this fails.  Ignore it.
        let mut ret = -1;
        if read_packetized_to_strbuf(fd, &mut buf, options).is_some() {
            ret = (self.application_cb)(&buf, &IpcServerReply { fd });
            packet_flush_gently(fd);
        }
        close(fd);
        ret
    }

    /// Handles a series of connections from clients.  It pulls the next fd from
    /// the queue, processes it, and then waits for the next client.
    ///
    /// Block SIGPIPE in this worker thread for the life of the thread. This avoids
    /// stray (and sometimes delayed) SIGPIPE signals caused by client errors
    /// and/or when we are under extremely heavy IO load.
    fn worker_thread_proc(&self) {
        trace2::thread_start("ipc-worker");
        thread_block_sigpipe();
        while let Some(fd) = self.wait_for_connection() {
            if !self.wait_for_io_start(fd) {
                continue; // client hung up without sending anything
            }
            if self.do_io(fd) == SIMPLE_IPC_QUIT {
                trace2::data_string("ipc-worker", None, "queue_stop_async", "application_quit");
                // The application layer is telling the ipc-server layer to
                // shutdown.
                //
                // We DO NOT have a response to send to the client.
                //
                // Queue an async stop (to stop the other threads) and allow this
                // worker thread to exit now (no sense waiting for the thread-pool
                // shutdown signal).
                //
                // Other non-idle worker threads are allowed to finish responding
                // to their current clients.
                self.stop_async();
                break;
            }
        }
        trace2::thread_exit();
    }

    /// Accept a new client connection on our socket.  This uses non-blocking IO so
    /// that we can also wait for shutdown requests on our socket-pair without
    /// actually spinning on a fast timeout.
    fn accept_connection(&self) -> Option<i32> {
        loop {
            let poll_in = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            let mut pollfd = [poll_in(self.fd_wait_shutdown), poll_in(self.server_socket.fd_socket)];
            // SAFETY: passes two structures.
            let result = unsafe { libc::poll(pollfd.as_mut_ptr(), 2, MY_ACCEPT_POLL_TIMEOUT_MS) };
            if result < 0 {
                if errno() == libc::EINTR {
                    continue;
                }
                return None;
            }
            if result == 0 {
                // If someone deletes or force-creates a new unix domain socket at
                // our path, all future clients will be routed elsewhere and we
                // silently starve. If that happens, just queue a shutdown.
                if self.server_socket.was_stolen() {
                    trace2::data_string("ipc-accept", None, "queue_stop_async", "socket_stolen");
                    self.stop_async();
                }
                continue;
            }
            if pollfd[0].revents & libc::POLLIN != 0 {
                // shutdown message queued to socketpair
                return None;
            }
            if pollfd[1].revents & libc::POLLIN != 0 {
                // SAFETY: the address of the peer is not asked for.
                let client_fd =
                    unsafe { libc::accept(self.server_socket.fd_socket, std::ptr::null_mut(), std::ptr::null_mut()) };
                if client_fd >= 0 {
                    return Some(client_fd);
                }
                // An error here is unlikely -- it probably indicates that the
                // connecting process has already dropped the connection.
                continue;
            }
            BUG!("unandled poll result errno={} r[0]={} r[1]={}", errno(), pollfd[0].revents, pollfd[1].revents);
        }
    }

    /// Waits for an incoming socket connection, appends it to the queue of
    /// available connections, and notifies a worker thread to process it.
    ///
    /// Block SIGPIPE in this thread for the life of the thread.  This avoids any
    /// stray SIGPIPE signals when closing pipe fds under extremely heavy loads
    /// (such as when the fifo queue is full and we drop incoming connections).
    fn accept_thread_proc(&self) {
        trace2::thread_start("ipc-accept");
        thread_block_sigpipe();
        loop {
            let client_fd = self.accept_connection();
            let mut state = self.lock_started();
            if state.shutdown_requested {
                drop(state);
                client_fd.map(close);
                break;
            }
            // ignore transient accept() errors
            let Some(client_fd) = client_fd else { continue };
            // One place of the circular buffer of upstream is always free.
            if state.fifo_fds.len() + 1 < self.queue_size {
                state.fifo_fds.push_back(client_fd);
            } else {
                close(client_fd);
            }
            self.work_available.notify_all();
        }
        trace2::thread_exit();
    }

    fn start_async(&self) {
        self.lock().started = true;
        self.work_available.notify_all();
    }

    /// Gently tell the IPC server threads to shutdown. Can be run on any thread.
    fn stop_async(&self) {
        trace2::region_enter("ipc-server", "server-stop-async", None);
        let mut state = self.lock();
        state.shutdown_requested = true;
        // Write a byte to the shutdown socket pair to wake up the accept-thread.
        // SAFETY: writes one byte from a constant.
        if unsafe { libc::write(self.fd_send_shutdown, b"Q".as_ptr().cast(), 1) } < 0 {
            error_errno!("could not write to fd_send_shutdown");
        }
        // Drain the queue of existing connections.
        state.fifo_fds.drain(..).for_each(|fd| _ = close(fd));
        // Gently tell worker threads to stop processing new connections and exit.
        // (This does not abort in-process conversations.)
        self.work_available.notify_all();
        drop(state);
        trace2::region_leave("ipc-server", "server-stop-async", None);
    }
}

/// Block SIGPIPE on the current thread (so that we get EPIPE from write() rather
/// than an actual signal), as sigchain_push() and sigchain_pop() around our IO
/// calls would not be thread safe.
fn thread_block_sigpipe() {
    // SAFETY: the set is initialized by sigemptyset() before it is used.
    unsafe {
        let mut new_set = std::mem::zeroed();
        libc::sigemptyset(&mut new_set);
        libc::sigaddset(&mut new_set, libc::SIGPIPE);
        libc::pthread_sigmask(libc::SIG_BLOCK, &new_set, std::ptr::null_mut());
    }
}

/// We can't predict the connection arrival rate relative to the worker processing
/// rate, therefore we allow the "accept-thread" to queue up a generous number of
/// connections, since we'd rather have the client not unnecessarily timeout if we
/// can avoid it.  (The assumption is that this will be used for FSMonitor and a
/// few second wait on a connection is better than having the client timeout and do
/// the full computation itself.)
///
/// The FIFO queue size is set to a multiple of the worker pool size. This value
/// chosen at random.
const FIFO_SCALE: usize = 100;

/// The backlog value for `listen(2)`.  This doesn't need to huge, rather just
/// large enough for our "accept-thread" to wake up and queue incoming connections
/// onto the FIFO without the kernel dropping any.
///
/// This value chosen at random.
const LISTEN_BACKLOG: i32 = 50;

fn create_listener_socket(path: &[u8], ipc_opts: &IpcServerOpts) -> Result<UnixSsSocket, i32> {
    let uslg_opts =
        UnixStreamListenOpts { listen_backlog_size: LISTEN_BACKLOG, disallow_chdir: ipc_opts.uds_disallow_chdir };
    let server_socket = unix_ss_create(path, &uslg_opts, -1)?;
    if !set_socket_blocking_flag(server_socket.fd_socket, true) {
        let err = errno();
        drop(server_socket);
        set_errno(err);
        return Err(-1);
    }
    trace2::data_string("ipc-server", None, "listen-with-lock", path);
    Ok(server_socket)
}

fn setup_listener_socket(path: &[u8], ipc_opts: &IpcServerOpts) -> Result<UnixSsSocket, i32> {
    trace2::region_enter("ipc-server", "create-listener_socket", None);
    let res = create_listener_socket(path, ipc_opts);
    let err = errno();
    trace2::region_leave("ipc-server", "create-listener_socket", None);
    set_errno(err);
    res
}

impl IpcServer {
    /// `ipc_server_init_async()`: creates the threads, which wait for
    /// [`IpcServer::start_async`]. The error is -2 if another server is alive, and
    /// -1 otherwise, with errno set.
    pub fn init_async(
        path: &[u8],
        opts: &IpcServerOpts,
        application_cb: Box<IpcServerApplicationCb>,
    ) -> Result<IpcServer, i32> {
        // Create a socketpair and set sv[1] to non-blocking.  This will used to
        // send a shutdown message to the accept-thread and allows the
        // accept-thread to wait on EITHER a client connection or a shutdown
        // request without spinning.
        let mut sv = [-1; 2];
        // SAFETY: writes two descriptors.
        if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, sv.as_mut_ptr()) } < 0 {
            return Err(-1);
        }
        let server_socket =
            if set_socket_blocking_flag(sv[1], true) { setup_listener_socket(path, opts) } else { Err(-1) };
        let server_socket = server_socket.inspect_err(|_| {
            let err = errno();
            sv.iter().for_each(|&fd| _ = close(fd));
            set_errno(err);
        })?;

        let nr_threads = opts.nr_threads.max(1) as usize;
        let shared = Arc::new(ServerShared {
            application_cb,
            server_socket,
            fd_send_shutdown: sv[0],
            fd_wait_shutdown: sv[1],
            queue_size: nr_threads * FIFO_SCALE,
            state: Mutex::new(ServerState { fifo_fds: VecDeque::new(), started: false, shutdown_requested: false }),
            work_available: Condvar::new(),
        });
        let spawn = |thread_proc: fn(&ServerShared)| {
            let shared = shared.clone();
            std::thread::Builder::new().spawn(move || thread_proc(&shared))
        };
        let accept_thread = spawn(ServerShared::accept_thread_proc);
        let accept_thread =
            Some(accept_thread.unwrap_or_else(|_| die_errno!("could not start accept_thread '{}'", b(path))));
        // Limp along with the thread pool that we have if a thread cannot be
        // created.
        let worker_threads: Vec<_> =
            (0..nr_threads).map_while(|_| spawn(ServerShared::worker_thread_proc).ok()).collect();
        if worker_threads.is_empty() {
            die!("could not start worker[0] for '{}'", b(path));
        }
        Ok(IpcServer { shared, accept_thread, worker_threads })
    }

    /// `ipc_server_start_async()`: lets the threads process connections.
    pub fn start_async(&self) {
        self.shared.start_async();
    }

    /// `ipc_server_stop_async()`
    pub fn stop_async(&self) {
        self.shared.stop_async();
    }

    pub fn handle(&self) -> IpcServerHandle {
        IpcServerHandle(self.shared.clone())
    }

    /// `ipc_server_await()`: waits for all threads to stop.
    pub fn wait(&mut self) {
        if let Some(thread) = self.accept_thread.take() {
            let _ = thread.join();
        }
        if !self.shared.lock().shutdown_requested {
            BUG!("ipc-server: accept-thread stopped for '{}'", b(&self.shared.server_socket.path_socket));
        }
        for thread in self.worker_threads.drain(..) {
            let _ = thread.join();
        }
    }
}

impl Drop for IpcServer {
    /// `ipc_server_free()`
    fn drop(&mut self) {
        if self.accept_thread.is_some() || !self.worker_threads.is_empty() {
            BUG!("cannot free ipc-server while running for '{}'", b(&self.shared.server_socket.path_socket));
        }
    }
}

/// `ipc_server_run()`: runs a server until it is told to stop. Returns 0, or the
/// error of [`IpcServer::init_async`].
pub fn ipc_server_run(path: &[u8], opts: &IpcServerOpts, application_cb: Box<IpcServerApplicationCb>) -> i32 {
    match IpcServer::init_async(path, opts, application_cb) {
        Ok(mut server) => {
            server.start_async();
            server.wait();
            0
        }
        Err(err) => err,
    }
}
