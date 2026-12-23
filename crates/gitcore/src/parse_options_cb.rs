//! Often used option callbacks and options built on them. Ported from
//! parse-options-cb.c and parse-options.h.
//!
//! Callbacks that need another subsystem take the missing part as a closure.
//! `OPT__NAME()` macros map to `opt_name()`.

use crate::alloc::CommitRef;
use crate::commit::{CommitList, list_insert, lookup_commit_reference};
use crate::hash::ObjectId;
use crate::object_name::repo_get_oid;
use crate::oid_array::OidArray;
use crate::parse::strtoimax;
use crate::parse_options::*;
use crate::repository::the_repository;
use crate::string_list::StringList;
use crate::usage::b;
use std::cell::{Cell, RefCell};

const MINIMUM_ABBREV: i32 = 4;

/// The `(int)strtol(arg, &end, 10)` idiom; `None` if anything is left over.
fn int_from_strtol(arg: &[u8]) -> Option<i32> {
    let (v, len) = strtoimax(arg, 10);
    (len == arg.len()).then_some(v as i32)
}

pub fn parse_opt_abbrev_cb(
    v: &impl Slot<i32>,
    opt: &Opt<'_>,
    arg: Option<&[u8]>,
    unset: bool,
    default_abbrev: i32,
) -> i32 {
    v.store(match arg {
        None if unset => 0,
        None => default_abbrev,
        Some(arg) => match int_from_strtol(arg) {
            Some(n) if !arg.is_empty() => {
                if n != 0 && n < MINIMUM_ABBREV {
                    MINIMUM_ABBREV
                } else {
                    n
                }
            }
            _ => return error!("option `{}' expects a numerical value", b(opt.long())),
        },
    });
    0
}

/// `OPT__ABBREV()`. `default_abbrev` supplies DEFAULT_ABBREV (core.abbrev)
/// when the option is parsed.
pub fn opt_abbrev<'a>(v: impl Slot<i32> + 'a, default_abbrev: impl Fn() -> i32 + 'a) -> Opt<'a> {
    opt_callback(0, "abbrev", "n", "use <n> digits to display object names", move |opt, arg, unset| {
        parse_opt_abbrev_cb(&v, opt, arg, unset, default_abbrev())
    })
    .flags(PARSE_OPT_OPTARG)
}

/// `OPT_EXPIRY_DATE()`; `parse` is `parse_expiry_date()` from date.c.
pub fn opt_expiry_date<'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: &'a Cell<u64>,
    h: &'a (impl Text + ?Sized),
    parse: impl Fn(&[u8]) -> Option<u64> + 'a,
) -> Opt<'a> {
    opt_callback(s, l, "expiry-date", h, move |_, arg, unset| {
        let arg = if unset { b"never" } else { arg.unwrap_or(b"") };
        match parse(arg) {
            Some(date) => v.set(date),
            None => die!("malformed expiration date '{}'", b(arg)),
        }
        0
    })
}

/// `OPT_COLOR_FLAG()`; `parse` is `git_config_colorbool(NULL, arg)` from
/// color.c, with `None` for GIT_COLOR_UNKNOWN.
pub fn opt_color_flag<'a, T>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: impl Slot<T> + 'a,
    h: &'a (impl Text + ?Sized),
    parse: impl Fn(&[u8]) -> Option<T> + 'a,
) -> Opt<'a> {
    opt_callback(s, l, "when", h, move |opt, arg, unset| {
        let arg = arg.or(if unset { Some(b"never") } else { opt.defval.str() });
        match arg.and_then(&parse) {
            Some(value) => v.store(value),
            None => return error!("option `{}' expects \"always\", \"auto\", or \"never\"", b(opt.long())),
        }
        0
    })
    .flags(PARSE_OPT_OPTARG)
    .defval("always")
}

/// `OPT__COLOR()`.
pub fn opt_color<'a, T>(
    v: impl Slot<T> + 'a,
    h: &'a (impl Text + ?Sized),
    parse: impl Fn(&[u8]) -> Option<T> + 'a,
) -> Opt<'a> {
    opt_color_flag(0, "color", v, h, parse)
}

/// `parse_opt_verbosity_cb()`.
pub fn parse_opt_verbosity_cb(target: &Cell<i32>, opt: &Opt<'_>, arg: Option<&[u8]>, unset: bool) -> i32 {
    bug_on_opt_arg(arg);
    let v = target.get();
    target.set(if unset {
        0 // --no-quiet, --no-verbose
    } else if opt.short_name == b'v' {
        if v >= 0 { v + 1 } else { 1 }
    } else {
        if v <= 0 { v - 1 } else { -1 }
    });
    0
}

