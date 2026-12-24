//! `git checkout-index`. Ported from builtin/checkout-index.c, which carries
//! the notice "Copyright (C) 2005 Linus Torvalds".

use crate::config::repo_config;
use crate::entry::{Checkout, checkout_entry};
use crate::environment::git_default_config;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::parallel_checkout::{get_parallel_checkout_configs, init_parallel_checkout, run_parallel_checkout};
use crate::parse_options::*;
use crate::parse_options_cb::{opt_force, opt_quiet};
use crate::quote::{unquote_c_style, write_name_quoted_relative};
use crate::read_cache::COMMIT_LOCK;
use crate::repository::{Repository, the_repository};
use crate::setup::prefix_path;
use crate::stdio::{stdin, stdout};
use crate::usage::b;
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &["git checkout-index [<options>] [--] [<file>...]"];

const CHECKOUT_ALL: u32 = 4;

struct CheckoutIndex<'a> {
    state: Checkout,
    prefix: Option<&'a [u8]>,
    nul_term_line: bool,
    checkout_stage: u32,
    ignore_skip_worktree: bool,
    to_tempfile: bool,
    /// The names of the temporary files, by stage.
    topath: [Vec<u8>; 4],
}

impl CheckoutIndex<'_> {
    fn write_tempfile_record(&mut self, name: &[u8]) {
        let topath = std::mem::take(&mut self.topath);
        let mut out = stdout();
        if self.checkout_stage == CHECKOUT_ALL {
            if topath[1..].iter().all(Vec::is_empty) {
                return;
            }
            let names: Vec<&[u8]> = topath[1..].iter().map(|p| if p.is_empty() { &b"."[..] } else { p }).collect();
            out.write(&names.join(&b' '));
        } else {
            let path = &topath[self.checkout_stage as usize];
            if path.is_empty() {
                return;
            }
            out.write(path);
        }
        out.write(b"\t");
        write_name_quoted_relative(name, self.prefix, &mut out, if self.nul_term_line { 0 } else { b'\n' });
    }

    fn wants_stage(&self, stage: u32) -> bool {
        stage == self.checkout_stage || (self.checkout_stage == CHECKOUT_ALL && stage != 0)
    }

    fn checkout_entry(&mut self, ce: &crate::cache_entry::CeRef) -> bool {
        let topath = self.to_tempfile.then_some(&mut self.topath[ce.stage() as usize]);
        checkout_entry(ce, &self.state, topath, None) >= 0
    }

    fn checkout_file(&mut self, name: &[u8]) -> bool {
        let index = the_repository().index();
        let mut pos = index.name_pos(name).unwrap_or_else(|pos| pos);
        let (mut has_same_name, mut is_file, mut is_skipped) = (false, false, true);
        let (mut did_checkout, mut ok) = (false, true);
        while let Some(ce) = index.get(pos).filter(|ce| ce.name() == name) {
            has_same_name = true;
            pos += 1;
            if ce.is_sparse_dir() {
                break;
            }
            is_file = true;
            if !self.ignore_skip_worktree && ce.skip_worktree() {
                break;
            }
            is_skipped = false;
            if !self.wants_stage(ce.stage()) {
                continue;
            }
            did_checkout = true;
            ok &= self.checkout_entry(&ce);
        }

        if did_checkout {
            if self.to_tempfile {
                self.write_tempfile_record(name);
            }
            return ok;
        }

        // At this point we know we didn't try to check anything out. If it was
        // because we did find an entry but it was stage 0, that's not an error.
        if has_same_name && self.checkout_stage == CHECKOUT_ALL {
            return true;
        }

        if !self.state.quiet {
            eprintf!("git checkout-index: {} ", b(name));
            if !has_same_name {
                eprintf!("is not in the cache");
            } else if !is_file {
                eprintf!("is a sparse directory");
            } else if is_skipped {
                eprintf!("has skip-worktree enabled; use '--ignore-skip-worktree-bits' to checkout");
            } else if self.checkout_stage != 0 {
                eprintf!("does not exist at stage {}", self.checkout_stage);
            } else {
                eprintf!("is unmerged");
            }
            eprintf!("\n");
        }
        false
    }

    fn checkout_all(&mut self) -> bool {
        let index = the_repository().index();
        let mut ok = true;
        let mut last_ce: Option<crate::cache_entry::CeRef> = None;
        let mut i = 0;
        while let Some(mut ce) = index.get(i) {
            if ce.is_sparse_dir() {
                if !ce.skip_worktree() {
                    BUG!("sparse directory '{}' does not have skip-worktree set", b(ce.name()));
                }
                // If the current entry is a sparse directory and skip-worktree
                // entries are being checked out, expand the index and continue
                // the loop on the current index position (now pointing to the
                // first entry inside the expanded sparse directory).
                if self.ignore_skip_worktree {
                    index.ensure_full_index();
                    ce = index.ce(i);
                }
            }
            i += 1;

            if !self.ignore_skip_worktree && ce.skip_worktree() {
                continue;
            }
            if !self.wants_stage(ce.stage()) {
                continue;
            }
            if let Some(prefix) = self.prefix
                && !prefix.is_empty()
                && (ce.namelen() <= prefix.len() || !ce.name().starts_with(prefix))
            {
                continue;
            }
            if let Some(last_ce) = last_ce.as_ref().filter(|last| self.to_tempfile && !last.same_name(&ce)) {
                self.write_tempfile_record(last_ce.name());
            }
            ok &= self.checkout_entry(&ce);
            last_ce = Some(ce);
        }
        if let Some(last_ce) = last_ce.filter(|_| self.to_tempfile) {
            self.write_tempfile_record(last_ce.name());
        }
        ok
    }
}

