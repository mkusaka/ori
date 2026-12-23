//! `git merge-index`. Ported from builtin/merge-index.c.

use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, run_command};
use crate::stdio;
use crate::usage::{b, show_usage_if_asked};

const USAGE: &str = "git merge-index [-o] [-q] <merge-program> (-a | [--] [<filename>...])";

struct MergeIndex {
    repo: &'static Repository,
    pgm: Vec<u8>,
    one_shot: bool,
    quiet: bool,
    err: i32,
}

impl MergeIndex {
    fn merge_entry(&mut self, pos: usize, path: &[u8]) -> usize {
        let mut arguments = <[Vec<u8>; 8]>::default();
        arguments[0].clone_from(&self.pgm);
        arguments[4] = path.to_vec();
        let mut found = 0;
        let index = self.repo.index();
        while let Some(ce) = index.get(pos + found).filter(|ce| ce.name() == path) {
            let stage = ce.stage() as usize;
            found += 1;
            arguments[stage] = ce.oid().to_string().into_bytes();
            arguments[stage + 4] = format!("{:o}", ce.mode()).into_bytes();
        }
        if found == 0 {
            die!("git merge-index: {} not in the cache", b(path));
        }

        let mut cmd = ChildProcess::default();
        cmd.args(arguments);
        if run_command(&mut cmd) != 0 {
            if self.one_shot {
                self.err += 1;
            } else {
                if !self.quiet {
                    die!("merge program failed");
                }
                stdio::exit(1);
            }
        }
        found
    }

    fn merge_one_path(&mut self, path: &[u8]) {
        // If it already exists in the cache as stage0, it's
        // already merged and there is nothing to do.
        if let Err(pos) = self.repo.index().name_pos(path) {
            self.merge_entry(pos, path);
        }
    }

    fn merge_all(&mut self) {
        let index = self.repo.index();
        // TODO: audit for interaction with sparse-index.
        index.ensure_full_index();
        let mut i = 0;
        while let Some(ce) = index.get(i) {
            i += if ce.stage() == 0 { 1 } else { self.merge_entry(i, ce.name()) };
        }
    }
}

pub fn cmd_merge_index(args: Vec<Vec<u8>>, _prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    // Without this we cannot rely on waitpid() to tell
    // what happened to our children.
    // SAFETY: sets the default action, no handler is involved.
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) };

    show_usage_if_asked(&args, USAGE);
    if args.len() < 3 {
        usagef!("{}", USAGE);
    }

    let repo = the_repository();
    repo.read_index();
    // TODO: audit for interaction with sparse-index.
    repo.index().ensure_full_index();

    let mut rest = args[1..].iter().peekable();
    let one_shot = rest.next_if(|arg| *arg == b"-o").is_some();
    let quiet = rest.next_if(|arg| *arg == b"-q").is_some();
    let Some(pgm) = rest.next().cloned() else { BUG!("no merge program") };
    let mut m = MergeIndex { repo, pgm, one_shot, quiet, err: 0 };
    let mut force_file = false;
    for arg in rest {
        match &arg[..] {
            b"--" if !force_file => force_file = true,
            b"-a" if !force_file => m.merge_all(),
            [b'-', ..] if !force_file => die!("git merge-index: unknown option {}", b(arg)),
            path => m.merge_one_path(path),
        }
    }
    if m.err != 0 && !quiet {
        die!("merge program failed");
    }
    m.err
}
