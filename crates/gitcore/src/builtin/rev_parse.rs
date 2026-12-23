//! `git rev-parse`. Ported from builtin/rev-parse.c.
//
// Copyright (C) Linus Torvalds, 2005

use crate::abspath::{prefix_filename, realpath};
use crate::bisect::read_bisect_terms;
use crate::commit::{list_iter, lookup_commit_reference};
use crate::commit_reach::repo_get_merge_bases;
use crate::config::repo_config;
use crate::cstdlib::strtoumax;
use crate::ctype::isspace;
use crate::date::approxidate;
use crate::environment::{DEFAULT_ABBREV, LOCAL_REPO_ENV, MINIMUM_ABBREV, git_default_config};
use crate::hash::{HashAlgo, ObjectId};
use crate::object_file_convert::repo_oid_to_algop;
use crate::object_name::{
    GET_OID_HASH_ANY, GET_OID_QUIETLY, repo_find_unique_abbrev, repo_for_each_abbrev, repo_get_oid,
    repo_get_oid_committish, repo_get_oid_with_flags,
};
use crate::parse_options::*;
use crate::path::{PathFormat, format_path, repo_git_path};
use crate::quote::{sq_quote_argv, sq_quote_buf};
use crate::refs::{RefsForEachRefOptions, get_main_ref_store, repo_dwim_ref};
use crate::repository::{Repository, leak, the_repository};
use crate::revision::RefExclusions;
use crate::setup::{
    is_inside_git_dir, is_inside_work_tree, resolve_gitdir_gently, setup_git_directory, verify_filename,
};
use crate::shallow::is_repository_shallow;
use crate::stdio::{self, puts, stdin, stdout};
use crate::strbuf::{getline, until_nul};
use crate::submodule::get_superproject_working_tree;
use crate::usage::{b, show_usage_if_asked};
use crate::wrapper::{getenv, xgetcwd};
use std::cell::{Cell, RefCell};

const DO_REVS: u32 = 1;
const DO_NOREV: u32 = 2;
const DO_FLAGS: u32 = 4;
const DO_NONFLAGS: u32 = 8;

/// Whether a revision is shown as it is, or with the sign for its negation.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Sign {
    #[default]
    Normal,
    Reversed,
}

