//! Filtering, sorting and formatting of references. Ported from ref-filter.c.
//!
//! As in C, the atoms that formats and sort keys use are collected in one
//! list for the process, and values are stored by their position in it.

use crate::alloc::CommitRef;
use crate::color::{GIT_COLOR_RESET, GitColorbool, color_parse};
use crate::commit::{
    SAVE_COMMIT_BUFFER, check_commit_signature, clear_commit_marks, clear_commit_marks_many, list_count, list_iter,
    lookup_commit_reference_by_name, lookup_commit_reference_by_name_gently, lookup_commit_reference_gently,
};
use crate::commit_reach::{
    AheadBehindCount, ContainsCache, ahead_behind, commit_contains, get_branch_base_for_tip, tips_reachable_from_bases,
};
use crate::cstdlib::{strcasecmp, strtol, strtol_checked, strtol_i, strtoul_ui, strtoumax};
use crate::ctype::isspace;
use crate::date::{parse_date_format, show_date};
use crate::diff::want_color;
use crate::environment::{DEFAULT_ABBREV, MINIMUM_ABBREV};
use crate::gettext::Translated;
use crate::gpg_interface::{SignatureCheck, TrustLevel, parse_signed_buffer};
use crate::hash::ObjectId;
use crate::hex::hex2chr;
use crate::ident::apply_mailmap_to_header;
use crate::mailmap::Mailmap;
use crate::object::{ObjectType, PARSE_OBJECT_SKIP_HASH_CHECK, PEEL_OBJECT_VERIFY_TAGGED_OBJECT_TYPE, PeelStatus};
use crate::object_name::{repo_find_unique_abbrev, repo_get_oid};
use crate::odb::{
    OBJECT_INFO_LOOKUP_REPLACE, ObjectInfo, WANT_CONTENT, WANT_DELTA_BASE, WANT_DISK_SIZE, WANT_SIZE, WANT_TYPE,
};
use crate::oid_array::OidArray;
use crate::pager::pager_in_use;
use crate::parse::git_parse_maybe_bool;
use crate::parse_options::{Opt, PARSE_OPT_LASTARG_DEFAULT, PARSE_OPT_NONEG, Slot, opt_callback};
use crate::parse_options_cb::{opt_string_list, parse_opt_commits};
use crate::pretty::{TrailerFormat, format_sanitized_subject};
use crate::qsort::merge_sort_by;
use crate::quote::{perl_quote_buf, python_quote_buf, sq_quote_buf, tcl_quote_buf};
use crate::refs::iterator::do_for_each_ref_iterator;
use crate::refs::repo_dwim_ref;
use crate::refs::{
    REF_BAD_NAME, REF_ISBROKEN, REF_ISPACKED, REF_ISSYMREF, REFS_FOR_EACH_INCLUDE_ROOT_REFS, RESOLVE_REF_READING,
    Reference, RefsForEachRefOptions, get_main_ref_store, has_glob_specials, is_pseudo_ref, is_root_ref,
};
use crate::remote::{
    AheadBehindFlags, BranchRef, branch_get, branch_get_push, branch_get_upstream, have_git_dir, pushremote_for_branch,
    remote_for_branch, remote_ref_for_branch, stat_tracking_info,
};
use crate::repository::{Repository, the_repository};
use crate::revision::{ALL_REV_FLAGS, UNINTERESTING};
use crate::run_command::{ChildProcess, pipe_command};
use crate::stdio::stdout;
use crate::strbuf::{rtrim, until_nul};
use crate::string_list::StringList;
use crate::usage::b;
use crate::utf8::{Align, utf8_align};
use crate::versioncmp::versioncmp_configured;
use crate::wildmatch::{WM_CASEFOLD, WM_PATHNAME, wildmatch};
use crate::worktree::get_worktrees;
use crate::wt_status::wt_status_get_state;
use std::cell::{Cell, OnceCell, RefCell};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

pub const FILTER_REFS_TAGS: u32 = 0x0002;
pub const FILTER_REFS_BRANCHES: u32 = 0x0004;
pub const FILTER_REFS_REMOTES: u32 = 0x0008;
pub const FILTER_REFS_OTHERS: u32 = 0x0010;
pub const FILTER_REFS_REGULAR: u32 = FILTER_REFS_TAGS | FILTER_REFS_BRANCHES | FILTER_REFS_REMOTES | FILTER_REFS_OTHERS;
pub const FILTER_REFS_DETACHED_HEAD: u32 = 0x0020;
pub const FILTER_REFS_PSEUDOREFS: u32 = 0x0040;
pub const FILTER_REFS_ROOT_REFS: u32 = 0x0080;
pub const FILTER_REFS_KIND_MASK: u32 =
    FILTER_REFS_REGULAR | FILTER_REFS_DETACHED_HEAD | FILTER_REFS_PSEUDOREFS | FILTER_REFS_ROOT_REFS;

pub const REF_SORTING_REVERSE: u32 = 1 << 0;
pub const REF_SORTING_ICASE: u32 = 1 << 1;
pub const REF_SORTING_VERSION: u32 = 1 << 2;
pub const REF_SORTING_DETACHED_HEAD_FIRST: u32 = 1 << 3;

/// Quoting styles
pub const QUOTE_NONE: i32 = 0;
pub const QUOTE_SHELL: i32 = 1;
pub const QUOTE_PERL: i32 = 2;
pub const QUOTE_PYTHON: i32 = 4;
pub const QUOTE_TCL: i32 = 8;

pub struct RefArrayItem {
    pub refname: Vec<u8>,
    pub objectname: ObjectId,
    pub peeled_oid: Option<ObjectId>,
    pub flag: u32,
    pub kind: u32,
    pub symref: RefCell<Option<Vec<u8>>>,
    pub commit: Option<CommitRef>,
    value: OnceCell<Vec<AtomValue>>,
    /// Ahead and behind, for each such atom. `None` if this is not a commit.
    counts: Option<Vec<(u32, u32)>>,
    is_base: Option<Vec<Option<Vec<u8>>>>,
}

#[derive(Default)]
pub struct RefArray {
    pub items: Vec<RefArrayItem>,
}

#[derive(Default)]
pub struct RefFilter {
    pub name_patterns: Vec<Vec<u8>>,
    pub start_after: Option<Vec<u8>>,
    pub exclude: Vec<Vec<u8>>,
    pub forked: Vec<Vec<u8>>,
    pub points_at: OidArray,
    pub with_commit: Vec<CommitRef>,
    pub no_commit: Vec<CommitRef>,
    pub reachable_from: Vec<CommitRef>,
    pub unreachable_from: Vec<CommitRef>,

    pub with_commit_tag_algo: bool,
    pub match_as_path: bool,
    pub ignore_case: bool,
    pub detached: bool,
    pub kind: u32,
    pub lines: u32,
    pub abbrev: i32,
    pub verbose: i32,

    contains_cache: ContainsCache,
    no_contains_cache: ContainsCache,
}

pub struct RefFormat {
    /// Set these to define the format; make sure you call
    /// verify_ref_format() afterwards to finalize.
    pub format: Vec<u8>,
    pub quote_style: i32,
    pub use_color: GitColorbool,

    /// Set by verify_ref_format()
    pub need_color_reset_at_eol: bool,

    /// 0 is unlimited
    pub max_count: i32,
    pub omit_empty: bool,
}

impl Default for RefFormat {
    fn default() -> RefFormat {
        RefFormat {
            format: Vec::new(),
            quote_style: QUOTE_NONE,
            use_color: GitColorbool::Unknown,
            need_color_reset_at_eol: false,
            max_count: 0,
            omit_empty: false,
        }
    }
}

