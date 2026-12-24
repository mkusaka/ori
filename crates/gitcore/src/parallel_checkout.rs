//! Writing many files of the working tree with several processes. Ported from
//! parallel-checkout.c.

use crate::cache_entry::{CacheEntry, CeRef};
use crate::convert::{
    ConvAttrs, ConvAttrsClassification, CrlfAction, classify_conv_attrs, convert_to_working_tree_ca,
    get_stream_filter_ca,
};
use crate::cstdlib::strtol_i;
use crate::entry::{
    Checkout, CheckoutCounter, checkout_entry_ca, fstat_checkout_output, read_blob_entry, update_ce_after_write,
};
use crate::hash::{HASH_ALGOS, MAX_RAWSZ, ObjectId};
use crate::pkt_line::{LARGE_PACKET_DATA_MAX, LARGE_PACKET_MAX, packet_flush, packet_read, packet_write};
use crate::progress::Progress;
use crate::read_cache::make_empty_transient_cache_entry;
use crate::repository::the_repository;
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::symlinks::has_dirs_only_path;
use crate::thread_utils::online_cpus;
use crate::trace2;
use crate::usage::{b, errno};
use crate::wrapper::{close, lstat, open, unlink, write_in_full};
use libc::stat as Stat;
use std::cell::{Cell, RefCell};

/// `enum pc_status`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PcStatus {
    Uninitialized,
    AcceptingEntries,
    Running,
}

/// `enum pc_item_status`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum PcItemStatus {
    Pending,
    Written,
    /// The entry could not be written because there was another file already
    /// present in its path or leading directories. Since checkout_entry_ca()
    /// removes such files from the working tree before enqueueing the entry for
    /// parallel checkout, it means that there was a path collision among the
    /// entries being written.
    Collided,
    Failed,
}

/// `struct parallel_checkout_item`
pub struct ParallelCheckoutItem {
    ce: CeRef,
    ca: ConvAttrs,
    /// The position in the queue of the main process.
    id: usize,
    checkout_counter: Option<CheckoutCounter>,

    // Output fields, sent from workers.
    status: PcItemStatus,
    /// Set if the entry was written and the caller refreshes the index.
    st: Option<Stat>,
}

struct PcWorker {
    cp: ChildProcess,
    next_item_to_complete: usize,
    nr_items_to_complete: usize,
}

thread_local! {
    static STATUS: Cell<PcStatus> = const { Cell::new(PcStatus::Uninitialized) };
    /// The queue.
    static ITEMS: RefCell<Vec<ParallelCheckoutItem>> = const { RefCell::new(Vec::new()) };
}

pub fn parallel_checkout_status() -> PcStatus {
    STATUS.get()
}

const DEFAULT_THRESHOLD_FOR_PARALLELISM: i32 = 100;
const DEFAULT_NUM_WORKERS: i32 = 1;

/// The number of workers, and the number of entries from which on they are used.
pub fn get_parallel_checkout_configs() -> (i32, i32) {
    let or_cpus = |n: i32| if n < 1 { online_cpus() } else { n };
    if let Some(env_workers) = crate::wrapper::getenv("GIT_TEST_CHECKOUT_WORKERS").filter(|v| !v.is_empty()) {
        let Some(num_workers) = strtol_i(&env_workers) else {
            die!("invalid value for '{}': '{}'", "GIT_TEST_CHECKOUT_WORKERS", b(&env_workers));
        };
        return (or_cpus(num_workers), 0);
    }
    let r = the_repository();
    (
        r.config_get_int("checkout.workers").map_or(DEFAULT_NUM_WORKERS, or_cpus),
        r.config_get_int("checkout.thresholdForParallelism").unwrap_or(DEFAULT_THRESHOLD_FOR_PARALLELISM),
    )
}

/// Starts to accept entries.
pub fn init_parallel_checkout() {
    if STATUS.get() != PcStatus::Uninitialized {
        BUG!("parallel checkout already initialized");
    }
    STATUS.set(PcStatus::AcceptingEntries);
}

