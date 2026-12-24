//! `git http-push`: pushes objects over HTTP/DAV. Ported from http-push.c.

use crate::curl::SList;
use crate::expat::{self, XmlEvent};
use crate::http::curl_sys::*;
use crate::http::*;
use gitcore::alloc::{BlobRef, CommitRef, ObjectRef, TreeRef};
use gitcore::blob::lookup_blob;
use gitcore::commit::lookup_commit_or_die;
use gitcore::commit_reach::{ref_newer, repo_in_merge_bases};
use gitcore::cstdlib::{c_str, strtol};
use gitcore::git_zlib::{GitZstream, Z_FINISH, Z_OK};
use gitcore::hash::{HashAlgo, HashCtx, ObjectId};
use gitcore::hex::get_oid_hex;
use gitcore::ident::ident_default_email;
use gitcore::list_objects::mark_edges_uninteresting;
use gitcore::object::ObjectType;
use gitcore::object_file::format_object_header;
use gitcore::odb::{ODB_HAS_OBJECT_FETCH_PROMISOR, ODB_HAS_OBJECT_RECHECK_PACKED};
use gitcore::packfile::PackedGit;
use gitcore::packfile_list::{PackfileList, packfile_list_find_oid};
use gitcore::refspec::Refspec;
use gitcore::remote::{MATCH_REFS_ALL, Ref, RefList, alloc_ref, get_local_heads, match_push_refs};
use gitcore::repository::the_repository;
use gitcore::revision::{RevInfo, SEEN, UNINTERESTING, setup_revisions};
use gitcore::setup::setup_git_directory;
use gitcore::stdio::exit;
use gitcore::strbuf::{addstr_xml_quoted, rtrim};
use gitcore::tag::deref_tag;
use gitcore::tree::lookup_tree;
use gitcore::tree_walk::TreeDesc;
use gitcore::url::str_end_url_with_slash;
use gitcore::usage::b;
use gitcore::{addf, die, eprintf, error, printf, sigchain, xstrfmt};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::SeqCst};
use std::time::{SystemTime, UNIX_EPOCH};

const HTTP_PUSH_USAGE: &str = "git http-push [--all] [--dry-run] [--force] [--verbose] <remote> [<head>...]\n";

/* DAV lock flags */
const DAV_PROP_LOCKWR: u32 = 1 << 0;
const DAV_PROP_LOCKEX: u32 = 1 << 1;
const DAV_LOCK_OK: u32 = 1 << 2;

/* DAV XML properties */
const DAV_CTX_LOCKENTRY: &[u8] = b".multistatus.response.propstat.prop.supportedlock.lockentry";
const DAV_CTX_LOCKTYPE_WRITE: &[u8] = b".multistatus.response.propstat.prop.supportedlock.lockentry.locktype.write";
const DAV_CTX_LOCKTYPE_EXCLUSIVE: &[u8] =
    b".multistatus.response.propstat.prop.supportedlock.lockentry.lockscope.exclusive";
const DAV_ACTIVELOCK_TIMEOUT: &[u8] = b".prop.lockdiscovery.activelock.timeout";
const DAV_ACTIVELOCK_TOKEN: &[u8] = b".prop.lockdiscovery.activelock.locktoken.href";
const DAV_PROPFIND_RESP: &[u8] = b".multistatus.response";
const DAV_PROPFIND_NAME: &[u8] = b".multistatus.response.href";
const DAV_PROPFIND_COLLECTION: &[u8] = b".multistatus.response.propstat.prop.resourcetype.collection";

/* DAV request body templates */
const XML_HEADER: &str = "<?xml version=\"1.0\" encoding=\"utf-8\" ?>\n";
const PROPFIND_ALL_REQUEST: &str = "<D:propfind xmlns:D=\"DAV:\">\n<D:allprop/>\n</D:propfind>";

const LOCK_TIME: i64 = 600;
const LOCK_REFRESH: i64 = 30;

/* Remember to update object flag allocation in object.h */
const LOCAL: u32 = 1 << 11;
const REMOTE: u32 = 1 << 12;
const FETCHING: u32 = 1 << 13;
const PUSHING: u32 = 1 << 14;

/// We allow "recursive" symbolic refs. Only within reason, though
const MAXDEPTH: i32 = 5;

const HAS_OBJECT: u32 = ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransferState {
    NeedFetch,
    RunFetchLoose,
    RunFetchPacked,
    NeedPush,
    RunMkcol,
    RunPut,
    RunMove,
    Aborted,
}

enum Download {
    Loose(HttpObjectRequest),
    Packed(HttpPackRequest),
}

struct TransferRequest {
    obj: ObjectRef,
    target: Cell<Option<&'static PackedGit>>,
    url: RefCell<Vec<u8>>,
    dest: RefCell<Vec<u8>>,
    lock: Option<Rc<RemoteLock>>,
    state: Cell<TransferState>,
    download: RefCell<Option<Download>>,
    slot: RefCell<Option<Rc<ActiveRequestSlot>>>,
}

struct RemoteLock {
    url: Vec<u8>,
    token: Vec<u8>,
    tmpfile_suffix: Vec<u8>,
    start_time: Cell<i64>,
    timeout: i64,
    refreshing: Cell<bool>,
}

/// The global state of http-push.c, with `struct repo`
struct Push {
    pushing: Cell<bool>,
    aborted: Cell<bool>,
    /// None if unknown
    remote_dir_exists: RefCell<[Option<bool>; 256]>,
    push_verbosely: bool,
    dry_run: bool,
    is_running_queue: Cell<bool>,

    url: Vec<u8>,
    path: Option<Vec<u8>>,
    can_update_info_refs: Cell<bool>,
    packs: RefCell<PackfileList>,
    /// The latest one comes last.
    locks: RefCell<Vec<Rc<RemoteLock>>>,
    /// The head of upstream's list comes last.
    request_queue: RefCell<Vec<Rc<TransferRequest>>>,
    remote_refs: RefCell<RefList>,
}

type Results = Rc<Cell<SlotResults>>;

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn xml_entities(s: &[u8]) -> Vec<u8> {
    let mut buf = Vec::new();
    addstr_xml_quoted(&mut buf, s);
    buf
}

fn curl_setup_http_get(slot: &ActiveRequestSlot, url: &[u8], custom_req: &str) {
    slot.setopt_long(CURLOPT_HTTPGET, 1);
    slot.setopt_str(CURLOPT_URL, Some(url));
    slot.setopt_str(CURLOPT_CUSTOMREQUEST, Some(custom_req.as_bytes()));
    slot.set_writer(|_, data| data.len());
}