/// One sort key. The first one of a list is the most significant.
#[derive(Clone, Copy)]
pub struct RefSorting {
    atom: usize,
    pub sort_flags: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CmpType {
    Str,
    Ulong,
    Time,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CmpStatus {
    Equal,
    Unequal,
    None,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum InfoSource {
    None,
    Obj,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AtomType {
    Refname,
    ObjectType,
    ObjectSize,
    ObjectName,
    DeltaBase,
    Tree,
    Parent,
    NumParent,
    Object,
    Type,
    Tag,
    Author,
    AuthorName,
    AuthorEmail,
    AuthorDate,
    Committer,
    CommitterName,
    CommitterEmail,
    CommitterDate,
    Tagger,
    TaggerName,
    TaggerEmail,
    TaggerDate,
    Creator,
    CreatorDate,
    Describe,
    Subject,
    Body,
    Trailers,
    Contents,
    Signature,
    Raw,
    Upstream,
    Push,
    Symref,
    Flag,
    Head,
    Color,
    WorktreePath,
    Align,
    End,
    If,
    Then,
    Else,
    Rest,
    AheadBehind,
    IsBase,
}

#[derive(Clone, Copy, Default)]
enum RefnameAtom {
    #[default]
    Normal,
    Short,
    Lstrip(i32),
    Rstrip(i32),
}

#[derive(Clone, Copy, Default)]
enum RemoteRefOption {
    #[default]
    Ref,
    Track,
    TrackShort,
    RemoteName,
    RemoteRef,
}

#[derive(Clone, Copy, Default)]
struct RemoteRefAtom {
    option: RemoteRefOption,
    refname: RefnameAtom,
    nobracket: bool,
    push: bool,
    push_remote: bool,
}

enum ContentsOption {
    Bare,
    Body,
    BodyDep,
    Length,
    Lines(u32),
    Sig,
    Sub,
    SubSanitize,
    Trailers(TrailerFormat),
}

#[derive(Clone, Copy)]
enum OidOption {
    Full,
    Short,
    Length(u32),
}

const EO_TRIM: u32 = 1 << 0;
const EO_LOCALPART: u32 = 1 << 1;
const EO_MAILMAP: u32 = 1 << 2;

#[derive(Clone, Copy)]
enum SignatureOption {
    Bare,
    Grade,
    Signer,
    Key,
    Fingerprint,
    PriKeyFp,
    TrustLevel,
}

/// The arguments of an atom: the union in `struct used_atom`.
enum AtomArg {
    None,
    Color(Vec<u8>),
    Align(Align, u32),
    RemoteRef(RemoteRefAtom),
    Contents(ContentsOption),
    Raw { size: bool },
    If(CmpStatus, Vec<u8>),
    Oid(OidOption),
    ObjectSize { disk: bool },
    Name { mailmap: bool },
    Email(u32),
    Signature(SignatureOption),
    Base(Vec<u8>, CommitRef),
    Describe(Vec<Vec<u8>>),
    Refname(RefnameAtom),
    Head(Option<Vec<u8>>),
}

/// An atom is a valid field atom listed below, possibly prefixed with
/// a "*" to denote deref_tag().
struct UsedAtom {
    atom_type: AtomType,
    /// Including the arguments and the "*".
    name: Vec<u8>,
    cmp_type: Cell<CmpType>,
    source: InfoSource,
    arg: AtomArg,
}

impl UsedAtom {
    fn deref(&self) -> bool {
        self.name.first() == Some(&b'*')
    }

    /// The name and arguments without the "*".
    fn bare_name(&self) -> &[u8] {
        self.name.strip_prefix(b"*").unwrap_or(&self.name)
    }
}

/// The file-scope variables of ref-filter.c.
#[derive(Default)]
struct State {
    used_atom: RefCell<Vec<Rc<UsedAtom>>>,
    need_tagged: Cell<bool>,
    need_symref: Cell<bool>,
    /// What to ask about the object, and about the object that a tag points to.
    want: Cell<u32>,
    want_deref: Cell<u32>,
    worktrees: OnceCell<HashMap<Vec<u8>, Vec<u8>>>,
    mailmap: OnceCell<Mailmap>,
}

thread_local! {
    static STATE: State = State::default();
}

fn used_atoms() -> Vec<Rc<UsedAtom>> {
    STATE.with(|state| state.used_atom.borrow().clone())
}

type ParseResult<T> = Result<T, Vec<u8>>;

fn upto_colon(name: &[u8]) -> &[u8] {
    name.split(|&c| c == b':').next().unwrap_or_default()
}

fn no_arg<T>(name: &[u8]) -> ParseResult<T> {
    Err(xstrfmt!(_("%({}) does not take arguments"), b(upto_colon(name))))
}

fn bad_arg<T>(name: &[u8], arg: &[u8]) -> ParseResult<T> {
    Err(xstrfmt!(_("unrecognized %({}) argument: {}"), b(upto_colon(name)), b(arg)))
}

/// Parse option of name "candidate" in the option string "to_parse" of
/// the form
///
/// "candidate1[=val1],candidate2[=val2],candidate3[=val3],..."
///
/// The inner value is `None` if there is no "=". On success the option is
/// removed from `to_parse`.
fn match_atom_arg_value<'a>(to_parse: &mut &'a [u8], candidate: &str) -> Option<Option<&'a [u8]>> {
    let rest = to_parse.strip_prefix(candidate.as_bytes())?;
    let (value, rest) = match rest.strip_prefix(b"=") {
        Some(value) => {
            let len = value.iter().position(|&c| c == b',').unwrap_or(value.len());
            (Some(&value[..len]), &value[len..])
        }
        None => (None, rest),
    };
    if !matches!(rest.first(), None | Some(b',')) {
        return None; // key begins with "candidate" but has more chars
    }
    *to_parse = rest.strip_prefix(b",").unwrap_or(rest);
    Some(value)
}

fn match_atom_bool_arg(to_parse: &mut &[u8], candidate: &str) -> Option<bool> {
    let mut end = *to_parse;
    let value = match match_atom_arg_value(&mut end, candidate)? {
        None => true,
        Some(value) => git_parse_maybe_bool(Some(value))?,
    };
    *to_parse = end;
    Some(value)
}

fn parse_refname_atom(arg: Option<&[u8]>, name: &[u8]) -> ParseResult<RefnameAtom> {
    let Some(arg) = arg else { return Ok(RefnameAtom::Normal) };
    if arg == b"short" {
        return Ok(RefnameAtom::Short);
    }
    if let Some(arg) = arg.strip_prefix(b"lstrip=").or_else(|| arg.strip_prefix(b"strip=")) {
        return strtol_i(arg)
            .map(RefnameAtom::Lstrip)
            .ok_or_else(|| xstrfmt!(_("Integer value expected refname:lstrip={}"), b(arg)));
    }
    if let Some(arg) = arg.strip_prefix(b"rstrip=") {
        return strtol_i(arg)
            .map(RefnameAtom::Rstrip)
            .ok_or_else(|| xstrfmt!(_("Integer value expected refname:rstrip={}"), b(arg)));
    }
    bad_arg(name, arg)
}

fn parse_remote_ref_atom(arg: Option<&[u8]>, name: &[u8]) -> ParseResult<RemoteRefAtom> {
    let mut atom = RemoteRefAtom { push: upto_colon(name) == b"push", ..RemoteRefAtom::default() };
    let Some(arg) = arg else { return Ok(atom) };
    for s in arg.split(|&c| c == b',') {
        match s {
            b"track" => atom.option = RemoteRefOption::Track,
            b"trackshort" => atom.option = RemoteRefOption::TrackShort,
            b"nobracket" => atom.nobracket = true,
            b"remotename" => {
                atom.option = RemoteRefOption::RemoteName;
                atom.push_remote = true;
            }
            b"remoteref" => {
                atom.option = RemoteRefOption::RemoteRef;
                atom.push_remote = true;
            }
            _ => {
                atom.option = RemoteRefOption::Ref;
                atom.refname = parse_refname_atom(Some(arg), name)?;
            }
        }
    }
    Ok(atom)
}

fn parse_signature_option(arg: Option<&[u8]>) -> Option<SignatureOption> {
    Some(match arg {
        None => SignatureOption::Bare,
        Some(b"signer") => SignatureOption::Signer,
        Some(b"grade") => SignatureOption::Grade,
        Some(b"key") => SignatureOption::Key,
        Some(b"fingerprint") => SignatureOption::Fingerprint,
        Some(b"primarykeyfingerprint") => SignatureOption::PriKeyFp,
        Some(b"trustlevel") => SignatureOption::TrustLevel,
        _ => return None,
    })
}

fn parse_trailers_atom(arg: Option<&[u8]>) -> ParseResult<ContentsOption> {
    let mut trailers = TrailerFormat::default();
    trailers.opts.no_divider = true;
    if let Some(arg) = arg {
        let argbuf = [arg, b")"].concat();
        trailers.parse_options(&mut &argbuf[..]).map_err(|invalid_arg| match invalid_arg {
            None => tr!("expected %(trailers:key=<value>)").0,
            Some(arg) => xstrfmt!(_("unknown %(trailers) argument: {}"), b(&arg)),
        })?;
    }
    Ok(ContentsOption::Trailers(trailers))
}

fn parse_contents_atom(arg: Option<&[u8]>) -> ParseResult<ContentsOption> {
    Ok(match arg {
        None => ContentsOption::Bare,
        Some(b"body") => ContentsOption::Body,
        Some(b"size") => ContentsOption::Length,
        Some(b"signature") => ContentsOption::Sig,
        Some(b"subject") => ContentsOption::Sub,
        Some(b"trailers") => parse_trailers_atom(None)?,
        Some(arg) => {
            if let Some(arg) = arg.strip_prefix(b"trailers:") {
                parse_trailers_atom(Some(arg))?
            } else if let Some(arg) = arg.strip_prefix(b"lines=") {
                let lines = strtoul_ui(arg);
                ContentsOption::Lines(
                    lines.ok_or_else(|| xstrfmt!(_("positive value expected contents:lines={}"), b(arg)))?,
                )
            } else {
                return bad_arg(b"contents", arg);
            }
        }
    })
}

fn parse_describe_option(args: &mut Vec<Vec<u8>>, arg: &mut &[u8]) -> ParseResult<bool> {
    if let Some(tags) = match_atom_bool_arg(arg, "tags") {
        args.push(if tags { b"--tags".to_vec() } else { b"--no-tags".to_vec() });
        return Ok(true);
    }

    let whole = *arg;
    if let Some(value) = match_atom_arg_value(arg, "abbrev") {
        let Some(value) = value.filter(|value| !value.is_empty()) else {
            return Err(tr!("argument expected for {}", "describe:abbrev").0);
        };
        // Upstream shows everything after the "=".
        let shown = &whole[b"abbrev=".len()..];
        let (abbrev, used) = strtol(shown);
        if abbrev < 0 {
            return Err(xstrfmt!(_("positive value expected {}={}"), "describe:abbrev", b(shown)));
        }
        if used != value.len() {
            return Err(xstrfmt!(_("cannot fully parse {}={}"), "describe:abbrev", b(shown)));
        }
        args.push([b"--abbrev=", value].concat());
        return Ok(true);
    }

    for name in ["match", "exclude"] {
        if let Some(value) = match_atom_arg_value(arg, name) {
            let Some(value) = value.filter(|value| !value.is_empty()) else {
                return Err(xstrfmt!(_("value expected {}="), format_args!("describe:{}", name)));
            };
            args.push([b"--", name.as_bytes(), b"=", value].concat());
            return Ok(true);
        }
    }
    Ok(false)
}

fn parse_describe_atom(arg: Option<&[u8]>) -> ParseResult<Vec<Vec<u8>>> {
    let mut args = Vec::new();
    let mut arg = arg.unwrap_or_default();
    while !arg.is_empty() {
        let bad = arg;
        if !parse_describe_option(&mut args, &mut arg)? {
            return bad_arg(b"describe", bad);
        }
    }
    Ok(args)
}

fn parse_oid_atom(arg: Option<&[u8]>, name: &[u8]) -> ParseResult<OidOption> {
    match arg {
        None => Ok(OidOption::Full),
        Some(b"short") => Ok(OidOption::Short),
        Some(arg) => {
            let Some(length) = arg.strip_prefix(b"short=") else { return bad_arg(name, arg) };
            match strtoul_ui(length) {
                None | Some(0) => Err(xstrfmt!(_("positive value expected '{}' in %({})"), b(length), b(name))),
                Some(length) => Ok(OidOption::Length(length.max(MINIMUM_ABBREV.get() as u32))),
            }
        }
    }
}

fn parse_person_email_atom(arg: Option<&[u8]>, name: &[u8]) -> ParseResult<u32> {
    let Some(mut arg) = arg else { return Ok(0) };
    let mut option = 0;
    loop {
        let known = [("trim", EO_TRIM), ("localpart", EO_LOCALPART), ("mailmap", EO_MAILMAP)];
        let found = known.iter().find_map(|(s, opt)| Some((arg.strip_prefix(s.as_bytes())?, *opt)));
        let Some((rest, opt)) = found else { return bad_arg(name, arg) };
        option |= opt;
        match rest {
            [] => return Ok(option),
            [b',', rest @ ..] => arg = rest,
            _ => return bad_arg(name, rest),
        }
    }
}

fn parse_align_position(s: &[u8]) -> Option<Align> {
    match s {
        b"right" => Some(Align::Right),
        b"middle" => Some(Align::Middle),
        b"left" => Some(Align::Left),
        _ => None,
    }
}

fn parse_align_atom(arg: Option<&[u8]>) -> ParseResult<AtomArg> {
    let Some(arg) = arg else { return Err(tr!("expected format: %(align:<width>,<position>)").0) };
    let mut position = Align::Left;
    let mut width = u32::MAX;
    for s in arg.split(|&c| c == b',') {
        if let Some(s) = s.strip_prefix(b"position=") {
            position = parse_align_position(s).ok_or_else(|| xstrfmt!(_("unrecognized position:{}"), b(s)))?;
        } else if let Some(s) = s.strip_prefix(b"width=") {
            width = strtoul_ui(s).ok_or_else(|| xstrfmt!(_("unrecognized width:{}"), b(s)))?;
        } else if let Some(value) = strtoul_ui(s) {
            width = value;
        } else if let Some(value) = parse_align_position(s) {
            position = value;
        } else {
            return Err(xstrfmt!(_("unrecognized %({}) argument: {}"), "align", b(s)));
        }
    }
    if width == u32::MAX {
        return Err(tr!("positive width expected with the %(align) atom").0);
    }
    Ok(AtomArg::Align(position, width))
}

fn parse_base_atom(arg: Option<&[u8]>, expected: impl FnOnce() -> Translated) -> ParseResult<AtomArg> {
    let Some(arg) = arg else { return Err(expected().0) };
    let Some(commit) = lookup_commit_reference_by_name(arg) else { die!("failed to find '{}'", b(arg)) };
    Ok(AtomArg::Base(arg.to_vec(), commit))
}

/// `valid_atom`, without the parsers.
///
/// Please update $__git_ref_fieldlist in git-completion.bash
/// when you add new atoms
const VALID_ATOMS: [(&str, AtomType, InfoSource, CmpType); 47] = {
    use {AtomType as T, CmpType as C, InfoSource as S};
    [
        ("refname", T::Refname, S::None, C::Str),
        ("objecttype", T::ObjectType, S::Other, C::Str),
        ("objectsize", T::ObjectSize, S::Other, C::Ulong),
        ("objectname", T::ObjectName, S::Other, C::Str),
        ("deltabase", T::DeltaBase, S::Other, C::Str),
        ("tree", T::Tree, S::Obj, C::Str),
        ("parent", T::Parent, S::Obj, C::Str),
        ("numparent", T::NumParent, S::Obj, C::Ulong),
        ("object", T::Object, S::Obj, C::Str),
        ("type", T::Type, S::Obj, C::Str),
        ("tag", T::Tag, S::Obj, C::Str),
        ("author", T::Author, S::Obj, C::Str),
        ("authorname", T::AuthorName, S::Obj, C::Str),
        ("authoremail", T::AuthorEmail, S::Obj, C::Str),
        ("authordate", T::AuthorDate, S::Obj, C::Time),
        ("committer", T::Committer, S::Obj, C::Str),
        ("committername", T::CommitterName, S::Obj, C::Str),
        ("committeremail", T::CommitterEmail, S::Obj, C::Str),
        ("committerdate", T::CommitterDate, S::Obj, C::Time),
        ("tagger", T::Tagger, S::Obj, C::Str),
        ("taggername", T::TaggerName, S::Obj, C::Str),
        ("taggeremail", T::TaggerEmail, S::Obj, C::Str),
        ("taggerdate", T::TaggerDate, S::Obj, C::Time),
        ("creator", T::Creator, S::Obj, C::Str),
        ("creatordate", T::CreatorDate, S::Obj, C::Time),
        ("describe", T::Describe, S::Obj, C::Str),
        ("subject", T::Subject, S::Obj, C::Str),
        ("body", T::Body, S::Obj, C::Str),
        ("trailers", T::Trailers, S::Obj, C::Str),
        ("contents", T::Contents, S::Obj, C::Str),
        ("signature", T::Signature, S::Obj, C::Str),
        ("raw", T::Raw, S::Obj, C::Str),
        ("upstream", T::Upstream, S::None, C::Str),
        ("push", T::Push, S::None, C::Str),
        ("symref", T::Symref, S::None, C::Str),
        ("flag", T::Flag, S::None, C::Str),
        ("HEAD", T::Head, S::None, C::Str),
        ("color", T::Color, S::None, C::Str),
        ("worktreepath", T::WorktreePath, S::None, C::Str),
        ("align", T::Align, S::None, C::Str),
        ("end", T::End, S::None, C::Str),
        ("if", T::If, S::None, C::Str),
        ("then", T::Then, S::None, C::Str),
        ("else", T::Else, S::None, C::Str),
        ("rest", T::Rest, S::None, C::Str),
        ("ahead-behind", T::AheadBehind, S::Other, C::Str),
        ("is-base", T::IsBase, S::Other, C::Str),
    ]
};

/// The parsers in `valid_atom`. `wants` gets what must be asked about the object.
fn parse_atom_arg(
    use_color: GitColorbool,
    atom_type: AtomType,
    name: &[u8],
    arg: Option<&[u8]>,
    wants: &mut u32,
) -> ParseResult<AtomArg> {
    let contents = |option| Ok(AtomArg::Contents(option));
    match atom_type {
        AtomType::Refname | AtomType::Symref => parse_refname_atom(arg, name).map(AtomArg::Refname),
        AtomType::ObjectType => {
            if arg.is_some() {
                return no_arg(b"objecttype");
            }
            *wants |= WANT_TYPE;
            Ok(AtomArg::None)
        }
        AtomType::ObjectSize => {
            let disk = match arg {
                None => false,
                Some(b"disk") => true,
                Some(arg) => return bad_arg(b"objectsize", arg),
            };
            *wants |= if disk { WANT_DISK_SIZE } else { WANT_SIZE };
            Ok(AtomArg::ObjectSize { disk })
        }
        AtomType::DeltaBase => {
            if arg.is_some() {
                return no_arg(b"deltabase");
            }
            *wants |= WANT_DELTA_BASE;
            Ok(AtomArg::None)
        }
        AtomType::ObjectName | AtomType::Tree | AtomType::Parent => parse_oid_atom(arg, name).map(AtomArg::Oid),
        AtomType::AuthorName | AtomType::CommitterName | AtomType::TaggerName => match arg {
            None => Ok(AtomArg::Name { mailmap: false }),
            Some(b"mailmap") => Ok(AtomArg::Name { mailmap: true }),
            Some(arg) => bad_arg(name, arg),
        },
        AtomType::AuthorEmail | AtomType::CommitterEmail | AtomType::TaggerEmail => {
            parse_person_email_atom(arg, name).map(AtomArg::Email)
        }
        AtomType::Describe => parse_describe_atom(arg).map(AtomArg::Describe),
        AtomType::Subject => match arg {
            None => contents(ContentsOption::Sub),
            Some(b"sanitize") => contents(ContentsOption::SubSanitize),
            Some(arg) => bad_arg(b"subject", arg),
        },
        AtomType::Body => match arg {
            None => contents(ContentsOption::BodyDep),
            Some(_) => no_arg(b"body"),
        },
        AtomType::Trailers => contents(parse_trailers_atom(arg)?),
        AtomType::Contents => contents(parse_contents_atom(arg)?),
        AtomType::Signature => match parse_signature_option(arg) {
            Some(option) => Ok(AtomArg::Signature(option)),
            None => bad_arg(b"signature", arg.unwrap_or_default()),
        },
        AtomType::Raw => match arg {
            None => Ok(AtomArg::Raw { size: false }),
            Some(b"size") => Ok(AtomArg::Raw { size: true }),
            Some(arg) => bad_arg(b"raw", arg),
        },
        AtomType::Upstream | AtomType::Push => parse_remote_ref_atom(arg, name).map(AtomArg::RemoteRef),
        AtomType::Head => {
            if arg.is_some() {
                return no_arg(b"HEAD");
            }
            let head = get_main_ref_store(the_repository()).resolve_ref_unsafe(b"HEAD", RESOLVE_REF_READING);
            Ok(AtomArg::Head(head.ok().map(|head| head.name)))
        }
        AtomType::Color => {
            let Some(value) = arg else { return Err(tr!("expected format: %(color:<color>)").0) };
            let Some(color) = color_parse(value) else {
                return Err(xstrfmt!(_("unrecognized color: %(color:{})"), b(value)));
            };
            // We check this after we've parsed the color, which lets us complain
            // about syntactically bogus color names even if they won't be used.
            Ok(AtomArg::Color(if want_color(use_color) { color } else { Vec::new() }))
        }
        AtomType::Align => parse_align_atom(arg),
        AtomType::If => match arg {
            None => Ok(AtomArg::If(CmpStatus::None, Vec::new())),
            Some(arg) => {
                if let Some(s) = arg.strip_prefix(b"equals=") {
                    Ok(AtomArg::If(CmpStatus::Equal, s.to_vec()))
                } else if let Some(s) = arg.strip_prefix(b"notequals=") {
                    Ok(AtomArg::If(CmpStatus::Unequal, s.to_vec()))
                } else {
                    bad_arg(b"if", arg)
                }
            }
        },
        AtomType::Rest => match arg {
            None => Ok(AtomArg::None),
            Some(_) => no_arg(b"rest"),
        },
        AtomType::AheadBehind => parse_base_atom(arg, || tr!("expected format: %(ahead-behind:<committish>)")),
        AtomType::IsBase => parse_base_atom(arg, || tr!("expected format: %(is-base:<committish>)")),
        _ => Ok(AtomArg::None),
    }
}

/// Used to parse format string and sort specifiers. Returns the position in
/// the list of used atoms.
fn parse_ref_filter_atom(use_color: GitColorbool, atom: &[u8]) -> ParseResult<usize> {
    let sp = atom.strip_prefix(b"*").unwrap_or(atom);
    if sp.is_empty() {
        return Err(xstrfmt!(_("malformed field name: {}"), b(atom)));
    }

    // Do we have the atom already used elsewhere?
    let used = STATE.with(|state| state.used_atom.borrow().iter().position(|used| used.name == atom));
    if let Some(used) = used {
        return Ok(used);
    }

    // If the atom name has a colon, strip it and everything after
    // it off - it specifies the format for this entry, and
    // shouldn't be used for checking against the valid_atom
    // table.
    let base = upto_colon(sp);
    let Some(&(_, atom_type, source, cmp_type)) = VALID_ATOMS.iter().find(|(name, ..)| name.as_bytes() == base) else {
        return Err(xstrfmt!(_("unknown field name: {}"), b(atom)));
    };
    if source != InfoSource::None && !have_git_dir() {
        return Err(xstrfmt!(_("not a git repository, but the field '{}' requires access to object data"), b(atom)));
    }

    // Treat empty sub-arguments list as NULL (i.e.,
    // "%(atom:)" is equivalent to "%(atom)").
    let arg = sp.get(base.len() + 1..).filter(|arg| !arg.is_empty());
    let mut wants = if source == InfoSource::Obj { WANT_CONTENT } else { 0 };
    let parsed = parse_atom_arg(use_color, atom_type, atom, arg, &mut wants)?;
    let is_number = matches!(parsed, AtomArg::Raw { size: true } | AtomArg::Contents(ContentsOption::Length));
    let used = UsedAtom {
        atom_type,
        name: atom.to_vec(),
        cmp_type: Cell::new(if is_number { CmpType::Ulong } else { cmp_type }),
        source,
        arg: parsed,
    };
    STATE.with(|state| {
        let want = if used.deref() { &state.want_deref } else { &state.want };
        want.set(want.get() | wants);
        if used.deref() {
            state.need_tagged.set(true);
        }
        if atom_type == AtomType::Symref {
            state.need_symref.set(true);
        }
        let mut used_atom = state.used_atom.borrow_mut();
        used_atom.push(Rc::new(used));
        Ok(used_atom.len() - 1)
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Handler {
    #[default]
    Append,
    Align,
    End,
    If,
    Then,
    Else,
}

#[derive(Default)]
struct AtomValue {
    /// `None` until it is known.
    s: Option<Vec<u8>>,
    handler: Handler,
    /// used for sorting when not FIELD_STR
    value: u64,
}

impl AtomValue {
    fn set(&mut self, s: impl AsRef<[u8]>) {
        self.s = Some(s.as_ref().to_vec());
    }

    fn set_number(&mut self, value: u64) {
        self.value = value;
        self.set(value.to_string());
    }

    fn s(&self) -> &[u8] {
        self.s.as_deref().unwrap_or_default()
    }
}

struct IfThenElse {
    cmp_status: CmpStatus,
    str: Vec<u8>,
    then_atom_seen: bool,
    else_atom_seen: bool,
    condition_satisfied: bool,
}

enum AtEnd {
    None,
    Align(Align, u32),
    If(Rc<RefCell<IfThenElse>>),
}

struct RefFormattingElement {
    output: Vec<u8>,
    at_end: AtEnd,
}

/// `struct ref_formatting_state`
struct RefFormatting {
    quote_style: i32,
    stack: Vec<RefFormattingElement>,
}

fn quote_formatting(s: &mut Vec<u8>, str: &[u8], quote_style: i32) {
    match quote_style {
        QUOTE_SHELL => sq_quote_buf(s, until_nul(str)),
        QUOTE_PERL => perl_quote_buf(s, str),
        QUOTE_PYTHON => python_quote_buf(s, until_nul(str)),
        QUOTE_TCL => tcl_quote_buf(s, until_nul(str)),
        _ => s.extend_from_slice(str),
    }
}

impl RefFormatting {
    fn new(quote_style: i32) -> RefFormatting {
        let mut state = RefFormatting { quote_style, stack: Vec::new() };
        state.push(AtEnd::None);
        state
    }

    fn push(&mut self, at_end: AtEnd) {
        self.stack.push(RefFormattingElement { output: Vec::new(), at_end });
    }

    fn top(&mut self) -> &mut RefFormattingElement {
        self.stack.last_mut().unwrap_or_else(|| BUG!("empty formatting stack"))
    }

    fn pop(&mut self) {
        if let Some(current) = self.stack.pop()
            && let Some(prev) = self.stack.last_mut()
        {
            prev.output.extend_from_slice(&current.output);
        }
    }

    fn append(&mut self, s: &[u8]) {
        // Quote formatting is only done when the stack has a single
        // element. Otherwise quote formatting is done on the
        // element's entire output strbuf when the %(end) atom is
        // encountered.
        let quote_style = if self.stack.len() == 1 { self.quote_style } else { QUOTE_NONE };
        quote_formatting(&mut self.top().output, s, quote_style);
    }

    fn append_literal(&mut self, mut cp: &[u8]) {
        let output = &mut self.top().output;
        while let [c, rest @ ..] = cp {
            if *c == b'%' {
                if rest.first() == Some(&b'%') {
                    output.push(b'%');
                    cp = &rest[1..];
                    continue;
                }
                if rest.len() >= 2
                    && let Some(ch) = hex2chr(rest)
                {
                    output.push(ch);
                    cp = &rest[2..];
                    continue;
                }
            }
            output.push(*c);
            cp = rest;
        }
    }

    fn if_then_else(&mut self) -> Option<Rc<RefCell<IfThenElse>>> {
        match &self.top().at_end {
            AtEnd::If(data) => Some(data.clone()),
            _ => None,
        }
    }

    fn end_if_then_else(&mut self, data: &IfThenElse) {
        if !data.then_atom_seen {
            die!("format: %({}) atom used without a %({}) atom", "if", "then");
        }
        if data.else_atom_seen {
            // There is an %(else) atom: we need to drop one state from the
            // stack, either the %(else) branch if the condition is satisfied, or
            // the %(then) branch if it isn't.
            let else_branch = std::mem::take(&mut self.top().output);
            self.pop();
            if !data.condition_satisfied {
                self.top().output = else_branch;
            }
        } else if !data.condition_satisfied {
            // No %(else) atom: just drop the %(then) branch if the
            // condition is not satisfied.
            self.top().output.clear();
        }
    }

    fn handle(&mut self, atom: &UsedAtom, value: &AtomValue) -> ParseResult<()> {
        let without =
            |atom: &str, other: &str| Err(xstrfmt!(_("format: %({}) atom used without a %({}) atom"), atom, other));
        match value.handler {
            Handler::Append => self.append(value.s()),
            Handler::Align => {
                let AtomArg::Align(position, width) = atom.arg else { BUG!("align atom without its arguments") };
                self.push(AtEnd::Align(position, width));
            }
            Handler::If => {
                let AtomArg::If(cmp_status, str) = &atom.arg else { BUG!("if atom without its arguments") };
                self.push(AtEnd::If(Rc::new(RefCell::new(IfThenElse {
                    cmp_status: *cmp_status,
                    str: str.clone(),
                    then_atom_seen: false,
                    else_atom_seen: false,
                    condition_satisfied: false,
                }))));
            }
            Handler::Then => {
                let Some(data) = self.if_then_else() else { return without("then", "if") };
                let mut data = data.borrow_mut();
                if data.then_atom_seen {
                    return Err(tr!("format: %(then) atom used more than once").0);
                }
                if data.else_atom_seen {
                    return Err(tr!("format: %(then) atom used after %(else)").0);
                }
                data.then_atom_seen = true;
                // If the 'equals' or 'notequals' attribute is used then
                // perform the required comparison. If not, only non-empty
                // strings satisfy the 'if' condition.
                let output = std::mem::take(&mut self.top().output);
                data.condition_satisfied = match data.cmp_status {
                    CmpStatus::Equal => data.str == output,
                    CmpStatus::Unequal => data.str != output,
                    CmpStatus::None => output.iter().any(|&c| !isspace(c)),
                };
            }
            Handler::Else => {
                let Some(data) = self.if_then_else() else { return without("else", "if") };
                if !data.borrow().then_atom_seen {
                    return without("else", "then");
                }
                if data
                    .replace_with(|data| IfThenElse { else_atom_seen: true, str: data.str.clone(), ..*data })
                    .else_atom_seen
                {
                    return Err(tr!("format: %(else) atom used more than once").0);
                }
                self.push(AtEnd::If(data));
            }
            Handler::End => {
                match std::mem::replace(&mut self.top().at_end, AtEnd::None) {
                    AtEnd::None => {
                        return Err(tr!("format: %(end) atom used without corresponding atom").0);
                    }
                    AtEnd::Align(position, width) => {
                        let mut s = Vec::new();
                        utf8_align(&mut s, position, width, until_nul(&self.top().output));
                        self.top().output = s;
                    }
                    AtEnd::If(data) => self.end_if_then_else(&data.borrow()),
                }

                // Perform quote formatting when the stack element is that of
                // a supporting atom. If nested then perform quote formatting
                // only on the topmost supporting atom.
                if self.stack.len() == 2 {
                    let mut s = Vec::new();
                    quote_formatting(&mut s, &self.stack[1].output, self.quote_style);
                    self.stack[1].output = s;
                }
                self.pop();
            }
        }
        Ok(())
    }
}

/// In a format string, find the next occurrence of %(atom).
fn find_next(format: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < format.len() {
        if format[i] == b'%' {
            // %( is the start of an atom;
            // %% is a quoted per-cent.
            match format.get(i + 1) {
                Some(b'(') => return Some(i),
                Some(b'%') => i += 1, // skip over two %
                _ => {}               // otherwise this is a singleton, literal %
            }
        }
        i += 1;
    }
    None
}

/// Make sure the format string is well formed, and parse out
/// the used atoms.
pub fn verify_ref_format(format: &mut RefFormat) -> i32 {
    format.need_color_reset_at_eol = false;
    let mut cp = &format.format[..];
    while let Some(start) = find_next(cp) {
        let sp = &cp[start..];
        let Some(ep) = sp.iter().position(|&c| c == b')') else {
            return error!("malformed format string {}", b(sp));
        };
        // sp points at "%(" and ep points at the closing ")"
        let name = &sp[2..ep];
        let at = parse_ref_filter_atom(format.use_color, name).unwrap_or_else(|err| die!("{}", b(&err)));
        let atom = used_atoms()[at].clone();
        if atom.atom_type == AtomType::Rest {
            die!("this command reject atom %({})", b(name));
        }

        if matches!(format.quote_style, QUOTE_PYTHON | QUOTE_SHELL | QUOTE_TCL)
            && matches!(atom.arg, AtomArg::Raw { size: false })
        {
            die!("--format={} cannot be used with --python, --shell, --tcl", b(name));
        }
        cp = &sp[ep + 1..];

        if let Some(color) = atom.name.strip_prefix(b"color:") {
            format.need_color_reset_at_eol = color != b"reset";
        }
    }
    if format.need_color_reset_at_eol && !want_color(format.use_color) {
        format.need_color_reset_at_eol = false;
    }
    0
}

fn do_grab_oid(oid: &ObjectId, atom: &UsedAtom) -> String {
    let length = match atom.arg {
        AtomArg::Oid(OidOption::Full) => return oid.to_string(),
        AtomArg::Oid(OidOption::Length(length)) => i32::try_from(length).unwrap_or(i32::MAX),
        AtomArg::Oid(OidOption::Short) => DEFAULT_ABBREV.get(),
        _ => BUG!("unknown %({}) option", b(&atom.name)),
    };
    repo_find_unique_abbrev(the_repository(), oid, length)
}

/// `struct expand_data`: an object and what was asked about it.
struct ExpandData<'a> {
    oid: ObjectId,
    info: ObjectInfo,
    refname: &'a [u8],
    deref: bool,
    object: OnceCell<crate::alloc::ObjectRef>,
}

impl ExpandData<'_> {
    fn content(&self) -> &[u8] {
        self.info.content.as_deref().unwrap_or_default()
    }

    fn get_or_parse_object(&self) -> ParseResult<crate::alloc::ObjectRef> {
        if let Some(object) = self.object.get() {
            return Ok(*object);
        }
        let content = self.content().to_vec();
        match the_repository().parse_object_buffer(&self.oid, self.info.type_, content) {
            Some(object) => Ok(*self.object.get_or_init(|| object)),
            None => Err(xstrfmt!(_("parse_object_buffer failed on {} for {}"), self.oid, b(self.refname))),
        }
    }

    /// The atoms that are about this object, with their values.
    fn atoms<'v>(
        &self,
        atoms: &'v [Rc<UsedAtom>],
        val: &'v mut [AtomValue],
    ) -> impl Iterator<Item = (&'v UsedAtom, &'v mut AtomValue)> + use<'v> {
        let deref = self.deref;
        atoms.iter().map(|atom| &**atom).zip(val).filter(move |(atom, _)| atom.deref() == deref)
    }

    /// See grab_values
    fn grab_common_values(&self, atoms: &[Rc<UsedAtom>], val: &mut [AtomValue]) {
        for (atom, v) in self.atoms(atoms, val) {
            match atom.atom_type {
                AtomType::ObjectType => v.set(self.info.type_.name()),
                AtomType::ObjectSize => {
                    let disk = matches!(atom.arg, AtomArg::ObjectSize { disk: true });
                    v.set_number(if disk { self.info.disk_size as u64 } else { self.info.size as u64 });
                }
                AtomType::DeltaBase => {
                    let null = the_repository().hash_algo().null_oid();
                    v.set(self.info.delta_base_oid.unwrap_or(null).to_string());
                }
                AtomType::ObjectName if self.deref => v.set(do_grab_oid(&self.oid, atom)),
                _ => {}
            }
        }
    }

    /// See grab_values
    fn grab_tag_values(&self, atoms: &[Rc<UsedAtom>], val: &mut [AtomValue]) -> ParseResult<()> {
        for (atom, v) in self.atoms(atoms, val) {
            let object = self.get_or_parse_object()?;
            let Some(tag) = object.as_tag() else { BUG!("{} is not a tag", self.oid) };
            match (atom.atom_type, tag.tagged()) {
                (AtomType::Tag, _) => v.set(tag.tag().unwrap_or_default()),
                (AtomType::Type, Some(tagged)) => v.set(tagged.type_().name()),
                (AtomType::Object, Some(tagged)) => v.set(tagged.oid.to_string()),
                _ => {}
            }
        }
        Ok(())
    }

    fn commit(&self) -> ParseResult<CommitRef> {
        let object = self.get_or_parse_object()?;
        Ok(object.as_commit().unwrap_or_else(|| BUG!("{} is not a commit", self.oid)))
    }

    /// See grab_values
    fn grab_commit_values(&self, atoms: &[Rc<UsedAtom>], val: &mut [AtomValue]) -> ParseResult<()> {
        for (atom, v) in self.atoms(atoms, val) {
            let commit = self.commit()?;
            match atom.atom_type {
                AtomType::Tree => {
                    if let Some(oid) = commit.tree_oid(the_repository()) {
                        v.set(do_grab_oid(&oid, atom));
                    }
                }
                AtomType::NumParent => v.set_number(list_count(commit.parents()) as u64),
                AtomType::Parent => {
                    let parents: Vec<String> =
                        list_iter(commit.parents()).map(|parent| do_grab_oid(&parent.object.oid, atom)).collect();
                    v.set(parents.join(" "));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// See grab_values
    fn grab_person(&self, who: &str, atoms: &[Rc<UsedAtom>], val: &mut [AtomValue]) {
        let buf = until_nul(self.content());
        for (atom, v) in self.atoms(atoms, val) {
            let Some(rest) = atom.bare_name().strip_prefix(who.as_bytes()) else { continue };
            let is_name = rest.starts_with(b"name");
            let is_email = rest.starts_with(b"email");
            let is_date = rest.starts_with(b"date");
            if !rest.is_empty() && !is_name && !is_email && !is_date {
                continue;
            }

            let use_mailmap = match atom.arg {
                AtomArg::Name { mailmap } => mailmap,
                AtomArg::Email(option) => option & EO_MAILMAP != 0,
                _ => false,
            };
            let mapped;
            let mut wholine = find_wholine(who, buf);
            if use_mailmap {
                mapped = with_mailmap(buf);
                wholine = find_wholine(who, &mapped);
            }

            if rest.is_empty() {
                v.set(copy_line(wholine));
            } else if is_name {
                v.set(copy_name(wholine));
            } else if is_email {
                v.set(copy_email(wholine, atom));
            } else {
                grab_date(wholine, v, atom);
            }
        }

        // For a tag or a commit object, if "creator" or "creatordate" is
        // requested, do something special.
        if who == "author" {
            return; // "author" for commit object is not wanted
        }
        let wholine = find_wholine(who, buf);
        for (atom, v) in self.atoms(atoms, val) {
            match atom.atom_type {
                AtomType::CreatorDate => grab_date(wholine, v, atom),
                AtomType::Creator => v.set(copy_line(wholine)),
                _ => {}
            }
        }
    }

    fn grab_signature(&self, atoms: &[Rc<UsedAtom>], val: &mut [AtomValue]) -> ParseResult<()> {
        let mut checked = None;
        for (atom, v) in self.atoms(atoms, val) {
            let AtomArg::Signature(option) = atom.arg else { continue };
            if checked.is_none() {
                let mut sigc = SignatureCheck::default();
                check_commit_signature(self.commit()?, &mut sigc);
                checked = Some(sigc);
            }
            let Some(sigc) = &checked else { continue };
            let text = |s: &Option<Vec<u8>>| s.clone().unwrap_or_default();
            match option {
                SignatureOption::Bare => v.set(text(&sigc.output)),
                SignatureOption::Signer => v.set(text(&sigc.signer)),
                SignatureOption::Grade => match sigc.result {
                    b'G' => {
                        let undefined = matches!(sigc.trust_level, TrustLevel::Undefined | TrustLevel::Never);
                        v.set(if undefined { "U" } else { "G" });
                    }
                    b'B' | b'E' | b'N' | b'X' | b'Y' | b'R' => v.set([sigc.result]),
                    _ => {}
                },
                SignatureOption::Key => v.set(text(&sigc.key)),
                SignatureOption::Fingerprint => v.set(text(&sigc.fingerprint)),
                SignatureOption::PriKeyFp => v.set(text(&sigc.primary_key_fingerprint)),
                SignatureOption::TrustLevel => v.set(sigc.trust_level.name()),
            }
        }
        Ok(())
    }

    fn grab_describe_values(&self, atoms: &[Rc<UsedAtom>], val: &mut [AtomValue]) {
        for (atom, v) in self.atoms(atoms, val) {
            let AtomArg::Describe(args) = &atom.arg else { continue };
            let mut cmd = ChildProcess { git_cmd: true, ..ChildProcess::default() };
            cmd.arg("describe").args(args).arg(self.oid.to_string());
            let (mut out, mut err) = (Vec::new(), Vec::new());
            if pipe_command(&mut cmd, None, Some((&mut out, 0)), Some((&mut err, 0))) < 0 {
                error!("failed to run 'describe'");
                v.set("");
                continue;
            }
            rtrim(&mut out);
            v.set(until_nul(&out));
        }
    }

    /// See grab_values
    fn grab_sub_body_contents(&self, atoms: &[Rc<UsedAtom>], val: &mut [AtomValue]) {
        let mut parts = None;
        for (atom, v) in self.atoms(atoms, val) {
            if let AtomArg::Raw { size } = atom.arg {
                if size {
                    v.set_number(self.info.size as u64);
                } else {
                    v.set(self.content());
                }
                continue;
            }
            let AtomArg::Contents(option) = &atom.arg else { continue };
            if !matches!(self.info.type_, ObjectType::Tag | ObjectType::Commit) {
                continue;
            }
            let parts: &Subpos<'_> = parts.get_or_insert_with(|| find_subpos(until_nul(self.content())));
            match option {
                ContentsOption::Sub => v.set(copy_subject(parts.sub)),
                ContentsOption::SubSanitize => {
                    let mut sb = Vec::new();
                    format_sanitized_subject(&mut sb, parts.sub);
                    v.set(sb);
                }
                ContentsOption::BodyDep => v.set(parts.body),
                ContentsOption::Length => v.set_number(parts.message.len() as u64),
                ContentsOption::Body => v.set(&parts.body[..parts.body.len() - parts.sig.len()]),
                ContentsOption::Sig => v.set(parts.sig),
                // Size is the length of the message after removing the signature
                ContentsOption::Lines(lines) => v.set(append_lines(parts.unsigned(), *lines)),
                ContentsOption::Trailers(trailers) => {
                    // Format the trailer info according to the trailer_opts given
                    let mut s = Vec::new();
                    trailers.format(parts.unsigned(), &mut s);
                    v.set(s);
                }
                ContentsOption::Bare => v.set(parts.message),
            }
        }
    }

    /// Extract the values for atoms in used_atom array out of the object.
    /// When deref is false, it is the object that is
    /// pointed at by the ref itself; otherwise it is the object the
    /// ref (which is a tag) refers to.
    fn grab_values(&self, atoms: &[Rc<UsedAtom>], val: &mut [AtomValue]) -> ParseResult<()> {
        match self.info.type_ {
            ObjectType::Tag => {
                self.grab_tag_values(atoms, val)?;
                self.grab_sub_body_contents(atoms, val);
                self.grab_person("tagger", atoms, val);
                self.grab_describe_values(atoms, val);
            }
            ObjectType::Commit => {
                self.grab_commit_values(atoms, val)?;
                self.grab_sub_body_contents(atoms, val);
                self.grab_person("author", atoms, val);
                self.grab_person("committer", atoms, val);
                self.grab_signature(atoms, val)?;
                self.grab_describe_values(atoms, val);
            }
            ObjectType::Tree | ObjectType::Blob => self.grab_sub_body_contents(atoms, val),
            other => die!("Eh?  Object of type {}?", other as i32),
        }
        Ok(())
    }
}

/// The rest of the header after `who` and a space, or nothing.
fn find_wholine<'a>(who: &str, mut buf: &'a [u8]) -> &'a [u8] {
    while !buf.is_empty() {
        if let Some(rest) = buf.strip_prefix(who.as_bytes()).and_then(|rest| rest.strip_prefix(b" ")) {
            return rest;
        }
        let Some(eol) = buf.iter().position(|&c| c == b'\n') else { return b"" };
        buf = &buf[eol + 1..];
        if buf.first() == Some(&b'\n') {
            return b""; // end of header
        }
    }
    b""
}

fn with_mailmap(buf: &[u8]) -> Vec<u8> {
    let mut mapped = buf.to_vec();
    STATE.with(|state| {
        let mailmap = state.mailmap.get_or_init(|| {
            let mut mailmap = Mailmap::default();
            mailmap.read(the_repository());
            mailmap
        });
        apply_mailmap_to_header(&mut mapped, &[b"author ", b"committer ", b"tagger "], mailmap);
    });
    mapped
}

fn copy_line(buf: &[u8]) -> &[u8] {
    buf.split(|&c| c == b'\n').next().unwrap_or_default()
}

fn copy_name(buf: &[u8]) -> &[u8] {
    let line = copy_line(buf);
    line.windows(2).position(|w| w == b" <").map_or(b"", |end| &line[..end])
}

fn copy_email<'a>(buf: &'a [u8], atom: &UsedAtom) -> &'a [u8] {
    let AtomArg::Email(opt) = atom.arg else { BUG!("no option for an email") };
    let find = |s: &[u8], c| s.iter().position(|&x| x == c);
    let Some(start) = find(buf, b'<') else { return b"" };
    let trimmed = &buf[start + 1..];
    if opt & EO_LOCALPART != 0 {
        let end = find(trimmed, b'@').or_else(|| find(trimmed, b'>'));
        return end.map_or(b"", |end| &trimmed[..end]);
    }
    let Some(end) = find(trimmed, b'>') else { return b"" };
    if opt & EO_TRIM != 0 { &trimmed[..end] } else { &buf[start..start + end + 2] }
}

fn copy_subject(buf: &[u8]) -> Vec<u8> {
    let mut sb = Vec::with_capacity(buf.len());
    for (i, &c) in buf.iter().enumerate() {
        match c {
            b'\r' if buf.get(i + 1) == Some(&b'\n') => {} // ignore CR in CRLF
            b'\n' => sb.push(b' '),
            _ => sb.push(c),
        }
    }
    sb
}

fn grab_date(buf: &[u8], v: &mut AtomValue, atom: &UsedAtom) {
    // We got here because atomname ends in "date" or "date<something>";
    // it's not possible that <something> is not ":<format>" because
    // parse_ref_filter_atom() wouldn't have allowed it, so we can assume that no
    // ":" means no format is specified, and use the default.
    let format = atom.name.iter().position(|&c| c == b':').map(|colon| &atom.name[colon + 1..]);
    let date_mode = format.map(|format| {
        // If this is a sort field and a format was specified, we'll
        // want to compare formatted date by string value.
        atom.cmp_type.set(CmpType::Str);
        parse_date_format(format, pager_in_use)
    });

    v.set("");
    v.value = 0;
    let Some(eoemail) = buf.windows(2).position(|w| w == b"> ") else { return };
    let date = &buf[eoemail + 2..];
    let (timestamp, used) = strtoumax(date);
    if timestamp == u64::MAX {
        return;
    }
    let zone = &date[used..];
    let (tz, _) = strtol(zone);
    if (tz == i64::MIN || tz == i64::MAX) && strtol_checked(zone).is_none() {
        return;
    }
    v.set(show_date(timestamp, tz as i32, &date_mode.unwrap_or_default()));
    v.value = timestamp;
}

/// The parts of the message of a commit or tag.
struct Subpos<'a> {
    /// From the subject to the end.
    message: &'a [u8],
    sub: &'a [u8],
    /// Including the signature.
    body: &'a [u8],
    sig: &'a [u8],
}