impl Sign {
    fn flip(self) -> Sign {
        if self == Sign::Normal { Sign::Reversed } else { Sign::Normal }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Symbolic {
    AsIs,
    Full,
}

/// The static variables of rev-parse.c.
struct State {
    filter: u32,
    def: Option<Vec<u8>>,
    show_type: Sign,
    symbolic: Option<Symbolic>,
    abbrev: i32,
    abbrev_ref: bool,
    abbrev_ref_strict: bool,
    output_sq: bool,
    ref_excludes: RefExclusions,
}

/// Some arguments are relevant "revision" arguments,
/// others are about output format or other details.
/// This sorts it all out.
fn is_rev_argument(arg: &[u8]) -> bool {
    const REV_ARGS: [&str; 28] = [
        "--all",
        "--bisect",
        "--dense",
        "--branches=",
        "--branches",
        "--header",
        "--ignore-missing",
        "--max-age=",
        "--max-count=",
        "--min-age=",
        "--no-merges",
        "--min-parents=",
        "--no-min-parents",
        "--max-parents=",
        "--no-max-parents",
        "--objects",
        "--objects-edge",
        "--parents",
        "--pretty",
        "--remotes=",
        "--remotes",
        "--glob=",
        "--sparse",
        "--tags=",
        "--tags",
        "--topo-order",
        "--date-order",
        "--unpacked",
    ];
    // accept -<digit>, like traditional "head"
    if let [b'-', digit, ..] = arg
        && digit.is_ascii_digit()
    {
        return true;
    }
    REV_ARGS.iter().any(|s| arg == s.as_bytes() || s.ends_with('=') && arg.starts_with(s.as_bytes()))
}

impl State {
    /// Output argument as a string, either SQ or normal
    fn show(&self, arg: &[u8]) {
        if self.output_sq {
            let mut out = vec![b'\''];
            for &ch in arg {
                if ch == b'\'' {
                    out.extend_from_slice(b"'\\'");
                }
                out.push(ch);
            }
            out.extend_from_slice(b"' ");
            stdout().write(&out);
        } else {
            puts(arg);
        }
    }

    /// Like show(), but with a negation prefix according to type
    fn show_with_type(&self, sign: Sign, arg: &[u8]) {
        if sign != self.show_type {
            stdout().putc(b'^');
        }
        self.show(arg);
    }

    /// Output a revision, only if filter allows it
    fn show_rev(&mut self, sign: Sign, oid: &ObjectId, name: Option<&[u8]>) {
        if self.filter & DO_REVS == 0 {
            return;
        }
        self.def = None;
        let r = the_repository();
        if let Some(name) = name.filter(|_| self.symbolic.is_some() || self.abbrev_ref) {
            if self.symbolic == Some(Symbolic::Full) || self.abbrev_ref {
                match repo_dwim_ref(r, name, false) {
                    // Not found -- not a ref.  We could
                    // emit "name" here, but symbolic-full
                    // users are interested in finding the
                    // refs spelled in full, and they would
                    // need to filter non-refs if we did so.
                    (0, _) | (_, None) => {}
                    (1, Some((_, mut full))) => {
                        if self.abbrev_ref {
                            full = get_main_ref_store(r).shorten_unambiguous_ref(&full, self.abbrev_ref_strict);
                        }
                        self.show_with_type(sign, &full);
                    }
                    _ => {
                        error!("refname '{}' is ambiguous", b(name));
                    }
                }
            } else {
                self.show_with_type(sign, name);
            }
        } else if self.abbrev != 0 {
            self.show_with_type(sign, repo_find_unique_abbrev(r, oid, self.abbrev).as_bytes());
        } else {
            self.show_with_type(sign, oid.to_string().as_bytes());
        }
    }

    /// Output a flag, only if filter allows it.
    fn show_flag(&self, arg: &[u8]) -> bool {
        if self.filter & DO_FLAGS == 0 {
            return false;
        }
        if self.filter & (if is_rev_argument(arg) { DO_REVS } else { DO_NOREV }) != 0 {
            self.show(arg);
            return true;
        }
        false
    }

    fn show_default(&mut self) -> bool {
        if let Some(s) = self.def.take()
            && let Some(oid) = repo_get_oid(the_repository(), &s)
        {
            self.show_rev(Sign::Normal, &oid, Some(&s));
            return true;
        }
        false
    }

    fn show_references(&mut self, opts: &RefsForEachRefOptions<'_>) {
        get_main_ref_store(the_repository()).for_each_ref_ext(opts, &mut |ref_| {
            if !self.ref_excludes.excludes(ref_.name) {
                self.show_rev(Sign::Normal, &ref_.oid, Some(ref_.name));
            }
            0
        });
    }

    fn show_datestring(&self, flag: &str, datestr: &[u8]) {
        // date handling requires both flags and revs
        if self.filter & (DO_FLAGS | DO_REVS) == DO_FLAGS | DO_REVS {
            self.show(format!("{flag}{}", approxidate(datestr)).as_bytes());
        }
    }

    fn show_file(&mut self, arg: &[u8], output_prefix: bool) -> bool {
        self.show_default();
        if self.filter & (DO_NONFLAGS | DO_NOREV) != DO_NONFLAGS | DO_NOREV {
            return false;
        }
        if output_prefix {
            self.show(&prefix_filename(the_repository().prefix.get(), arg));
        } else {
            self.show(arg);
        }
        true
    }

    fn try_difference(&mut self, arg: &[u8]) -> bool {
        let Some(dotdot) = arg.windows(2).position(|w| w == b"..") else { return false };
        let (mut start, mut end) = (&arg[..dotdot], &arg[dotdot + 2..]);
        let symmetric = end.first() == Some(&b'.');
        if symmetric {
            end = &end[1..];
        }
        if start.is_empty() && end.is_empty() && !symmetric {
            // Just ".."?  That is not a range but the
            // pathspec for the parent directory.
            return false;
        }
        if end.is_empty() {
            end = b"HEAD";
        }
        if start.is_empty() {
            start = b"HEAD";
        }
        let r = the_repository();
        let Some(start_oid) = repo_get_oid_committish(r, start) else { return false };
        let Some(end_oid) = repo_get_oid_committish(r, end) else { return false };
        self.show_rev(Sign::Normal, &end_oid, Some(end));
        self.show_rev(if symmetric { Sign::Normal } else { Sign::Reversed }, &start_oid, Some(start));
        if symmetric {
            let one = lookup_commit_reference(r, &start_oid);
            let two = lookup_commit_reference(r, &end_oid);
            let (Some(one), Some(two)) = (one, two) else { return false };
            let Some(exclude) = repo_get_merge_bases(r, one, two) else { stdio::exit(128) };
            for commit in exclude {
                self.show_rev(Sign::Reversed, &commit.object.oid, None);
            }
        }
        true
    }

    fn try_parent_shorthands(&mut self, arg: &[u8]) -> bool {
        let find = |what: &[u8]| arg.windows(2).position(|w| w == what);
        let (mut include_rev, mut include_parents, mut exclude_parent) = (false, false, 0i32);
        let mark = if let Some(mark) = find(b"^!") {
            include_rev = true;
            if arg.len() > mark + 2 {
                return false;
            }
            mark
        } else if let Some(mark) = find(b"^@") {
            include_parents = true;
            if arg.len() > mark + 2 {
                return false;
            }
            mark
        } else if let Some(mark) = find(b"^-") {
            include_rev = true;
            exclude_parent = 1;
            let number = &arg[mark + 2..];
            if !number.is_empty() {
                let (value, used) = strtoumax(number);
                exclude_parent = value as i32;
                if used != number.len() || exclude_parent == 0 {
                    return false;
                }
            }
            mark
        } else {
            return false;
        };

        let arg = &arg[..mark];
        let r = the_repository();
        let Some(oid) = repo_get_oid_committish(r, arg) else { return false };
        let Some(commit) = lookup_commit_reference(r, &oid) else { return false };
        let parents = list_iter(commit.parents()).collect::<Vec<_>>();
        if exclude_parent != 0 && exclude_parent as u32 as usize > parents.len() {
            return false;
        }
        if include_rev {
            self.show_rev(Sign::Normal, &oid, Some(arg));
        }
        for (parent, number) in parents.iter().zip(1..) {
            if exclude_parent != 0 && number != exclude_parent {
                continue;
            }
            let name = self.symbolic.map(|_| mkpath!("{}^{}", b(arg), number));
            let sign = if include_parents { Sign::Normal } else { Sign::Reversed };
            self.show_rev(sign, &parent.object.oid, name.as_deref());
        }
        true
    }

    fn handle_ref_opt(&mut self, pattern: Option<&[u8]>, prefix: Option<&[u8]>) {
        self.show_references(&RefsForEachRefOptions {
            pattern,
            prefix,
            trim_prefix: prefix.map_or(0, <[u8]>::len),
            ..Default::default()
        });
        self.ref_excludes.clear();
    }
}

fn parseopt_dump(parsed: &mut Vec<u8>, stuck_long: bool, o: &Opt<'_>, arg: Option<&[u8]>, unset: bool) {
    let long_name = o.long_name.unwrap_or_default();
    if unset {
        addf!(*parsed, " --no-{}", b(long_name));
    } else if o.short_name != 0 && (o.long_name.is_none() || !stuck_long) {
        parsed.extend_from_slice(&[b' ', b'-', o.short_name]);
    } else {
        addf!(*parsed, " --{}", b(long_name));
    }
    if let Some(arg) = arg {
        if !stuck_long {
            parsed.push(b' ');
        } else if o.long_name.is_some() {
            parsed.push(b'=');
        }
        sq_quote_buf(parsed, arg);
    }
}

fn skipspaces(s: &[u8]) -> &[u8] {
    &s[s.iter().position(|&c| !isspace(c)).unwrap_or(s.len())..]
}

/// One line of the option specification.
#[derive(Default)]
struct OptSpec {
    group: bool,
    short_name: u8,
    long_name: Vec<u8>,
    argh: Vec<u8>,
    help: Vec<u8>,
    flags: u32,
}

/// `(<short>|<short>,<long>|<long>)[*=?!]*<arghint>? SP+ <help>`
fn parse_opt_spec(line: &[u8]) -> OptSpec {
    let help = match line.iter().position(|&c| isspace(c)) {
        None | Some(0) => return OptSpec { group: true, help: skipspaces(line).to_vec(), ..Default::default() },
        Some(help) => help,
    };
    let spec = &line[..help];
    let mut o = OptSpec { help: skipspaces(&line[help + 1..]).to_vec(), flags: PARSE_OPT_NOARG, ..Default::default() };

    // name(s)
    let mut s = spec.iter().position(|c| b"*=?!".contains(c)).unwrap_or(help);
    if s == 0 {
        die!("missing opt-spec before option flags");
    }
    if s == 1 {
        // short option only
        o.short_name = spec[0];
    } else if spec[1] != b',' {
        // long option only
        o.long_name = spec[..s].to_vec();
    } else {
        o.short_name = spec[0];
        o.long_name = spec[2..s].to_vec();
    }

    // flags
    while let Some(c) = spec.get(s) {
        match c {
            b'=' => o.flags &= !PARSE_OPT_NOARG,
            b'?' => o.flags = o.flags & !PARSE_OPT_NOARG | PARSE_OPT_OPTARG,
            b'!' => o.flags |= PARSE_OPT_NONEG,
            b'*' => o.flags |= PARSE_OPT_HIDDEN,
            _ => break,
        }
        s += 1;
    }
    o.argh = spec[s..].to_vec();
    o
}

fn cmd_parseopt(mut args: Vec<Vec<u8>>, prefix: Option<&[u8]>) -> i32 {
    let (keep_dashdash, stop_at_non_option, stuck_long) = (Cell::new(false), Cell::new(false), Cell::new(false));
    const PARSEOPT_USAGE: [&str; 1] = ["git rev-parse --parseopt [<options>] -- [<args>...]"];
    let parseopt_opts = [
        opt_bool(0, "keep-dashdash", &keep_dashdash, "keep the `--` passed as an arg"),
        opt_bool(0, "stop-at-non-option", &stop_at_non_option, "stop parsing after the first non-option argument"),
        opt_bool(0, "stuck-long", &stuck_long, "output in stuck long form"),
    ];
    parse_options(&mut args, prefix, &parseopt_opts, &PARSEOPT_USAGE, PARSE_OPT_KEEP_DASHDASH);
    if args.first().is_none_or(|a| a != b"--") {
        usage_with_options(&PARSEOPT_USAGE, &parseopt_opts);
    }

    // get the usage up to the first line with a -- on it
    let mut sb = Vec::new();
    let mut usage: Vec<Vec<u8>> = Vec::new();
    loop {
        if !getline(&mut sb, &mut stdin()) {
            die!("premature end of input");
        }
        sb.truncate(until_nul(&sb).len());
        if sb == b"--" {
            if usage.is_empty() {
                die!("no usage string given before the `--' separator");
            }
            break;
        }
        usage.push(sb.clone());
    }

    let mut specs = Vec::new();
    while getline(&mut sb, &mut stdin()) {
        if !sb.is_empty() {
            specs.push(parse_opt_spec(until_nul(&sb)));
        }
    }
    let parsed = RefCell::new(b"set --".to_vec());
    let opts: Vec<Opt<'_>> = specs
        .iter()
        .map(|o| {
            if o.group {
                return opt_group(&o.help);
            }
            opt_callback(o.short_name, &o.long_name, &o.argh, &o.help, |opt, arg, unset| {
                parseopt_dump(&mut parsed.borrow_mut(), stuck_long.get(), opt, arg, unset);
                0
            })
            .flags(o.flags)
        })
        .collect();
    let mut flags = PARSE_OPT_SHELL_EVAL;
    if keep_dashdash.get() {
        flags |= PARSE_OPT_KEEP_DASHDASH;
    }
    if stop_at_non_option.get() {
        flags |= PARSE_OPT_STOP_AT_NON_OPTION;
    }
    parse_options(&mut args, prefix, &opts, &usage, flags);

    let mut parsed = parsed.borrow_mut();
    parsed.extend_from_slice(b" --");
    sq_quote_argv(&mut parsed, &args);
    puts(&*parsed);
    0
}

fn cmd_sq_quote(args: &[Vec<u8>]) -> i32 {
    let mut buf = Vec::new();
    sq_quote_argv(&mut buf, args);
    puts(buf);
    0
}

fn die_no_single_rev(quiet: bool) -> ! {
    if quiet {
        stdio::exit(1);
    }
    die!("Needed a single revision")
}

const BUILTIN_REV_PARSE_USAGE: &str = "git rev-parse --parseopt [<options>] -- [<args>...]
   or: git rev-parse --sq-quote [<arg>...]
   or: git rev-parse [<options>] [<arg>...]

Run \"git rev-parse --parseopt -h\" for more information on the first usage.";

/// Parses "opt" or "opt=<value>". The value is `None` without a "=".
fn opt_with_value<'a>(arg: &'a [u8], opt: &str) -> Option<Option<&'a [u8]>> {
    match arg.strip_prefix(opt.as_bytes())? {
        [] => Some(None),
        [b'=', value @ ..] => Some(Some(value)),
        _ => None,
    }
}