/// Returns what receives the response.
fn curl_setup_http(slot: &ActiveRequestSlot, url: &[u8], custom_req: &str, buf: Vec<u8>) -> Rc<RefCell<Vec<u8>>> {
    slot.setopt_long(CURLOPT_UPLOAD, 1);
    slot.setopt_str(CURLOPT_URL, Some(url));
    slot.setopt_off_t(CURLOPT_INFILESIZE_LARGE, buf.len() as i64);
    slot.set_body(Rc::new(RefCell::new(Buffer { buf, posn: 0 })));
    let response: Rc<RefCell<Vec<u8>>> = Rc::default();
    let shared = response.clone();
    slot.set_writer(move |_, data| {
        shared.borrow_mut().extend_from_slice(data);
        data.len()
    });
    slot.setopt_long(CURLOPT_NOBODY, 0);
    slot.setopt_str(CURLOPT_CUSTOMREQUEST, Some(custom_req.as_bytes()));
    slot.setopt_long(CURLOPT_UPLOAD, 1);
    response
}

/// `get_active_slot()` with `slot->results`
fn get_slot() -> (Rc<ActiveRequestSlot>, Results) {
    let (slot, results) = (get_active_slot(), Results::default());
    slot.set_results(Some(results.clone()));
    (slot, results)
}

/// Runs the request unless it cannot be started.
fn run(slot: &ActiveRequestSlot, results: &Results) -> Option<SlotResults> {
    if !start_active_slot(slot) {
        return None;
    }
    run_active_slot(slot);
    Some(results.get())
}

impl RemoteLock {
    fn add_if(&self, headers: &mut SList) {
        headers.append(xstrfmt!("If: (<{}>)", b(&self.token)));
    }

    fn headers_if(&self) -> SList {
        let mut headers = http_copy_default_headers();
        self.add_if(&mut headers);
        headers
    }

    fn refresh(&self) -> bool {
        self.refreshing.set(true);
        let mut headers = self.headers_if();
        headers.append(xstrfmt!("Timeout: Second-{}", self.timeout));

        let (slot, results) = get_slot();
        curl_setup_http_get(&slot, &self.url, "LOCK");
        slot.set_headers(headers);
        let ok = match run(&slot, &results) {
            Some(results) if results.curl_result == CURLE_OK => {
                self.start_time.set(now());
                true
            }
            Some(results) => {
                eprintf!("LOCK HTTP error {}\n", results.http_code);
                false
            }
            None => false,
        };
        self.refreshing.set(false);
        ok
    }
}

impl TransferRequest {
    fn new(obj: ObjectRef, state: TransferState, lock: Option<Rc<RemoteLock>>) -> Rc<TransferRequest> {
        Rc::new(TransferRequest {
            obj,
            target: Cell::new(None),
            url: RefCell::default(),
            dest: RefCell::default(),
            lock,
            state: Cell::new(state),
            download: RefCell::default(),
            slot: RefCell::default(),
        })
    }

    fn dir(&self) -> usize {
        self.obj.oid.raw()[0].into()
    }
}

impl Push {
    /// Lets process_response() run when the slot has finished.
    fn set_callback(self: &Rc<Self>, slot: &ActiveRequestSlot, request: &Rc<TransferRequest>) {
        let (push, request) = (self.clone(), request.clone());
        slot.set_callback(move || push.finish_request(&request));
    }

    /// Upstream leaves the request in the queue for good then, and never ends.
    fn cannot_start(&self, request: &TransferRequest) {
        request.state.set(TransferState::Aborted);
        self.aborted.set(true);
    }

    fn start(self: &Rc<Self>, slot: Rc<ActiveRequestSlot>, request: &Rc<TransferRequest>, state: TransferState) {
        // Upstream sets these after the start, where nothing can finish yet.
        request.state.set(state);
        request.slot.replace(Some(slot.clone()));
        if !start_active_slot(&slot) {
            request.slot.take();
            self.cannot_start(request);
        }
    }

    fn start_fetch_loose(self: &Rc<Self>, request: &Rc<TransferRequest>) {
        let Some(obj_req) = HttpObjectRequest::new(&self.url, &request.obj.oid) else {
            // Upstream leaves the request in the queue for good, and never ends.
            self.can_update_info_refs.set(false);
            self.release_request(request);
            return;
        };
        let Some(slot) = obj_req.slot.clone() else { die!("a new request without a slot") };
        self.set_callback(&slot, request);
        request.slot.replace(Some(slot.clone()));
        request.download.replace(Some(Download::Loose(obj_req)));

        // Try to get the request started, abort the request on error
        request.state.set(TransferState::RunFetchLoose);
        if !start_active_slot(&slot) {
            eprintf!("Unable to start GET request\n");
            self.can_update_info_refs.set(false);
            if let Some(Download::Loose(obj_req)) = request.download.take() {
                obj_req.release();
            }
            self.release_request(request);
        }
    }

    fn start_mkcol(self: &Rc<Self>, request: &Rc<TransferRequest>) {
        let url = get_remote_object_url(&self.url, &request.obj.oid.to_string(), true);
        let slot = get_active_slot();
        self.set_callback(&slot, request);
        curl_setup_http_get(&slot, &url, "MKCOL");
        request.url.replace(url);
        self.start(slot, request, TransferState::RunMkcol);
    }

    fn start_fetch_packed(self: &Rc<Self>, request: &Rc<TransferRequest>) {
        let oid = &request.obj.oid;
        let Some(target) = packfile_list_find_oid(self.packs.borrow().as_slice(), oid) else {
            eprintf!("Unable to fetch {}, will not be able to update server info refs\n", oid);
            self.can_update_info_refs.set(false);
            self.release_request(request);
            return;
        };
        target.close_pack_index();
        request.target.set(Some(target));

        let hash = target.hash.get();
        eprintf!("Fetching pack {}\n", hash);
        eprintf!(" which contains {}\n", oid);

        let Some(preq) = HttpPackRequest::new(&hash, &self.url) else {
            // Upstream leaves the request in the queue for good, and never ends.
            self.can_update_info_refs.set(false);
            self.release_request(request);
            return;
        };

        // Make sure there isn't another open request for this pack
        let running =
            |r: &Rc<TransferRequest>| r.state.get() == TransferState::RunFetchPacked && *r.url.borrow() == preq.url;
        if self.request_queue.borrow().iter().any(running) {
            drop(preq);
            self.release_request(request);
            return;
        }

        let Some(slot) = preq.slot.clone() else { die!("a new request without a slot") };
        self.set_callback(&slot, request);
        request.slot.replace(Some(slot.clone()));
        // Upstream compares with this, but never sets it.
        request.url.replace(preq.url.clone());
        request.download.replace(Some(Download::Packed(preq)));

        // Try to get the request started, abort the request on error
        request.state.set(TransferState::RunFetchPacked);
        if !start_active_slot(&slot) {
            eprintf!("Unable to start GET request\n");
            request.download.take();
            self.can_update_info_refs.set(false);
            self.release_request(request);
        }
    }