impl<'a> Subpos<'a> {
    fn unsigned(&self) -> &'a [u8] {
        &self.message[..self.message.len() - self.sig.len()]
    }
}

fn find_subpos(mut buf: &[u8]) -> Subpos<'_> {
    // skip past header until we hit empty line
    while !matches!(buf.first(), None | Some(b'\n')) {
        let eol = buf.iter().position(|&c| c == b'\n').map_or(buf.len(), |eol| eol + 1);
        buf = &buf[eol..];
    }
    let skip = |buf: &[u8], chars: &[u8]| buf.iter().position(|c| !chars.contains(c)).unwrap_or(buf.len());
    // skip any empty lines
    let message = &buf[skip(buf, b"\n")..];
    // parse signature first; we might not even have a subject line
    let sigstart = parse_signed_buffer(message);

    // subject is first non-empty line
    // subject goes to first empty line before signature begins
    let find = |needle: &[u8]| message.windows(needle.len()).position(|w| w == needle);
    // treat whole message as subject if there is none
    let eol = find(b"\n\n").or_else(|| find(b"\r\n\r\n")).map_or(sigstart, |eol| eol.min(sigstart));
    let mut sub = &message[..eol];
    // drop trailing newline, if present
    while let [rest @ .., b'\n' | b'\r'] = sub {
        sub = rest;
    }

    // skip any empty lines
    let body = &message[eol + skip(&message[eol..], b"\r\n")..];
    Subpos { message, sub, body, sig: &message[sigstart..] }
}

