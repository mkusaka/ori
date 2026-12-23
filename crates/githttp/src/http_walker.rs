//! Getting objects, one by one or in packs, from a repository that is served
//! as plain files. Ported from http-walker.c.

use crate::http::*;
use curl_sys::{CURLE_OK, CURLOPT_URL};
use gitcore::cstdlib::c_str;
use gitcore::git_zlib::Z_STREAM_END;
use gitcore::hash::ObjectId;
use gitcore::object_file::loose_path;
use gitcore::odb::{ODB_HAS_OBJECT_FETCH_PROMISOR, ODB_HAS_OBJECT_RECHECK_PACKED};
use gitcore::packfile_list::{PackfileList, packfile_list_find_oid};
use gitcore::repository::the_repository;
use gitcore::transport::is_transport_allowed;
use gitcore::usage::b;
use gitcore::walker::{Walker, WalkerOptions, walker_say};
use gitcore::{eprintf, error, warning, xstrfmt};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The repository or one of its alternates.
struct AltBase {
    base: Vec<u8>,
    got_indices: Cell<bool>,
    packs: RefCell<PackfileList>,
}

impl AltBase {
    fn new(base: Vec<u8>) -> Rc<AltBase> {
        Rc::new(AltBase { base, got_indices: Cell::new(false), packs: RefCell::default() })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ObjectRequestState {
    Waiting,
    Aborted,
    Active,
    Complete,
}

struct ObjectRequest {
    oid: ObjectId,
    /// Index into the list of alternates.
    repo: Cell<usize>,
    state: Cell<ObjectRequestState>,
    req: RefCell<Option<HttpObjectRequest>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Alternates {
    /// None were asked for, or that failed.
    Unknown,
    Requested,
    Known,
}

struct WalkerData {
    options: WalkerOptions,
    got_alternates: Cell<Alternates>,
    alt: RefCell<Vec<Rc<AltBase>>>,
    object_queue: RefCell<Vec<Rc<ObjectRequest>>>,
    corrupt_object_found: Cell<bool>,
}

pub struct HttpWalker(Rc<WalkerData>);

fn have_object(oid: &ObjectId) -> bool {
    the_repository().objects().has_object(oid, ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR)
}

fn is_alternate_allowed(url: &[u8]) -> bool {
    if http_follow_config() != HttpFollowConfig::Always {
        warning!("alternate disabled by http.followRedirects: {}", b(url));
        return false;
    }
    let protocol = ["http", "https", "ftp", "ftps"]
        .into_iter()
        .find(|p| url.strip_prefix(p.as_bytes()).is_some_and(|end| end.starts_with(b"://")));
    let Some(protocol) = protocol else {
        warning!("ignoring alternate with unknown protocol: {}", b(url));
        return false;
    };
    if !is_transport_allowed(protocol.as_bytes(), Some(false)) {
        warning!("ignoring alternate with restricted protocol: {}", b(url));
        return false;
    }
    true
}

fn position(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The URL that a line of a list of alternates stands for.
fn alternate_url(base: &[u8], line: &[u8], http_specific: bool) -> Option<Vec<u8>> {
    if line.first() == Some(&b'/') {
        // This counts
        // http://git.host/pub/scm/linux.git/
        // -----------here^
        // so base[..serverlen] is up to "...git.host".
        let host = position(base, b"://")? + 3;
        let serverlen = base[host..].iter().position(|&c| c == b'/').map_or(base.len(), |i| host + i);
        return Some([&base[..serverlen], line].concat());
    }
    if let Some(mut line) = line.strip_prefix(b"../") {
        // Relative URL; chop the corresponding number of subpath from base
        // (and ../ from data), and concatenate the result.
        //
        // The code first drops ../ from data, and then drops one ../ from data
        // and one path from base. IOW, one extra ../ is dropped from data than
        // path is dropped from base.
        //
        // This is not wrong. The alternate in
        //     http://git.host/pub/scm/linux.git/
        // to borrow from
        //     http://git.host/pub/scm/linus.git/
        // is ../../linus.git/objects/. You need two ../../ to borrow from your
        // direct neighbour.
        let mut server = base;
        while let Some(rest) = line.strip_prefix(b"../") {
            server = &server[..server.len().saturating_sub(1)];
            server = &server[..server.iter().rposition(|&c| c == b'/').map_or(0, |i| i + 1)];
            line = rest;
        }
        // If the server got removed, give up.
        let colon = base.iter().position(|&c| c == b':')?;
        return (colon + 3 < server.len()).then(|| [server, line].concat());
    }
    if http_specific {
        let colon = line.iter().position(|&c| c == b':')?;
        let slash = line.iter().position(|&c| c == b'/')?;
        return (colon < slash).then(|| line.to_vec());
    }
    None
}

struct AlternatesRequest {
    base: Vec<u8>,
    buffer: Rc<RefCell<Vec<u8>>>,
    slot: Rc<ActiveRequestSlot>,
    http_specific: bool,
}

impl WalkerData {
    fn start_object_request(self: &Rc<Self>, obj_req: &Rc<ObjectRequest>) {
        let repo = self.alt.borrow()[obj_req.repo.get()].clone();
        let Some(req) = HttpObjectRequest::new(&repo.base, &obj_req.oid) else {
            obj_req.state.set(ObjectRequestState::Aborted);
            return;
        };
        let slot = req.slot.clone().expect("a new request has a slot");
        obj_req.req.replace(Some(req));
        let (this, this_req) = (self.clone(), obj_req.clone());
        slot.set_callback(move || this.process_object_response(&this_req));

        // Try to get the request started, abort the request on error
        obj_req.state.set(ObjectRequestState::Active);
        if !start_active_slot(&slot) {
            obj_req.state.set(ObjectRequestState::Aborted);
            obj_req.release();
        }
    }

    fn finish_object_request(&self, obj_req: &ObjectRequest) {
        let Some(mut req) = obj_req.req.take() else { return };
        if req.finish() == 0 && req.rename == 0 {
            walker_say(self.options, format_args!("got {}\n", obj_req.oid));
        }
        obj_req.req.replace(Some(req));
    }

    fn process_object_response(self: &Rc<Self>, obj_req: &Rc<ObjectRequest>) {
        let missing = {
            let mut req = obj_req.req.borrow_mut();
            let Some(req) = &mut *req else { return };
            req.process();
            obj_req.state.set(ObjectRequestState::Complete);
            normalize_curl_result(&mut req.curl_result, req.http_code, &req.errorstr);
            missing_target(req.http_code, req.curl_result)
        };

        // Use alternates if necessary
        if missing {
            self.fetch_alternates();
            if obj_req.repo.get() + 1 < self.alt.borrow().len() {
                obj_req.repo.set(obj_req.repo.get() + 1);
                obj_req.release();
                self.start_object_request(obj_req);
                return;
            }
        }
        self.finish_object_request(obj_req);
    }

    fn release_object_request(&self, obj_req: &Rc<ObjectRequest>) {
        if let Some(req) = &*obj_req.req.borrow()
            && req.localfile() != -1
        {
            error!("fd leakage in release: {}", req.localfile());
        }
        self.object_queue.borrow_mut().retain(|r| !Rc::ptr_eq(r, obj_req));
    }

    fn fill_active_slot(self: &Rc<Self>) -> bool {
        let queue = self.object_queue.borrow().clone();
        for obj_req in queue {
            if obj_req.state.get() == ObjectRequestState::Waiting {
                if have_object(&obj_req.oid) {
                    obj_req.state.set(ObjectRequestState::Complete);
                } else {
                    self.start_object_request(&obj_req);
                    return true;
                }
            }
        }
        false
    }

    fn process_alternates_response(self: &Rc<Self>, mut alt_req: AlternatesRequest) {
        let slot = alt_req.slot.clone();
        let mut curl_result = slot.curl_result();
        normalize_curl_result(&mut curl_result, slot.http_code(), &curl_errorstr_buffer());

        if alt_req.http_specific {
            if curl_result != CURLE_OK || alt_req.buffer.borrow().is_empty() {
                // Try reusing the slot to get non-http alternates
                alt_req.http_specific = false;
                let url = xstrfmt!("{}/objects/info/alternates", b(&alt_req.base));
                slot.setopt_str(CURLOPT_URL, Some(&url));
                let this = self.clone();
                slot.set_callback(move || this.process_alternates_response(alt_req));
                if !restart_active_slot(&slot) {
                    self.got_alternates.set(Alternates::Unknown);
                }
                return;
            }
        } else if curl_result != CURLE_OK && !missing_target(slot.http_code(), curl_result) {
            self.got_alternates.set(Alternates::Unknown);
            return;
        }

        let buffer = alt_req.buffer.borrow();
        // What does not end in a newline does not count.
        let lines = &buffer[..buffer.iter().rposition(|&c| c == b'\n').map_or(0, |end| end + 1)];
        for line in lines.split(|&c| c == b'\n') {
            let Some(target) = alternate_url(&alt_req.base, line, alt_req.http_specific) else { continue };
            let Some(base) = target.strip_suffix(b"objects") else {
                warning!("ignoring alternate that does not end in 'objects': {}", b(c_str(&target)));
                continue;
            };
            let base = c_str(base);
            if is_alternate_allowed(base) {
                warning!("adding alternate object store: {}", b(base));
                self.alt.borrow_mut().push(AltBase::new(base.to_vec()));
            }
        }
        self.got_alternates.set(Alternates::Known);
    }

    fn fetch_alternates(self: &Rc<Self>) {
        // If another request has already started fetching alternates, wait for
        // them to arrive and return to processing this request's curl message
        while self.got_alternates.get() == Alternates::Requested {
            step_active_slots();
        }

        // Nothing to do if they've already been fetched
        if self.got_alternates.get() == Alternates::Known {
            return;
        }

        // Start the fetch
        self.got_alternates.set(Alternates::Requested);
        let base = self.alt.borrow()[0].base.clone();
        if self.options.get_verbosely {
            eprintf!("Getting alternates list for {}\n", b(&base));
        }
        let url = xstrfmt!("{}/objects/info/http-alternates", b(&base));

        // Use a callback to process the result, since another request may fail
        // and need to have alternates loaded before continuing
        let slot = get_active_slot();
        let buffer = Rc::new(RefCell::new(Vec::new()));
        let received = buffer.clone();
        slot.set_writer(move |_, data| {
            received.borrow_mut().extend_from_slice(data);
            data.len()
        });
        slot.setopt_str(CURLOPT_URL, Some(&url));
        let alt_req = AlternatesRequest { base, buffer, slot: slot.clone(), http_specific: true };
        let this = self.clone();
        slot.set_callback(move || this.process_alternates_response(alt_req));

        if start_active_slot(&slot) {
            run_active_slot(&slot);
        } else {
            self.got_alternates.set(Alternates::Unknown);
        }
    }

    fn fetch_indices(&self, repo: &AltBase) -> i32 {
        if repo.got_indices.get() {
            return 0;
        }
        if self.options.get_verbosely {
            eprintf!("Getting pack list for {}\n", b(&repo.base));
        }
        let mut packs = repo.packs.take();
        let result = http_get_info_packs(&repo.base, &mut packs);
        repo.packs.replace(packs);
        let ok = matches!(result, HttpResult::Ok | HttpResult::MissingTarget);
        repo.got_indices.set(ok);
        if ok { 0 } else { -1 }
    }

    fn http_fetch_pack(&self, repo: &AltBase, oid: &ObjectId) -> i32 {
        if self.fetch_indices(repo) != 0 {
            return -1;
        }
        let Some(target) = packfile_list_find_oid(repo.packs.borrow().as_slice(), oid) else { return -1 };
        target.close_pack_index();
        let hash = target.hash.get();
        if self.options.get_verbosely {
            eprintf!("Getting pack {}\n", hash);
            eprintf!(" which contains {}\n", oid);
        }

        let Some(mut preq) = HttpPackRequest::new(&hash, &repo.base) else { return -1 };
        let slot = preq.slot.take().expect("a new request has a slot");
        let results = Rc::new(Cell::new(SlotResults::default()));
        slot.set_results(Some(results.clone()));
        if !start_active_slot(&slot) {
            return error!("Unable to start request");
        }
        run_active_slot(&slot);
        let results = results.get();
        if results.curl_result != CURLE_OK && results.http_code != 416 {
            return error!("Unable to get pack file {}\n{}", b(&preq.url), b(&curl_errorstr()));
        }
        let ret = preq.finish();
        drop(preq);
        if ret != 0 {
            return ret;
        }
        http_install_packfile(target, &mut repo.packs.borrow_mut());
        0
    }

    fn fetch_object(self: &Rc<Self>, oid: &ObjectId) -> i32 {
        let obj_req = self.object_queue.borrow().iter().find(|r| r.oid == *oid).cloned();
        let Some(obj_req) = obj_req else {
            return error!("Couldn't find request for {} in the queue", oid);
        };
        if have_object(oid) {
            if let Some(req) = obj_req.req.take() {
                req.abort();
            }
            self.release_object_request(&obj_req);
            return 0;
        }

        while obj_req.state.get() == ObjectRequestState::Waiting {
            step_active_slots();
        }
        // The request might change when fetching alternates in the callback
        // process_object_response(), so do not hold on to it.
        while obj_req.state.get() == ObjectRequestState::Active {
            let slot = obj_req.req.borrow().as_ref().and_then(|req| req.slot.clone());
            match slot {
                Some(slot) => run_active_slot(&slot),
                None => step_active_slots(),
            }
        }

        let ret = match obj_req.req.take() {
            // Upstream crashes if the request could not even be made.
            None => error!("Request for {} aborted", oid),
            Some(mut req) => {
                normalize_curl_result(&mut req.curl_result, req.http_code, &req.errorstr);
                let ret = if obj_req.state.get() == ObjectRequestState::Aborted {
                    error!("Request for {} aborted", oid)
                } else if req.curl_result != CURLE_OK && req.http_code != 416 {
                    if missing_target(req.http_code, req.curl_result) {
                        -1 // Be silent, it is probably in a pack.
                    } else {
                        error!(
                            "{} (curl_result = {}, http_code = {}, sha1 = {})",
                            b(&req.errorstr.get()),
                            req.curl_result,
                            req.http_code,
                            oid
                        )
                    }
                } else if req.zret() != Z_STREAM_END {
                    self.corrupt_object_found.set(true);
                    error!("File {} ({}) corrupt", oid, b(&req.url))
                } else if req.real_oid != *oid {
                    error!("File {} has bad hash", oid)
                } else if req.rename < 0 {
                    let path = loose_path(the_repository().objects().source_path(), oid);
                    error!("unable to write sha1 filename {}", b(&path))
                } else {
                    0
                };
                req.release();
                ret
            }
        };
        self.release_object_request(&obj_req);
        ret
    }
}

impl ObjectRequest {
    /// `release_http_object_request()`
    fn release(&self) {
        let req = self.req.take();
        if let Some(req) = req {
            req.release();
        }
    }
}

impl Walker for HttpWalker {
    fn options(&self) -> WalkerOptions {
        self.0.options
    }

    fn fetch_ref(&self, name: &[u8]) -> Option<ObjectId> {
        http_fetch_ref(&self.0.alt.borrow()[0].base, name).map(|found| match found {
            FetchedRef::Oid(oid) => oid,
            FetchedRef::Symref(_) => the_repository().hash_algo().null_oid(),
        })
    }

    fn prefetch(&self, oid: &ObjectId) {
        let newreq = ObjectRequest {
            oid: *oid,
            repo: Cell::new(0),
            state: Cell::new(ObjectRequestState::Waiting),
            req: RefCell::new(None),
        };
        set_http_is_verbose(self.0.options.get_verbosely);
        self.0.object_queue.borrow_mut().push(Rc::new(newreq));
        fill_active_slots();
        step_active_slots();
    }

    fn fetch(&self, oid: &ObjectId) -> i32 {
        if self.0.fetch_object(oid) == 0 {
            return 0;
        }
        let mut i = 0;
        loop {
            // The list may grow.
            let altbase = self.0.alt.borrow().get(i).cloned();
            let Some(altbase) = altbase else { break };
            if self.0.http_fetch_pack(&altbase, oid) == 0 {
                return 0;
            }
            self.0.fetch_alternates();
            i += 1;
        }
        error!("Unable to find {} under {}", oid, b(&self.0.alt.borrow()[0].base))
    }
}

impl HttpWalker {
    pub fn corrupt_object_found(&self) -> bool {
        self.0.corrupt_object_found.get()
    }
}

pub fn get_http_walker(url: &[u8], options: WalkerOptions) -> HttpWalker {
    let end = url.iter().rposition(|&c| c != b'/').map_or(0, |i| i + 1);
    let data = Rc::new(WalkerData {
        options,
        got_alternates: Cell::new(Alternates::Unknown),
        alt: RefCell::new(vec![AltBase::new(url[..end].to_vec())]),
        object_queue: RefCell::default(),
        corrupt_object_found: Cell::new(false),
    });
    let this = data.clone();
    add_fill_function(move || this.fill_active_slot());
    HttpWalker(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_of_alternates() {
        let url = |line: &str, http_specific| {
            alternate_url(b"http://host/pub/a.git", line.as_bytes(), http_specific)
                .map(|url| String::from_utf8(url).unwrap())
        };
        assert_eq!(url("/b.git/objects", false).unwrap(), "http://host/b.git/objects");
        assert_eq!(url("../../b.git/objects", false).unwrap(), "http://host/pub/b.git/objects");
        assert_eq!(url("../../../b.git/objects", false).unwrap(), "http://host/b.git/objects");
        assert_eq!(url("../b", false).unwrap(), "http://host/pub/a.gitb");
        assert_eq!(url("../../../../../b.git/objects", false), None);
        assert_eq!(url("http://x/y/objects", true).unwrap(), "http://x/y/objects");
        assert_eq!(url("http://x/y/objects", false), None);
        assert_eq!(url("x/y:z", true), None);
        assert_eq!(url("", true), None);
    }
}