    fn start_put(self: &Rc<Self>, request: &Rc<TransferRequest>) {
        let r = the_repository();
        let oid = &request.obj.oid;
        // Upstream would send nonsense or crash.
        let Some((ty, unpacked)) = r.objects().read_object(oid) else { die!("unable to read {}", oid) };
        let hdr = format_object_header(ty, unpacked.len());

        // Set it up
        let mut stream = GitZstream::deflate_init(r.cfg().zlib_compression_level.get());
        let mut buf = vec![0; stream.deflate_bound(unpacked.len() + hdr.len())];

        // Compress it: first header, then the data itself
        let mut posn = 0;
        for (data, flush) in [(&hdr[..], 0), (&unpacked[..], Z_FINISH)] {
            let mut done = 0;
            loop {
                let io = stream.deflate(&data[done..], &mut buf[posn..], flush);
                done += io.consumed;
                posn += io.produced;
                if io.status != Z_OK || flush == 0 && done == data.len() {
                    break;
                }
            }
        }
        stream.deflate_end();
        buf.truncate(posn);

        let hex = oid.to_string();
        let mut dest = b"Destination: ".to_vec();
        append_remote_object_url(&mut dest, &self.url, &hex, false);
        request.dest.replace(dest);
        let mut url = get_remote_object_url(&self.url, &hex, false);
        request.lock.iter().for_each(|lock| url.extend_from_slice(&lock.tmpfile_suffix));

        let slot = get_active_slot();
        self.set_callback(&slot, request);
        curl_setup_http(&slot, &url, "PUT", buf);
        request.url.replace(url);
        self.start(slot, request, TransferState::RunPut);
    }

    fn start_move(self: &Rc<Self>, request: &Rc<TransferRequest>) {
        let mut headers = http_copy_default_headers();
        let slot = get_active_slot();
        self.set_callback(&slot, request);
        curl_setup_http_get(&slot, &request.url.borrow(), "MOVE");
        headers.append(&*request.dest.borrow());
        headers.append("Overwrite: T");
        slot.set_headers(headers);
        self.start(slot, request, TransferState::RunMove);
    }

    fn check_locks(&self) {
        let current_time = now();
        let locks = self.locks.borrow().clone();
        for lock in locks.iter().rev() {
            let time_remaining = lock.start_time.get() + lock.timeout - current_time;
            if !lock.refreshing.get() && time_remaining < LOCK_REFRESH && !lock.refresh() {
                eprintf!("Unable to refresh lock for {}\n", b(&lock.url));
                self.aborted.set(true);
                return;
            }
        }
    }

    fn release_request(&self, request: &Rc<TransferRequest>) {
        self.request_queue.borrow_mut().retain(|entry| !Rc::ptr_eq(entry, request));
    }

    fn finish_request(self: &Rc<Self>, request: &Rc<TransferRequest>) {
        let slot = request.slot.take();
        let (curl_result, http_code) = slot.map_or((CURLE_OK, 0), |slot| (slot.curl_result(), slot.http_code()));
        let oid = &request.obj.oid;

        // Keep locks active
        self.check_locks();

        let failed = |what: &str| {
            eprintf!("{} {} failed, aborting ({}/{})\n", what, oid, curl_result, http_code);
            request.state.set(TransferState::Aborted);
            self.aborted.set(true);
        };
        match request.state.get() {
            TransferState::RunMkcol => {
                if curl_result == CURLE_OK || http_code == 405 {
                    self.remote_dir_exists.borrow_mut()[request.dir()] = Some(true);
                    self.start_put(request);
                } else {
                    failed("MKCOL");
                }
            }
            TransferState::RunPut => {
                if curl_result == CURLE_OK {
                    self.start_move(request);
                } else {
                    failed("PUT");
                }
            }
            TransferState::RunMove => {
                if curl_result == CURLE_OK {
                    if self.push_verbosely {
                        eprintf!("    sent {}\n", oid);
                    }
                    request.obj.set_flags(REMOTE);
                    self.release_request(request);
                } else {
                    failed("MOVE");
                }
            }
            TransferState::RunFetchLoose => {
                let download = request.download.take();
                if let Some(Download::Loose(mut obj_req)) = download {
                    if obj_req.finish() == 0 && obj_req.rename == 0 {
                        request.obj.set_flags(LOCAL | REMOTE);
                    }
                    obj_req.release();
                }
                // Try fetching packed if necessary
                if request.obj.has(LOCAL) {
                    self.release_request(request);
                } else {
                    self.start_fetch_packed(request);
                }
            }
            TransferState::RunFetchPacked => {
                let mut fail = true;
                let download = request.download.take();
                if curl_result != CURLE_OK && http_code != 416 {
                    eprintf!("Unable to get pack file {}\n{}", b(&*request.url.borrow()), b(&curl_errorstr()));
                } else if let Some(Download::Packed(mut preq)) = download {
                    fail = preq.finish() != 0;
                }
                match request.target.get() {
                    Some(target) if !fail => http_install_packfile(target, &mut self.packs.borrow_mut()),
                    _ => self.can_update_info_refs.set(false),
                }
                self.release_request(request);
            }
            TransferState::NeedFetch | TransferState::NeedPush | TransferState::Aborted => {}
        }
    }

    fn fill_active_slot(self: &Rc<Self>) -> bool {
        if self.aborted.get() || !self.is_running_queue.get() {
            return false;
        }
        let needs = |request: &&Rc<TransferRequest>| match request.state.get() {
            TransferState::NeedFetch => true,
            TransferState::NeedPush => self.pushing.get(),
            _ => false,
        };
        let request = self.request_queue.borrow().iter().rev().find(needs).cloned();
        let Some(request) = request else { return false };
        if request.state.get() == TransferState::NeedFetch {
            self.start_fetch_loose(&request);
        } else if self.remote_dir_exists.borrow()[request.dir()] == Some(true) {
            self.start_put(&request);
        } else {
            self.start_mkcol(&request);
        }
        true
    }

    fn list_objects_of_dir(self: &Rc<Self>, obj: ObjectRef) {
        let dir = obj.oid.raw()[0];
        if self.remote_dir_exists.borrow()[usize::from(dir)].is_none() {
            self.get_remote_object_list(dir);
        }
    }

    fn add_request(&self, request: Rc<TransferRequest>) {
        self.request_queue.borrow_mut().push(request);
        fill_active_slots();
        step_active_slots();
    }

    fn add_fetch_request(self: &Rc<Self>, obj: ObjectRef) {
        self.check_locks();

        // Don't fetch the object if it's known to exist locally
        // or is already in the request queue
        self.list_objects_of_dir(obj);
        if obj.has(LOCAL | FETCHING) {
            return;
        }
        obj.set_flags(FETCHING);
        self.add_request(TransferRequest::new(obj, TransferState::NeedFetch, None));
    }

    /// Returns the number of requests, which is 0 or 1.
    fn add_send_request(self: &Rc<Self>, obj: ObjectRef, lock: &Rc<RemoteLock>) -> usize {
        // Keep locks active
        self.check_locks();

        // Don't push the object if it's known to exist on the remote
        // or is already in the request queue
        self.list_objects_of_dir(obj);
        if obj.has(REMOTE | PUSHING) {
            return 0;
        }
        if packfile_list_find_oid(self.packs.borrow().as_slice(), &obj.oid).is_some() {
            obj.set_flags(REMOTE);
            return 0;
        }
        obj.set_flags(PUSHING);
        self.add_request(TransferRequest::new(obj, TransferState::NeedPush, Some(lock.clone())));
        1
    }