/// The first `lines` lines, of which all but the first are indented.
fn append_lines(buf: &[u8], lines: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = buf;
    // C uses an int for the number
    for i in 0..(lines as i32).max(0) {
        if rest.is_empty() {
            break;
        }
        if i > 0 {
            out.extend_from_slice(b"\n    ");
        }
        let line = copy_line(rest);
        out.extend_from_slice(line);
        rest = rest.get(line.len() + 1..).unwrap_or_default();
    }
    out
}

fn normalize_component_count(refname: &[u8], len: i32) -> i64 {
    // The number of components we need to strip is now
    // the total minus the components to be left (Plus one
    // because we count the number of '/', but the number
    // of components is one more than the no of '/').
    let slashes = || refname.iter().filter(|&&c| c == b'/').count() as i64;
    if len < 0 { slashes() + i64::from(len) + 1 } else { len.into() }
}

fn lstrip_ref_components(mut refname: &[u8], len: i32) -> Vec<u8> {
    for _ in 0..normalize_component_count(refname, len).max(0) {
        let Some(slash) = refname.iter().position(|&c| c == b'/') else { return Vec::new() };
        refname = &refname[slash + 1..];
    }
    refname.to_vec()
}

fn rstrip_ref_components(mut refname: &[u8], len: i32) -> Vec<u8> {
    for _ in 0..normalize_component_count(refname, len).max(0) {
        let Some(slash) = refname.iter().rposition(|&c| c == b'/') else { return Vec::new() };
        refname = &refname[..slash];
    }
    refname.to_vec()
}

