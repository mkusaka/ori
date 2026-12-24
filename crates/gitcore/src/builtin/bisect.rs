//! `git bisect`. Ported from builtin/bisect.c.

use crate::alloc::CommitRef;
use crate::bisect::{
    BISECT_FAILED, BISECT_INTERNAL_SUCCESS_1ST_BAD_FOUND, BISECT_INTERNAL_SUCCESS_MERGE_BASE, BISECT_OK,
    BISECT_ONLY_SKIPPED_LEFT, bisect_checkout, bisect_clean_state, bisect_next_all, read_bisect_terms,
};
use crate::commit::{lookup_commit_reference, lookup_commit_reference_by_name};
use crate::copy::copy_fd;
use crate::ctype::isspace;
use crate::hash::ObjectId;
use crate::object_name::{GetOidError, repo_get_oid, repo_get_oid_commit, repo_get_oid_with_flags};
use crate::pager::isatty;
use crate::parse_options::*;
use crate::path::repo_git_path;
use crate::pretty::{PrettyPrintContext, repo_format_commit_message};
use crate::prompt::{PROMPT_ECHO, git_prompt};
use crate::quote::{sq_dequote_to_vec, sq_quote_argv};
use crate::refs::{
    ActionOnErr, REF_NO_DEREF, Reference, RefsForEachRefOptions, check_refname_format, get_main_ref_store,
};
use crate::repository::{Repository, the_repository};
use crate::revision::{RevInfo, UNINTERESTING, reset_revision_walk, setup_revisions};
use crate::run_command::{ChildProcess, exists_in_path, run_command};
use crate::stdio::{self, Stream};
use crate::strbuf::{self, getwholeline};
use crate::usage::b;
use crate::wrapper::{
    close, fopen_read, fopen_write, getenv, is_empty_or_missing_file, open, unlink_or_warn, write_file_buf,
};
use std::cell::Cell;
use std::fmt;

const GIT_BISECT_USAGE: &[&str] = &[
    "git bisect start [--term-(bad|new)=<term-new> --term-(good|old)=<term-old>]
                 [--no-checkout] [--first-parent] [--reset-when-found[=<where>]] [<bad> [<good>...]] [--] [<pathspec>...]",
    "git bisect (bad|new|<term-new>) [<rev>]",
    "git bisect (good|old|<term-old>) [<rev>...]",
    "git bisect terms [--term-(good|old) | --term-(bad|new)]",
    "git bisect skip [(<rev>|<range>)...]",
    "git bisect next",
    "git bisect reset [<commit>]",
    "git bisect (visualize|view)",
    "git bisect replay <logfile>",
    "git bisect log",
    "git bisect run [--reset-when-found[=<where>]] <cmd> [<arg>...]",
    "git bisect help",
];

const BISECT_REFS: &[u8] = b"refs/bisect/";