    fn fetch_indices(&self) {
        if self.push_verbosely {
            eprintf!("Getting pack list\n");
        }
        // Upstream does not look at the result, either.
        http_get_info_packs(&self.url, &mut self.packs.borrow_mut());
    }
}

/// Upstream also puts the object into the list that get_delta() uses, where it
/// has no effect: what the remote has is not sent.
fn one_remote_object(oid: &ObjectId) {
    let r = the_repository();
    // Ignore remote objects that don't exist locally
    if let Some(obj) = r.lookup_object(oid).or_else(|| r.parse_object(oid)) {
        obj.set_flags(REMOTE);
    }
}

/// `struct xml_ctx`
#[derive(Default)]
struct XmlCtx {
    /// The names of the open elements, each after a dot.
    name: Vec<u8>,
    cdata: Option<Vec<u8>>,
}

/// Calls `user_func` when an element starts, and with `true` when it ends.
/// Returns whether the document is well-formed.
fn parse_xml(document: &[u8], user_func: &mut dyn FnMut(&XmlCtx, bool)) -> bool {
    fn local(name: &[u8]) -> &[u8] {
        name.iter().position(|&c| c == b':').map_or(name, |colon| &name[colon + 1..])
    }
    let mut ctx = XmlCtx::default();
    let result = expat::parse(document, &mut |event| match event {
        XmlEvent::Start(name) => {
            ctx.name.push(b'.');
            ctx.name.extend_from_slice(local(name));
            ctx.cdata = None;
            user_func(&ctx, false);
        }
        XmlEvent::End(name) => {
            user_func(&ctx, true);
            ctx.name.truncate(ctx.name.len() - local(name).len() - 1);
        }
        XmlEvent::Data(data) => ctx.cdata = Some(data.to_vec()),
    });
    if let Err(msg) = &result {
        eprintf!("XML error: {}\n", msg);
    }
    result.is_ok()
}

fn handle_lockprop_ctx(ctx: &XmlCtx, tag_closed: bool, lock_flags: &mut u32) {
    if !tag_closed {
        return;
    }
    match &ctx.name[..] {
        DAV_CTX_LOCKENTRY => {
            if *lock_flags & DAV_PROP_LOCKEX != 0 && *lock_flags & DAV_PROP_LOCKWR != 0 {
                *lock_flags |= DAV_LOCK_OK;
            }
            *lock_flags &= DAV_LOCK_OK;
        }
        DAV_CTX_LOCKTYPE_WRITE => *lock_flags |= DAV_PROP_LOCKWR,
        DAV_CTX_LOCKTYPE_EXCLUSIVE => *lock_flags |= DAV_PROP_LOCKEX,
        _ => {}
    }
}

impl Push {
    fn lock_remote(&self, path: &[u8], timeout: i64) -> Option<Rc<RemoteLock>> {
        let url = [&self.url[..], path].concat();

        // Make sure leading directories exist for the remote ref
        for end in self.url.len() + 1..url.len() {
            if url[end] != b'/' {
                continue;
            }
            let dir = &url[..=end];
            let (slot, results) = get_slot();
            curl_setup_http_get(&slot, dir, "MKCOL");
            match run(&slot, &results) {
                Some(results) if results.curl_result != CURLE_OK && results.http_code != 405 => {
                    eprintf!("Unable to create branch path {}\n", b(dir));
                    return None;
                }
                Some(_) => {}
                None => {
                    eprintf!("Unable to start MKCOL request\n");
                    return None;
                }
            }
        }

        let request = xstrfmt!(
            "{XML_HEADER}<D:lockinfo xmlns:D=\"DAV:\">\n<D:lockscope><D:exclusive/></D:lockscope>\n\
             <D:locktype><D:write/></D:locktype>\n<D:owner>\n<D:href>mailto:{}</D:href>\n</D:owner>\n</D:lockinfo>",
            b(&xml_entities(&ident_default_email()))
        );
        let mut headers = http_copy_default_headers();
        headers.append(xstrfmt!("Timeout: Second-{}", timeout));
        headers.append("Content-Type: text/xml");

        let (slot, results) = get_slot();
        let response = curl_setup_http(&slot, &url, "LOCK", request);
        slot.set_headers(headers);

        // The owner that the server names is not used.
        let (mut token, mut timeout) = (None, -1);
        match run(&slot, &results) {
            Some(results) if results.curl_result == CURLE_OK => {
                let well_formed = parse_xml(&response.take(), &mut |ctx, tag_closed| {
                    let Some(cdata) = ctx.cdata.as_deref().filter(|_| tag_closed) else { return };
                    match &ctx.name[..] {
                        DAV_ACTIVELOCK_TIMEOUT => {
                            if let Some(arg) = cdata.strip_prefix(b"Second-") {
                                timeout = strtol(arg).0;
                            }
                        }
                        DAV_ACTIVELOCK_TOKEN => token = Some(cdata.to_vec()),
                        _ => {}
                    }
                });
                if !well_formed {
                    timeout = -1;
                }
            }
            Some(results) => {
                eprintf!("error: curl result={}, HTTP code={}\n", results.curl_result, results.http_code);
            }
            None => eprintf!("Unable to start LOCK request\n"),
        }

        let token = token.filter(|_| timeout > 0)?;
        let mut hash_ctx = HashCtx::new(the_repository().hash_algo());
        hash_ctx.update(&token);
        let tmpfile_suffix = xstrfmt!("_{}", hash_ctx.finish());
        let (start_time, refreshing) = (Cell::new(now()), Cell::new(false));
        let lock = Rc::new(RemoteLock { url, token, tmpfile_suffix, start_time, timeout, refreshing });
        self.locks.borrow_mut().push(lock.clone());
        Some(lock)
    }

    fn unlock_remote(&self, lock: &Rc<RemoteLock>) {
        let mut headers = http_copy_default_headers();
        headers.append(xstrfmt!("Lock-Token: <{}>", b(&lock.token)));

        let (slot, results) = get_slot();
        curl_setup_http_get(&slot, &lock.url, "UNLOCK");
        slot.set_headers(headers);
        match run(&slot, &results) {
            Some(results) if results.curl_result == CURLE_OK => {}
            Some(results) => eprintf!("UNLOCK HTTP error {}\n", results.http_code),
            None => eprintf!("Unable to start UNLOCK request\n"),
        }
        self.locks.borrow_mut().retain(|other| !Rc::ptr_eq(other, lock));
    }

    fn remove_locks(&self) {
        eprintf!("Removing remote locks...\n");
        let locks = self.locks.borrow().clone();
        locks.iter().rev().for_each(|lock| self.unlock_remote(lock));
    }