fn show_ref(atom: &RefnameAtom, refname: &[u8]) -> Vec<u8> {
    match *atom {
        RefnameAtom::Short => {
            let r = the_repository();
            get_main_ref_store(r).shorten_unambiguous_ref(refname, r.warn_ambiguous_refs())
        }
        RefnameAtom::Lstrip(len) => lstrip_ref_components(refname, len),
        RefnameAtom::Rstrip(len) => rstrip_ref_components(refname, len),
        RefnameAtom::Normal => refname.to_vec(),
    }
}

/// Whether [`setup_ref_filter_porcelain_msg`] was called.
static PORCELAIN_MSGS: AtomicBool = AtomicBool::new(false);

/// Translates what is shown for the user. The output of other commands is for
/// scripts.
pub fn setup_ref_filter_porcelain_msg() {
    PORCELAIN_MSGS.store(true, Relaxed);
}

fn fill_remote_ref_details(atom: &RemoteRefAtom, refname: &[u8], branch: Option<BranchRef>) -> Vec<u8> {
    let stat = || branch.and_then(|branch| stat_tracking_info(branch, atom.push, AheadBehindFlags::Full).1);
    match atom.option {
        RemoteRefOption::Ref => show_ref(&atom.refname, refname),
        RemoteRefOption::Track => {
            let translate = PORCELAIN_MSGS.load(Relaxed);
            let s = match stat().map(|stat| (stat.ours, stat.theirs)) {
                Some((0, 0)) => return Vec::new(),
                None if translate => tr!("gone").0,
                Some((0, theirs)) if translate => tr!("behind {}", theirs).0,
                Some((ours, 0)) if translate => tr!("ahead {}", ours).0,
                Some((ours, theirs)) if translate => tr!("ahead {}, behind {}", ours, theirs).0,
                None => b"gone".to_vec(),
                Some((0, theirs)) => xstrfmt!("behind {}", theirs),
                Some((ours, 0)) => xstrfmt!("ahead {}", ours),
                Some((ours, theirs)) => xstrfmt!("ahead {}, behind {}", ours, theirs),
            };
            if atom.nobracket { s } else { [b"[", &s[..], b"]"].concat() }
        }
        RemoteRefOption::TrackShort => match stat().map(|stat| (stat.ours, stat.theirs)) {
            None => b"".to_vec(),
            Some((0, 0)) => b"=".to_vec(),
            Some((0, _)) => b"<".to_vec(),
            Some((_, 0)) => b">".to_vec(),
            Some(_) => b"<>".to_vec(),
        },
        RemoteRefOption::RemoteName => {
            let (remote, explicit) = if atom.push { pushremote_for_branch(branch) } else { remote_for_branch(branch) };
            if explicit { remote } else { Vec::new() }
        }
        RemoteRefOption::RemoteRef => remote_ref_for_branch(branch, atom.push).unwrap_or_default(),
    }
}

