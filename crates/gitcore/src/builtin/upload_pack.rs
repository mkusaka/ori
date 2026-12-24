//! `git upload-pack`. Ported from builtin/upload-pack.c.

use crate::commit::SAVE_COMMIT_BUFFER;
use crate::exec_cmd::setup_path;
use crate::parse_options::{opt_alias, opt_bool, opt_hidden_bool, opt_integer, parse_options, usage_with_options};
use crate::pkt_line::{packet_trace_identity, packet_write_fmt};
use crate::protocol::{ProtocolVersion, determine_protocol_version_server};
use crate::replace_object::disable_replace_refs;
use crate::repository::{Repository, the_repository};
use crate::serve::{protocol_v2_advertise_capabilities, protocol_v2_serve_loop};
use crate::setup::{ENTER_REPO_ANY_OWNER_OK, ENTER_REPO_STRICT, enter_repo};
use crate::upload_pack::{upload_pack, upload_pack_lazy_fetch_trusted};
use crate::usage::b;
use crate::wrapper::{getenv, setenv};
use std::cell::Cell;
use std::sync::atomic::Ordering::Relaxed;

const USAGE: &[&str] = &["git-upload-pack [--[no-]strict] [--timeout=<n>] [--stateless-rpc]\n\
                \x20               [--advertise-refs] <directory>"];

pub fn cmd_upload_pack(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let strict = Cell::new(false);
    let advertise_refs = Cell::new(false);
    let stateless_rpc = Cell::new(false);
    let timeout = Cell::new(0i32);
    let options = [
        opt_bool(0, "stateless-rpc", &stateless_rpc, "quit after a single request/response exchange"),
        opt_hidden_bool(0, "http-backend-info-refs", &advertise_refs, "serve up the info/refs for git-http-backend"),
        opt_alias(0, "advertise-refs", "http-backend-info-refs"),
        opt_bool(0, "strict", &strict, "do not try <directory>/.git/ if <directory> is no Git directory"),
        opt_integer(0, "timeout", &timeout, "interrupt transfer after <n> seconds of inactivity"),
    ];

    packet_trace_identity(b"upload-pack");
    disable_replace_refs();
    SAVE_COMMIT_BUFFER.store(false, Relaxed);

    parse_options(&mut args, prefix, &options, USAGE, 0);
    let [dir] = &args[..] else { usage_with_options(USAGE, &options) };

    setup_path();

    let r = the_repository();
    let flags = ENTER_REPO_ANY_OWNER_OK | if strict.get() { ENTER_REPO_STRICT } else { 0 };
    if enter_repo(r, dir, flags).is_none() {
        die!("'{}' does not appear to be a git repository", b(dir));
    }

    // Lazily fetching while serving a client would run `git fetch`, which may
    // execute arbitrary commands from the configuration and hooks of the served
    // repo, so we disable it by default as we trust nobody. There are two ways
    // for a server operator to allow it though:
    //
    //   - if GIT_NO_LAZY_FETCH is already set, we leave it alone and honor
    //     whatever the operator put there,
    //
    //   - otherwise, if the served repo is in the "uploadpack.lazyFetchTrusted"
    //     protected allowlist, we don't disable lazy fetching.
    if getenv("GIT_NO_LAZY_FETCH").is_none() && !upload_pack_lazy_fetch_trusted(r) {
        setenv("GIT_NO_LAZY_FETCH", b"1");
    }

    let version = determine_protocol_version_server();
    match version {
        ProtocolVersion::V2 if advertise_refs.get() => protocol_v2_advertise_capabilities(r),
        ProtocolVersion::V2 => protocol_v2_serve_loop(r, stateless_rpc.get()),
        _ => {
            // v1 is just the original protocol with a version string.
            if version == ProtocolVersion::V1 && (advertise_refs.get() || !stateless_rpc.get()) {
                packet_write_fmt(1, format_args!("version 1\n"));
            }
            upload_pack(advertise_refs.get(), stateless_rpc.get(), timeout.get());
        }
    }
    0
}