    /// Upstream sends the requests from within the signal handler, which is not
    /// safe. Here the handler leaves a note, and this is called whenever the
    /// transfers go on.
    fn check_signal(&self) {
        let signo = SIGNAL.swap(0, SeqCst);
        if signo != 0 {
            self.remove_locks();
            // Once more through all handlers, as others may have been added
            // after this one.
            LOCKS_REMOVED.store(true, SeqCst);
            // SAFETY: raise() has no preconditions.
            unsafe { libc::raise(signo) };
        }
    }
}

static SIGNAL: AtomicI32 = AtomicI32::new(0);
static LOCKS_REMOVED: AtomicBool = AtomicBool::new(false);

extern "C" fn remove_locks_on_signal(signo: i32) {
    if LOCKS_REMOVED.load(SeqCst) {
        sigchain::pop_and_raise(signo);
    } else {
        SIGNAL.store(signo, SeqCst);
    }
}

/// extract hex from sharded "xx/x{38}" filename
fn get_oid_hex_from_objpath(path: &[u8], algo: HashAlgo) -> Option<ObjectId> {
    if path.len() != algo.hexsz() + 1 {
        return None;
    }
    get_oid_hex(&[&path[..2], &path[3..]].concat(), algo)
}

/// What the callbacks of remote_ls() get to see of `struct remote_ls_ctx`.
struct Entry<'a> {
    path: &'a [u8],
    name: &'a [u8],
    is_dir: bool,
}

#[derive(Clone, Copy)]
struct LsFlags {
    process_dirs: bool,
    recursive: bool,
}

type LsFn<'a> = dyn FnMut(&Entry<'_>) + 'a;

impl Push {
    /// `handle_remote_ls_ctx()`. `dentry` has the name and whether it is a
    /// directory.
    fn handle_remote_ls_ctx(
        self: &Rc<Self>,
        ctx: &XmlCtx,
        tag_closed: bool,
        (path, flags): (&[u8], LsFlags),
        dentry: &mut (Option<Vec<u8>>, bool),
        user_func: &mut LsFn<'_>,
    ) {
        if !tag_closed {
            if ctx.name == DAV_PROPFIND_RESP {
                *dentry = (None, false);
            }
            return;
        }
        match &ctx.name[..] {
            DAV_PROPFIND_RESP => {
                let (Some(name), is_dir) = dentry else { return };
                if !*is_dir {
                    user_func(&Entry { path, name, is_dir: false });
                    return;
                }
                // ensure collection names end with slash
                *name = str_end_url_with_slash(name);
                if flags.process_dirs {
                    user_func(&Entry { path, name, is_dir: true });
                }
                if name != path && flags.recursive {
                    self.remote_ls(name, flags, user_func);
                }
            }
            DAV_PROPFIND_NAME => {
                let Some(mut name) = ctx.cdata.as_deref() else { return };
                if name.first() == Some(&b'h') {
                    let Some(slashes) = name.windows(2).position(|w| w == b"//") else { return };
                    let Some(slash) = name[slashes + 2..].iter().position(|&c| c == b'/') else { return };
                    name = &name[slashes + 2 + slash..];
                }
                let url = self.path.as_ref().unwrap_or(&self.url);
                match name.strip_prefix(&url[..]) {
                    Some(name) => dentry.0 = Some(name.to_vec()),
                    None => _ = error!("Parsed path '{}' does not match url: '{}'", b(name), b(url)),
                }
            }
            DAV_PROPFIND_COLLECTION => dentry.1 = true,
            _ => {}
        }
    }

    /// NEEDSWORK: remote_ls() ignores info/refs on the remote side.  But it
    /// should _only_ heed the information from that file, instead of trying to
    /// determine the refs from the remote file system (badly: it does not even
    /// know about packed-refs).
    ///
    /// All callers of upstream set PROCESS_FILES.
    fn remote_ls(self: &Rc<Self>, path: &[u8], flags: LsFlags, user_func: &mut LsFn<'_>) {
        let url = [&self.url[..], path].concat();
        let mut headers = http_copy_default_headers();
        headers.append("Depth: 1");
        headers.append("Content-Type: text/xml");

        let (slot, results) = get_slot();
        let response =
            curl_setup_http(&slot, &url, "PROPFIND", format!("{XML_HEADER}{PROPFIND_ALL_REQUEST}").into_bytes());
        slot.set_headers(headers);
        match run(&slot, &results) {
            Some(results) if results.curl_result == CURLE_OK => {
                let mut dentry = (None, false);
                parse_xml(&response.take(), &mut |ctx, tag_closed| {
                    self.handle_remote_ls_ctx(ctx, tag_closed, (path, flags), &mut dentry, user_func);
                });
            }
            Some(_) => {}
            None => eprintf!("Unable to start PROPFIND request\n"),
        }
    }

    fn get_remote_object_list(self: &Rc<Self>, parent: u8) {
        self.remote_dir_exists.borrow_mut()[usize::from(parent)] = Some(false);
        let path = format!("objects/{parent:02x}/");
        let algo = the_repository().hash_algo();
        self.remote_ls(path.as_bytes(), LsFlags { process_dirs: true, recursive: false }, &mut |ls| {
            if ls.path == ls.name {
                self.remote_dir_exists.borrow_mut()[usize::from(parent)] = Some(true);
            } else if let Some(path) = ls.name.strip_prefix(b"objects/")
                && let Some(oid) = get_oid_hex_from_objpath(path, algo)
            {
                one_remote_object(&oid);
            }
        });
    }

    fn locking_available(&self) -> bool {
        let request = xstrfmt!(
            "{XML_HEADER}<D:propfind xmlns:D=\"DAV:\">\n<D:prop xmlns:R=\"{}\">\n<D:supportedlock/>\n</D:prop>\n\
             </D:propfind>",
            b(&xml_entities(&self.url))
        );
        let mut headers = http_copy_default_headers();
        headers.append("Depth: 0");
        headers.append("Content-Type: text/xml");

        let (slot, results) = get_slot();
        let response = curl_setup_http(&slot, &self.url, "PROPFIND", request);
        slot.set_headers(headers);
        match run(&slot, &results) {
            Some(results) if results.curl_result == CURLE_OK => {
                let mut lock_flags = 0;
                if !parse_xml(&response.take(), &mut |ctx, closed| handle_lockprop_ctx(ctx, closed, &mut lock_flags)) {
                    lock_flags = 0;
                }
                if lock_flags == 0 {
                    error!("no DAV locking support on {}", b(&self.url));
                }
                lock_flags != 0
            }
            Some(results) => {
                error!("Cannot access URL {}, return code {}", b(&self.url), results.curl_result);
                false
            }
            None => {
                error!("Unable to start PROPFIND request on {}", b(&self.url));
                false
            }
        }
    }
}

fn process_blob(blob: BlobRef, objects: &mut Vec<ObjectRef>) {
    let obj = blob.obj();
    obj.set_flags(LOCAL);
    if obj.has(UNINTERESTING | SEEN) {
        return;
    }
    obj.set_flags(SEEN);
    objects.push(obj);
}