/// `OPT__VERBOSITY()`, which expands to two table entries.
pub fn opt_verbosity(v: &Cell<i32>) -> [Opt<'_>; 2] {
    let opt = |s, l, h| {
        opt_callback(s, l, "", h, move |opt, arg, unset| parse_opt_verbosity_cb(v, opt, arg, unset))
            .flags(PARSE_OPT_NOARG)
    };
    [opt(b'v', "verbose", "be more verbose"), opt(b'q', "quiet", "be more quiet")]
}

/// `OPT__VERBOSE()`.
pub fn opt_verbose<'a, V: IntVar + 'a>(v: V, h: &'a (impl Text + ?Sized)) -> Opt<'a> {
    opt_countup(b'v', "verbose", v, h)
}

/// `OPT__QUIET()`.
pub fn opt_quiet<'a, V: IntVar + 'a>(v: V, h: &'a (impl Text + ?Sized)) -> Opt<'a> {
    opt_countup(b'q', "quiet", v, h)
}

/// `OPT__DRY_RUN()`.
pub fn opt_dry_run<'a, V: IntVar + 'a>(v: V, h: &'a (impl Text + ?Sized)) -> Opt<'a> {
    opt_bool(b'n', "dry-run", v, h)
}

/// `OPT__FORCE()`.
pub fn opt_force<'a, V: IntVar + 'a>(v: V, h: &'a (impl Text + ?Sized), flags: u32) -> Opt<'a> {
    opt_countup(b'f', "force", v, h).flags(flags)
}

/// `OPT__SUPER_PREFIX()`.
pub fn opt_super_prefix(v: &impl Slot<OptString>) -> Opt<'_> {
    opt_string(0, "super-prefix", v, "prefix", "prefixed path to initial superproject").flags(PARSE_OPT_HIDDEN)
}

/// `OPT_UYN()`: 1 for yes, 2 for no, unchanged when not given.
pub fn opt_uyn<'a>(s: u8, l: &'a (impl Text + ?Sized), v: &'a Cell<i32>, h: &'a (impl Text + ?Sized)) -> Opt<'a> {
    opt_callback(s, l, "", h, move |_, arg, unset| {
        bug_on_opt_arg(arg);
        v.set(if unset { 2 } else { 1 });
        0
    })
    .flags(PARSE_OPT_NOARG)
}

/// `OPT_STRING_LIST()`: appends; the negated form clears the list.
pub fn opt_string_list<'a, T: 'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: &'a impl Slot<StringList<T>>,
    a: &'a (impl Text + ?Sized),
    h: &'a (impl Text + ?Sized),
) -> Opt<'a> {
    opt_callback(s, l, a, h, move |_, arg, unset| {
        match arg {
            _ if unset => v.modify(&mut |list| list.clear()),
            Some(arg) => v.modify(&mut |list| {
                list.append(arg);
            }),
            None => return -1,
        }
        0
    })
}

/// `OPT_STRVEC()`: like [`opt_string_list`] for a plain vector.
pub fn opt_strvec<'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: &'a impl Slot<Vec<Vec<u8>>>,
    a: &'a (impl Text + ?Sized),
    h: &'a (impl Text + ?Sized),
) -> Opt<'a> {
    opt_callback(s, l, a, h, move |_, arg, unset| {
        match arg {
            _ if unset => v.modify(&mut Vec::clear),
            Some(arg) => v.modify(&mut |list| list.push(arg.to_vec())),
            None => return -1,
        }
        0
    })
}

const NOOP_HELP: &str = "no-op (backward compatibility)";

pub fn opt_noop_noarg<'a>(s: u8, l: &'a (impl Text + ?Sized)) -> Opt<'a> {
    opt_callback(s, l, "", NOOP_HELP, |_, _, _| 0).flags(PARSE_OPT_HIDDEN | PARSE_OPT_NOARG)
}

pub fn opt_noop_arg<'a>(s: u8, l: &'a (impl Text + ?Sized)) -> Opt<'a> {
    opt_callback(s, l, "ignored", NOOP_HELP, |_, _, _| 0).flags(PARSE_OPT_HIDDEN)
}