fn git_path(name: &str) -> Vec<u8> {
    repo_git_path(the_repository(), name)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResetWhenFound {
    None,
    ToOriginal,
    ToFound,
}

/// Unset without a file that defines them; most commands start from the
/// default instead.
#[derive(Default)]
struct BisectTerms {
    term_good: Option<Vec<u8>>,
    term_bad: Option<Vec<u8>>,
}

impl BisectTerms {
    fn new(bad: &[u8], good: &[u8]) -> BisectTerms {
        BisectTerms { term_good: Some(good.to_vec()), term_bad: Some(bad.to_vec()) }
    }

    // Unset terms are only seen by commands that end without a bisection,
    // which look for references with the name printf() has for them.
    fn good(&self) -> &[u8] {
        self.term_good.as_deref().unwrap_or(b"(null)")
    }

    fn bad(&self) -> &[u8] {
        self.term_bad.as_deref().unwrap_or(b"(null)")
    }
}

const VOCAB_BAD: &str = "bad|new";
const VOCAB_GOOD: &str = "good|old";

/// return code [`BISECT_INTERNAL_SUCCESS_MERGE_BASE`]
/// and [`BISECT_INTERNAL_SUCCESS_1ST_BAD_FOUND`] are codes
/// that indicate special success.
fn is_bisect_success(res: i32) -> bool {
    matches!(res, BISECT_OK | BISECT_INTERNAL_SUCCESS_1ST_BAD_FOUND | BISECT_INTERNAL_SUCCESS_MERGE_BASE)
}

/// `append_to_file()`, or `write_to_file()` without `append`.
fn write_in_file(path: &[u8], append: bool, args: fmt::Arguments<'_>) -> i32 {
    let Some(mut fp) = fopen_write(path, if append { libc::O_APPEND } else { libc::O_TRUNC }) else {
        return error_errno!("cannot open file '{}' in mode '{}'", b(path), if append { "a" } else { "w" });
    };
    fp.printf(args);
    if fp.error() {
        return error_errno!("could not write to file '{}'", b(path));
    }
    if fp.close() { 0 } else { -1 }
}

fn print_file_to_stdout(path: &[u8]) -> i32 {
    let fd = open(path, libc::O_RDONLY, 0);
    if fd < 0 {
        return error_errno!("cannot open file '{}' for reading", b(path));
    }
    let ret = if copy_fd(fd, 1).is_err() { error_errno!("failed to read '{}'", b(path)) } else { 0 };
    close(fd);
    ret
}

fn check_term_format(term: &[u8], orig_term: &[u8]) -> i32 {
    if !check_refname_format(&[BISECT_REFS, term].concat(), 0) {
        return error!("'{}' is not a valid term", b(term));
    }
    if matches!(
        term,
        b"help"
            | b"start"
            | b"skip"
            | b"next"
            | b"reset"
            | b"visualize"
            | b"view"
            | b"replay"
            | b"log"
            | b"run"
            | b"terms"
    ) {
        return error!("can't use the builtin command '{}' as a term", b(term));
    }

    // In theory, nothing prevents swapping completely good and bad,
    // but this situation could be confusing and hasn't been tested
    // enough. Forbid it for now.
    if (orig_term != b"bad" && matches!(term, b"bad" | b"new"))
        || (orig_term != b"good" && matches!(term, b"good" | b"old"))
    {
        return error!("can't change the meaning of the term '{}'", b(term));
    }
    0
}

fn write_terms(terms: &BisectTerms) -> i32 {
    let (bad, good) = (terms.bad(), terms.good());
    if bad == good {
        return error!("please use two different terms");
    }
    if check_term_format(bad, b"bad") != 0 || check_term_format(good, b"good") != 0 {
        return -1;
    }
    write_in_file(&git_path("BISECT_TERMS"), false, format_args!("{}\n{}\n", b(bad), b(good)))
}

fn bisect_reset(commit: Option<&[u8]>, quiet: bool) -> i32 {
    let mut branch = Vec::new();
    if let Some(commit) = commit {
        if repo_get_oid_commit(the_repository(), commit).is_none() {
            return error!("'{}' is not a valid commit", b(commit));
        }
        branch.extend_from_slice(commit);
    } else if strbuf::read_file(&mut branch, &git_path("BISECT_START")) == 0 {
        printf!(_("We are not bisecting.\n"));
    } else {
        strbuf::rtrim(&mut branch);
        branch.truncate(strbuf::until_nul(&branch).len());
    }

    if !branch.is_empty() && !get_main_ref_store(the_repository()).ref_exists(b"BISECT_HEAD") {
        let mut cmd = ChildProcess::new();
        cmd.git_cmd = true;
        cmd.arg("checkout").arg("--ignore-other-worktrees");
        if quiet {
            cmd.arg("--quiet");
        }
        cmd.arg(&branch).arg("--");
        if run_command(&mut cmd) != 0 {
            return error!("could not check out original HEAD '{}'. Try 'git bisect reset <commit>'.", b(&branch));
        }
    }
    0
}

/// Reports an invalid value.
fn parse_reset_when_found(value: &[u8]) -> Option<ResetWhenFound> {
    match value {
        b"original" => Some(ResetWhenFound::ToOriginal),
        b"found" => Some(ResetWhenFound::ToFound),
        _ => {
            error!("invalid value for '--reset-when-found': '{}'", b(value));
            None
        }
    }
}

fn write_reset_when_found(mode: ResetWhenFound) {
    let name: &[u8] = match mode {
        ResetWhenFound::ToOriginal => b"original\n",
        ResetWhenFound::ToFound => b"found\n",
        ResetWhenFound::None => BUG!("no name for unset reset-when-found mode"),
    };
    write_file_buf(&git_path("BISECT_RESET_WHEN_FOUND"), name);
}

/// `None` after an error was reported.
fn read_reset_when_found() -> Option<ResetWhenFound> {
    let path = git_path("BISECT_RESET_WHEN_FOUND");
    if is_empty_or_missing_file(&path) {
        return Some(ResetWhenFound::None);
    }
    let mut value = Vec::new();
    if strbuf::read_file(&mut value, &path) < 0 {
        error_errno!("could not read '{}'", b(&path));
        return None;
    }
    strbuf::trim(&mut value);
    parse_reset_when_found(strbuf::until_nul(&value))
}

fn bisect_reset_when_found(mode: ResetWhenFound) -> i32 {
    let commit = match mode {
        ResetWhenFound::ToFound => Some([BISECT_REFS, &read_bisect_terms().0].concat()),
        ResetWhenFound::ToOriginal => None,
        ResetWhenFound::None => BUG!("automatic reset requested without a reset mode"),
    };
    match bisect_reset(commit.as_deref(), true) {
        0 => bisect_clean_state(),
        res => res,
    }
}

/// The subject of the message.
fn commit_name(commit: CommitRef) -> Vec<u8> {
    let mut commit_msg = Vec::new();
    repo_format_commit_message(the_repository(), commit, b"%s", &mut commit_msg, &PrettyPrintContext::default());
    commit_msg
}

fn bisect_write(state: &[u8], rev: &[u8], terms: &BisectTerms, nolog: bool) -> i32 {
    let r = the_repository();
    let tag = if state == terms.bad() {
        [BISECT_REFS, state].concat()
    } else if state == terms.good() || state == b"skip" {
        [BISECT_REFS, state, b"-", rev].concat()
    } else {
        return error!("Bad bisect_write argument: {}", b(state));
    };
    let Some(oid) = repo_get_oid(r, rev) else {
        return error!("couldn't get the oid of the rev '{}'", b(rev));
    };
    if get_main_ref_store(r).update_ref(None, &tag, &oid, None, 0, ActionOnErr::Msg) != 0 {
        return -1;
    }

    let log = git_path("BISECT_LOG");
    let Some(mut fp) = fopen_write(&log, libc::O_APPEND) else {
        return error_errno!("couldn't open the file '{}'", b(&log));
    };
    // Upstream crashes on objects that are not commits.
    let commit = lookup_commit_reference(r, &oid).unwrap_or_else(|| die!("Not a valid commit name {}", oid));
    fp.printf(format_args!("# {}: [{}] {}\n", b(state), commit.object.oid, b(&commit_name(commit))));
    if !nolog {
        fp.printf(format_args!("git bisect {} {}\n", b(state), b(rev)));
    }
    fp.close();
    0
}

fn check_and_set_terms(terms: &mut BisectTerms, cmd: &[u8]) -> i32 {
    let has_term_file = !is_empty_or_missing_file(&git_path("BISECT_TERMS"));
    if matches!(cmd, b"skip" | b"start" | b"terms") {
        return 0;
    }
    if has_term_file {
        if cmd != terms.bad() && cmd != terms.good() {
            return error!("Invalid command: you're currently in a {}/{} bisect", b(terms.bad()), b(terms.good()));
        }
        return 0;
    }
    match cmd {
        b"bad" | b"good" => *terms = BisectTerms::new(b"bad", b"good"),
        b"new" | b"old" => *terms = BisectTerms::new(b"new", b"old"),
        _ => return 0,
    }
    write_terms(terms)
}

fn decide_next(terms: &BisectTerms, current_term: Option<&[u8]>, missing_good: bool, missing_bad: bool) -> i32 {
    if !missing_good && !missing_bad {
        return 0;
    }
    let Some(current_term) = current_term else { return -1 };

    if missing_good && !missing_bad && current_term == terms.good() {
        // have bad (or new) but not good (or old). We could bisect
        // although this is less optimum.
        warning!("bisecting only with a {} commit", b(terms.bad()));
        if !isatty(0) {
            return 0;
        }
        let yesno = git_prompt(&tr!("Are you sure [Y/n]? ").0, PROMPT_ECHO);
        return -i32::from(yesno.starts_with(b"N") || yesno.starts_with(b"n"));
    }

    if !is_empty_or_missing_file(&git_path("BISECT_START")) {
        error!(
            "You need to give me at least one {} and {} revision.\n\
             You can use \"git bisect {}\" and \"git bisect {}\" for that.",
            VOCAB_BAD, VOCAB_GOOD, VOCAB_BAD, VOCAB_GOOD
        )
    } else {
        error!(
            "You need to start by \"git bisect start\".\n\
             You then need to give me at least one {} and {} revision.\n\
             You can use \"git bisect {}\" and \"git bisect {}\" for that.",
            VOCAB_GOOD, VOCAB_BAD, VOCAB_GOOD, VOCAB_BAD
        )
    }
}

/// Calls `f` for the references below refs/bisect/ that match `pattern`.
fn for_each_bisect_ref(pattern: &[u8], f: &mut dyn FnMut(&Reference<'_>) -> i32) {
    let opts = RefsForEachRefOptions {
        pattern: Some(pattern),
        prefix: Some(BISECT_REFS),
        trim_prefix: BISECT_REFS.len(),
        ..Default::default()
    };
    get_main_ref_store(the_repository()).for_each_ref_ext(&opts, f);
}

fn good_glob(terms: &BisectTerms) -> Vec<u8> {
    [terms.good(), b"-*"].concat()
}

/// How many good commits are known, and whether a bad one is.
fn bisect_status(terms: &BisectTerms) -> (u32, bool) {
    let bad = get_main_ref_store(the_repository()).ref_exists(&[BISECT_REFS, terms.bad()].concat());
    let mut nr_good = 0;
    for_each_bisect_ref(&good_glob(terms), &mut |_| {
        nr_good += 1;
        0
    });
    (nr_good, bad)
}

fn bisect_print_status(terms: &BisectTerms) {
    let (good, bad) = (b(terms.good()), b(terms.bad()));
    let buf = match bisect_status(terms) {
        (0, false) => xstrfmt!(_("status: waiting for both '{}' and '{}' commits\n"), good, bad),
        (0, true) => xstrfmt!(_("status: waiting for '{}' commit(s), '{}' commit known\n"), good, bad),
        (nr, false) => {
            trn!(
                nr as u64,
                "status: waiting for '{}' commit, {} '{}' commit known\n",
                "status: waiting for '{}' commit, {} '{}' commits known\n",
                bad,
                nr,
                good
            )
            .0
        }
        // If we had both, we'd already be started, and shouldn't get here.
        (_, true) => return,
    };
    printf!("{}", b(&buf));
    write_in_file(&git_path("BISECT_LOG"), true, format_args!("# {}", b(&buf)));
}

fn bisect_next_check(terms: &BisectTerms, current_term: Option<&[u8]>) -> i32 {
    let (nr_good, bad) = bisect_status(terms);
    decide_next(terms, current_term, nr_good == 0, !bad)
}

fn getline_lf(fp: &mut Stream) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    if !getwholeline(&mut line, fp, b'\n') {
        return None;
    }
    line.pop_if(|c| *c == b'\n');
    Some(strbuf::until_nul(&line).to_vec())
}

fn get_terms(terms: &mut BisectTerms, file_missing_is_ok: bool) -> i32 {
    let Some(mut fp) = fopen_read(&git_path("BISECT_TERMS")) else { return if file_missing_is_ok { 0 } else { -1 } };
    *terms = BisectTerms::default();
    let (Some(bad), Some(good)) = (getline_lf(&mut fp), getline_lf(&mut fp)) else { return -1 };
    *terms = BisectTerms { term_good: Some(good), term_bad: Some(bad) };
    0
}

fn bisect_terms(terms: &mut BisectTerms, option: Option<&[u8]>) -> i32 {
    if get_terms(terms, false) != 0 {
        return error!("no terms defined");
    }
    match option {
        None => printf!(
            _("Your current terms are '{}' for the old state\nand '{}' for the new state.\n"),
            b(terms.good()),
            b(terms.bad())
        ),
        Some(b"--term-good" | b"--term-old") => printf!("{}\n", b(terms.good())),
        Some(b"--term-bad" | b"--term-new") => printf!("{}\n", b(terms.bad())),
        Some(option) => {
            return error!(
                "invalid argument {} for 'git bisect terms'.\n\
                 Supported options are: --term-good|--term-old and --term-bad|--term-new.",
                b(option)
            );
        }
    }
    0
}

fn bisect_append_log_quoted(argv: &[Vec<u8>]) -> i32 {
    let Some(mut fp) = fopen_write(&git_path("BISECT_LOG"), libc::O_APPEND) else { return -1 };
    let mut orig_args = Vec::new();
    sq_quote_argv(&mut orig_args, argv);
    fp.write(b"git bisect start");
    fp.printf(format_args!("{}\n", b(&orig_args)));
    let ret = if fp.error() { -1 } else { 0 };
    fp.close();
    ret
}

/// A walk over the commits that may be the first bad one, or `None` after an
/// error was reported.
fn prepare_revs(terms: &BisectTerms) -> Option<RevInfo> {
    // It is important to reset the flags used by revision walks
    // as the previous call to bisect_next_all() in turn
    // sets up a revision walk.
    reset_revision_walk();
    let mut revs = RevInfo::new(the_repository(), None);
    setup_revisions(Vec::new(), &mut revs, None);

    // We cannot use the bad term directly as a pattern and we have to append
    // a '*' to it, otherwise '/' and '*' will be appended.
    for (pattern, flags) in [([terms.bad(), b"*"].concat(), 0), (good_glob(terms), UNINTERESTING)] {
        for_each_bisect_ref(&pattern, &mut |ref_| {
            revs.add_pending_oid(ref_.name, &ref_.oid, flags);
            0
        });
    }
    if !revs.prepare_walk() {
        error!("revision walk setup failed");
        return None;
    }
    Some(revs)
}

fn bisect_skipped_commits(terms: &BisectTerms) -> i32 {
    let Some(mut revs) = prepare_revs(terms) else { return -1 };
    let log = git_path("BISECT_LOG");
    let Some(mut fp) = fopen_write(&log, libc::O_APPEND) else {
        return error_errno!("could not open '{}' for appending", b(&log));
    };
    fp.write(b"# only skipped commits left to test\n");
    while let Some(commit) = revs.get_revision() {
        let (oid, name) = (&commit.object.oid, commit_name(commit));
        fp.printf(format_args!("# possible first '{}' commit: [{}] {}\n", b(terms.bad()), oid, b(&name)));
    }
    // Reset the flags used by revision walks in case
    // there is another revision walk after this one.
    reset_revision_walk();
    fp.close();
    0
}

fn bisect_successful(terms: &BisectTerms) -> i32 {
    let bad_ref = [BISECT_REFS, terms.bad()].concat();
    let Some(commit) = lookup_commit_reference_by_name(&bad_ref) else {
        return error!("could not find commit for '{}'", b(&bad_ref));
    };
    let (oid, name) = (&commit.object.oid, commit_name(commit));
    write_in_file(
        &git_path("BISECT_LOG"),
        true,
        format_args!("# first '{}' commit: [{}] {}\n", b(terms.bad()), oid, b(&name)),
    )
}

fn bisect_next(terms: &mut BisectTerms, prefix: Option<&[u8]>) -> i32 {
    if bisect_autostart(terms) != 0 || bisect_next_check(terms, terms.term_good.as_deref()) != 0 {
        return BISECT_FAILED;
    }
    // Perform all bisection computation
    let res = bisect_next_all(the_repository(), prefix);
    let logged = match res {
        BISECT_INTERNAL_SUCCESS_1ST_BAD_FOUND => bisect_successful(terms),
        BISECT_ONLY_SKIPPED_LEFT => bisect_skipped_commits(terms),
        _ => 0,
    };
    if logged != 0 { logged } else { res }
}

fn bisect_auto_next(terms: &mut BisectTerms, prefix: Option<&[u8]>) -> i32 {
    if bisect_next_check(terms, None) != 0 {
        bisect_print_status(terms);
        return BISECT_OK;
    }
    bisect_next(terms, prefix)
}

fn bisect_start(terms: &mut BisectTerms, argv: &[Vec<u8>]) -> i32 {
    let res = bisect_start_1(terms, argv);
    if res != 0 {
        return res;
    }
    let res = bisect_auto_next(terms, None);
    if !is_bisect_success(res) {
        bisect_clean_state();
    }
    res
}

/// Everything but the first step.
fn bisect_start_1(terms: &mut BisectTerms, argv: &[Vec<u8>]) -> i32 {
    let r = the_repository();
    let mut no_checkout = r.is_bare();
    let (mut first_parent_only, mut must_write_terms) = (false, false);
    let mut reset_when_found = ResetWhenFound::None;
    let mut revs: Vec<Vec<u8>> = Vec::new();

    // Check for one bad and then some good revisions
    let has_double_dash = argv.iter().any(|arg| arg == b"--");
    let mut i = 0;
    while let Some(arg) = argv.get(i) {
        let value = |names: [&[u8]; 2]| names.iter().find_map(|&name| arg.strip_prefix(name));
        match &arg[..] {
            b"--" => break,
            b"--no-checkout" => no_checkout = true,
            b"--first-parent" => first_parent_only = true,
            b"--reset-when-found" => reset_when_found = ResetWhenFound::ToOriginal,
            b"--term-good" | b"--term-old" | b"--term-bad" | b"--term-new" => {
                i += 1;
                let Some(term) = argv.get(i) else { return error!("'' is not a valid term") };
                must_write_terms = true;
                let good = matches!(&arg[..], b"--term-good" | b"--term-old");
                *if good { &mut terms.term_good } else { &mut terms.term_bad } = Some(term.clone());
            }
            _ => {
                if let Some(value) = arg.strip_prefix(b"--reset-when-found=") {
                    match parse_reset_when_found(value) {
                        Some(mode) => reset_when_found = mode,
                        None => return BISECT_FAILED,
                    }
                } else if let Some(term) = value([b"--term-good=", b"--term-old="]) {
                    must_write_terms = true;
                    terms.term_good = Some(term.to_vec());
                } else if let Some(term) = value([b"--term-bad=", b"--term-new="]) {
                    must_write_terms = true;
                    terms.term_bad = Some(term.to_vec());
                } else if arg.starts_with(b"--") {
                    return error!("unrecognized option: '{}'", b(arg));
                } else if let Some(oid) = repo_get_oid(r, &[arg, &b"^{commit}"[..]].concat()) {
                    revs.push(oid.to_string().into_bytes());
                } else if has_double_dash {
                    die!("'{}' does not appear to be a valid revision", b(arg));
                } else {
                    break;
                }
            }
        }
        i += 1;
    }
    if reset_when_found != ResetWhenFound::None && no_checkout {
        return error!("options '{}' and '{}' cannot be used together", "--reset-when-found", "--no-checkout");
    }
    let pathspec_pos = i;

    // The user ran "git bisect start <sha1> <sha1>", hence did not
    // explicitly specify the terms, but we are already starting to
    // set references named with the default terms, and won't be able
    // to change afterwards.
    must_write_terms |= !revs.is_empty();

    // Verify HEAD
    let refs = get_main_ref_store(r);
    let head = match refs.resolve_ref_unsafe(b"HEAD", 0) {
        Ok(head) => head.name,
        Err(_) if repo_get_oid(r, b"HEAD").is_none() => return error!("bad HEAD - I need a HEAD"),
        Err(_) => b"HEAD".to_vec(),
    };

    // Check if we are bisecting
    let start = git_path("BISECT_START");
    let mut start_head = Vec::new();
    if !is_empty_or_missing_file(&start) {
        // Reset to the rev from where we started
        strbuf::read_file(&mut start_head, &start);
        strbuf::trim(&mut start_head);
        start_head.truncate(strbuf::until_nul(&start_head).len());
        if !no_checkout {
            let mut cmd = ChildProcess::new();
            cmd.git_cmd = true;
            cmd.arg("checkout").arg(&start_head).arg("--");
            if run_command(&mut cmd) != 0 {
                return error!("checking out '{}' failed. Try 'git bisect start <valid-branch>'.", b(&start_head));
            }
        }
    } else {
        // Get the rev from where we start.
        let branch = head.strip_prefix(b"refs/heads/");
        start_head = match (repo_get_oid(r, &head), branch) {
            (Some(head_oid), None) => head_oid.to_string().into_bytes(),
            _ => match (repo_get_oid(r, &head), branch) {
                (Some(_), Some(branch)) => branch.to_vec(),
                _ => return error!("bad HEAD - strange symbolic ref"),
            },
        };
    }

    // Get rid of any old bisect state.
    if bisect_clean_state() != 0 {
        return BISECT_FAILED;
    }

    // Write new start state
    write_file_buf(&start, &[&start_head[..], b"\n"].concat());
    if first_parent_only {
        write_file_buf(&git_path("BISECT_FIRST_PARENT"), b"\n");
    }
    if reset_when_found != ResetWhenFound::None {
        write_reset_when_found(reset_when_found);
    }
    if no_checkout {
        let Some(oid) = repo_get_oid(r, &start_head) else {
            return error!("invalid ref: '{}'", b(&start_head));
        };
        if refs.update_ref(None, b"BISECT_HEAD", &oid, None, 0, ActionOnErr::Msg) != 0 {
            return BISECT_FAILED;
        }
    }

    // A single argument that is left is not used.
    let mut bisect_names = Vec::new();
    if pathspec_pos + 1 < argv.len() {
        sq_quote_argv(&mut bisect_names, &argv[pathspec_pos..]);
    }
    bisect_names.push(b'\n');
    write_file_buf(&git_path("BISECT_NAMES"), &bisect_names);

    for (i, rev) in revs.iter().enumerate() {
        let state = if i == 0 { terms.bad() } else { terms.good() };
        if bisect_write(state, rev, terms, true) != 0 {
            return BISECT_FAILED;
        }
    }
    if must_write_terms && write_terms(terms) != 0 {
        return BISECT_FAILED;
    }
    bisect_append_log_quoted(argv)
}

fn bisect_autostart(terms: &mut BisectTerms) -> i32 {
    if !is_empty_or_missing_file(&git_path("BISECT_START")) {
        return 0;
    }
    eprintf!("{}\n", tr!("You need to start by \"git bisect start\"\n"));
    if !isatty(0) {
        return -1;
    }
    let yesno = git_prompt(&tr!("Do you want me to do it for you [Y/n]? ").0, PROMPT_ECHO);
    if yesno.first().is_some_and(|c| c.eq_ignore_ascii_case(&b'n')) { -1 } else { bisect_start(terms, &[]) }
}

fn bisect_state(terms: &mut BisectTerms, argv: &[Vec<u8>]) -> i32 {
    let r = the_repository();
    let Some((state, argv)) = argv.split_first() else {
        return error!("Please call `--bisect-state` with at least one argument");
    };
    if bisect_autostart(terms) != 0 {
        return BISECT_FAILED;
    }
    if check_and_set_terms(terms, state) != 0 || !(state == terms.good() || state == terms.bad() || state == b"skip") {
        return BISECT_FAILED;
    }
    if argv.len() > 1 && state == terms.bad() {
        return error!("'git bisect {}' can take only one argument.", b(terms.bad()));
    }

    // All input revs must be checked before executing bisect_write()
    // to discard junk revs.
    let mut revs: Vec<ObjectId> = Vec::new();
    if argv.is_empty() {
        let mut head = "BISECT_HEAD";
        let mut oid = repo_get_oid_with_flags(r, head.as_bytes(), 0);
        if oid == Err(GetOidError::MissingObject) {
            head = "HEAD";
            oid = repo_get_oid_with_flags(r, head.as_bytes(), 0);
        }
        // Upstream goes on with whatever is in the memory for the name.
        let Ok(oid) = oid else { return error!("Bad rev input: {}", head) };
        revs.push(oid);
    }
    for arg in argv {
        let Some(oid) = repo_get_oid(r, arg) else { return error!("Bad rev input: {}", b(arg)) };
        let Some(commit) = lookup_commit_reference(r, &oid) else {
            die!("Bad rev input (not a commit): {}", b(arg));
        };
        revs.push(commit.object.oid);
    }

    // Ignore invalid file contents
    let refs = get_main_ref_store(r);
    let mut expected = refs.read_ref(b"BISECT_EXPECTED_REV");
    for rev in &revs {
        if bisect_write(state, rev.to_string().as_bytes(), terms, false) != 0 {
            return BISECT_FAILED;
        }
        if expected.take_if(|expected| expected != rev).is_some() {
            unlink_or_warn(&git_path("BISECT_ANCESTORS_OK"));
            refs.delete_ref(None, b"BISECT_EXPECTED_REV", None, REF_NO_DEREF);
        }
    }
    bisect_auto_next(terms, None)
}

fn bisect_log() -> i32 {
    let filename = git_path("BISECT_LOG");
    if is_empty_or_missing_file(&filename) {
        return error!("We are not bisecting.");
    }
    let fd = open(&filename, libc::O_RDONLY, 0);
    if fd < 0 {
        return BISECT_FAILED;
    }
    let status = copy_fd(fd, 1);
    close(fd);
    if status.is_err() { BISECT_FAILED } else { BISECT_OK }
}

/// Without the blanks at the beginning.
fn skip_blanks(s: &[u8]) -> &[u8] {
    &s[s.iter().take_while(|c| matches!(c, b' ' | b'\t')).count()..]
}

fn process_replay_line(terms: &mut BisectTerms, line: &[u8]) -> i32 {
    let line = strbuf::until_nul(line);
    let p = skip_blanks(line);
    let Some(p) = p.strip_prefix(b"git bisect").or_else(|| p.strip_prefix(b"git-bisect")) else { return 0 };
    if !p.first().is_some_and(|&c| isspace(c)) {
        return 0;
    }
    let p = skip_blanks(p);
    let (word, rev) = p.split_at(p.iter().position(|c| matches!(c, b' ' | b'\t')).unwrap_or(p.len()));
    let rev = skip_blanks(rev);

    if get_terms(terms, true) != 0 {
        return error!("no terms defined");
    }
    if check_and_set_terms(terms, word) != 0 {
        return -1;
    }
    let argv = || {
        let mut argv = Vec::new();
        sq_dequote_to_vec(rev, &mut argv);
        argv
    };
    if word == b"start" {
        return bisect_start(terms, &argv());
    }
    if word == terms.good() || word == terms.bad() || word == b"skip" {
        return bisect_write(word, rev, terms, false);
    }
    if word == b"terms" {
        return match &argv()[..] {
            [option] => bisect_terms(terms, Some(option)),
            _ => bisect_terms(terms, None),
        };
    }
    error!("'{}'?? what are you talking about?", b(word))
}

fn bisect_replay(terms: &mut BisectTerms, filename: &[u8]) -> i32 {
    if is_empty_or_missing_file(filename) {
        return error!("cannot read file '{}' for replaying", b(filename));
    }
    if bisect_clean_state() != 0 {
        return BISECT_FAILED;
    }
    let Some(mut fp) = fopen_read(filename) else { return BISECT_FAILED };
    let mut line = Vec::new();
    while strbuf::getline(&mut line, &mut fp) {
        if process_replay_line(terms, &line) != 0 {
            return BISECT_FAILED;
        }
    }
    drop(fp);
    bisect_auto_next(terms, None)
}

fn bisect_skip(terms: &mut BisectTerms, argv: &[Vec<u8>]) -> i32 {
    let mut argv_state = vec![b"skip".to_vec()];
    for arg in argv {
        if !arg.windows(2).any(|w| w == b"..") {
            argv_state.push(arg.clone());
            continue;
        }
        let mut revs = RevInfo::new(the_repository(), None);
        setup_revisions(vec![b"skip".to_vec(), arg.clone()], &mut revs, None);
        if !revs.prepare_walk() {
            die!("revision walk setup failed");
        }
        while let Some(commit) = revs.get_revision() {
            argv_state.push(commit.object.oid.to_string().into_bytes());
        }
        reset_revision_walk();
    }
    bisect_state(terms, &argv_state)
}

fn bisect_visualize(terms: &BisectTerms, argv: &[Vec<u8>]) -> i32 {
    if bisect_next_check(terms, None) != 0 {
        return BISECT_FAILED;
    }
    let mut cmd = ChildProcess::new();
    cmd.no_stdin = true;
    if let Some(first) = argv.first() {
        if first.starts_with(b"-") {
            cmd.arg("log");
            cmd.git_cmd = true;
        } else if first != b"tig" && !first.starts_with(b"git") {
            cmd.git_cmd = true;
        }
        cmd.args.extend_from_slice(argv);
    } else {
        let display = ["DISPLAY", "SESSIONNAME", "MSYSTEM", "SECURITYSESSIONID"];
        if display.iter().any(|name| getenv(name).is_some()) && exists_in_path(b"gitk") {
            cmd.arg("gitk");
        } else {
            cmd.arg("log");
            cmd.git_cmd = true;
        }
    }
    cmd.arg("--bisect").arg("--");
    let mut names = Vec::new();
    strbuf::read_file(&mut names, &git_path("BISECT_NAMES"));
    sq_dequote_to_vec(strbuf::until_nul(&names), &mut cmd.args);
    run_command(&mut cmd)
}

fn do_bisect_run(command: &[u8]) -> i32 {
    printf!(_("running {}\n"), b(command));
    let mut cmd = ChildProcess::new();
    cmd.use_shell = true;
    cmd.arg(command);
    run_command(&mut cmd)
}

fn verify_good(terms: &BisectTerms, command: &[u8]) -> i32 {
    let refs = get_main_ref_store(the_repository());
    let no_checkout = refs.ref_exists(b"BISECT_HEAD");
    let mut good_rev = None;
    for_each_bisect_ref(&good_glob(terms), &mut |ref_| {
        good_rev = Some(ref_.oid);
        1
    });
    let current_rev = refs.read_ref(if no_checkout { b"BISECT_HEAD" } else { b"HEAD" });
    let (Some(good_rev), Some(current_rev)) = (good_rev, current_rev) else { return -1 };

    if bisect_checkout(&good_rev, no_checkout) != BISECT_OK {
        return -1;
    }
    let rc = do_bisect_run(command);
    if bisect_checkout(&current_rev, no_checkout) != BISECT_OK {
        return -1;
    }
    rc
}

/// [`bisect_state()`] with the output going to a file. `None` after an error
/// was reported.
fn bisect_state_to_file(terms: &mut BisectTerms, new_state: &[u8], path: &[u8]) -> Option<i32> {
    let temporary_stdout_fd = open(path, libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC, 0o666);
    if temporary_stdout_fd < 0 {
        error_errno!("cannot open file '{}' for writing", b(path));
        return None;
    }
    // SAFETY: dup2() takes no pointers.
    let dup2 = |from: i32, to: i32| unsafe { libc::dup2(from, to) };
    stdio::flush_stdout();
    // SAFETY: dup() takes no pointers.
    let saved_stdout = unsafe { libc::dup(1) };
    if saved_stdout < 0 || dup2(temporary_stdout_fd, 1) < 0 {
        error_errno!("could not duplicate stdout");
        if saved_stdout >= 0 {
            close(saved_stdout);
        }
        close(temporary_stdout_fd);
        return None;
    }

    let res = bisect_state(terms, &[new_state.to_vec()]);

    stdio::flush_stdout();
    dup2(saved_stdout, 1);
    close(saved_stdout);
    close(temporary_stdout_fd);
    Some(res)
}

fn bisect_run(terms: &mut BisectTerms, mut argv: &[Vec<u8>]) -> i32 {
    if bisect_next_check(terms, None) != 0 {
        return BISECT_FAILED;
    }

    let mut reset_when_found = ResetWhenFound::None;
    if let Some(first) = argv.first() {
        if first == b"--reset-when-found" {
            reset_when_found = ResetWhenFound::ToOriginal;
        } else if let Some(value) = first.strip_prefix(b"--reset-when-found=") {
            match parse_reset_when_found(value) {
                Some(mode) => reset_when_found = mode,
                None => return BISECT_FAILED,
            }
        }
    }
    if reset_when_found != ResetWhenFound::None {
        if get_main_ref_store(the_repository()).ref_exists(b"BISECT_HEAD") {
            return error!("options '{}' and '{}' cannot be used together", "--reset-when-found", "--no-checkout");
        }
        write_reset_when_found(reset_when_found);
        argv = &argv[1..];
    }
    if argv.is_empty() {
        return error!("bisect run failed: no command provided.");
    }

    let mut command = Vec::new();
    sq_quote_argv(&mut command, argv);
    strbuf::ltrim(&mut command);
    let mut is_first_run = true;
    loop {
        let res = do_bisect_run(&command);

        // Exit code 126 and 127 can either come from the shell
        // if it was unable to execute or even find the script,
        // or from the script itself.  Check with a known-good
        // revision to avoid trashing the bisect run due to a
        // missing or non-executable script.
        if is_first_run && (res == 126 || res == 127) {
            let rc = verify_good(terms, &command);
            is_first_run = false;
            if !(0..128).contains(&rc) {
                return error!("unable to verify {} on '{}' revision", b(&command), b(terms.good()));
            }
            if rc == res {
                return error!("bogus exit code {} for '{}' revision", rc, b(terms.good()));
            }
        }
        if !(0..128).contains(&res) {
            error!("bisect run failed: exit code {} from {} is < 0 or >= 128", res, b(&command));
            return res;
        }

        let new_state = match res {
            125 => b"skip",
            0 => terms.good(),
            _ => terms.bad(),
        }
        .to_vec();
        let output = git_path("BISECT_RUN");
        let Some(res) = bisect_state_to_file(terms, &new_state, &output) else { return -1 };
        print_file_to_stdout(&output);

        match res {
            BISECT_OK => continue,
            BISECT_ONLY_SKIPPED_LEFT => {
                error!("bisect run cannot continue any more");
            }
            BISECT_INTERNAL_SUCCESS_MERGE_BASE => {
                stdio::puts(tr!("bisect run success"));
                return BISECT_OK;
            }
            BISECT_INTERNAL_SUCCESS_1ST_BAD_FOUND => {
                printf!(_("bisect found first '{}' commit\n"), b(terms.bad()));
            }
            _ => {
                error!("bisect run failed: 'git bisect {}' exited with error code {}", b(&new_state), res);
            }
        }
        return res;
    }
}

type SubcommandFn = fn(&[Vec<u8>], Option<&'static [u8]>) -> i32;

fn cmd_bisect_reset(argv: &[Vec<u8>], _prefix: Option<&'static [u8]>) -> i32 {
    if argv.len() > 1 {
        return error!("'{}' requires either no argument or a commit", "git bisect reset");
    }
    match bisect_reset(argv.first().map(|arg| &arg[..]), false) {
        0 => bisect_clean_state(),
        res => res,
    }
}

fn cmd_bisect_terms(argv: &[Vec<u8>], _prefix: Option<&'static [u8]>) -> i32 {
    if argv.len() > 1 {
        return error!("'{}' requires 0 or 1 argument", "git bisect terms");
    }
    bisect_terms(&mut BisectTerms::default(), argv.first().map(|arg| &arg[..]))
}

fn cmd_bisect_start(argv: &[Vec<u8>], _prefix: Option<&'static [u8]>) -> i32 {
    bisect_start(&mut BisectTerms::new(b"bad", b"good"), argv)
}

/// Runs `f` with the terms from the file, or `terms` without one.
fn with_terms(mut terms: BisectTerms, f: impl FnOnce(&mut BisectTerms) -> i32) -> i32 {
    if get_terms(&mut terms, true) != 0 {
        return error!("no terms defined");
    }
    f(&mut terms)
}

fn cmd_bisect_next(argv: &[Vec<u8>], prefix: Option<&'static [u8]>) -> i32 {
    if !argv.is_empty() {
        return error!("'{}' requires 0 arguments", "git bisect next");
    }
    with_terms(BisectTerms::default(), |terms| bisect_next(terms, prefix))
}

fn cmd_bisect_log(_argv: &[Vec<u8>], _prefix: Option<&'static [u8]>) -> i32 {
    bisect_log()
}

fn cmd_bisect_replay(argv: &[Vec<u8>], _prefix: Option<&'static [u8]>) -> i32 {
    let [filename] = argv else { return error!("no logfile given") };
    bisect_replay(&mut BisectTerms::new(b"bad", b"good"), filename)
}

fn cmd_bisect_skip(argv: &[Vec<u8>], _prefix: Option<&'static [u8]>) -> i32 {
    with_terms(BisectTerms::new(b"bad", b"good"), |terms| bisect_skip(terms, argv))
}

fn cmd_bisect_visualize(argv: &[Vec<u8>], _prefix: Option<&'static [u8]>) -> i32 {
    with_terms(BisectTerms::default(), |terms| bisect_visualize(terms, argv))
}

fn cmd_bisect_run(argv: &[Vec<u8>], _prefix: Option<&'static [u8]>) -> i32 {
    if argv.is_empty() {
        return error!("'{}' failed: no command provided.", "git bisect run");
    }
    with_terms(BisectTerms::default(), |terms| bisect_run(terms, argv))
}

pub fn cmd_bisect(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let func: Cell<Option<SubcommandFn>> = Cell::new(None);
    let options = [
        opt_subcommand("reset", &func, cmd_bisect_reset as SubcommandFn),
        opt_subcommand("terms", &func, cmd_bisect_terms),
        opt_subcommand("start", &func, cmd_bisect_start),
        opt_subcommand("next", &func, cmd_bisect_next),
        opt_subcommand("log", &func, cmd_bisect_log),
        opt_subcommand("replay", &func, cmd_bisect_replay),
        opt_subcommand("skip", &func, cmd_bisect_skip),
        opt_subcommand("visualize", &func, cmd_bisect_visualize),
        opt_subcommand("view", &func, cmd_bisect_visualize),
        opt_subcommand("run", &func, cmd_bisect_run),
    ];
    parse_options(&mut args, prefix, &options, GIT_BISECT_USAGE, PARSE_OPT_SUBCOMMAND_OPTIONAL);

    let mut res = if let Some(func) = func.get() {
        func(&args[1..], prefix)
    } else {
        let Some(cmd) = args.first() else {
            usage_msg_opt(tr!("need a command"), GIT_BISECT_USAGE, &options);
        };
        if cmd == b"help" {
            usage_with_options(GIT_BISECT_USAGE, &options);
        }
        let mut terms = BisectTerms::new(b"bad", b"good");
        if get_terms(&mut terms, true) != 0 {
            return error!("no terms defined");
        }
        if check_and_set_terms(&mut terms, cmd) != 0 || !(cmd == terms.good() || cmd == terms.bad()) {
            usage_msg_opt(tr!("unknown command: '{}'", b(cmd)), GIT_BISECT_USAGE, &options);
        }
        bisect_state(&mut terms, &args)
    };

    if res == BISECT_INTERNAL_SUCCESS_1ST_BAD_FOUND {
        match read_reset_when_found() {
            Some(ResetWhenFound::None) => {}
            Some(mode) if bisect_reset_when_found(mode) == 0 => {}
            _ => res = BISECT_FAILED,
        }
    }
    if is_bisect_success(res) { 0 } else { -res }
}