fn process_tree(tree: TreeRef, objects: &mut Vec<ObjectRef>) {
    let r = the_repository();
    let obj = tree.obj();
    obj.set_flags(LOCAL);
    if obj.has(UNINTERESTING | SEEN) {
        return;
    }
    if tree.parse(r) < 0 {
        die!(raw "bad tree object {}", obj.oid);
    }
    obj.set_flags(SEEN);
    objects.push(obj);

    let buffer = tree.buffer().unwrap_or_default();
    let mut desc = TreeDesc::new(r.hash_algo(), &buffer);
    while let Some(entry) = desc.next_entry() {
        match ObjectType::from_mode(entry.mode) {
            ObjectType::Tree => match lookup_tree(r, &entry.oid) {
                Some(tree) => process_tree(tree, objects),
                None => die!(raw "bad tree object {}", entry.oid),
            },
            ObjectType::Blob => match lookup_blob(r, &entry.oid) {
                Some(blob) => process_blob(blob, objects),
                None => die!("bad blob object {}", entry.oid),
            },
            // Subproject commit - not in this repository
            _ => {}
        }
    }
    tree.free_buffer();
}

/// Extra checks before a branch is deleted
fn verify_merge_base(head_oid: &ObjectId, remote: &Ref) -> bool {
    let head = lookup_commit_or_die(head_oid, b"HEAD");
    let branch = lookup_commit_or_die(&remote.old_oid.get(), &remote.name);
    repo_in_merge_bases(the_repository(), branch, head).unwrap_or_else(|| exit(128))
}

impl Push {
    fn get_delta(self: &Rc<Self>, revs: &mut RevInfo, lock: &Rc<RemoteLock>) -> usize {
        let r = the_repository();
        let mut objects = Vec::new();
        let mut count = 0;

        while let Some(commit) = revs.get_revision() {
            let commit: CommitRef = commit;
            let Some(tree) = commit.tree(r) else {
                die!("unable to load root tree for commit {}", commit.object.oid);
            };
            process_tree(tree, &mut objects);
            let obj = commit.obj();
            obj.set_flags(LOCAL);
            if !obj.has(UNINTERESTING) {
                count += self.add_send_request(obj, lock);
            }
        }

        for entry in &revs.pending {
            let obj = entry.item;
            if obj.has(UNINTERESTING | SEEN) {
                continue;
            }
            match obj.type_() {
                ObjectType::Tag => {
                    obj.set_flags(SEEN);
                    objects.push(obj);
                }
                ObjectType::Tree => _ = lookup_tree(r, &obj.oid).map(|tree| process_tree(tree, &mut objects)),
                ObjectType::Blob => _ = lookup_blob(r, &obj.oid).map(|blob| process_blob(blob, &mut objects)),
                _ => die!("unknown pending object {} ({})", obj.oid, b(entry.name.as_deref().unwrap_or_default())),
            }
        }

        for obj in objects {
            if !obj.has(UNINTERESTING) {
                count += self.add_send_request(obj, lock);
            }
        }
        count
    }

    /// Puts something in the place of what is locked.
    fn put_locked(&self, lock: &RemoteLock, content: Vec<u8>) -> Option<SlotResults> {
        let (slot, results) = get_slot();
        curl_setup_http(&slot, &lock.url, "PUT", content);
        slot.set_headers(lock.headers_if());
        let results = run(&slot, &results)?;
        if results.curl_result != CURLE_OK {
            eprintf!("PUT error: curl result={}, HTTP code={}\n", results.curl_result, results.http_code);
        }
        Some(results)
    }

    fn update_remote(&self, oid: &ObjectId, lock: &RemoteLock) -> bool {
        match self.put_locked(lock, xstrfmt!("{}\n", oid)) {
            // We should attempt recovery?
            Some(results) => results.curl_result == CURLE_OK,
            None => {
                eprintf!("Unable to start PUT request\n");
                false
            }
        }
    }

    /// `http_fetch_ref()`. A symbolic ref leaves the name of the object zero.
    fn fetch_ref(&self, refname: &[u8]) -> Option<ObjectId> {
        let ref_ = http_fetch_ref(&self.url, refname);
        match ref_ {
            Some(FetchedRef::Oid(oid)) => Some(oid),
            Some(FetchedRef::Symref(_)) => Some(the_repository().hash_algo().null_oid()),
            None => {
                eprintf!("Unable to fetch ref {} from {}\n", b(refname), b(&self.url));
                None
            }
        }
    }

    fn one_remote_ref(self: &Rc<Self>, refname: &[u8]) {
        let r = the_repository();
        let Some(oid) = self.fetch_ref(refname) else { return };
        let ref_ = alloc_ref(refname);
        ref_.old_oid.set(oid);

        // Fetch a copy of the object if it doesn't exist locally - it
        // may be required for updating server info later.
        if self.can_update_info_refs.get() && !r.objects().has_object(&oid, HAS_OBJECT) {
            let obj = r.lookup_unknown_object(&oid);
            eprintf!("  fetch {} for {}\n", oid, b(refname));
            self.add_fetch_request(obj);
        }
        self.remote_refs.borrow_mut().push(ref_);
    }

    fn get_dav_remote_heads(self: &Rc<Self>) {
        self.remote_ls(b"refs/", LsFlags { process_dirs: true, recursive: true }, &mut |ls| {
            if !ls.is_dir {
                self.one_remote_ref(ls.name);
            } else if ls.path == ls.name {
                eprintf!("  {}\n", b(ls.name));
            }
        });
        // Upstream puts each ref in front of the others.
        self.remote_refs.borrow_mut().reverse();
    }

    fn add_remote_info_ref(&self, refname: &[u8], mut buf: &mut Vec<u8>) {
        let r = the_repository();
        let Some(oid) = self.fetch_ref(refname) else {
            self.aborted.set(true);
            return;
        };
        let Some(o) = r.parse_object(&oid) else {
            eprintf!("Unable to parse object {} for remote ref {}\n", oid, b(refname));
            self.aborted.set(true);
            return;
        };
        addf!(buf, "{}\t{}\n", oid, b(refname));
        if o.type_() == ObjectType::Tag
            && let Some(o) = deref_tag(r, Some(o), Some(refname))
        {
            addf!(buf, "{}\t{}^{{}}\n", o.oid, b(refname));
        }
    }

    fn update_remote_info_refs(self: &Rc<Self>, lock: &RemoteLock) {
        let mut buffer = Vec::new();
        self.remote_ls(b"refs/", LsFlags { process_dirs: false, recursive: true }, &mut |ls| {
            self.add_remote_info_ref(ls.name, &mut buffer);
        });
        if !self.aborted.get() {
            self.put_locked(lock, buffer);
        }
    }

    /// Whether the remote has this, or it could not be found out.
    fn may_exist(&self, path: &str) -> bool {
        let url = [&self.url[..], path.as_bytes()].concat();
        match http_get_strbuf(&url, None, &mut HttpGetOptions::default()) {
            HttpResult::MissingTarget => false,
            HttpResult::Error => {
                error!(raw "unable to access '{}': {}", b(&url), b(&curl_errorstr()));
                true
            }
            _ => true,
        }
    }