/// `recreate_opt()`: the command line form of an option.
fn recreate_opt(opt: &Opt<'_>, arg: Option<&[u8]>, unset: bool) -> OptString {
    let value = b(arg.unwrap_or(b""));
    if let Some(l) = opt.long_name {
        let dashes = if unset { "--no-" } else { "--" };
        Some(xstrfmt!("{dashes}{}{}{value}", b(l), if arg.is_some() { "=" } else { "" }))
    } else if opt.short_name != 0 && !unset {
        Some(xstrfmt!("-{}{value}", b(&[opt.short_name])))
    } else {
        None
    }
}

/// `OPT_PASSTHRU()`: stores the option as given; the last one wins.
pub fn opt_passthru<'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: &'a impl Slot<OptString>,
    a: &'a (impl Text + ?Sized),
    h: &'a (impl Text + ?Sized),
    flags: u32,
) -> Opt<'a> {
    opt_callback(s, l, a, h, move |opt, arg, unset| match recreate_opt(opt, arg, unset) {
        Some(text) => {
            v.store(Some(text));
            0
        }
        None => -1,
    })
    .flags(flags)
}

/// `OPT_PASSTHRU_ARGV()`: appends the option as given.
pub fn opt_passthru_argv<'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: &'a impl Slot<Vec<Vec<u8>>>,
    a: &'a (impl Text + ?Sized),
    h: &'a (impl Text + ?Sized),
    flags: u32,
) -> Opt<'a> {
    opt_callback(s, l, a, h, move |opt, arg, unset| match recreate_opt(opt, arg, unset) {
        Some(text) => {
            v.modify(&mut |list| list.push(text.clone()));
            0
        }
        None => -1,
    })
    .flags(flags)
}

/// `parse_opt_tracking_mode()`. `modes` holds BRANCH_TRACK_NEVER, _EXPLICIT
/// and _INHERIT from branch.h.
pub fn parse_opt_tracking_mode<T: Copy>(
    v: &Cell<T>,
    modes: [T; 3],
) -> impl Fn(&Opt<'_>, Option<&[u8]>, bool) -> i32 + '_ {
    move |_, arg, unset| {
        let [never, explicit, inherit] = modes;
        v.set(match arg {
            _ if unset => never,
            None | Some(b"direct") => explicit,
            Some(b"inherit") => inherit,
            _ => return error!("option `{}' expects \"{}\" or \"{}\"", "--track", "direct", "inherit"),
        });
        0
    }
}

/// `_OPT_CONTAINS_OR_WITH()`. `add` is the part of `parse_opt_commits()` that
/// looks up the commit, reports errors, and adds it to the list.
fn opt_contains_or_with<'a>(
    l: &'a str,
    h: &'a (impl Text + ?Sized),
    flags: u32,
    add: impl Fn(&[u8]) -> i32 + 'a,
) -> Opt<'a> {
    opt_callback(0, l, "commit", h, move |_, arg, unset| {
        bug_on_opt_neg(unset);
        arg.map_or(-1, &add)
    })
    .flags(PARSE_OPT_LASTARG_DEFAULT | PARSE_OPT_NONEG | flags)
    .defval("HEAD")
}

fn object_name(arg: Option<&[u8]>, complain: impl FnOnce(&[u8]) -> i32) -> Result<ObjectId, i32> {
    let arg = arg.ok_or(-1)?;
    repo_get_oid(the_repository(), arg).ok_or_else(|| complain(arg))
}

fn commit_name(arg: Option<&[u8]>, unset: bool) -> Result<CommitRef, i32> {
    bug_on_opt_neg(unset);
    let oid = object_name(arg, |arg| error!(raw "malformed object name {}", b(arg)))?;
    lookup_commit_reference(the_repository(), &oid)
        .ok_or_else(|| error!("no such commit {}", b(arg.unwrap_or_default())))
}

fn status(result: Result<(), i32>) -> i32 {
    result.err().unwrap_or(0)
}

/// `parse_opt_commits()`: prepends the commit named by the argument.
pub fn parse_opt_commits(list: &Cell<CommitList>, arg: Option<&[u8]>, unset: bool) -> i32 {
    status(commit_name(arg, unset).map(|c| list_insert(c, list)))
}

pub fn parse_opt_commit(target: &Cell<Option<CommitRef>>, arg: Option<&[u8]>, unset: bool) -> i32 {
    status(commit_name(arg, unset).map(|c| target.set(Some(c))))
}

/// `parse_opt_object_name()`: appends; the negated option clears the list.
pub fn parse_opt_object_name(list: &RefCell<OidArray>, arg: Option<&[u8]>, unset: bool) -> i32 {
    if unset {
        list.borrow_mut().clear();
        return 0;
    }
    let oid = object_name(arg, |arg| error!("malformed object name '{}'", b(arg)));
    status(oid.map(|oid| list.borrow_mut().append(oid)))
}