pub fn cmd_checkout_index(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let repo = the_repository();
    let [all, ignore_skip_worktree, not_new, index_opt, nul_term_line, read_from_stdin] =
        [const { Cell::new(false) }; 6];
    let (force, quiet) = (Cell::new(0), Cell::new(0));
    let to_tempfile: Cell<Option<bool>> = Cell::new(None);
    let base_dir: RefCell<OptString> = RefCell::default();
    let checkout_stage = Cell::new(0);
    let options = [
        opt_bool(b'a', "all", &all, "check out all files in the index"),
        opt_bool(0, "ignore-skip-worktree-bits", &ignore_skip_worktree, "do not skip files with skip-worktree set"),
        opt_force(&force, "force overwrite of existing files", 0),
        opt_quiet(&quiet, "no warning for existing files and files not in index"),
        opt_bool(b'n', "no-create", &not_new, "don't checkout new files"),
        opt_bool(b'u', "index", &index_opt, "update stat information in the index file"),
        opt_bool(b'z', "", &nul_term_line, "paths are separated with NUL character"),
        opt_bool(0, "stdin", &read_from_stdin, "read list of paths from the standard input"),
        opt_bool(0, "temp", &to_tempfile, "write the content to temporary files"),
        opt_string(0, "prefix", &base_dir, "string", "when creating files, prepend <string>"),
        opt_callback(0, "stage", "(1|2|3|all)", "copy out the files from named stage", |_, arg, unset| {
            bug_on_opt_neg(unset);
            checkout_stage.set(match arg.unwrap_or_default() {
                b"all" => CHECKOUT_ALL,
                [ch @ b'1'..=b'3', ..] => u32::from(ch - b'0'),
                _ => die!("stage should be between 1 and 3 or all"),
            });
            0
        })
        .flags(PARSE_OPT_NONEG),
    ];
    show_usage_with_options_if_asked(&args, USAGE, &options);
    repo_config(Some(repo), &mut git_default_config);

    repo.settings_mut().command_requires_full_index = false;
    repo.read_index();

    let argc = parse_options(&mut args, prefix, &options, USAGE, 0);
    drop(options);
    let index = repo.index();
    let (all, read_from_stdin, nul_term_line) = (all.get(), read_from_stdin.get(), nul_term_line.get());
    let to_tempfile = to_tempfile.get().unwrap_or(checkout_stage.get() == CHECKOUT_ALL);
    if !to_tempfile && checkout_stage.get() == CHECKOUT_ALL {
        die!("options '{}' and '{}' cannot be used together", "--stage=all", "--no-temp");
    }
    let base_dir = base_dir.into_inner().unwrap_or_default();
    // when --prefix is specified we do not want to update cache.
    let refresh_cache = index_opt.get() && base_dir.is_empty() && !to_tempfile;
    let mut lock_file = LockFile::new();
    if refresh_cache {
        repo.hold_locked_index(&mut lock_file, LOCK_DIE_ON_ERROR);
    }
    let mut c = CheckoutIndex {
        state: Checkout {
            istate: Some(index.clone()),
            base_dir,
            force: force.get() != 0,
            quiet: quiet.get() != 0,
            not_new: not_new.get(),
            refresh_cache,
            ..Checkout::default()
        },
        prefix,
        nul_term_line,
        checkout_stage: checkout_stage.get(),
        ignore_skip_worktree: ignore_skip_worktree.get(),
        to_tempfile,
        topath: Default::default(),
    };

    let (pc_workers, pc_threshold) = get_parallel_checkout_configs();
    if pc_workers > 1 {
        init_parallel_checkout();
    }

    // Check out named files first
    let mut ok = true;
    for arg in &args[..argc] {
        if all {
            die!("git checkout-index: don't mix '--all' and explicit filenames");
        }
        if read_from_stdin {
            die!("git checkout-index: don't mix '--stdin' and explicit filenames");
        }
        ok &= c.checkout_file(&prefix_path(repo, prefix, arg));
    }

    if read_from_stdin {
        if all {
            die!("git checkout-index: don't mix '--all' and '--stdin'");
        }
        let mut buf = Vec::new();
        while crate::strbuf::getdelim(&mut buf, &mut stdin(), if nul_term_line { 0 } else { b'\n' }) {
            if !nul_term_line && buf.starts_with(b"\"") {
                // Like upstream, does not care what follows.
                match unquote_c_style(&buf) {
                    Some((unquoted, _)) => buf = unquoted,
                    None => die!("line is badly quoted"),
                }
            }
            ok &= c.checkout_file(&prefix_path(repo, prefix, &buf));
        }
    }

    if all {
        ok &= c.checkout_all();
    }
    if pc_workers > 1 {
        ok &= run_parallel_checkout(&c.state, pc_workers, pc_threshold, None, &mut 0) == 0;
    }
    if !ok {
        return 1;
    }
    if lock_file.is_locked() && !index.write_locked(&mut lock_file, COMMIT_LOCK) {
        die!(raw "Unable to write new index file");
    }
    0
}