/// The size of what [`send_one_item`] sends besides the two strings.
const PC_ITEM_FIXED_PORTION: usize = 8 + 1 + MAX_RAWSZ + 4 + 1 + 1 + 4;

fn is_eligible_for_parallel_checkout(ce: &CacheEntry, ca: &ConvAttrs) -> bool {
    // Symlinks cannot be checked out in parallel as, in case of path collision,
    // they could racily replace leading directories of other entries being
    // checked out. Submodules are checked out in child processes, which have
    // their own parallel checkout queues.
    if !ce.is_reg() {
        return false;
    }

    // The amount of data we send to the workers per checkout item is typically
    // small (75~300B). So unless we find an insanely huge path of 64KB, we should
    // never reach the 65KB limit of one pkt-line. If that does happen, we let the
    // sequential code handle the item.
    let packed_item_size =
        PC_ITEM_FIXED_PORTION + ce.namelen() + ca.working_tree_encoding.as_ref().map_or(0, |e| e.len());
    if packed_item_size > LARGE_PACKET_DATA_MAX {
        return false;
    }

    match classify_conv_attrs(ca) {
        ConvAttrsClassification::Incore | ConvAttrsClassification::Streamable => true,
        // It would be safe to allow concurrent instances of single-file smudge
        // filters, like rot13, but we should not assume that all filters are
        // parallel-process safe. So we don't allow this.
        ConvAttrsClassification::IncoreFilter => false,
        // The parallel queue and the delayed queue are not compatible, so they
        // must be kept completely separated. And we can't tell if a long-running
        // process will delay its response without actually asking it to perform
        // the filtering. Therefore, this type of filter is not allowed in
        // parallel checkout.
        //
        // Furthermore, there should only be one instance of the long-running
        // process filter as we don't know how it is managing its own concurrency.
        // So, spreading the entries that requisite such a filter among the
        // parallel workers would require a lot more inter-process communication.
        // We would probably have to designate a single process to interact with
        // the filter and send all the necessary data to it, for each entry.
        ConvAttrsClassification::IncoreProcess => false,
    }
}

/// Queues the entry for later write. Returns false if parallel checkout is
/// currently not accepting entries or if the entry is not eligible.
pub fn enqueue_checkout(ce: &CeRef, ca: Option<&ConvAttrs>, checkout_counter: Option<&CheckoutCounter>) -> bool {
    let Some(ca) =
        ca.filter(|ca| STATUS.get() == PcStatus::AcceptingEntries && is_eligible_for_parallel_checkout(ce, ca))
    else {
        return false;
    };
    ITEMS.with_borrow_mut(|items| {
        items.push(ParallelCheckoutItem {
            ce: ce.clone(),
            ca: ca.clone(),
            id: items.len(),
            checkout_counter: checkout_counter.cloned(),
            status: PcItemStatus::Pending,
            st: None,
        });
    });
    true
}

pub fn pc_queue_size() -> usize {
    ITEMS.with_borrow(Vec::len)
}

/// Counts the entries that are done.
struct Meter<'a> {
    progress: Option<&'a mut Progress>,
    count: &'a mut u64,
}

impl Meter<'_> {
    /// `advance_progress_meter()`
    fn advance(&mut self) {
        if let Some(progress) = &mut self.progress {
            *self.count += 1;
            progress.display(*self.count);
        }
    }
}