/// `format` is what the user asked for.
fn print_path(path: &[u8], prefix: Option<&[u8]>, format: Option<PathFormat>, def: PathFormat) {
    puts(format_path(path, prefix, format.unwrap_or(def)));
}

fn print_bool(value: bool) -> bool {
    puts(if value { "true" } else { "false" });
    true
}

fn show_git_dir(arg: &[u8], prefix: Option<&[u8]>, format: Option<PathFormat>) {
    let mut gitdir = getenv("GIT_DIR");
    let mut wanted = format;
    if arg == b"--git-dir" {
        if gitdir.is_none() && prefix.is_none() {
            gitdir = Some(b".git".to_vec());
        }
        if let Some(gitdir) = gitdir {
            print_path(&gitdir, prefix, format, PathFormat::Unmodified);
            return;
        }
    } else {
        // --absolute-git-dir
        wanted = Some(PathFormat::Canonical);
        if gitdir.is_none() && prefix.is_none() {
            gitdir = Some(b".git".to_vec());
        }
        if let Some(gitdir) = gitdir {
            puts(realpath(&gitdir));
            return;
        }
    }
    let mut buf = xgetcwd();
    if !buf.is_empty() && !buf.ends_with(b"/") {
        buf.push(b'/');
    }
    buf.extend_from_slice(b".git");
    print_path(&buf, prefix, wanted, PathFormat::Canonical);
}

