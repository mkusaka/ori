//! Exercises http.rs. `remote` does the part of `git remote-http` that does not
//! need the rest of remote-curl.c, so that the two can be compared.

use gitcore::packfile_list::PackfileList;
use gitcore::protocol::{ProtocolVersion, get_protocol_version_config};
use gitcore::repository::the_repository;
use gitcore::setup::setup_git_directory_gently;
use gitcore::usage::b;
use gitcore::{die, eprintf, hex, printf, stdio, strbuf, trace2, url, utf8, warning};
use githttp::http::curl_sys::*;
use githttp::http::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn anonymize(url: &[u8]) -> String {
    let url = String::from_utf8_lossy(url).into_owned();
    let Some((scheme, rest)) = url.split_once("://") else { return url };
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    format!("{scheme}://{}{path}", host.rsplit('@').next().unwrap_or(host))
}

fn show_http_message(kind: &[u8], charset: &[u8], msg: &[u8]) {
    if kind != b"text/plain" {
        return;
    }
    let mut msg = utf8::reencode_string(msg, b"UTF-8", Some(charset)).unwrap_or_else(|| msg.to_vec());
    strbuf::trim(&mut msg);
    if !msg.is_empty() {
        msg.split(|&c| c == b'\n').for_each(|line| eprintf!("remote: {}\n", b(line)));
    }
}

/// discover_refs() and parse_info_refs()
fn list(base: &mut Vec<u8>) {
    let version = get_protocol_version_config();
    let mut refs_url = [&base[..], b"info/refs"].concat();
    refs_url.push(if base.contains(&b'?') { b'&' } else { b'?' });
    refs_url.extend_from_slice(b"service=git-upload-pack");
    let extra_headers: Vec<Vec<u8>> = (version > ProtocolVersion::V0)
        .then(|| format!("Git-Protocol: version={}", version as i32).into_bytes())
        .into_iter()
        .collect();
    let (mut kind, mut charset, mut effective_url, mut buffer) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut options = HttpGetOptions {
        content_type: Some(&mut kind),
        charset: Some(&mut charset),
        effective_url: Some(&mut effective_url),
        base_url: Some(base),
        extra_headers: &extra_headers,
        initial_request: true,
        no_cache: true,
        ..HttpGetOptions::default()
    };
    let ret = http_get_strbuf(&refs_url, Some(&mut buffer), &mut options);
    let retry_after = options.retry_after;
    if ret != HttpResult::Ok {
        show_http_message(&kind, &charset, &buffer);
    }
    let name = anonymize(base);
    let error = curl_errorstr();
    match ret {
        HttpResult::Ok => (),
        HttpResult::MissingTarget => die!("repository '{}' not found", name),
        HttpResult::Noauth => die!("Authentication failed for '{}'", name),
        HttpResult::NoMatchPublicKey => {
            die!("unable to access '{}' with http.pinnedPubkey configuration: {}", name, b(&error))
        }
        HttpResult::RateLimited if retry_after > 0 => {
            die!("rate limited by '{}', please try again in {} seconds", name, retry_after)
        }
        HttpResult::RateLimited => die!("rate limited by '{}', please try again later", name),
        _ => die!("unable to access '{}': {}", name, b(&error)),
    }
    if !refs_url.starts_with(base) {
        warning!("redirecting to {}", name);
    }

    let refs: Vec<(&[u8], &[u8])> = buffer
        .split(|&c| c == b'\n')
        .filter_map(|line| line.iter().position(|&c| c == b'\t').map(|i| (&line[..i], &line[i + 1..])))
        .collect();
    match http_fetch_ref(base, b"HEAD") {
        Some(FetchedRef::Symref(target)) if refs.iter().any(|(_, name)| *name == target) => {
            printf!("@{} HEAD\n", b(&target));
        }
        Some(FetchedRef::Oid(oid)) => printf!("{} HEAD\n", oid),
        _ => (),
    }
    refs.iter().for_each(|(oid, name)| printf!("{} {}\n", b(oid), b(name)));
    printf!("\n");
}

fn cmd_remote(name: &[u8], base: &[u8]) {
    let r = the_repository();
    trace2::cmd_name("remote-curl");
    let mut base = url::str_end_url_with_slash(base);
    let key = |suffix: &str| format!("remote.{}.{suffix}", b(name));
    let (proxy, method) = (r.config_get_string(&key("proxy")), r.config_get_string(&key("proxyauthmethod")));
    let remote = RemoteProxy { http_proxy: proxy.as_deref(), http_proxy_authmethod: method.as_deref() };
    http_init(Some(&remote), Some(&base), false);
    let mut line = Vec::new();
    while strbuf::getdelim_strip_crlf(&mut line, &mut stdio::stdin(), b'\n') && !line.is_empty() {
        if line == b"list" {
            list(&mut base);
        } else if let Some(arg) = line.strip_prefix(b"get ") {
            let space = arg.iter().position(|&c| c == b' ').unwrap_or_else(|| die!("missing space"));
            let (url, path) = (&arg[..space], &arg[space + 1..]);
            if http_get_file(url, path, &mut HttpGetOptions::default()) != HttpResult::Ok {
                die!("failed to download file at URL '{}'", b(url));
            }
            printf!("\n");
        } else {
            die!("unknown command '{}'", b(&line));
        }
        stdio::flush_stdout();
    }
    http_cleanup();
}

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
            [b"remote", name, url] => cmd_remote(name, url),
            [b"objects", url, ..] => cmd_objects(url, &argv[3..]),
            [b"packs", url] => cmd_packs(url),
            [b"post", url, data] => cmd_post(url, data, false),
            [b"post-streamed", url, data] => cmd_post(url, data, true),
            _ => die!("unknown command"),
        }
        0
    })
}
