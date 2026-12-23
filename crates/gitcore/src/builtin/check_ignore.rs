//! `git check-ignore`. Ported from builtin/check-ignore.c.

use crate::config::repo_config;
use crate::dir::{DirStruct, PATTERN_FLAG_MUSTBEDIR, PATTERN_FLAG_NEGATIVE, PathPattern};
use crate::environment::git_default_config;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_quiet, opt_verbose};
use crate::pathspec::*;
use crate::quote::{quote_c_style, unquote_c_style, write_name_quoted};
use crate::repository::{Repository, the_repository};
use crate::stdio::{stdin, stdout};
use crate::strbuf;
use crate::submodule::die_path_inside_submodule;
use crate::usage::b;
use crate::write_or_die::maybe_flush_stdout_or_die;
use std::cell::Cell;

const USAGE: &[&str] = &["git check-ignore [<options>] <pathname>...", "git check-ignore [<options>] --stdin"];

struct CheckIgnore {
    repo: &'static Repository,
    prefix: Option<&'static [u8]>,
    dir: DirStruct,
    quiet: bool,
    verbose: bool,
    nul_term_line: bool,
    show_non_matching: bool,
}

impl CheckIgnore {
    fn output_pattern(&self, path: &[u8], pattern: Option<&PathPattern>) {
        let mut out = stdout();
        if !self.verbose {
            if self.nul_term_line {
                out.printf(format_args!("{}\0", b(path)));
            } else {
                write_name_quoted(path, &mut out, b'\n');
            }
            return;
        }
        let flag = |flag, text| if pattern.is_some_and(|p| p.flags & flag != 0) { text } else { "" };
        let (bang, slash) = (flag(PATTERN_FLAG_NEGATIVE, "!"), flag(PATTERN_FLAG_MUSTBEDIR, "/"));
        let src = |p: &PathPattern| p.src.clone().unwrap_or_default();
        if self.nul_term_line {
            match pattern {
                Some(p) => out.printf(format_args!(
                    "{}\0{}\0{}{}{}\0{}\0",
                    b(&src(p)),
                    p.srcpos,
                    bang,
                    b(&p.pattern),
                    slash,
                    b(path)
                )),
                None => out.printf(format_args!("\0\0\0{}\0", b(path))),
            }
            return;
        }
        let mut line = Vec::new();
        match pattern {
            Some(p) => {
                quote_c_style(&src(p), &mut line, 0);
                addf!(line, ":{}:{}{}{}\t", p.srcpos, bang, b(&p.pattern), slash);
            }
            None => line.extend_from_slice(b"::\t"),
        }
        quote_c_style(path, &mut line, 0);
        line.push(b'\n');
        out.write(&line);
    }

    /// Returns the number of ignored paths.
    fn check_ignore(&mut self, args: &[Vec<u8>]) -> usize {
        // check-ignore just needs paths. Magic beyond :/ is really
        // irrelevant.
        let pathspec = parse_pathspec(
            PATHSPEC_ALL_MAGIC & !PATHSPEC_FROMTOP,
            PATHSPEC_SYMLINK_LEADING_PATH | PATHSPEC_KEEP_ORDER,
            self.prefix,
            args,
        );
        let index = self.repo.index();
        die_path_inside_submodule(&index, &pathspec);

        // look for pathspecs matching entries in the index, since these
        // should not be ignored, in order to be consistent with
        // 'git status', 'git add' etc.
        let seen = find_pathspecs_matching_against_index(&pathspec, &index, PsSkipWorktreeAction::Heed);
        let mut num_ignored = 0;
        for (item, seen) in pathspec.items.iter().zip(seen) {
            let mut pattern = None;
            if seen == 0 {
                pattern = self.dir.last_matching_pattern(&index, &item.match_, &mut { libc::DT_UNKNOWN });
                if !self.verbose {
                    pattern = pattern.filter(|p| p.flags & PATTERN_FLAG_NEGATIVE == 0);
                }
            }
            if !self.quiet && (pattern.is_some() || self.show_non_matching) {
                self.output_pattern(&item.original, pattern.as_deref());
            }
            num_ignored += usize::from(pattern.is_some());
        }
        num_ignored
    }

    fn check_ignore_stdin_paths(&mut self) -> usize {
        let mut buf = Vec::new();
        let mut num_ignored = 0;
        let term = if self.nul_term_line { 0 } else { b'\n' };
        while strbuf::getdelim(&mut buf, &mut stdin(), term) {
            if !self.nul_term_line && buf.first() == Some(&b'"') {
                match unquote_c_style(&buf) {
                    Some((unquoted, _)) => buf = unquoted,
                    None => die!("line is badly quoted"),
                }
            }
            num_ignored += self.check_ignore(&[strbuf::until_nul(&buf).to_vec()]);
            maybe_flush_stdout_or_die("check-ignore to stdout");
        }
        num_ignored
    }
}

pub fn cmd_check_ignore(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let repo = the_repository();
    repo_config(Some(repo), &mut |var, value, kvi| git_default_config(var, value, kvi));

    let [quiet, verbose] = [const { Cell::new(0) }; 2];
    let [stdin_paths, nul_term_line, show_non_matching, no_index] = [const { Cell::new(false) }; 4];
    let options = [
        opt_quiet(&quiet, "suppress progress reporting"),
        opt_verbose(&verbose, "be verbose"),
        opt_group(""),
        opt_bool(0, "stdin", &stdin_paths, "read file names from stdin"),
        opt_bool(b'z', "", &nul_term_line, "terminate input and output records by a NUL character"),
        opt_bool(b'n', "non-matching", &show_non_matching, "show non-matching input paths"),
        opt_bool(0, "no-index", &no_index, "ignore index when checking"),
    ];
    let argc = parse_options(&mut args, prefix, &options, USAGE, 0);

    let (quiet, verbose) = (quiet.get() != 0, verbose.get() != 0);
    if stdin_paths.get() {
        if argc > 0 {
            die!("cannot specify pathnames with --stdin");
        }
    } else {
        if nul_term_line.get() {
            die!("-z only makes sense with --stdin");
        }
        if argc == 0 {
            die!("no path specified");
        }
    }
    if quiet {
        if argc > 1 {
            die!("--quiet is only valid with a single pathname");
        }
        if verbose {
            die!("cannot have both --quiet and --verbose");
        }
    }
    if show_non_matching.get() && !verbose {
        die!("--non-matching is only valid with --verbose");
    }

    // The index is only necessary so we can watch out for submodules.
    if !no_index.get() {
        repo.read_index();
    }

    let mut dir = DirStruct::default();
    dir.setup_standard_excludes();
    let mut check = CheckIgnore {
        repo,
        prefix,
        dir,
        quiet,
        verbose,
        nul_term_line: nul_term_line.get(),
        show_non_matching: show_non_matching.get(),
    };
    let num_ignored = if stdin_paths.get() {
        check.check_ignore_stdin_paths()
    } else {
        let num_ignored = check.check_ignore(&args);
        maybe_flush_stdout_or_die("ignore to stdout");
        num_ignored
    };
    i32::from(num_ignored == 0)
}