fn handle_results(items: &[ParallelCheckoutItem], state: &Checkout, meter: &mut Meter<'_>) -> i32 {
    let mut ret = 0;
    let mut have_pending = false;

    // We first update the successfully written entries with the collected stat()
    // data, so that they can be found by mark_colliding_entries(), in the next
    // loop, when necessary.
    for item in items {
        if item.status == PcItemStatus::Written
            && let Some(st) = &item.st
        {
            update_ce_after_write(state, &item.ce, st);
        }
    }

    for item in items {
        let counter = item.checkout_counter.as_ref();
        match item.status {
            PcItemStatus::Written => {
                if let Some(n) = counter {
                    n.set(n.get() + 1);
                }
            }
            // The entry could not be checked out due to a path collision with
            // another entry. Since there can only be one entry of each colliding
            // group on the disk, we could skip trying to check out this one and
            // move on. However, this would leave the unwritten entries with null
            // stat() fields on the index, which could potentially slow down
            // subsequent operations that require refreshing it: git would not be
            // able to trust st_size and would have to go to the filesystem to see
            // if the contents match (see ie_modified()).
            //
            // Instead, let's pay the overhead only once, now, and call
            // checkout_entry_ca() again for this file, to have its stat() data
            // stored in the index. This also has the benefit of adding this entry
            // and its colliding pair to the collision report message.
            // Additionally, this overwriting behavior is consistent with what the
            // sequential checkout does, so it doesn't add any extra overhead.
            PcItemStatus::Collided => {
                ret |= checkout_entry_ca(&item.ce, Some(&item.ca), state, None, counter);
                meter.advance();
            }
            PcItemStatus::Pending => {
                have_pending = true;
                ret = -1;
            }
            PcItemStatus::Failed => ret = -1,
        }
    }

    if have_pending {
        error!("parallel checkout finished with pending entries");
    }
    ret
}

fn reset_fd(fd: i32, path: &[u8]) -> bool {
    // SAFETY: plain system calls on a descriptor.
    if unsafe { libc::lseek(fd, 0, libc::SEEK_SET) } != 0 {
        error_errno!("failed to rewind descriptor of '{}'", b(path));
        return false;
    }
    // SAFETY: as above.
    if unsafe { libc::ftruncate(fd, 0) } != 0 {
        error_errno!("failed to truncate file '{}'", b(path));
        return false;
    }
    true
}

fn write_pc_item_to_fd(item: &ParallelCheckoutItem, fd: i32, path: &[u8]) -> bool {
    let oid = item.ce.oid();
    // Sanity check
    if !is_eligible_for_parallel_checkout(&item.ce, &item.ca) {
        BUG!("the entry '{}' cannot be checked out in parallel", b(item.ce.name()));
    }

    if let Some(filter) = get_stream_filter_ca(&item.ca, &oid) {
        if the_repository().objects().stream_blob_to_fd(fd, &oid, Some(filter), true) == 0 {
            return true;
        }
        // On error, reset fd to try writing without streaming
        if !reset_fd(fd, path) {
            return false;
        }
    }

    let Some(blob) = read_blob_entry(&item.ce) else {
        error!(raw "cannot read object {} '{}'", oid, b(item.ce.name()));
        return false;
    };

    // checkout metadata is used to give context for external process filters.
    // Files requiring such filters are not eligible for parallel checkout, so
    // pass nothing. Note: if that changes, the metadata must also be passed from
    // the main process to the workers.
    let blob = convert_to_working_tree_ca(&item.ca, item.ce.name(), &blob, None).unwrap_or(blob);
    if !write_in_full(fd, &blob) {
        error!("unable to write file '{}'", b(path));
        return false;
    }
    true
}

pub fn write_pc_item(item: &mut ParallelCheckoutItem, state: &Checkout) {
    let mode = if item.ce.mode() & 0o100 != 0 { 0o777 } else { 0o666 };
    let path = [&state.base_dir[..], item.ce.name()].concat();

    // The leading dirs should have been already created by now. But, in case of
    // path collisions, one of the dirs could have been replaced by a symlink
    // (checked out after we enqueued this entry for parallel checkout). Thus, we
    // must check the leading dirs again.
    if let Some(dir_sep) = path.iter().rposition(|&c| c == b'/')
        && !has_dirs_only_path(&path[..dir_sep], state.base_dir.len())
    {
        item.status = PcItemStatus::Collided;
        trace2::data_string("pcheckout", None, "collision/dirname", &path);
        return;
    }

    let fd = open(&path, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, mode);
    if fd < 0 {
        if matches!(errno(), libc::EEXIST | libc::EISDIR) {
            // Errors which probably represent a path collision. Suppress the
            // error message and mark the item to be retried later, sequentially.
            // ENOTDIR and ENOENT are also interesting, but the above
            // has_dirs_only_path() call should have already caught these cases.
            item.status = PcItemStatus::Collided;
            trace2::data_string("pcheckout", None, "collision/basename", &path);
        } else {
            error_errno!("failed to open file '{}'", b(&path));
            item.status = PcItemStatus::Failed;
        }
        return;
    }

    item.status = PcItemStatus::Failed;
    if !write_pc_item_to_fd(item, fd, &path) {
        // Error was already reported.
        close(fd);
        unlink(&path);
        return;
    }
    item.st = fstat_checkout_output(fd, state);
    if close(fd) != 0 {
        error_errno!("unable to close file '{}'", b(&path));
        return;
    }
    if state.refresh_cache && item.st.is_none() {
        item.st = lstat(&path);
        if item.st.is_none() {
            error_errno!("unable to stat just-written file '{}'", b(&path));
            return;
        }
    }
    item.status = PcItemStatus::Written;
}