    fn fetch_symref(&self, path: &[u8]) -> (Option<Vec<u8>>, ObjectId) {
        let url = [&self.url[..], path].concat();
        let mut buffer = Vec::new();
        if http_get_strbuf(&url, Some(&mut buffer), &mut HttpGetOptions::default()) != HttpResult::Ok {
            die!("Couldn't get {} for remote symref\n{}", b(&url), b(&curl_errorstr()));
        }
        // Cut off trailing newline.
        rtrim(&mut buffer);

        // If it's a symref, set the refname; otherwise try for a sha1
        let algo = the_repository().hash_algo();
        match buffer.strip_prefix(b"ref: ") {
            Some(name) => (Some(c_str(name).to_vec()), algo.null_oid()),
            None => (None, get_oid_hex(&buffer, algo).unwrap_or(algo.null_oid())),
        }
    }

    fn delete_remote_branch(&self, pattern: &[u8], force: bool) -> bool {
        // Find the remote branch(es) matching the specified branch name
        let refs = self.remote_refs.borrow().clone();
        let matches = |name: &[u8]| name.strip_suffix(pattern).is_some_and(|dir| dir.is_empty() || dir.ends_with(b"/"));
        let mut matching = refs.iter().filter(|ref_| matches(&ref_.name));
        let Some(remote_ref) = matching.next() else {
            error!("No remote branch matches {}", b(pattern));
            return false;
        };
        if matching.next().is_some() {
            error!("More than one remote branch matches {}", b(pattern));
            return false;
        }

        // Remote HEAD must be a symref (not exactly foolproof; a remote
        // symlink to a symref will look like a symref)
        let (mut symref, mut head_oid) = self.fetch_symref(b"HEAD");
        if symref.is_none() {
            error!("Remote HEAD is not a symref");
            return false;
        }

        // Remote branch must not be the remote HEAD
        for _ in 0..MAXDEPTH {
            let Some(name) = &symref else { break };
            if remote_ref.name == *name {
                error!("Remote branch {} is the current HEAD", b(name));
                return false;
            }
            (symref, head_oid) = self.fetch_symref(name);
        }

        // Run extra sanity checks if delete is not forced
        if !force {
            let name = b(&remote_ref.name);
            // Remote HEAD must resolve to a known object
            if symref.is_some() {
                error!("Remote HEAD symrefs too deep");
                return false;
            }
            if head_oid.is_null() {
                error!("Unable to resolve remote HEAD");
                return false;
            }
            let objects = the_repository().objects();
            if !objects.has_object(&head_oid, HAS_OBJECT) {
                error!(raw "Remote HEAD resolves to object {}\nwhich does not exist locally, perhaps you need to fetch?", head_oid);
                return false;
            }

            // Remote branch must resolve to a known object
            let old_oid = remote_ref.old_oid.get();
            if old_oid.is_null() {
                error!("Unable to resolve remote branch {}", name);
                return false;
            }
            if !objects.has_object(&old_oid, HAS_OBJECT) {
                error!(raw "Remote branch {} resolves to object {}\nwhich does not exist locally, perhaps you need to fetch?", name, old_oid);
                return false;
            }

            // Remote branch must be an ancestor of remote HEAD
            if !verify_merge_base(&head_oid, remote_ref) {
                error!(
                    "The branch '{}' is not an ancestor of your current HEAD.\n\
                     If you are sure you want to delete it, run:\n\t'git http-push -D {} {}'",
                    name,
                    b(&self.url),
                    b(pattern)
                );
                return false;
            }
        }

        // Send delete request
        eprintf!("Removing remote branch '{}'\n", b(&remote_ref.name));
        if self.dry_run {
            return true;
        }
        let url = [&self.url[..], &remote_ref.name].concat();
        let (slot, results) = get_slot();
        curl_setup_http_get(&slot, &url, "DELETE");
        match run(&slot, &results) {
            Some(results) if results.curl_result == CURLE_OK => true,
            Some(results) => {
                error!("DELETE request failed ({}/{})", results.curl_result, results.http_code);
                false
            }
            None => {
                error!("Unable to start DELETE request");
                false
            }
        }
    }

    fn run_request_queue(self: &Rc<Self>) {
        self.is_running_queue.set(true);
        fill_active_slots();
        let push = self.clone();
        add_fill_function(move || push.fill_active_slot());
        loop {
            finish_all_active_slots();
            fill_active_slots();
            if self.request_queue.borrow().is_empty() || self.aborted.get() {
                break;
            }
        }
        self.is_running_queue.set(false);
    }
}

#[derive(Default)]
struct Args {
    url: Option<Vec<u8>>,
    path: Option<Vec<u8>>,
    push_all: bool,
    force_all: bool,
    dry_run: bool,
    helper_status: bool,
    push_verbosely: bool,
    delete_branch: bool,
    force_delete: bool,
}

fn find_path(url: &[u8]) -> Option<Vec<u8>> {
    let rest = &url[url.windows(2).position(|w| w == b"//")? + 2..];
    Some(rest[rest.iter().position(|&c| c == b'/')?..].to_vec())
}

pub fn cmd_main(argv: Vec<Vec<u8>>) -> i32 {
    let r = the_repository();
    let mut args = Args::default();
    let mut rs = Refspec::new_push(r.hash_algo_opt().unwrap_or(HashAlgo::Sha1));
    for (i, arg) in argv.iter().enumerate().skip(1) {
        match &arg[..] {
            b"--all" => args.push_all = true,
            b"--force" => args.force_all = true,
            b"--dry-run" => args.dry_run = true,
            b"--helper-status" => args.helper_status = true,
            b"--verbose" => {
                args.push_verbosely = true;
                set_http_is_verbose(true);
            }
            b"-d" => args.delete_branch = true,
            b"-D" => (args.delete_branch, args.force_delete) = (true, true),
            b"-h" => gitcore::usagef!("{HTTP_PUSH_USAGE}"),
            _ if args.url.is_none() => {
                let url = str_end_url_with_slash(arg);
                // Upstream takes the path from the argument. If that has no
                // slash at the end, the names of directories do not match and
                // remote_ls() visits them without end.
                args.path = find_path(&url);
                args.url = Some(url);
            }
            _ => {
                rs.append_all(&argv[i..]);
                break;
            }
        }
    }
    let Some(url) = args.url.take() else { gitcore::usagef!("{HTTP_PUSH_USAGE}") };
    if args.delete_branch && rs.items.len() != 1 {
        die!("You must specify only one branch name when deleting a remote branch");
    }
    let prefix = setup_git_directory(r);
    http_init(None, Some(&url), true);

    let push = Rc::new(Push {
        pushing: Cell::new(false),
        aborted: Cell::new(false),
        remote_dir_exists: RefCell::new([None; 256]),
        push_verbosely: args.push_verbosely,
        dry_run: args.dry_run,
        is_running_queue: Cell::new(false),
        url,
        path: args.path.take(),
        can_update_info_refs: Cell::new(false),
        packs: RefCell::default(),
        locks: RefCell::default(),
        request_queue: RefCell::default(),
        remote_refs: RefCell::default(),
    });
    // Verify DAV compliance/lock support
    let rc = if push.locking_available() {
        let shared = push.clone();
        set_step_function(move || shared.check_signal());
        sigchain::push_common(remove_locks_on_signal);

        // Check whether the remote has server info files
        let has_info_refs = push.may_exist("info/refs");
        let has_info_packs = push.may_exist("objects/info/packs");
        let info_ref_lock = if has_info_refs { push.lock_remote(b"info/refs", LOCK_TIME) } else { None };
        push.can_update_info_refs.set(info_ref_lock.is_some());
        let rc = if has_info_refs && info_ref_lock.is_none() {
            error!("cannot lock existing info/refs");
            1
        } else {
            if has_info_packs {
                push.fetch_indices();
            }
            push.push_refs(&args, rs, prefix, info_ref_lock.as_ref().filter(|_| has_info_refs), has_info_refs)
        };
        info_ref_lock.iter().for_each(|lock| push.unlock_remote(lock));
        push.check_signal();
        rc
    } else {
        1
    };
    http_cleanup();

    push.request_queue.take();
    rc
}