/// Get the current HEAD's description
pub fn get_head_description() -> Vec<u8> {
    let state = wt_status_get_state(the_repository(), true);
    let detached_from = state.detached_from.as_deref();
    if state.rebase_in_progress || state.rebase_interactive_in_progress {
        match &state.branch {
            Some(branch) => xstrfmt!(_("(no branch, rebasing {})"), b(branch)),
            None => xstrfmt!(_("(no branch, rebasing detached HEAD {})"), b(detached_from.unwrap_or(b"(null)"))),
        }
    } else if state.bisect_in_progress {
        xstrfmt!(_("(no branch, bisect started on {})"), b(state.bisecting_from.as_deref().unwrap_or(b"(null)")))
    } else if let Some(detached_from) = detached_from {
        if state.detached_at {
            xstrfmt!(_("(HEAD detached at {})"), b(detached_from))
        } else {
            xstrfmt!(_("(HEAD detached from {})"), b(detached_from))
        }
    } else {
        tr!("(no branch)").0
    }
}

fn get_worktree_path(refname: &[u8]) -> Vec<u8> {
    STATE.with(|state| {
        let map = state.worktrees.get_or_init(|| {
            get_worktrees(the_repository()).into_iter().filter_map(|wt| Some((wt.head_ref?, wt.path))).collect()
        });
        map.get(refname).cloned().unwrap_or_default()
    })
}

impl RefArrayItem {
    fn new(refname: &[u8], objectname: ObjectId, peeled_oid: Option<ObjectId>) -> RefArrayItem {
        RefArrayItem {
            refname: refname.to_vec(),
            objectname,
            peeled_oid,
            flag: 0,
            kind: 0,
            symref: RefCell::new(None),
            commit: None,
            value: OnceCell::new(),
            counts: None,
            is_base: None,
        }
    }

    fn get_object(
        &self,
        oid: ObjectId,
        deref: bool,
        want: u32,
        atoms: &[Rc<UsedAtom>],
        val: &mut [AtomValue],
    ) -> ParseResult<ObjectType> {
        // We need to know that to use parse_object_buffer properly
        let has_content = want & WANT_CONTENT != 0;
        let mut info = ObjectInfo::new(if has_content { want | WANT_SIZE | WANT_TYPE } else { want });
        if the_repository().objects().read_object_info(&oid, Some(&mut info), OBJECT_INFO_LOOKUP_REPLACE).is_err() {
            return Err(xstrfmt!(_("missing object {} for {}"), oid, b(&self.refname)));
        }
        if info.wants(WANT_DISK_SIZE) && info.disk_size < 0 {
            BUG!("Object size is less than zero.");
        }
        let data = ExpandData { oid, info, refname: &self.refname, deref, object: OnceCell::new() };
        if has_content {
            data.grab_values(atoms, val)?;
        }
        data.grab_common_values(atoms, val);
        Ok(data.info.type_)
    }

    /// The values that do not need the object.
    fn fill_special(
        &self,
        atom: &UsedAtom,
        v: &mut AtomValue,
        ahead_behind_atoms: &mut usize,
        is_base_atoms: &mut usize,
    ) {
        let branch_name = || self.refname.strip_prefix(b"refs/heads/");
        let refname = match (atom.atom_type, &atom.arg) {
            (AtomType::Refname, AtomArg::Refname(option)) => {
                if self.kind & FILTER_REFS_DETACHED_HEAD != 0 {
                    get_head_description()
                } else {
                    show_ref(option, &self.refname)
                }
            }
            (AtomType::Symref, AtomArg::Refname(option)) => {
                self.symref.borrow().as_ref().map_or(Vec::new(), |symref| show_ref(option, symref))
            }
            (AtomType::WorktreePath, _) => {
                let is_branch = self.kind == FILTER_REFS_BRANCHES;
                return v.set(if is_branch { get_worktree_path(&self.refname) } else { Vec::new() });
            }
            (AtomType::Upstream, AtomArg::RemoteRef(option)) => {
                v.set("");
                // only local branches may have an upstream
                let Some(branch_name) = branch_name() else { return };
                let branch = branch_get(Some(branch_name));
                if let Ok(refname) = branch_get_upstream(branch) {
                    v.set(fill_remote_ref_details(option, &refname, branch));
                }
                return;
            }
            (AtomType::Push, AtomArg::RemoteRef(option)) if option.push => {
                v.set("");
                let Some(branch_name) = branch_name() else { return };
                let branch = branch_get(Some(branch_name));
                let refname = if option.push_remote {
                    Vec::new()
                } else {
                    let Ok(refname) = branch_get_push(branch) else { return };
                    refname
                };
                return v.set(fill_remote_ref_details(option, &refname, branch));
            }
            (_, AtomArg::Color(color)) => return v.set(color),
            (AtomType::Flag, _) => {
                let mut flags = Vec::new();
                if self.flag & REF_ISSYMREF != 0 {
                    flags.push("symref");
                }
                if self.flag & REF_ISPACKED != 0 {
                    flags.push("packed");
                }
                return v.set(flags.join(","));
            }
            (AtomType::ObjectName, _) if !atom.deref() => return v.set(do_grab_oid(&self.objectname, atom)),
            (_, AtomArg::Head(head)) => return v.set(if head.as_ref() == Some(&self.refname) { "*" } else { " " }),
            (AtomType::Align, _) => {
                v.handler = Handler::Align;
                return v.set("");
            }
            (AtomType::End, _) => {
                v.handler = Handler::End;
                return v.set("");
            }
            (AtomType::If, _) => {
                v.handler = Handler::If;
                return v.set(atom.bare_name().strip_prefix(b"if:").unwrap_or_default());
            }
            (AtomType::Then, _) => {
                v.handler = Handler::Then;
                return v.set("");
            }
            (AtomType::Else, _) => {
                v.handler = Handler::Else;
                return v.set("");
            }
            (AtomType::Rest, _) => return v.set(""),
            (AtomType::AheadBehind, _) => {
                v.set(""); // Not a commit.
                if let Some(counts) = &self.counts {
                    let (ahead, behind) = counts[*ahead_behind_atoms];
                    *ahead_behind_atoms += 1;
                    v.set(format!("{ahead} {behind}"));
                }
                return;
            }
            (AtomType::IsBase, _) => {
                v.set("");
                if let Some(Some(base)) = self.is_base.as_ref().map(|is_base| &is_base[*is_base_atoms]) {
                    v.set([b"(", &base[..], b")"].concat());
                }
                *is_base_atoms += 1;
                return;
            }
            _ => return,
        };
        v.s = Some(if atom.deref() { [&refname[..], b"^{}"].concat() } else { refname });
    }

    /// Parse the object referred by ref, and grab needed value.
    fn populate_value(&self, atoms: &[Rc<UsedAtom>]) -> ParseResult<Vec<AtomValue>> {
        let r = the_repository();
        let (need_symref, need_tagged) = STATE.with(|state| (state.need_symref.get(), state.need_tagged.get()));
        if need_symref && self.flag & REF_ISSYMREF != 0 && self.symref.borrow().is_none() {
            let target = get_main_ref_store(r).resolve_ref_unsafe(&self.refname, RESOLVE_REF_READING);
            self.symref.replace(Some(target.map_or(Vec::new(), |target| target.name)));
        }

        // Fill in specials first
        let mut val: Vec<AtomValue> = atoms.iter().map(|_| AtomValue::default()).collect();
        let (mut ahead_behind_atoms, mut is_base_atoms) = (0, 0);
        for (atom, v) in atoms.iter().zip(&mut val) {
            self.fill_special(atom, v, &mut ahead_behind_atoms, &mut is_base_atoms);
        }
        if atoms.iter().zip(&val).any(|(atom, v)| v.s.is_none() && atom.source == InfoSource::None) {
            return Err(xstrfmt!(_("missing object {} for {}"), self.objectname, b(&self.refname)));
        }

        let (want, want_deref) = STATE.with(|state| {
            if need_tagged {
                state.want.set(state.want.get() | WANT_CONTENT);
            }
            (state.want.get(), state.want_deref.get())
        });
        if want == 0 && want_deref == 0 {
            return Ok(val);
        }

        let object_type = self.get_object(self.objectname, false, want, atoms, &mut val)?;

        // If there is no atom that wants to know about tagged
        // object, we are done.
        if !need_tagged || object_type != ObjectType::Tag {
            return Ok(val);
        }

        // If it is a tag object, see if we use the peeled value. If we do,
        // grab the peeled OID.
        let peeled = self.peeled_oid.filter(|oid| !oid.is_null()).unwrap_or_else(|| {
            match r.peel_object(&self.objectname, PEEL_OBJECT_VERIFY_TAGGED_OBJECT_TYPE) {
                PeelStatus::Peeled(oid, _) => oid,
                _ => die!("bad tag"),
            }
        });
        self.get_object(peeled, true, want_deref, atoms, &mut val)?;
        Ok(val)
    }

    /// Returns the value for the atoms.  This lazily gets value
    /// out of the object by calling populate value.
    fn values(&self) -> ParseResult<&[AtomValue]> {
        if let Some(values) = self.value.get() {
            return Ok(values);
        }
        let values = self.populate_value(&used_atoms())?;
        Ok(self.value.get_or_init(|| values))
    }
}

/// Return true if the refname matches one of the patterns.
/// A pattern can be a literal prefix (e.g. a refname "refs/heads/master"
/// matches a pattern "refs/heads/mas") or a wildcard (e.g. the same ref
/// matches "refs/heads/mas*", too).
fn match_pattern(patterns: &[Vec<u8>], refname: &[u8], ignore_case: bool) -> bool {
    let flags = if ignore_case { WM_CASEFOLD } else { 0 };

    // When no '--format' option is given we need to skip the prefix
    // for matching refs of tags and branches.
    let prefixes: [&[u8]; 4] = [b"refs/tags/", b"refs/heads/", b"refs/remotes/", b"refs/"];
    let refname = prefixes.iter().find_map(|prefix| refname.strip_prefix(*prefix)).unwrap_or(refname);
    patterns.iter().any(|pattern| wildmatch(pattern, refname, flags))
}

/// Return true if the refname matches one of the patterns.
/// A pattern can be path prefix (e.g. a refname "refs/heads/master"
/// matches a pattern "refs/heads/" but not "refs/heads/m") or a
/// wildcard (e.g. the same ref matches "refs/heads/m*", too).
fn match_name_as_path(patterns: &[Vec<u8>], refname: &[u8], ignore_case: bool) -> bool {
    let flags = WM_PATHNAME | if ignore_case { WM_CASEFOLD } else { 0 };
    patterns.iter().any(|p| {
        let is_prefix = refname
            .strip_prefix(&p[..])
            .is_some_and(|rest| matches!(rest.first(), None | Some(b'/')) || p.ends_with(b"/"));
        is_prefix || wildmatch(p, refname, flags)
    })
}

fn short_upstream_name(full_ref: &[u8]) -> &[u8] {
    full_ref.strip_prefix(b"refs/heads/").or_else(|| full_ref.strip_prefix(b"refs/remotes/")).unwrap_or(full_ref)
}

pub fn ref_kind_from_refname(refname: &[u8]) -> u32 {
    if refname == b"HEAD" {
        FILTER_REFS_DETACHED_HEAD
    } else if refname.starts_with(b"refs/heads/") {
        FILTER_REFS_BRANCHES
    } else if refname.starts_with(b"refs/remotes/") {
        FILTER_REFS_REMOTES
    } else if refname.starts_with(b"refs/tags/") {
        FILTER_REFS_TAGS
    } else if is_pseudo_ref(refname) {
        FILTER_REFS_PSEUDOREFS
    } else if is_root_ref(refname) {
        FILTER_REFS_ROOT_REFS
    } else {
        FILTER_REFS_OTHERS
    }
}

/// Given a ref (oid, refname), check if the ref belongs to the array
/// of oids. If the given ref is a tag, check if the given tag points
/// at one of the oids in the given oid array.
fn match_points_at(points_at: &mut OidArray, oid: &ObjectId, refname: &[u8]) -> bool {
    let r = the_repository();
    if points_at.lookup(oid).is_some() {
        return true;
    }
    let mut obj = r.parse_object_with_flags(oid, PARSE_OBJECT_SKIP_HASH_CHECK);
    while let Some(tag) = obj.and_then(|obj| obj.as_tag()) {
        if tag.parse(r) < 0 {
            obj = None;
            break;
        }
        if points_at.lookup(&tag.tagged_oid()).is_some() {
            return true;
        }
        obj = tag.tagged();
    }
    if obj.is_none() {
        die!("malformed object at '{}'", b(refname));
    }
    false
}