const CRLF_ACTIONS: [CrlfAction; 8] = [
    CrlfAction::Undefined,
    CrlfAction::Binary,
    CrlfAction::Text,
    CrlfAction::TextInput,
    CrlfAction::TextCrlf,
    CrlfAction::Auto,
    CrlfAction::AutoInput,
    CrlfAction::AutoCrlf,
];

/// Takes integers off the front of a message.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn bytes<const N: usize>(&mut self) -> [u8; N] {
        let Some((head, rest)) = self.0.split_first_chunk::<N>() else {
            BUG!("too short message between checkout workers");
        };
        self.0 = rest;
        *head
    }

    fn u8(&mut self) -> u8 {
        self.bytes::<1>()[0]
    }

    fn u32(&mut self) -> u32 {
        u32::from_ne_bytes(self.bytes())
    }

    fn u64(&mut self) -> u64 {
        u64::from_ne_bytes(self.bytes())
    }
}

/// Not all fields are passed, only the ones that will be required by the workers
/// to smudge and write the entry. Any changes in the size of the message must
/// also be made in [`PC_ITEM_FIXED_PORTION`].
fn send_one_item(fd: i32, item: &ParallelCheckoutItem) {
    let (ce, ca, oid) = (&item.ce, &item.ca, item.ce.oid());
    let encoding = ca.working_tree_encoding.as_deref().unwrap_or_default();
    let mut data = Vec::with_capacity(PC_ITEM_FIXED_PORTION + encoding.len() + ce.namelen());
    data.extend_from_slice(&(item.id as u64).to_ne_bytes());
    data.push(oid.algo() as u8);
    data.extend_from_slice(oid.padded());
    data.extend_from_slice(&ce.mode().to_ne_bytes());
    data.push(ca.crlf_action as u8);
    data.push(u8::from(ca.ident));
    data.extend_from_slice(&(encoding.len() as u32).to_ne_bytes());
    data.extend_from_slice(encoding);
    data.extend_from_slice(ce.name());
    packet_write(fd, &data);
}

/// `packet_to_pc_item()` of builtin/checkout--worker.c
pub fn packet_to_pc_item(buffer: &[u8]) -> ParallelCheckoutItem {
    let mut r = Reader(buffer);
    let id = r.u64() as usize;
    let algo = r.u8();
    let Some(algo) = HASH_ALGOS.into_iter().find(|a| *a as u8 == algo) else {
        BUG!("checkout worker received corrupted item");
    };
    let oid = ObjectId::from_raw(&r.bytes::<MAX_RAWSZ>(), algo);
    let mode = r.u32();
    let Some(&crlf_action) = CRLF_ACTIONS.get(usize::from(r.u8())) else {
        BUG!("checkout worker received corrupted item");
    };
    let ident = r.u8() != 0;
    let Some((encoding, name)) = r.u32().try_into().ok().and_then(|len: usize| r.0.split_at_checked(len)) else {
        BUG!("checkout worker received corrupted item");
    };
    let ce = make_empty_transient_cache_entry(name, None);
    ce.set_mode(mode);
    ce.set_oid(&oid);
    ParallelCheckoutItem {
        ce,
        ca: ConvAttrs {
            drv: None,
            attr_action: CrlfAction::Undefined,
            crlf_action,
            ident,
            // Note: the main process uses zero length to communicate that there is
            // no encoding. There is no use case that requires sending an actual
            // empty string.
            working_tree_encoding: (!encoding.is_empty()).then(|| encoding.to_vec()),
        },
        id,
        checkout_counter: None,
        status: PcItemStatus::Pending,
        st: None,
    }
}

