//! `git rerere`. Ported from builtin/rerere.c.

use crate::config::repo_config;
use crate::parse_options::*;
use crate::pathspec::{PATHSPEC_PREFER_CWD, parse_pathspec};
use crate::repository::{Repository, the_repository};
use crate::rerere::*;
use crate::stdio::flush_stdout;
use crate::usage::b;
use crate::wrapper::write_in_full;
use crate::xdiff::{XdEmitCb, XdEmitConf, XpParam};
use crate::xdiff_interface::{git_xmerge_config, read_mmfile, xdi_diff};
use std::cell::Cell;

const USAGE: &[&str] = &["git rerere [clear | forget <pathspec>... | diff | status | remaining | gc]"];

struct Outf;

impl XdEmitCb for Outf {
    fn out_line(&mut self, mb: &[&[u8]]) -> i32 {
        if mb.iter().all(|part| write_in_full(1, part)) { 0 } else { -1 }
    }
}

fn diff_two(file1: &[u8], label1: &[u8], file2: &[u8], label2: &[u8]) -> bool {
    let Some(minus) = read_mmfile(file1) else { return false };
    let Some(plus) = read_mmfile(file2) else { return false };
    printf!("--- a/{}\n+++ b/{}\n", b(label1), b(label2));
    flush_stdout();
    let xecfg = XdEmitConf { ctxlen: 3, ..XdEmitConf::default() };
    xdi_diff(&minus, &plus, &XpParam::default(), &xecfg, &mut Outf).is_ok()
}

pub fn cmd_rerere(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let repo = the_repository();
    let autoupdate = Cell::new(-1);
    let skip_locked = Cell::new(false);
    let options = [
        opt_set_int(0, "rerere-autoupdate", &autoupdate, "register clean resolutions in index", 1),
        opt_hidden_bool(0, "skip-locked", &skip_locked, "skip gc while another process holds the lock"),
    ];
    parse_options(&mut args, prefix, &options, USAGE, 0);

    let command = args.first().map(|arg| &arg[..]);
    let skip_locked = skip_locked.get();
    if skip_locked && command != Some(b"gc") {
        die!("the option '{}' requires '{}'", "--skip-locked", "gc");
    }

    repo_config(Some(repo), &mut |var, value, kvi| git_xmerge_config(var, value, kvi));

    let flags = match autoupdate.get() {
        1 => RERERE_AUTOUPDATE,
        0 => RERERE_NOAUTOUPDATE,
        _ => 0,
    };

    let mut merge_rr = MergeRr::new();
    match command {
        None => return repo_rerere(repo, flags),
        Some(b"forget") => {
            if args.len() < 2 {
                warning!("'git rerere forget' without paths is deprecated");
            }
            return rerere_forget(repo, &parse_pathspec(0, PATHSPEC_PREFER_CWD, prefix, &args[1..]));
        }
        Some(b"clear") => rerere_clear(repo, &mut merge_rr),
        Some(b"gc") => rerere_gc(repo, &mut merge_rr, if skip_locked { RERERE_NOWAIT } else { 0 }),
        Some(b"status") => {
            let Some(_cache) = rerere_cache_setup(repo, &mut merge_rr, flags | RERERE_READONLY) else { return 0 };
            merge_rr.strings().for_each(|path| printf!("{}\n", b(path)));
        }
        Some(b"remaining") => {
            rerere_remaining(repo, &mut merge_rr);
            for item in merge_rr.iter().filter(|item| !matches!(item.util, Some(RerereUtil::Resolved))) {
                printf!("{}\n", b(&item.string));
            }
        }
        Some(b"diff") => {
            let Some(_cache) = rerere_cache_setup(repo, &mut merge_rr, flags | RERERE_READONLY) else { return 0 };
            for item in &merge_rr {
                let path = &item.string;
                let Some(RerereUtil::Id(id)) = &item.util else { BUG!("no conflict ID for {}", b(path)) };
                if !diff_two(&id.path(repo, "preimage"), path, path, path) {
                    die!("unable to generate diff for '{}'", b(&id.dir(repo)));
                }
            }
        }
        _ => usage_with_options(USAGE, &options),
    }
    0
}
