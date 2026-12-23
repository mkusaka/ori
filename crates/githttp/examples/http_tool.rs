//! Exercises the parts of http.rs that no program shows on their own.

use gitcore::hash::ObjectId;
use gitcore::packfile_list::PackfileList;
use gitcore::repository::the_repository;
use gitcore::setup::setup_git_directory_gently;
use gitcore::url::str_end_url_with_slash;
use gitcore::usage::b;
use gitcore::walker::{Target, Walker, WalkerOptions, walker_fetch};
use gitcore::{die, hex, printf};
use githttp::http::curl_sys::*;
use githttp::http::*;
use githttp::http_walker::{HttpWalker, get_http_walker};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Fetches loose objects in parallel. A slot is reused once its request is done,
/// so there must not be more of them than slots.
fn cmd_objects(base: &[u8], names: &[Vec<u8>]) {
    http_init(None, Some(base), false);
    set_http_is_verbose(true);
    let done = Rc::new(Cell::new(0));
    let mut requests = Vec::new();
    for name in names {
        let oid = hex::get_oid_hex(name, the_repository().hash_algo()).unwrap_or_else(|| die!("bad name"));
        let Some(request) = HttpObjectRequest::new(base, &oid) else { die!("cannot start") };
        let slot = request.slot.clone().unwrap_or_else(|| die!("no slot"));
        let done = done.clone();
        slot.set_callback(move || done.set(done.get() + 1));
        if !start_active_slot(&slot) {
            request.abort();
            continue;
        }
        requests.push(request);
    }
    finish_all_active_slots();
    for mut request in requests {
        let ret = request.finish();
        printf!("{} {} {} {}\n", request.oid, ret, request.http_code, b(&request.errorstr.get()));
        request.release();
    }
    printf!("done {} active {}\n", done.get(), active_requests());
    http_cleanup();
}

/// Fetches all packs that the server has.
fn cmd_packs(base: &[u8]) {
    http_init(None, Some(base), false);
    set_http_is_verbose(true);
    let mut packs = PackfileList::default();
    let ret = http_get_info_packs(base, &mut packs);
    printf!("{}\n", ret as i32);
    while let Some(&pack) = packs.as_slice().first() {
        let hash = pack.hash.get();
        let Some(mut request) = HttpPackRequest::new(&hash, base) else { die!("cannot start") };
        let slot = request.slot.clone().unwrap_or_else(|| die!("no slot"));
        let results = Rc::new(Cell::new(SlotResults::default()));
        slot.set_results(Some(results.clone()));
        if start_active_slot(&slot) {
            run_active_slot(&slot);
        }
        printf!("{} {} {}\n", hash, results.get().curl_result, results.get().http_code);
        let ret = request.finish();
        printf!("{}\n", ret);
        http_install_packfile(pack, &mut packs);
    }
    http_cleanup();
}

/// Sends the arguments, which has to be repeated after a redirection.
fn cmd_post(url: &[u8], data: &[u8], streamed: bool) {
    http_init(None, Some(url), false);
    let slot = get_active_slot();
    slot.setopt_long(CURLOPT_NOBODY, 0);
    slot.setopt_long(CURLOPT_POST, 1);
    slot.setopt_long(CURLOPT_FOLLOWLOCATION, 1);
    slot.setopt_str(CURLOPT_URL, Some(url));
    if streamed {
        slot.set_body(Rc::new(RefCell::new(Buffer { buf: data.to_vec(), posn: 0 })));
        slot.setopt_off_t(CURLOPT_POSTFIELDSIZE_LARGE, data.len() as i64);
    } else {
        slot.set_postfields(data.to_vec());
    }
    let results = Rc::new(Cell::new(SlotResults::default()));
    // Without a writer, the response goes to stdout.
    let ret = run_one_slot(&slot, &results);
    printf!("{:?}\n", ret);
    http_cleanup();
}

/// A walker that goes on for too short or too long when an object is missing.
struct OddWalker {
    inner: HttpWalker,
    stop_at_once: bool,
    /// What is fetched after the first failure.
    others: RefCell<Vec<ObjectId>>,
}

impl Walker for OddWalker {
    fn options(&self) -> WalkerOptions {
        self.inner.options()
    }

    fn fetch_ref(&self, name: &[u8]) -> Option<ObjectId> {
        self.inner.fetch_ref(name)
    }

    fn prefetch(&self, oid: &ObjectId) {
        if !self.stop_at_once {
            self.inner.prefetch(oid);
        }
    }

    fn fetch(&self, oid: &ObjectId) -> i32 {
        if self.stop_at_once {
            self.inner.prefetch(oid);
        }
        let ret = self.inner.fetch(oid);
        if ret != 0 {
            for other in self.others.take().iter().filter(|other| *other != oid) {
                self.inner.prefetch(other);
                self.inner.fetch(other);
            }
        }
        ret
    }
}

/// `git http-fetch -v <commit> <url>` with an odd walker.
fn cmd_walk(how: &[u8], commit: &[u8], raw_url: &[u8], objects: &[Vec<u8>]) -> i32 {
    let url = str_end_url_with_slash(raw_url);
    http_init(None, Some(&url), false);
    let others = if how == b"fetch-all" { objects } else { &[] };
    let oid = |name: &Vec<u8>| hex::get_oid_hex(name, the_repository().hash_algo()).unwrap_or_else(|| die!("bad name"));
    let walker = OddWalker {
        inner: get_http_walker(&url, WalkerOptions { get_verbosely: true, ..Default::default() }),
        stop_at_once: how == b"stop-at-once",
        others: RefCell::new(others.iter().map(oid).collect()),
    };
    let target = Target { name: commit.to_vec(), write_ref: None };
    let ret = walker_fetch(&walker, &[target], false, Some(&url));
    http_cleanup();
    ret
}

fn main() {
    gitcore::common_init::run(|argv| {
        setup_git_directory_gently(the_repository(), Some(&mut 0));
        let args: Vec<&[u8]> = argv.iter().map(Vec::as_slice).collect();
        match args[1..] {
            [b"objects", url, ..] => cmd_objects(url, &argv[3..]),
            [b"packs", url] => cmd_packs(url),
            [b"walk", how, commit, url, ..] => return cmd_walk(how, commit, url, &argv[5..]),
            [b"post", url, data] => cmd_post(url, data, false),
            [b"post-streamed", url, data] => cmd_post(url, data, true),
            _ => die!("unknown command"),
        }
        0
    })
}