/// `report_result()` of builtin/checkout--worker.c. The stat data is omitted on
/// error.
pub fn report_result(item: &ParallelCheckoutItem) {
    let mut res = (item.id as u64).to_ne_bytes().to_vec();
    res.push(item.status as u8);
    if item.status == PcItemStatus::Written {
        let Some(st) = &item.st else { BUG!("no stat data of a written file") };
        for v in [
            st.st_size as u64,
            st.st_ino,
            st.st_mtime as u64,
            st.st_mtime_nsec as u64,
            st.st_ctime as u64,
            st.st_ctime_nsec as u64,
            st.st_dev as u64,
        ] {
            res.extend_from_slice(&v.to_ne_bytes());
        }
        for v in [u32::from(st.st_mode), st.st_uid, st.st_gid] {
            res.extend_from_slice(&v.to_ne_bytes());
        }
    }
    packet_write(1, &res);
}

fn read_stat(r: &mut Reader<'_>) -> Stat {
    // SAFETY: the structure consists of integers.
    let mut st: Stat = unsafe { std::mem::zeroed() };
    st.st_size = r.u64() as _;
    st.st_ino = r.u64() as _;
    st.st_mtime = r.u64() as _;
    st.st_mtime_nsec = r.u64() as _;
    st.st_ctime = r.u64() as _;
    st.st_ctime_nsec = r.u64() as _;
    st.st_dev = r.u64() as _;
    st.st_mode = r.u32() as _;
    st.st_uid = r.u32();
    st.st_gid = r.u32();
    st
}

fn send_batch(fd: i32, items: &[ParallelCheckoutItem]) {
    crate::sigchain::push_ignore(libc::SIGPIPE);
    for item in items {
        send_one_item(fd, item);
    }
    packet_flush(fd);
    crate::sigchain::pop(libc::SIGPIPE);
}

fn setup_workers(items: &[ParallelCheckoutItem], state: &Checkout, num_workers: usize) -> Vec<PcWorker> {
    let mut workers = Vec::with_capacity(num_workers);
    for _ in 0..num_workers {
        let mut cp = ChildProcess::new();
        cp.git_cmd = true;
        cp.in_ = -1;
        cp.out = -1;
        cp.clean_on_exit = true;
        cp.arg("checkout--worker");
        if !state.base_dir.is_empty() {
            cp.arg([b"--prefix=", &state.base_dir[..]].concat());
        }
        if start_command(&mut cp) != 0 {
            die!("failed to spawn checkout worker");
        }
        workers.push(PcWorker { cp, next_item_to_complete: 0, nr_items_to_complete: 0 });
    }

    let base_batch_size = items.len() / num_workers;
    let workers_with_one_extra_item = items.len() % num_workers;
    let mut batch_beginning = 0;
    for (i, worker) in workers.iter_mut().enumerate() {
        // distribute the extra work evenly
        let batch_size = base_batch_size + usize::from(i < workers_with_one_extra_item);
        send_batch(worker.cp.in_, &items[batch_beginning..batch_beginning + batch_size]);
        worker.next_item_to_complete = batch_beginning;
        worker.nr_items_to_complete = batch_size;
        batch_beginning += batch_size;
    }
    workers
}

fn finish_workers(mut workers: Vec<PcWorker>) {
    // Close pipes before calling finish_command() to let the workers exit
    // asynchronously and avoid spending extra time on wait().
    for worker in &workers {
        for fd in [worker.cp.in_, worker.cp.out] {
            if fd >= 0 {
                close(fd);
            }
        }
    }
    for (i, worker) in workers.iter_mut().enumerate() {
        let rc = finish_command(&mut worker.cp);
        if rc > 128 {
            // For a normal non-zero exit, the worker should have already printed
            // something useful to stderr. But a death by signal should be
            // mentioned to the user.
            error!("checkout worker {} died of signal {}", i, rc - 128);
        }
    }
}

