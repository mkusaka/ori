//! `git http-fetch`: downloads from a repository that is served as plain
//! files. Ported from http-fetch.c.

use crate::http::*;
use crate::http_walker::get_http_walker;
use curl_sys::CURLE_OK;
use gitcore::config::repo_config;
use gitcore::environment::git_default_config;
use gitcore::hash::ObjectId;
use gitcore::hex::parse_oid_hex;
use gitcore::parse::git_env_bool;
use gitcore::repository::the_repository;
use gitcore::setup::setup_git_directory_gently;
use gitcore::trace2;
use gitcore::url::str_end_url_with_slash;
use gitcore::urlmatch::url_normalize;
use gitcore::usage::b;
use gitcore::walker::{Target, WalkerOptions, walker_fetch, walker_targets_stdin};
use gitcore::{die, eprintf, usagef};
use std::cell::Cell;
use std::rc::Rc;

const HTTP_FETCH_USAGE: &str = "git http-fetch \
    [-c] [-t] [-a] [-v] [--recover] [-w ref] [--stdin | --packfile=hash | commit-id] url";

fn fetch_using_walker(raw_url: &[u8], options: WalkerOptions, targets: &[Target], write_ref: bool) -> i32 {
    let url = str_end_url_with_slash(raw_url);
    http_init(None, Some(&url), false);
    let walker = get_http_walker(&url, options);
    let rc = walker_fetch(&walker, targets, write_ref, Some(&url));
    if walker.corrupt_object_found() {
        eprintf!(
            "Some loose object were found to be corrupt, but they might be just\n\
             a false '404 Not Found' error message sent with incorrect HTTP\n\
             status code.  Suggest running 'git fsck'.\n"
        );
    }
    http_cleanup();
    rc
}

fn fetch_single_packfile(packfile_hash: &ObjectId, url: &[u8], index_pack_args: Vec<Vec<u8>>) {
    http_init(None, Some(url), false);
    let Some(mut preq) = HttpPackRequest::new_direct(packfile_hash, url.to_vec()) else {
        die!("couldn't create http pack request");
    };
    let slot = preq.slot.take().expect("a new request has a slot");
    let results = Rc::new(Cell::new(SlotResults::default()));
    slot.set_results(Some(results.clone()));
    preq.index_pack_args = Some(index_pack_args);
    preq.preserve_index_pack_stdout = true;

    if !start_active_slot(&slot) {
        die!("Unable to start request");
    }
    run_active_slot(&slot);
    let results = results.get();
    if results.curl_result != CURLE_OK && results.http_code != 416 {
        match url_normalize(&preq.url) {
            Ok(url) if git_env_bool("GIT_TRACE_REDACT", true) => die!(
                "failed to get '{}' url from '{}' (full URL redacted due to GIT_TRACE_REDACT setting)\n{}",
                b(&url.url[..url.scheme_len]),
                b(&url.url[url.host_off..url.host_off + url.host_len]),
                b(&curl_errorstr())
            ),
            _ => die!("unable to get pack file '{}'\n{}", b(&preq.url), b(&curl_errorstr())),
        }
    }
    let ret = preq.finish();
    if ret != 0 {
        die!("finish_http_pack_request gave result {}", ret);
    }
    drop(preq);
    http_cleanup();
}

pub fn cmd_main(argv: Vec<Vec<u8>>) -> i32 {
    let r = the_repository();
    let mut nongit = 0;
    setup_git_directory_gently(r, Some(&mut nongit));
    let nongit = nongit != 0;

    let mut options = WalkerOptions::default();
    let mut commits_on_stdin = false;
    let mut write_ref = None;
    let mut packfile = None;
    let mut index_pack_args = Vec::new();
    let mut arg = 1;
    while let Some([b'-', opt @ ..]) = argv.get(arg).map(|arg| &arg[..]) {
        match opt {
            [b't' | b'c' | b'a', ..] => {}
            [b'v', ..] => options.get_verbosely = true,
            [b'w', ..] => {
                arg += 1;
                write_ref = argv.get(arg).cloned();
            }
            [b'h', ..] => usagef!("{HTTP_FETCH_USAGE}"),
            b"-recover" => options.get_recover = true,
            b"-stdin" => commits_on_stdin = true,
            _ => {
                if let Some(p) = opt.strip_prefix(b"-packfile=") {
                    if nongit {
                        die!("not a git repository");
                    }
                    let Some((oid, b"")) = parse_oid_hex(p, r.hash_algo()) else {
                        die!("argument to --packfile must be a valid hash (got '{}')", b(p));
                    };
                    packfile = Some(oid);
                } else if let Some(p) = opt.strip_prefix(b"-index-pack-arg=") {
                    index_pack_args.push(p.to_vec());
                }
            }
        }
        arg += 1;
    }
    if argv.len() + usize::from(commits_on_stdin || packfile.is_some()) != arg + 2 {
        usagef!("{HTTP_FETCH_USAGE}");
    }
    if nongit {
        die!("not a git repository");
    }

    trace2::cmd_name("http-fetch");
    repo_config(Some(r), &mut git_default_config);

    if let Some(packfile_hash) = packfile {
        if index_pack_args.is_empty() {
            die!("the option '{}' requires '{}'", "--packfile", "--index-pack-arg");
        }
        fetch_single_packfile(&packfile_hash, &argv[arg], index_pack_args);
        return 0;
    }
    if !index_pack_args.is_empty() {
        die!("the option '{}' requires '{}'", "--index-pack-arg", "--packfile");
    }

    if commits_on_stdin {
        return fetch_using_walker(&argv[arg], options, &walker_targets_stdin(), true);
    }
    let store = write_ref.is_some();
    let target = Target { name: argv[arg].clone(), write_ref };
    fetch_using_walker(&argv[arg + 1], options, &[target], store)
}