/// `parse_opt_object_id()`: the negated option stores the null object name.
pub fn parse_opt_object_id(target: &Cell<ObjectId>, arg: Option<&[u8]>, unset: bool) -> i32 {
    if unset {
        target.set(the_repository().hash_algo().null_oid());
        return 0;
    }
    let oid = object_name(arg, |arg| error!("malformed object name '{}'", b(arg)));
    status(oid.map(|oid| target.set(oid)))
}

/// `OPT_CONTAINS()`; `add` calls [`parse_opt_commits`] with the list.
pub fn opt_contains<'a>(h: &'a (impl Text + ?Sized), add: impl Fn(&[u8]) -> i32 + 'a) -> Opt<'a> {
    opt_contains_or_with("contains", h, 0, add)
}

/// `OPT_NO_CONTAINS()`; see [`opt_contains`].
pub fn opt_no_contains<'a>(h: &'a (impl Text + ?Sized), add: impl Fn(&[u8]) -> i32 + 'a) -> Opt<'a> {
    opt_contains_or_with("no-contains", h, 0, add)
}

/// `OPT_WITH()`; see [`opt_contains`].
pub fn opt_with<'a>(h: &'a (impl Text + ?Sized), add: impl Fn(&[u8]) -> i32 + 'a) -> Opt<'a> {
    opt_contains_or_with("with", h, PARSE_OPT_HIDDEN, add)
}

/// `OPT_WITHOUT()`; see [`opt_contains`].
pub fn opt_without<'a>(h: &'a (impl Text + ?Sized), add: impl Fn(&[u8]) -> i32 + 'a) -> Opt<'a> {
    opt_contains_or_with("without", h, PARSE_OPT_HIDDEN, add)
}

/// `OPT_COLUMN()`; `cb` is `parseopt_column_callback()` from column.c.
pub fn opt_column<'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    h: &'a (impl Text + ?Sized),
    cb: impl Fn(&Opt<'_>, Option<&[u8]>, bool) -> i32 + 'a,
) -> Opt<'a> {
    opt_callback(s, l, "style", h, cb).flags(PARSE_OPT_OPTARG)
}

pub fn opt_cleanup(v: &impl Slot<OptString>) -> Opt<'_> {
    opt_string(0, "cleanup", v, "mode", "how to strip spaces and #comments from message")
}

pub fn opt_pathspec_from_file(v: &impl Slot<OptString>) -> Opt<'_> {
    opt_filename(0, "pathspec-from-file", v, "read pathspec from file")
}

pub fn opt_pathspec_file_nul<T: OptInt>(v: &Cell<T>) -> Opt<'_> {
    let help = "with --pathspec-from-file, pathspec elements are separated with NUL character";
    opt_bool(0, "pathspec-file-nul", v, help)
}

pub fn opt_autostash<T: OptInt>(v: &Cell<T>) -> Opt<'_> {
    opt_bool(0, "autostash", v, "automatically stash/stash pop before and after")
}

pub fn opt_diff_unified<T: SignedOptInt>(v: &Cell<T>) -> Opt<'_> {
    opt_integer(b'U', "unified", v, "generate diffs with <n> lines context").flags(PARSE_OPT_NONEG)
}

pub fn opt_diff_interhunk_context<T: SignedOptInt>(v: &Cell<T>) -> Opt<'_> {
    let help = "show context between diff hunks up to the specified number of lines";
    opt_integer(0, "inter-hunk-context", v, help).flags(PARSE_OPT_NONEG)
}

/// `OPT_IPVERSION()`, which expands to two table entries. `ipv4` and `ipv6`
/// are TRANSPORT_FAMILY_IPV4 and TRANSPORT_FAMILY_IPV6.
pub fn opt_ipversion<'a, T: Copy + 'a>(v: &'a Cell<T>, ipv4: T, ipv6: T) -> [Opt<'a>; 2] {
    [
        opt_set(b'4', "ipv4", v, "use IPv4 addresses only", ipv4),
        opt_set(b'6', "ipv6", v, "use IPv6 addresses only", ipv6),
    ]
}

/// `parse_options_concat()`; `parse_options_dup()` is `to_vec()`.
pub fn parse_options_concat<'a>(a: &[Opt<'a>], b: &[Opt<'a>]) -> Vec<Opt<'a>> {
    [a, b].concat()
}