type EachRefFn<'a> = dyn FnMut(&Reference<'_>, &mut RefFilter) -> i32 + 'a;

impl RefFilter {
    fn matches(&self, patterns: &[Vec<u8>], refname: &[u8]) -> bool {
        if self.match_as_path {
            match_name_as_path(patterns, refname, self.ignore_case)
        } else {
            match_pattern(patterns, refname, self.ignore_case)
        }
    }

    /// Match the configured upstream of a branch against the registered
    /// --forked patterns. Exact patterns are compared against the full
    /// upstream refname so they are unambiguous; glob patterns are matched
    /// against the abbreviated upstream so that a glob such as origin/...
    /// works as typed.
    fn forked_match(&self, refname: &[u8]) -> bool {
        let Some(short_name) = refname.strip_prefix(b"refs/heads/") else { return false };
        let Ok(upstream) = branch_get_upstream(branch_get(Some(short_name))) else { return false };
        self.forked.iter().any(|pattern| {
            if has_glob_specials(pattern) {
                wildmatch(pattern, short_upstream_name(&upstream), WM_PATHNAME)
            } else {
                *pattern == upstream
            }
        })
    }

    /// `ref_filter_forked_add()`: register a --forked <branch> pattern on the
    /// filter. The argument is either a ref, which is resolved to its full
    /// refname, or a shell-style glob. Returns false if the argument is not a
    /// valid ref or pattern.
    pub fn forked_add(&mut self, arg: &[u8]) -> bool {
        if has_glob_specials(arg) {
            self.forked.push(arg.to_vec());
            return true;
        }
        if let (1, Some((_, full_ref))) = repo_dwim_ref(the_repository(), arg, false)
            && (full_ref.starts_with(b"refs/heads/") || full_ref.starts_with(b"refs/remotes/"))
        {
            self.forked.push(full_ref);
            return true;
        }
        false
    }

    fn ref_kind(&self, refname: &[u8]) -> u32 {
        match self.kind {
            FILTER_REFS_BRANCHES | FILTER_REFS_REMOTES | FILTER_REFS_TAGS => self.kind,
            _ => ref_kind_from_refname(refname),
        }
    }

    /// `apply_ref_filter()`
    fn apply(&mut self, ref_: &Reference<'_>) -> Option<RefArrayItem> {
        if ref_.flags & REF_BAD_NAME != 0 {
            warning!("ignoring ref with broken name {}", b(ref_.name));
            return None;
        }
        if ref_.flags & REF_ISBROKEN != 0 {
            warning!("ignoring broken ref {}", b(ref_.name));
            return None;
        }

        // Obtain the current ref kind from filter_ref_kind() and ignore unwanted refs.
        let mut kind = self.ref_kind(ref_.name);

        // Generally HEAD refs are printed with special description denoting a rebase,
        // detached state and so forth. This is useful when only printing the HEAD ref
        // But when it is being printed along with other root refs, it makes sense to
        // keep the formatting consistent. So we mask the type to act like a root ref.
        if self.kind & FILTER_REFS_ROOT_REFS != 0 && kind == FILTER_REFS_DETACHED_HEAD {
            kind = FILTER_REFS_ROOT_REFS;
        } else if kind & self.kind == 0 {
            return None;
        }

        // No pattern always matches
        if !self.name_patterns.is_empty() && !self.matches(&self.name_patterns, ref_.name) {
            return None;
        }
        if self.matches(&self.exclude, ref_.name) {
            return None;
        }
        if !self.points_at.is_empty() && !match_points_at(&mut self.points_at, &ref_.oid, ref_.name) {
            return None;
        }
        if !self.forked.is_empty() && !self.forked_match(ref_.name) {
            return None;
        }

        // A merge filter is applied on refs pointing to commits. Hence
        // obtain the commit using the 'oid' available and discard all
        // non-commits early. The actual filtering is done later.
        let mut commit = None;
        if !self.reachable_from.is_empty()
            || !self.unreachable_from.is_empty()
            || !self.with_commit.is_empty()
            || !self.no_commit.is_empty()
            || self.verbose != 0
        {
            let found = lookup_commit_reference_gently(the_repository(), &ref_.oid, true)?;
            let tag_algo = self.with_commit_tag_algo;
            // We perform the filtering for the '--contains' option...
            if !self.with_commit.is_empty()
                && !commit_contains(tag_algo, found, &self.with_commit, &mut self.contains_cache)
            {
                return None;
            }
            // ...or for the `--no-contains' option
            if !self.no_commit.is_empty()
                && commit_contains(tag_algo, found, &self.no_commit, &mut self.no_contains_cache)
            {
                return None;
            }
            commit = Some(found);
        }

        // We do not open the object yet; sort may only need refname
        // to do its job and the resulting list may yet to be pruned
        // by maxcount logic.
        let mut item = RefArrayItem::new(ref_.name, ref_.oid, ref_.peeled_oid);
        item.commit = commit;
        item.flag = ref_.flags;
        item.kind = kind;
        item.symref = RefCell::new(ref_.target.map(<[u8]>::to_vec));
        Some(item)
    }

    fn for_each_fullref_with_seek(&mut self, prefix: &[u8], flags: u32, cb: &mut EachRefFn<'_>) -> i32 {
        let store = get_main_ref_store(the_repository());
        let mut iter = store.ref_iterator_begin(prefix, &[], 0, flags);
        if let Some(marker) = &self.start_after {
            // We need to seek to the reference right after a given marker but excluding any
            // matching references. So we seek to the lexicographically next reference.
            if !iter.seek(&[marker, &b"\x01"[..]].concat(), 0) {
                return -1;
            }
        }
        do_for_each_ref_iterator(iter, &mut |ref_| cb(ref_, self))
    }

    /// This is the same as for_each_fullref_in(), but it tries to iterate
    /// only over the patterns we'll care about. Note that it _doesn't_ do a full
    /// pattern match, so the callback still has to match each ref individually.
    fn for_each_fullref_in_pattern(&mut self, cb: &mut EachRefFn<'_>) -> i32 {
        if self.kind & FILTER_REFS_ROOT_REFS != 0 {
            // In this case, we want to print all refs including root refs.
            return self.for_each_fullref_with_seek(b"", REFS_FOR_EACH_INCLUDE_ROOT_REFS, cb);
        }
        // If the patterns are not matched as paths, they are applied after
        // prefixes like "refs/heads/" etc. are stripped off,
        // so we have to look at everything. We can't handle case-insensitive
        // comparisons, so just return everything and let the caller
        // sort it out.
        if !self.match_as_path || self.ignore_case || self.name_patterns.is_empty() {
            return self.for_each_fullref_with_seek(b"", 0, cb);
        }

        let (patterns, exclude) = (self.name_patterns.clone(), self.exclude.clone());
        let opts = RefsForEachRefOptions { exclude_patterns: &exclude, ..Default::default() };
        get_main_ref_store(the_repository()).for_each_ref_in_prefixes(&patterns, &opts, &mut |ref_| cb(ref_, self))
    }

    /// `do_filter_refs()`
    fn for_each(&mut self, type_: u32, cb: &mut EachRefFn<'_>) -> i32 {
        self.kind = type_ & FILTER_REFS_KIND_MASK;
        self.contains_cache = ContainsCache::new();
        self.no_contains_cache = ContainsCache::new();

        // Simple per-ref filtering
        if self.kind == 0 {
            die!("filter_refs: invalid type");
        }

        // For common cases where we need only branches or remotes or tags,
        // we only iterate through those refs. If a mix of refs is needed,
        // we iterate over all refs and filter out required refs with the help
        // of filter_ref_kind().
        let prefix: Option<&[u8]> = match self.kind {
            FILTER_REFS_BRANCHES => Some(b"refs/heads/"),
            FILTER_REFS_REMOTES => Some(b"refs/remotes/"),
            FILTER_REFS_TAGS => Some(b"refs/tags/"),
            _ => None,
        };
        let mut ret = 0;
        if let Some(prefix) = prefix {
            ret = self.for_each_fullref_with_seek(if self.start_after.is_some() { b"" } else { prefix }, 0, cb);
        } else if self.kind & FILTER_REFS_REGULAR != 0 {
            ret = self.for_each_fullref_in_pattern(cb);
        }

        // When printing all ref types, HEAD is already included,
        // so we don't want to print HEAD again.
        if ret == 0 && self.kind & FILTER_REFS_ROOT_REFS == 0 && self.kind & FILTER_REFS_DETACHED_HEAD != 0 {
            get_main_ref_store(the_repository()).head_ref(&mut |ref_| cb(ref_, self));
        }

        self.contains_cache = ContainsCache::new();
        self.no_contains_cache = ContainsCache::new();
        ret
    }
}

fn without_commit_buffers<T>(f: impl FnOnce() -> T) -> T {
    let save_commit_buffer_orig = SAVE_COMMIT_BUFFER.swap(false, Relaxed);
    let ret = f();
    SAVE_COMMIT_BUFFER.store(save_commit_buffer_orig, Relaxed);
    ret
}

/// Finds the refs of the given types that pass the filter.
pub fn filter_refs(array: &mut RefArray, filter: &mut RefFilter, type_: u32) -> i32 {
    without_commit_buffers(|| {
        let ret = filter.for_each(type_, &mut |ref_, filter| {
            array.items.extend(filter.apply(ref_));
            0
        });

        // Filters that need revision walking
        array.reach_filter(&mut filter.reachable_from, true);
        array.reach_filter(&mut filter.unreachable_from, false);
        ret
    })
}

fn can_do_iterative_format(filter: &RefFilter, sorting: &[RefSorting]) -> bool {
    let atoms = used_atoms();
    // Reference backends sort patterns lexicographically by refname, so if
    // the sorting options ask for exactly that we are able to do iterative
    // formatting.
    //
    // Note that we do not have to worry about multiple name patterns,
    // either. Those get sorted and deduplicated eventually in
    // `refs_for_each_fullref_in_prefixes()`, so we return names in the
    // correct ordering here, too.
    match sorting {
        [] => {}
        [key] if key.sort_flags == 0 && atoms[key.atom].atom_type == AtomType::Refname => {}
        _ => return false,
    }

    // Filtering & formatting results within a single ref iteration
    // callback is not compatible with options that require
    // post-processing a filtered ref_array. These include:
    // - filtering on reachability
    // - including ahead-behind information in the formatted output
    !atoms.iter().any(|atom| matches!(atom.atom_type, AtomType::AheadBehind | AtomType::IsBase))
        && filter.reachable_from.is_empty()
        && filter.unreachable_from.is_empty()
}

fn print_item(item: &RefArrayItem, format: &RefFormat, omit_empty: bool) {
    let mut output = Vec::new();
    if let Err(err) = item.format(format, &mut output) {
        die!("{}", b(&err));
    }
    if !output.is_empty() || !omit_empty {
        output.push(b'\n');
        stdout().write(&output);
    }
}

/// Filter refs using the given ref_filter and type, sort the contents
/// according to the given ref_sorting, format the filtered refs with the
/// given ref_format, and print them to stdout.
pub fn filter_and_format_refs(filter: &mut RefFilter, type_: u32, sorting: &[RefSorting], format: &RefFormat) {
    if can_do_iterative_format(filter, sorting) {
        let mut count = 0;
        without_commit_buffers(|| {
            filter.for_each(type_, &mut |ref_, filter| {
                let Some(item) = filter.apply(ref_) else { return 0 };
                print_item(&item, format, format.omit_empty);

                // Increment the running count of refs that match the filter. If
                // max_count is set and we've reached the max, stop the ref
                // iteration by returning a nonzero value.
                count += 1;
                (format.max_count != 0 && count >= format.max_count).into()
            })
        });
    } else {
        let mut array = RefArray::default();
        filter_refs(&mut array, filter, type_);
        array.filter_ahead_behind(the_repository());
        array.filter_is_base(the_repository());
        array.sort(sorting);
        array.print_formatted(format);
    }
}

fn compare_detached_head(a: &RefArrayItem, b: &RefArrayItem) -> Ordering {
    let is_head = |item: &RefArrayItem| item.kind & FILTER_REFS_DETACHED_HEAD != 0;
    if a.kind == b.kind {
        BUG!("ref_kind_from_refname() should only mark one ref as HEAD");
    }
    is_head(b).cmp(&is_head(a))
}