pub fn cmd_rev_parse(mut argv: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    show_usage_if_asked(&argv, BUILTIN_REV_PARSE_USAGE);
    match argv.get(1).map(Vec::as_slice) {
        Some(b"--parseopt") => {
            argv.remove(0);
            return cmd_parseopt(argv, prefix);
        }
        Some(b"--sq-quote") => return cmd_sq_quote(&argv[2..]),
        Some(b"-h") => usagef!("{}", BUILTIN_REV_PARSE_USAGE),
        _ => {}
    }
    let has_dashdash = argv[1..].iter().any(|a| a == b"--");
    let r = the_repository();

    // No options; just report on whether we're in a git repo or not.
    if argv.len() == 1 {
        setup_git_directory(r);
        repo_config(Some(r), &mut git_default_config);
        return 0;
    }

    let mut st = State {
        filter: !0,
        def: None,
        show_type: Sign::Normal,
        symbolic: None,
        abbrev: 0,
        abbrev_ref: false,
        abbrev_ref_strict: false,
        output_sq: false,
        ref_excludes: RefExclusions::default(),
    };
    let mut prefix = prefix;
    // 2 is after "--".
    let mut as_is = 0;
    let (mut verify, mut quiet, mut revs_count) = (false, false, 0);
    let mut sign = Sign::Normal;
    let mut output_algo: Option<HashAlgo> = None;
    let mut compat = None;
    let mut did_repo_setup = false;
    let mut output_prefix = false;
    let mut flags = 0;
    let mut last: Option<(ObjectId, &[u8])> = None;
    let mut seen_end_of_options = false;
    let mut format: Option<PathFormat> = None;

    let mut i = 0;
    loop {
        i += 1;
        let Some(arg) = argv.get(i).map(Vec::as_slice) else { break };

        if as_is != 0 {
            if st.show_file(arg, output_prefix) && as_is < 2 {
                verify_filename(r, prefix, arg, false);
            }
            continue;
        }

        if !seen_end_of_options {
            if arg == b"--local-env-vars" {
                LOCAL_REPO_ENV.iter().for_each(puts);
                continue;
            }
            if arg == b"--resolve-git-dir" {
                i += 1;
                let Some(gitdir) = argv.get(i) else { die!("--resolve-git-dir requires an argument") };
                match resolve_gitdir_gently(gitdir) {
                    Ok(dir) => puts(dir),
                    Err(e) => {
                        crate::setup::read_gitfile_error_die(e, gitdir);
                        die!("not a gitdir '{}'", b(gitdir));
                    }
                }
                continue;
            }
        }

        // The rest of the options require a git repository.
        if !did_repo_setup {
            prefix = setup_git_directory(r);
            repo_config(Some(r), &mut git_default_config);
            did_repo_setup = true;
            r.settings_mut().command_requires_full_index = false;
            compat = r.compat_hash_algo();
        }

        if arg == b"--" {
            as_is = 2;
            // Pass on the "--" if we show anything but files..
            if st.filter & (DO_FLAGS | DO_REVS) != 0 {
                st.show_file(arg, false);
            }
            continue;
        }

        if !seen_end_of_options && arg.first() == Some(&b'-') {
            let next = argv.get(i + 1).map(Vec::as_slice);
            let mut done = true;
            match arg {
                b"--git-path" => {
                    let Some(path) = next else { die!("--git-path requires an argument") };
                    print_path(&repo_git_path(r, path), prefix, format, PathFormat::RelativeIfShared);
                    i += 1;
                }
                b"-n" => {
                    let Some(count) = next else { die!("-n requires an argument") };
                    i += 1;
                    if st.filter & DO_FLAGS != 0 && st.filter & DO_REVS != 0 {
                        st.show(arg);
                        st.show(count);
                    }
                }
                [b'-', b'n', ..] => {
                    if st.filter & DO_FLAGS != 0 && st.filter & DO_REVS != 0 {
                        st.show(arg);
                    }
                }
                b"--default" => {
                    let Some(def) = next else { die!("--default requires an argument") };
                    i += 1;
                    st.def = Some(def.to_vec());
                }
                b"--prefix" => {
                    let Some(value) = next else { die!("--prefix requires an argument") };
                    i += 1;
                    prefix = Some(leak(value));
                    r.prefix.set(prefix);
                    output_prefix = true;
                }
                b"--revs-only" => st.filter &= !DO_NOREV,
                b"--no-revs" => st.filter &= !DO_REVS,
                b"--flags" => st.filter &= !DO_NONFLAGS,
                b"--no-flags" => st.filter &= !DO_FLAGS,
                b"--verify" => {
                    st.filter &= !(DO_FLAGS | DO_NOREV);
                    verify = true;
                }
                b"--quiet" | b"-q" => {
                    quiet = true;
                    flags |= GET_OID_QUIETLY;
                }
                b"--sq" => st.output_sq = true,
                b"--not" => st.show_type = st.show_type.flip(),
                b"--symbolic" => st.symbolic = Some(Symbolic::AsIs),
                b"--symbolic-full-name" => st.symbolic = Some(Symbolic::Full),
                b"--all" => {
                    st.show_references(&RefsForEachRefOptions::default());
                    st.ref_excludes.clear();
                }
                b"--bisect" => {
                    let (term_bad, term_good) = read_bisect_terms();
                    let bad = [b"refs/bisect/", term_bad.as_slice()].concat();
                    st.show_references(&RefsForEachRefOptions { prefix: Some(&bad), ..Default::default() });
                    let good = [b"refs/bisect/", term_good.as_slice()].concat();
                    let opts = RefsForEachRefOptions { prefix: Some(&good), ..Default::default() };
                    get_main_ref_store(r).for_each_ref_ext(&opts, &mut |ref_| {
                        st.show_rev(Sign::Reversed, &ref_.oid, Some(ref_.name));
                        0
                    });
                }
                b"--show-toplevel" => match r.work_tree() {
                    Some(work_tree) => print_path(work_tree, prefix, format, PathFormat::Unmodified),
                    None => die!("this operation must be run in a work tree"),
                },
                b"--show-superproject-working-tree" => {
                    if let Some(superproject) = get_superproject_working_tree(r) {
                        print_path(&superproject, prefix, format, PathFormat::Unmodified);
                    }
                }
                b"--show-prefix" => puts(prefix.unwrap_or_default()),
                b"--show-cdup" => {
                    if is_inside_work_tree(r) {
                        let depth = prefix.unwrap_or_default().iter().filter(|&&c| c == b'/').count();
                        puts("../".repeat(depth));
                    } else if let Some(work_tree) = r.work_tree() {
                        puts(work_tree);
                    }
                }
                b"--git-dir" | b"--absolute-git-dir" => show_git_dir(arg, prefix, format),
                b"--git-common-dir" => print_path(r.common_dir(), prefix, format, PathFormat::RelativeIfShared),
                b"--is-inside-git-dir" => done = print_bool(is_inside_git_dir(r)),
                b"--is-inside-work-tree" => done = print_bool(is_inside_work_tree(r)),
                b"--is-bare-repository" => done = print_bool(r.is_bare()),
                b"--is-shallow-repository" => done = print_bool(is_repository_shallow(r)),
                b"--shared-index-path" => {
                    r.read_index();
                    if let Some(split) = &*r.index().split_index.borrow() {
                        let path = repo_git_path(r, format!("sharedindex.{}", split.base_oid.get()));
                        print_path(&path, prefix, format, PathFormat::Relative);
                    }
                }
                b"--show-ref-format" | b"--show-ref-storage-format" => {
                    let name = r.ref_storage_format.get().name();
                    match r.ref_storage_payload.get() {
                        Some(payload) => printf!("{}://{}\n", name, b(payload)),
                        None => puts(name),
                    }
                }
                b"--show-object-storage-format" => {
                    let name = r.object_storage_format.get().name();
                    match r.object_storage_payload.get() {
                        Some(payload) => printf!("{}://{}\n", name, b(payload)),
                        None => puts(name),
                    }
                }
                b"--end-of-options" => {
                    seen_end_of_options = true;
                    if st.filter & (DO_FLAGS | DO_REVS) != 0 {
                        st.show_file(arg, false);
                    }
                }
                _ => done = false,
            }
            if done {
                continue;
            }

            if let Some(value) = opt_with_value(arg, "--path-format") {
                format = Some(match value {
                    None => die!("--path-format requires an argument"),
                    Some(b"absolute") => PathFormat::Canonical,
                    Some(b"relative") => PathFormat::Relative,
                    Some(value) => die!("unknown argument to --path-format: {}", b(value)),
                });
            } else if let Some(value) = opt_with_value(arg, "--output-object-format") {
                let Some(value) = value else { die!("no object format specified") };
                if value == b"storage" || value == r.hash_algo().name().as_bytes() {
                    output_algo = Some(r.hash_algo());
                } else if compat.is_some_and(|c| c.name().as_bytes() == value) {
                    output_algo = compat;
                } else {
                    die!("unsupported object format: {}", b(value));
                }
                flags |= GET_OID_HASH_ANY;
            } else if let Some(value) = opt_with_value(arg, "--short") {
                st.filter &= !(DO_FLAGS | DO_NOREV);
                verify = true;
                st.abbrev = DEFAULT_ABBREV.get();
                if let Some(value) = value {
                    let hexsz = r.hash_algo().hexsz() as i32;
                    // The value of strtoul() is stored in an int.
                    let abbrev = strtoumax(value).0 as i32;
                    st.abbrev = if abbrev < MINIMUM_ABBREV.get() { MINIMUM_ABBREV.get() } else { abbrev.min(hexsz) };
                }
            } else if let Some(value) = opt_with_value(arg, "--abbrev-ref") {
                st.abbrev_ref = true;
                st.abbrev_ref_strict = match value {
                    None => r.warn_ambiguous_refs(),
                    Some(b"strict") => true,
                    Some(b"loose") => false,
                    Some(value) => die!("unknown mode for --abbrev-ref: {}", b(value)),
                };
            } else if let Some(value) = arg.strip_prefix(b"--disambiguate=") {
                repo_for_each_abbrev(r, value, Some(r.hash_algo()), &mut |oid| {
                    st.show_rev(Sign::Normal, oid, None);
                    0
                });
            } else if let Some((option, value, prefix)) =
                [("--branches", "refs/heads/"), ("--tags", "refs/tags/"), ("--remotes", "refs/remotes/")]
                    .iter()
                    .find_map(|(option, prefix)| opt_with_value(arg, option).map(|value| (option, value, prefix)))
            {
                if st.ref_excludes.hidden_refs_configured {
                    return error!("options '{}' and '{}' cannot be used together", "--exclude-hidden", option);
                }
                st.handle_ref_opt(value, Some(prefix.as_bytes()));
            } else if let Some(value) = arg.strip_prefix(b"--glob=") {
                st.handle_ref_opt(Some(value), None);
            } else if let Some(value) = arg.strip_prefix(b"--exclude=") {
                st.ref_excludes.add(value);
            } else if let Some(value) = arg.strip_prefix(b"--exclude-hidden=") {
                st.ref_excludes.exclude_hidden_refs(value);
            } else if let Some(value) = arg.strip_prefix(b"--since=").or_else(|| arg.strip_prefix(b"--after=")) {
                st.show_datestring("--max-age=", value);
            } else if let Some(value) = arg.strip_prefix(b"--before=").or_else(|| arg.strip_prefix(b"--until=")) {
                st.show_datestring("--min-age=", value);
            } else if let Some(value) = opt_with_value(arg, "--show-object-format") {
                match value.unwrap_or(b"storage") {
                    b"storage" | b"input" | b"output" => puts(r.hash_algo().name()),
                    b"compat" => puts(r.compat_hash_algo().map_or("", |algo| algo.name())),
                    value => die!("unknown mode for --show-object-format: {}", b(value)),
                }
            } else if st.show_flag(arg) && verify {
                die_no_single_rev(quiet);
            }
            continue;
        }

        // Not a flag argument
        if st.try_difference(arg) || st.try_parent_shorthands(arg) {
            continue;
        }
        let mut name = arg;
        sign = Sign::Normal;
        if let Some(rest) = arg.strip_prefix(b"^") {
            name = rest;
            sign = Sign::Reversed;
        }
        if let Ok(mut oid) = repo_get_oid_with_flags(r, name, flags) {
            if let Some(algo) = output_algo {
                oid = repo_oid_to_algop(r, &oid, algo).unwrap_or(oid);
            }
            if verify {
                revs_count += 1;
            } else {
                st.show_rev(sign, &oid, Some(name));
            }
            last = Some((oid, name));
            continue;
        }
        if verify {
            die_no_single_rev(quiet);
        }
        if has_dashdash {
            die!("bad revision '{}'", b(arg));
        }
        as_is = 1;
        if st.show_file(arg, output_prefix) {
            verify_filename(r, prefix, arg, true);
        }
    }
    if !verify {
        st.show_default();
        return 0;
    }
    match last {
        Some((oid, name)) if revs_count == 1 => st.show_rev(sign, &oid, Some(name)),
        _ if revs_count == 0 && st.show_default() => {}
        _ => die_no_single_rev(quiet),
    }
    0
}