fn parse_and_save_result(
    buffer: &[u8],
    worker: &mut PcWorker,
    items: &mut [ParallelCheckoutItem],
    meter: &mut Meter<'_>,
) {
    let mut r = Reader(buffer);
    let id = r.u64() as usize;
    let status = match r.u8() {
        0 => PcItemStatus::Pending,
        1 => PcItemStatus::Written,
        2 => PcItemStatus::Collided,
        3 => PcItemStatus::Failed,
        _ => BUG!("unknown checkout item status in parallel checkout"),
    };
    let st = (status == PcItemStatus::Written).then(|| read_stat(&mut r));
    if !r.0.is_empty() {
        BUG!("wrong result size from checkout worker (got {}B, exp {}B)", buffer.len(), buffer.len() - r.0.len());
    }
    if worker.nr_items_to_complete == 0 {
        BUG!("received result from supposedly finished checkout worker");
    }
    if id != worker.next_item_to_complete {
        BUG!("unexpected item id from checkout worker (got {}, exp {})", id, worker.next_item_to_complete);
    }
    worker.next_item_to_complete += 1;
    worker.nr_items_to_complete -= 1;

    items[id].status = status;
    items[id].st = st;
    if status != PcItemStatus::Collided {
        meter.advance();
    }
}

fn gather_results_from_workers(workers: &mut [PcWorker], items: &mut [ParallelCheckoutItem], meter: &mut Meter<'_>) {
    let mut active_workers = workers.len();
    let mut packet = Vec::new();
    let mut pfds: Vec<_> =
        workers.iter().map(|w| libc::pollfd { fd: w.cp.out, events: libc::POLLIN, revents: 0 }).collect();
    while active_workers > 0 {
        // SAFETY: the array has the length that is passed.
        let mut nr = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, -1) };
        if nr < 0 {
            if errno() == libc::EINTR {
                continue;
            }
            die_errno!("failed to poll checkout workers");
        }
        for (worker, pfd) in workers.iter_mut().zip(&mut pfds) {
            if nr <= 0 {
                break;
            }
            if pfd.revents == 0 {
                continue;
            }
            if pfd.revents & libc::POLLIN != 0 {
                match packet_read(pfd.fd, &mut packet, LARGE_PACKET_MAX, 0) {
                    None => BUG!("packet_read() returned negative value"),
                    Some(0) => {
                        pfd.fd = -1;
                        active_workers -= 1;
                    }
                    Some(_) => parse_and_save_result(&packet, worker, items, meter),
                }
            } else if pfd.revents & libc::POLLHUP != 0 {
                pfd.fd = -1;
                active_workers -= 1;
            } else if pfd.revents & (libc::POLLNVAL | libc::POLLERR) != 0 {
                die!("error polling from checkout worker");
            }
            nr -= 1;
        }
    }
}

/// Writes all the queued entries, returning 0 on success. If the number of
/// entries is smaller than the specified threshold, the operation is performed
/// sequentially.
pub fn run_parallel_checkout(
    state: &Checkout,
    num_workers: i32,
    threshold: i32,
    progress: Option<&mut Progress>,
    progress_cnt: &mut u64,
) -> i32 {
    if STATUS.get() != PcStatus::AcceptingEntries {
        BUG!("cannot run parallel checkout: uninitialized or already running");
    }
    STATUS.set(PcStatus::Running);
    let mut items = ITEMS.take();
    let mut meter = Meter { progress, count: progress_cnt };

    // Like upstream, a negative number stands for a huge one.
    let num_workers = items.len().min(num_workers as usize);
    if num_workers <= 1 || items.len() < threshold as usize {
        // write_items_sequentially()
        for item in &mut items {
            write_pc_item(item, state);
            if item.status != PcItemStatus::Collided {
                meter.advance();
            }
        }
    } else {
        let mut workers = setup_workers(&items, state, num_workers);
        gather_results_from_workers(&mut workers, &mut items, &mut meter);
        finish_workers(workers);
    }

    let ret = handle_results(&items, state, &mut meter);
    STATUS.set(PcStatus::Uninitialized);
    ret
}