fn cmp_ref_sorting(s: &RefSorting, atom: &UsedAtom, a: &RefArrayItem, b: &RefArrayItem) -> Ordering {
    let value = |item: &'_ RefArrayItem| match item.values() {
        Ok(_) => {}
        Err(err) => die!("{}", crate::usage::b(&err)),
    };
    value(a);
    value(b);
    let (Ok(va), Ok(vb)) = (a.values(), b.values()) else { BUG!("no values") };
    let (va, vb) = (&va[s.atom], &vb[s.atom]);

    if s.sort_flags & REF_SORTING_DETACHED_HEAD_FIRST != 0 && (a.kind | b.kind) & FILTER_REFS_DETACHED_HEAD != 0 {
        return compare_detached_head(a, b);
    }
    let cmp = if s.sort_flags & REF_SORTING_VERSION != 0 {
        versioncmp_configured(until_nul(va.s()), until_nul(vb.s())).cmp(&0)
    } else if atom.cmp_type.get() == CmpType::Str {
        if s.sort_flags & REF_SORTING_ICASE == 0 {
            va.s().cmp(vb.s())
        } else if matches!(atom.arg, AtomArg::Raw { size: false }) {
            // memcasecmp(): not only up to a NUL, and in any locale
            let lower = |value: &'_ AtomValue| value.s().to_ascii_lowercase();
            lower(va).cmp(&lower(vb))
        } else {
            strcasecmp(va.s(), vb.s())
        }
    } else {
        va.value.cmp(&vb.value)
    };
    if s.sort_flags & REF_SORTING_REVERSE != 0 { cmp.reverse() } else { cmp }
}

/// Set REF_SORTING_* sort_flags for all elements of a sorting list
pub fn ref_sorting_set_sort_flags_all(sorting: &mut [RefSorting], mask: u32, on: bool) {
    for s in sorting {
        if on {
            s.sort_flags |= mask;
        } else {
            s.sort_flags &= !mask;
        }
    }
}

impl RefArray {
    /// `ref_array_push()`: push a single ref onto the array; this can be used to
    /// construct your own ref_array without using filter_refs().
    pub fn push(&mut self, refname: &[u8], oid: ObjectId, peeled_oid: Option<ObjectId>) -> &mut RefArrayItem {
        self.items.push(RefArrayItem::new(refname, oid, peeled_oid));
        let last = self.items.len() - 1;
        &mut self.items[last]
    }

    fn reach_filter(&mut self, check_reachable: &mut Vec<CommitRef>, include_reached: bool) {
        if check_reachable.is_empty() {
            return;
        }
        let to_clear: Vec<CommitRef> = self.items.iter().filter_map(|item| item.commit).collect();
        tips_reachable_from_bases(the_repository(), check_reachable, &to_clear, UNINTERESTING);
        self.items.retain(|item| {
            let is_merged = item.commit.is_some_and(|commit| commit.object.flags() & UNINTERESTING != 0);
            is_merged == include_reached
        });
        clear_commit_marks_many(&to_clear, ALL_REV_FLAGS);
        for merge_commit in check_reachable.drain(..) {
            clear_commit_marks(merge_commit, ALL_REV_FLAGS);
        }
    }

    /// If the provided format includes ahead-behind atoms, then compute the
    /// ahead-behind values for the array of filtered references. Must be
    /// called after filter_refs() but before outputting the formatted refs.
    ///
    /// If this is not called, then any ahead-behind atoms will be blank.
    pub fn filter_ahead_behind(&mut self, r: &'static Repository) {
        let bases = |atom: &Rc<UsedAtom>| match (atom.atom_type, &atom.arg) {
            (AtomType::AheadBehind, AtomArg::Base(_, commit)) => Some(*commit),
            _ => None,
        };
        let mut commits: Vec<CommitRef> = used_atoms().iter().filter_map(bases).collect();
        let bases_nr = commits.len();
        if self.items.is_empty() || bases_nr == 0 {
            return;
        }

        let mut counts = Vec::new();
        let mut found = Vec::new();
        for (i, item) in self.items.iter().enumerate() {
            let Some(commit) = lookup_commit_reference_by_name(&item.refname) else { continue };
            let tip_index = commits.len();
            commits.push(commit);
            found.push(i);
            counts.extend((0..bases_nr).map(|base_index| AheadBehindCount {
                tip_index,
                base_index,
                ahead: 0,
                behind: 0,
            }));
        }

        ahead_behind(r, &commits, &mut counts);
        for (i, counts) in found.into_iter().zip(counts.chunks(bases_nr)) {
            self.items[i].counts = Some(counts.iter().map(|count| (count.ahead, count.behind)).collect());
        }
    }

    /// If the provided format includes is-base atoms, then compute the base checks
    /// for those tips against all refs.
    ///
    /// If this is not called, then any is-base atoms will be blank.
    pub fn filter_is_base(&mut self, r: &'static Repository) {
        let atoms = used_atoms();
        let tips: Vec<(&Vec<u8>, CommitRef)> = atoms
            .iter()
            .filter_map(|atom| match (atom.atom_type, &atom.arg) {
                (AtomType::IsBase, AtomArg::Base(name, commit)) => Some((name, *commit)),
                _ => None,
            })
            .collect();
        if self.items.is_empty() || tips.is_empty() {
            return;
        }

        let (mut bases, mut back_index) = (Vec::new(), Vec::new());
        for (i, item) in self.items.iter_mut().enumerate() {
            item.is_base = Some(vec![None; tips.len()]);
            if let Some(commit) = lookup_commit_reference_by_name_gently(&item.refname, true) {
                bases.push(commit);
                back_index.push(i);
            }
        }

        // As upstream does, only count the tips that have a base.
        let mut j = 0;
        for (name, tip) in tips {
            let Some(base_index) = get_branch_base_for_tip(r, tip, &bases) else { continue };
            // Store the string for use in output later.
            if let Some(is_base) = &mut self.items[back_index[base_index]].is_base {
                is_base[j] = Some(name.clone());
            }
            j += 1;
        }
    }

    /// `ref_array_sort()`
    pub fn sort(&mut self, sorting: &[RefSorting]) {
        let Some(first) = sorting.first() else { return };
        let atoms = used_atoms();
        // versioncmp() is no order with some suffixes: v1 < v1--rc < v1-rc < v1 with "-rc".
        merge_sort_by(&mut self.items, |a, b| {
            let cmp = sorting.iter().map(|s| cmp_ref_sorting(s, &atoms[s.atom], a, b)).find(|cmp| cmp.is_ne());
            cmp.unwrap_or_else(|| {
                if first.sort_flags & REF_SORTING_ICASE != 0 {
                    strcasecmp(&a.refname, &b.refname)
                } else {
                    a.refname.cmp(&b.refname)
                }
            })
        });
    }

    /// `print_formatted_ref_array()`: print up to maxcount ref_array elements to
    /// stdout using the given ref_format.
    pub fn print_formatted(&self, format: &RefFormat) {
        let total = usize::try_from(format.max_count).ok().filter(|&total| total != 0).unwrap_or(usize::MAX);
        for item in self.items.iter().take(total) {
            print_item(item, format, format.omit_empty);
        }
    }
}

impl RefArrayItem {
    /// `format_ref_array_item()`: based on the given format and quote_style, fill
    /// the buffer
    pub fn format(&self, format: &RefFormat, final_buf: &mut Vec<u8>) -> Result<(), Vec<u8>> {
        let mut state = RefFormatting::new(format.quote_style);
        let mut cp = &format.format[..];
        while let Some(sp) = find_next(cp) {
            let Some(ep) = cp[sp..].iter().position(|&c| c == b')').map(|ep| sp + ep) else {
                BUG!("unverified format string {}", b(&format.format));
            };
            state.append_literal(&cp[..sp]);
            let pos = parse_ref_filter_atom(format.use_color, &cp[sp + 2..ep])?;
            let value = &self.values()?[pos];
            state.handle(&used_atoms()[pos], value)?;
            cp = &cp[ep + 1..];
        }
        state.append_literal(cp);
        if format.need_color_reset_at_eol {
            state.append(GIT_COLOR_RESET);
        }
        if state.stack.len() > 1 {
            return Err(tr!("format: %(end) atom missing").0);
        }
        final_buf.extend_from_slice(&state.top().output);
        Ok(())
    }
}

/// Print a single ref, outside of any ref-filter. Note that the
/// name must be a fully qualified refname.
pub fn pretty_print_ref(name: &[u8], oid: ObjectId, peeled_oid: Option<ObjectId>, format: &RefFormat) {
    let mut item = RefArrayItem::new(name, oid, peeled_oid);
    item.kind = ref_kind_from_refname(name);
    print_item(&item, format, false);
}

/// Convert list of sort options into ref_sorting. The last option is the
/// primary key.
pub fn ref_sorting_options(options: &StringList) -> Vec<RefSorting> {
    let parse = |arg: &[u8]| {
        let mut s = RefSorting { atom: 0, sort_flags: 0 };
        let mut arg = arg;
        if let Some(rest) = arg.strip_prefix(b"-") {
            s.sort_flags |= REF_SORTING_REVERSE;
            arg = rest;
        }
        if let Some(rest) = arg.strip_prefix(b"version:").or_else(|| arg.strip_prefix(b"v:")) {
            s.sort_flags |= REF_SORTING_VERSION;
            arg = rest;
        }
        s.atom = parse_ref_filter_atom(GitColorbool::Unknown, arg).unwrap_or_else(|err| die!("{}", b(&err)));
        s
    };
    let mut sorting: Vec<RefSorting> = options.iter().map(|item| parse(&item.string)).collect();
    sorting.reverse();
    sorting
}

/// `OPT_REF_SORT()`
pub fn opt_ref_sort(var: &impl Slot<StringList>) -> Opt<'_> {
    opt_string_list(0, "sort", var, "key", "field name to sort on")
}

/// `OPT_REF_FILTER_EXCLUDE()`
pub fn opt_ref_filter_exclude(filter: &RefCell<RefFilter>) -> Opt<'_> {
    opt_callback(0, "exclude", "pattern", "exclude refs which match pattern", |_, arg, unset| {
        let exclude = &mut filter.borrow_mut().exclude;
        match arg {
            _ if unset => exclude.clear(),
            Some(arg) => exclude.push(arg.to_vec()),
            None => return -1,
        }
        0
    })
}

/// `parse_opt_merge_filter()`: function to parse --merged and --no-merged options
fn parse_opt_merge_filter(filter: &RefCell<RefFilter>, no: bool, arg: &[u8]) -> i32 {
    let r = the_repository();
    let Some(oid) = repo_get_oid(r, arg) else { die!("malformed object name {}", b(arg)) };
    let Some(merge_commit) = lookup_commit_reference_gently(r, &oid, false) else {
        return error!("option `{}' must point to a commit", if no { "no-merged" } else { "merged" });
    };
    let filter = &mut *filter.borrow_mut();
    let list = if no { &mut filter.unreachable_from } else { &mut filter.reachable_from };
    list.insert(0, merge_commit);
    0
}

fn opt_merge_filter<'a>(filter: &'a RefCell<RefFilter>, no: bool, h: &'a str) -> Opt<'a> {
    opt_callback(0, if no { "no-merged" } else { "merged" }, "commit", h, move |_, arg, _| {
        parse_opt_merge_filter(filter, no, arg.unwrap_or_default())
    })
    .flags(PARSE_OPT_LASTARG_DEFAULT | PARSE_OPT_NONEG)
    .defval("HEAD")
}

/// `OPT_MERGED()`
pub fn opt_merged<'a>(filter: &'a RefCell<RefFilter>, h: &'a str) -> Opt<'a> {
    opt_merge_filter(filter, false, h)
}

/// `OPT_NO_MERGED()`
pub fn opt_no_merged<'a>(filter: &'a RefCell<RefFilter>, h: &'a str) -> Opt<'a> {
    opt_merge_filter(filter, true, h)
}

fn add_commit(list: &mut Vec<CommitRef>, arg: &[u8]) -> i32 {
    let commits = Cell::default();
    let ret = parse_opt_commits(&commits, Some(arg), false);
    list.splice(0..0, list_iter(commits.get()));
    ret
}

/// The part of `OPT_CONTAINS()` that adds to the filter.
pub fn add_with_commit(filter: &RefCell<RefFilter>, arg: &[u8]) -> i32 {
    add_commit(&mut filter.borrow_mut().with_commit, arg)
}

/// The part of `OPT_NO_CONTAINS()` that adds to the filter.
pub fn add_no_commit(filter: &RefCell<RefFilter>, arg: &[u8]) -> i32 {
    add_commit(&mut filter.borrow_mut().no_commit, arg)
}