impl Push {
    /// What cmd_main() of upstream does between fetching the packs and the end.
    fn push_refs(
        self: &Rc<Self>,
        args: &Args,
        mut rs: Refspec,
        prefix: Option<&'static [u8]>,
        info_ref_lock: Option<&Rc<RemoteLock>>,
        has_info_refs: bool,
    ) -> i32 {
        let r = the_repository();
        // Get a list of all local and remote heads to validate refspecs
        let local_refs = get_local_heads();
        eprintf!("Fetching remote heads...\n");
        self.get_dav_remote_heads();
        self.run_request_queue();

        let status = |text: Vec<u8>| {
            if args.helper_status {
                printf!("{}\n", b(&text));
            }
        };

        // Remove a remote branch if -d or -D was specified
        if args.delete_branch {
            // Upstream takes the refspec with the number that the argument has.
            let branch = rs.items[0].src.clone().unwrap_or_default();
            if !self.delete_remote_branch(&branch, args.force_delete) {
                eprintf!("Unable to delete remote branch {}\n", b(&branch));
                status(xstrfmt!("error {} cannot remove", b(&branch)));
            }
            return 0;
        }

        // match them up
        let mut remote_refs = self.remote_refs.borrow().clone();
        let push_all = if args.push_all { MATCH_REFS_ALL } else { 0 };
        if match_push_refs(&local_refs, &mut remote_refs, &mut rs, push_all) != 0 {
            return -1;
        }
        if remote_refs.is_empty() {
            eprintf!("No refs in common and none specified; doing nothing.\n");
            status(b"error null no match".to_vec());
            return 0;
        }
        self.remote_refs.replace(remote_refs.clone());

        let mut rc = 0;
        let mut new_refs = 0;
        for ref_ in &remote_refs {
            let Some(peer) = ref_.peer() else { continue };
            let (name, old_oid, new_oid) = (b(&ref_.name), ref_.old_oid.get(), peer.new_oid.get());

            if new_oid.is_null() {
                if self.delete_remote_branch(&ref_.name, true) {
                    status(xstrfmt!("ok {}", name));
                } else {
                    error!("Could not remove {}", name);
                    status(xstrfmt!("error {} cannot remove", name));
                    rc = -4;
                }
                new_refs += 1;
                continue;
            }

            if old_oid == new_oid {
                if self.push_verbosely {
                    // stable plumbing output; do not modify or localize
                    eprintf!("'{}': up-to-date\n", name);
                }
                status(xstrfmt!("ok {} up to date", name));
                continue;
            }

            if !args.force_all
                && !old_oid.is_null()
                && !ref_.force.get()
                && (!r.objects().has_object(&old_oid, HAS_OBJECT) || !ref_newer(&new_oid, &old_oid))
            {
                // We do not have the remote ref, or we know that the remote
                // ref is not an ancestor of what we are trying to push.
                // Either way this can be losing commits at the remote end and
                // likely we were not up to date to begin with.
                // stable plumbing output; do not modify or localize
                error!(
                    "remote '{}' is not an ancestor of\nlocal '{}'.\n\
                     Maybe you are not up-to-date and need to pull first?",
                    name,
                    b(&peer.name)
                );
                status(xstrfmt!("error {} non-fast forward", name));
                rc = -2;
                continue;
            }
            ref_.new_oid.set(new_oid);
            new_refs += 1;

            eprintf!("updating '{}'", name);
            if ref_.name != peer.name {
                eprintf!(" using '{}'", b(&peer.name));
            }
            eprintf!("\n  from {}\n  to   {}\n", old_oid, new_oid);
            if self.dry_run {
                status(xstrfmt!("ok {}", name));
                continue;
            }

            // Lock remote branch ref
            let Some(ref_lock) = self.lock_remote(&ref_.name, LOCK_TIME) else {
                eprintf!("Unable to lock remote branch {}\n", name);
                status(xstrfmt!("error {} lock error", name));
                rc = 1;
                continue;
            };

            // Set up revision info for this refspec
            let mut commit_argv = vec![Vec::new(), b"--objects".to_vec(), xstrfmt!("{}", new_oid)];
            if !args.push_all && !old_oid.is_null() {
                commit_argv.push(xstrfmt!("^{}", old_oid));
            }
            let mut revs = RevInfo::new(r, prefix);
            setup_revisions(commit_argv, &mut revs, None);
            revs.edge_hint = false; // just in case

            // Generate a list of objects that need to be pushed
            self.pushing.set(false);
            if !revs.prepare_walk() {
                die!(raw "revision walk setup failed");
            }
            mark_edges_uninteresting(&revs, &mut |_| (), false);
            let objects_to_send = self.get_delta(&mut revs, &ref_lock);
            finish_all_active_slots();

            // Push missing objects to remote, this would be a
            // convenient time to pack them first if appropriate.
            self.pushing.set(true);
            if objects_to_send != 0 {
                eprintf!("    sending {} objects\n", objects_to_send);
            }
            self.run_request_queue();

            // Update the remote branch if all went well
            if self.aborted.get() || !self.update_remote(&new_oid, &ref_lock) {
                rc = 1;
            }
            if rc == 0 {
                eprintf!("    done\n");
            }
            status(xstrfmt!("{} {}", if rc == 0 { "ok" } else { "error" }, name));
            self.unlock_remote(&ref_lock);
            self.check_locks();
        }

        // Update remote server info if appropriate
        if has_info_refs && new_refs != 0 {
            match info_ref_lock {
                Some(lock) if self.can_update_info_refs.get() => {
                    eprintf!("Updating remote server info\n");
                    if !self.dry_run {
                        self.update_remote_info_refs(lock);
                    }
                }
                _ => eprintf!("Unable to update server info\n"),
            }
        }
        rc
    }
}
