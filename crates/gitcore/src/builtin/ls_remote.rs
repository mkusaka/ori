//! `git ls-remote`. Ported from builtin/ls-remote.c.

use std::cell::{Cell, RefCell};

use crate::connect::{REF_BRANCHES, REF_NORMAL, REF_TAGS, check_ref_type};
use crate::hash::HashAlgo;
use crate::parse_options::{
    PARSE_OPT_HIDDEN, PARSE_OPT_NOCOMPLETE, PARSE_OPT_STOP_AT_NON_OPTION, opt_bit, opt_bool, opt_set_int, opt_string,
    parse_options,
};
use crate::parse_options_cb::{opt_quiet, opt_string_list};
use crate::pkt_line::packet_trace_identity;
use crate::remote::{RefPtr, remote_get};
use crate::repository::{Repository, the_repository};
use crate::string_list::StringList;
use crate::transport::{TRANS_OPT_UPLOADPACK, Transport, TransportLsRefsOptions};
use crate::usage::b;
use crate::wildmatch::wildmatch;

const USAGE: &[&str] = &["git ls-remote [--branches] [--tags] [--refs] [--upload-pack=<exec>]\n\
     \u{20}             [-q | --quiet] [--exit-code] [--get-url] [--sort=<key>]\n\
     \u{20}             [--symref] [--show-object-format]\n\
     \u{20}             [<repository> [<patterns>...]]"];

/// Is there one among the list of patterns that match the tail part of the path?
fn tail_match(patterns: &[Vec<u8>], path: &[u8]) -> bool {
    // no restriction
    if patterns.is_empty() {
        return true;
    }
    let path = xstrfmt!("/{}", b(path));
    patterns.iter().any(|pattern| wildmatch(pattern, &path, 0))
}

/// `ref_array_sort(ref_sorting_options(keys), refs)`: without keys, the order is the server's.
fn sort_refs(keys: &StringList, _refs: &mut [RefPtr]) {
    if !keys.is_empty() {
        die!("not ported: ls-remote --sort (ref-filter.c)");
    }
}

pub fn cmd_ls_remote(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let quiet = Cell::new(false);
    let uploadpack = RefCell::default();
    let flags = Cell::new(0u32);
    let get_url = Cell::new(false);
    let sorting_options = RefCell::new(StringList::default());
    let status = Cell::new(0i32);
    let show_symref_target = Cell::new(false);
    let show_object_format = Cell::new(false);
    let server_options = RefCell::new(StringList::default());
    let options = [
        opt_quiet(&quiet, "do not print remote URL"),
        opt_string(0, "upload-pack", &uploadpack, "exec", "path of git-upload-pack on the remote host"),
        opt_string(0, "exec", &uploadpack, "exec", "path of git-upload-pack on the remote host")
            .flags(PARSE_OPT_HIDDEN),
        opt_bit(b't', "tags", &flags, "limit to tags", REF_TAGS),
        opt_bit(b'b', "branches", &flags, "limit to branches", REF_BRANCHES),
        opt_bit(b'h', "heads", &flags, "deprecated synonym for --branches", REF_BRANCHES).flags(PARSE_OPT_HIDDEN),
        opt_bit(0, "refs", &flags, "do not show peeled tags", REF_NORMAL),
        opt_bool(0, "get-url", &get_url, "take url.<base>.insteadOf into account"),
        opt_string_list(0, "sort", &sorting_options, "key", "field name to sort on"),
        opt_set_int(0, "exit-code", &status, "exit with exit code 2 if no matching refs are found", 2)
            .flags(PARSE_OPT_NOCOMPLETE),
        opt_bool(0, "symref", &show_symref_target, "show underlying ref in addition to the object pointed by it"),
        opt_bool(0, "show-object-format", &show_object_format, "show the object format used by the remote repository"),
        opt_string_list(b'o', "server-option", &server_options, "server-specific", "option to transmit"),
    ];
    parse_options(&mut args, prefix, &options, USAGE, PARSE_OPT_STOP_AT_NON_OPTION);
    drop(options);
    let dest = args.first().map(Vec::as_slice);
    let flags = flags.get();

    // TODO: This is buggy, but required for transport helpers. When a
    // transport helper advertises a "refspec", then we'd add that to a
    // list of refspecs, which transitively depends on the hash algorithm of the
    // repository.
    //
    // We really should fix this in the transport helper logic such that we
    // lazily parse refspec capabilities _after_ we have learned about the
    // remote's object format. Otherwise, we may end up misparsing refspecs
    // depending on what object hash the remote uses.
    if the_repository().hash_algo_opt().is_none() {
        the_repository().set_hash_algo(HashAlgo::Sha1);
    }

    packet_trace_identity(b"ls-remote");

    let patterns: Vec<Vec<u8>> = args.iter().skip(1).map(|arg| xstrfmt!("*/{}", b(arg))).collect();

    let mut transport_options = TransportLsRefsOptions::default();
    if flags & REF_TAGS != 0 {
        transport_options.ref_prefixes.push(b"refs/tags/".to_vec());
    }
    if flags & REF_BRANCHES != 0 {
        transport_options.ref_prefixes.push(b"refs/heads/".to_vec());
    }

    let Some(remote) = remote_get(dest) else {
        if let Some(dest) = dest {
            die!("bad repository '{}'", b(dest));
        }
        die!("No remote configured to list refs from.");
    };

    if get_url.get() {
        printf!("{}\n", b(&remote.url.borrow()[0]));
        return 0;
    }

    let mut transport = Transport::new(remote, None);
    if let Some(uploadpack) = uploadpack.borrow().as_deref() {
        transport.set_option(TRANS_OPT_UPLOADPACK, Some(uploadpack));
    }
    let server_options = server_options.into_inner();
    if !server_options.is_empty() {
        transport.server_options = Some(server_options);
    }

    let mut refs = transport.get_remote_refs(Some(&mut transport_options));
    if !refs.is_empty() {
        the_repository().set_hash_algo(transport.hash_algo);
    }

    if dest.is_none() && !quiet.get() {
        eprintf!("From {}\n", b(&remote.url.borrow()[0]));
    }
    if show_object_format.get() {
        printf!("object-format: {}\n", transport.hash_algo.name());
    }

    refs.retain(|ref_| check_ref_type(ref_, flags) && tail_match(&patterns, &ref_.name));
    sort_refs(&sorting_options.borrow(), &mut refs);

    for ref_ in &refs {
        if show_symref_target.get()
            && let Some(symref) = ref_.symref.borrow().as_deref()
        {
            printf!("ref: {}\t{}\n", b(symref), b(&ref_.name));
        }
        printf!("{}\t{}\n", ref_.old_oid.get(), b(&ref_.name));
        // we found something
        status.set(0);
    }

    if transport.disconnect() != 0 {
        status.set(1);
    }
    status.get()
}
