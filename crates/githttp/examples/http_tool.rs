//! Exercises the parts of http.rs that no program shows on their own.

use gitcore::packfile_list::PackfileList;
use gitcore::repository::the_repository;
use gitcore::setup::setup_git_directory_gently;
use gitcore::usage::b;
use gitcore::{die, hex, printf};
use githttp::http::curl_sys::*;
use githttp::http::*;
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

fn main() {
    gitcore::common_init::run(|argv| {
        setup_git_directory_gently(the_repository(), Some(&mut 0));
        let args: Vec<&[u8]> = argv.iter().map(Vec::as_slice).collect();
        match args[1..] {
            [b"objects", url, ..] => cmd_objects(url, &argv[3..]),
            [b"packs", url] => cmd_packs(url),
            [b"post", url, data] => cmd_post(url, data, false),
            [b"post-streamed", url, data] => cmd_post(url, data, true),
            _ => die!("unknown command"),
        }
        0
    })
}
