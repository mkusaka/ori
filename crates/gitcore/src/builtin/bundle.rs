//! `git bundle`: connects repositories via sneakernet. Ported from
//! builtin/bundle.c.

use crate::abspath::prefix_filename_except_for_dash;
use crate::bundle::{
    BundleHeader, VERIFY_BUNDLE_QUIET, VERIFY_BUNDLE_VERBOSE, create_bundle, list_bundle_refs, read_bundle_header,
    read_bundle_header_fd, unbundle, verify_bundle,
};
use crate::pager::isatty;
use crate::parse_options::*;
use crate::parse_options_cb::opt_noop_noarg;
use crate::pkt_line::packet_trace_identity;
use crate::repository::{Repository, the_repository};
use crate::setup::have_repository;
use crate::usage::b;
use crate::wrapper::close;
use std::cell::Cell;

type Args = Vec<Vec<u8>>;
type Prefix = Option<&'static [u8]>;

const CREATE_USAGE: &str = "git bundle create [-q | --quiet | --progress]\n\
     \x20                 [--version=<version>] <file> <git-rev-list-args>";
const VERIFY_USAGE: &str = "git bundle verify [-q | --quiet] <file>";
const LIST_HEADS_USAGE: &str = "git bundle list-heads <file> [<refname>...]";
const UNBUNDLE_USAGE: &str = "git bundle unbundle [--progress] <file> [<refname>...]";

/// Returns the name of the bundle, which is also left as the first argument.
fn parse_options_cmd_bundle(args: &mut Args, prefix: Prefix, usage: &str, options: &[Opt<'_>]) -> Vec<u8> {
    parse_options(args, None, options, &[usage], PARSE_OPT_STOP_AT_NON_OPTION);
    let Some(file) = args.first() else {
        usage_msg_opt(tr!("need a <file> argument"), &[usage], options);
    };
    prefix_filename_except_for_dash(prefix, file)
}

fn cmd_bundle_create(mut args: Args, prefix: Prefix) -> i32 {
    let progress = Cell::new(i32::from(isatty(2)));
    let version = Cell::new(-1i32);
    let options = [
        opt_negbit(b'q', "quiet", &progress, "do not show progress meter", 1),
        opt_bit(0, "progress", &progress, "show progress meter", 1),
        opt_bit(0, "all-progress", &progress, "historical; same as --progress", 1).flags(PARSE_OPT_HIDDEN),
        opt_noop_noarg(0, "all-progress-implied"),
        opt_integer(0, "version", &version, "specify bundle format version"),
    ];
    let bundle_file = parse_options_cmd_bundle(&mut args, prefix, CREATE_USAGE, &options);
    if !have_repository() {
        die!("Need a repository to create a bundle.");
    }
    let version = Some(version.get()).filter(|&version| version != -1);
    i32::from(create_bundle(the_repository(), &bundle_file, args, version, progress.get() != 0) != 0)
}

/// Similar to `read_bundle_header()`, but handles "-" as stdin.
fn open_bundle(path: &[u8]) -> Option<(i32, BundleHeader)> {
    if path == b"-" {
        return read_bundle_header_fd(0, Some(b"<stdin>")).map(|header| (0, header));
    }
    read_bundle_header(path)
}

fn cmd_bundle_verify(mut args: Args, prefix: Prefix) -> i32 {
    let quiet = Cell::new(false);
    let options = [opt_bool(b'q', "quiet", &quiet, "do not show bundle details")];
    let bundle_file = parse_options_cmd_bundle(&mut args, prefix, VERIFY_USAGE, &options);
    if !have_repository() {
        return error!("need a repository to verify a bundle");
    }
    let Some((bundle_fd, header)) = open_bundle(&bundle_file) else { return 1 };
    close(bundle_fd);
    let flags = if quiet.get() { VERIFY_BUNDLE_QUIET } else { VERIFY_BUNDLE_VERBOSE };
    if verify_bundle(the_repository(), &header, flags) != 0 {
        return 1;
    }
    let name = if bundle_file == b"-" { &b"<stdin>"[..] } else { &bundle_file };
    eprintf!(_("{} is okay\n"), b(name));
    0
}

fn cmd_bundle_list_heads(mut args: Args, prefix: Prefix) -> i32 {
    let bundle_file = parse_options_cmd_bundle(&mut args, prefix, LIST_HEADS_USAGE, &[]);
    let Some((bundle_fd, header)) = open_bundle(&bundle_file) else { return 1 };
    close(bundle_fd);
    list_bundle_refs(&header, &args[1..]);
    0
}

fn cmd_bundle_unbundle(mut args: Args, prefix: Prefix) -> i32 {
    let progress = Cell::new(isatty(2));
    let options = [opt_bool(0, "progress", &progress, "show progress meter")];
    let bundle_file = parse_options_cmd_bundle(&mut args, prefix, UNBUNDLE_USAGE, &options);
    if !have_repository() {
        die!("Need a repository to unbundle.");
    }
    let Some((bundle_fd, header)) = open_bundle(&bundle_file) else { return 1 };
    let mut extra_index_pack_args: Args = Vec::new();
    if progress.get() {
        extra_index_pack_args.extend(["-v", "--progress-title"].map(Into::into));
        extra_index_pack_args.push(tr!("Unbundling objects").into());
    }
    if unbundle(the_repository(), &header, bundle_fd, &extra_index_pack_args, 0, b"") != 0 {
        return 1;
    }
    list_bundle_refs(&header, &args[1..]);
    0
}

pub fn cmd_bundle(mut args: Args, prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    let subcommand = Cell::new(None);
    let options = [
        opt_subcommand("create", &subcommand, cmd_bundle_create as fn(Args, Prefix) -> i32),
        opt_subcommand("verify", &subcommand, cmd_bundle_verify),
        opt_subcommand("list-heads", &subcommand, cmd_bundle_list_heads),
        opt_subcommand("unbundle", &subcommand, cmd_bundle_unbundle),
    ];
    let usage = [CREATE_USAGE, VERIFY_USAGE, LIST_HEADS_USAGE, UNBUNDLE_USAGE];
    parse_options(&mut args, prefix, &options, &usage, 0);
    packet_trace_identity(b"bundle");
    let subcommand = subcommand.get().unwrap_or_else(|| BUG!("parse_options() needs a subcommand"));
    i32::from(subcommand(args, prefix) != 0)
}
