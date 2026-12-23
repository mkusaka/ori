//! Names of objects. Ported from object-name.c, which is
//! Copyright (C) Linus Torvalds and others.

use crate::advice::{Advice, advice_enabled};
use crate::alloc::{CommitRef, ObjectRef};
use crate::commit::{
    clear_commit_marks, compare_commits_by_commit_date, list_iter, lookup_commit_reference,
    lookup_commit_reference_gently, pop_most_recent_commit,
};
use crate::commit_reach::repo_get_merge_bases;
use crate::config::config_error_nonbool;
use crate::cstdlib::strtol;
use crate::date::{DateModeType, approxidate_careful, show_date};
use crate::environment::{DEFAULT_ABBREV, MINIMUM_ABBREV};
use crate::hash::{HashAlgo, MAX_RAWSZ, ObjectId};
use crate::hex::{get_oid_hex, hexval};
use crate::object::{ObjectType, S_IFINVALID};
use crate::odb::ForEachObjectOptions;
use crate::oid_array::OidArray;
use crate::oidtree::OidPrefix;
use crate::path::repo_file_exists;
use crate::prio_queue::PrioQueue;
use crate::read_cache::IndexState;
use crate::refs::{
    REFNAME_ALLOW_ONELEVEL, Reference, ReflogCutoff, check_refname_format, get_main_ref_store, repo_dwim_log,
    repo_dwim_ref,
};
use crate::regex::{REG_EXTENDED, Regex};
use crate::repository::{Repository, the_repository};
use crate::setup::{is_inside_work_tree, prefix_path};
use crate::strbuf::istarts_with;
use crate::tag::{deref_tag, lookup_tag};
use crate::tree_walk::{FollowedEntry, get_tree_entry, get_tree_entry_follow_symlinks};
use crate::usage::{b, errno};
use crate::wrapper::is_missing_file_error;
use std::cell::Cell;

/// Flags of [`repo_get_oid_with_flags`].
pub const GET_OID_QUIETLY: u32 = 0o1;
pub const GET_OID_COMMIT: u32 = 0o2;
pub const GET_OID_COMMITTISH: u32 = 0o4;
pub const GET_OID_TREE: u32 = 0o10;
pub const GET_OID_TREEISH: u32 = 0o20;
pub const GET_OID_BLOB: u32 = 0o40;
pub const GET_OID_FOLLOW_SYMLINKS: u32 = 0o100;
pub const GET_OID_RECORD_PATH: u32 = 0o200;
pub const GET_OID_ONLY_TO_DIE: u32 = 0o4000;
pub const GET_OID_REQUIRE_PATH: u32 = 0o10000;
pub const GET_OID_HASH_ANY: u32 = 0o20000;
pub const GET_OID_SKIP_AMBIGUITY_CHECK: u32 = 0o40000;
pub const GET_OID_GENTLY: u32 = 0o100000;

pub const GET_OID_DISAMBIGUATORS: u32 =
    GET_OID_COMMIT | GET_OID_COMMITTISH | GET_OID_TREE | GET_OID_TREEISH | GET_OID_BLOB;

/// Remember to update object flag allocation in object.rs
const ONELINE_SEEN: u32 = 1 << 20;

/// `core.disambiguate`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum DisambiguateHint {
    #[default]
    None,
    Commit,
    Committish,
    Tree,
    Treeish,
    Blob,
}

impl DisambiguateHint {
    /// Whether the hint accepts an object. Must not be [`DisambiguateHint::None`].
    fn accepts(self, r: &'static Repository, oid: &ObjectId) -> bool {
        let Some(kind) = r.objects().object_type(oid) else { return false };
        // We need to do this the hard way...
        let peeled = || (kind == ObjectType::Tag).then(|| deref_tag(r, r.parse_object(oid), None)).flatten();
        match self {
            DisambiguateHint::None => BUG!("there is no hint"),
            DisambiguateHint::Commit => kind == ObjectType::Commit,
            DisambiguateHint::Committish => {
                kind == ObjectType::Commit || peeled().is_some_and(|o| o.type_() == ObjectType::Commit)
            }
            DisambiguateHint::Tree => kind == ObjectType::Tree,
            DisambiguateHint::Treeish => {
                let treeish = |ty| ty == ObjectType::Tree || ty == ObjectType::Commit;
                treeish(kind) || peeled().is_some_and(|o| treeish(o.type_()))
            }
            DisambiguateHint::Blob => kind == ObjectType::Blob,
        }
    }
}

thread_local! {
    static DEFAULT_DISAMBIGUATE_HINT: Cell<DisambiguateHint> = const { Cell::new(DisambiguateHint::None) };
}

pub fn set_disambiguate_hint_config(var: &[u8], value: Option<&[u8]>) -> i32 {
    let Some(value) = value else { return config_error_nonbool(var) };
    DEFAULT_DISAMBIGUATE_HINT.set(match value.to_ascii_lowercase().as_slice() {
        b"none" => DisambiguateHint::None,
        b"commit" => DisambiguateHint::Commit,
        b"committish" => DisambiguateHint::Committish,
        b"tree" => DisambiguateHint::Tree,
        b"treeish" => DisambiguateHint::Treeish,
        b"blob" => DisambiguateHint::Blob,
        _ => return error!("unknown hint type for '{}': {}", b(var), b(value)),
    });
    0
}

/// The failures of `enum get_oid_result`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GetOidError {
    /// The requested object is missing.
    MissingObject,
    ShortNameAmbiguous,
    /// The initial symlink is there, but (transitively) points to a missing
    /// in-tree file. This and the following only apply when symlinks are
    /// followed.
    DanglingSymlink,
    SymlinkLoop,
    /// Somewhere along the symlink chain, a path is requested which contains a
    /// file as a non-final element.
    NotDir,
}

/// `struct disambiguate_state`
struct DisambiguateState {
    repo: &'static Repository,
    hint: DisambiguateHint,
    candidate: Option<ObjectId>,
    candidate_checked: bool,
    candidate_ok: bool,
    hint_used: bool,
    ambiguous: bool,
}

impl DisambiguateState {
    fn new(repo: &'static Repository, hint: DisambiguateHint) -> Self {
        DisambiguateState {
            repo,
            hint,
            candidate: None,
            candidate_checked: false,
            candidate_ok: false,
            hint_used: false,
            ambiguous: false,
        }
    }

    /// `update_disambiguate_state()`: returns true to stop.
    fn update(&mut self, current: &ObjectId) -> bool {
        // The hash algorithm of current has already been filtered
        let Some(candidate) = self.candidate else {
            // this is the first candidate
            self.candidate = Some(*current);
            return false;
        };
        if candidate == *current {
            // the same as what we already have seen
            return false;
        }
        if self.hint == DisambiguateHint::None {
            // cannot disambiguate between the candidate and current
            self.ambiguous = true;
            return true;
        }
        if !self.candidate_checked {
            self.candidate_ok = self.hint.accepts(self.repo, &candidate);
            self.hint_used = true;
            self.candidate_checked = true;
        }
        if !self.candidate_ok {
            // discard the candidate; we know it does not satisfy the hint
            self.candidate = Some(*current);
            self.candidate_checked = false;
            return false;
        }
        // if we reach this point, we know the candidate satisfies the hint
        if self.hint.accepts(self.repo, current) {
            // if both current and candidate satisfy the hint, we cannot
            // disambiguate.
            self.candidate_ok = false;
            self.ambiguous = true;
        }
        // otherwise, current can be discarded and candidate is still good
        self.ambiguous
    }

    /// `finish_object_disambiguation()`
    fn finish(&mut self) -> Result<ObjectId, GetOidError> {
        if self.ambiguous {
            return Err(GetOidError::ShortNameAmbiguous);
        }
        let candidate = self.candidate.ok_or(GetOidError::MissingObject)?;
        if !self.candidate_checked {
            // If this is the only candidate, there is no point
            // calling the disambiguation hint callback.
            //
            // On the other hand, if the current candidate
            // replaced an earlier candidate that did _not_ pass
            // the disambiguation hint callback, then we do have
            // more than one objects that match the short name
            // given, so we should make sure this one matches;
            // otherwise, if we discovered this one and the one
            // that we previously discarded in the reverse order,
            // we would end up showing different results in the
            // same repository!
            self.candidate_ok = !self.hint_used || self.hint.accepts(self.repo, &candidate);
        }
        if self.candidate_ok { Ok(candidate) } else { Err(GetOidError::ShortNameAmbiguous) }
    }
}

fn parse_oid_prefix(name: &[u8], algo: Option<HashAlgo>) -> Option<OidPrefix> {
    let mut hash = [0; MAX_RAWSZ];
    for (i, &c) in name.iter().enumerate() {
        let val = hexval(c)?;
        *hash.get_mut(i / 2)? |= if i.is_multiple_of(2) { val << 4 } else { val };
    }
    Some(OidPrefix { hash, hexlen: name.len(), algo })
}

/// `%ad` with short dates and `%s` of `repo_format_commit_message()`, which is
/// part of pretty.c.
fn format_date_and_subject(commit: CommitRef) -> Vec<u8> {
    die!("not ported: formatting the ambiguous commit {}", commit.object.oid)
}

/// Appends a line of the list of candidates.
fn show_ambiguous_object(ds: &DisambiguateState, oid: &ObjectId, advice: &mut Vec<u8>) {
    let r = ds.repo;
    if ds.hint != DisambiguateHint::None && !ds.hint.accepts(r, oid) {
        return;
    }
    let hash = repo_find_unique_abbrev(r, oid, DEFAULT_ABBREV.get());
    let Some(ty) = r.objects().object_type(oid) else {
        addf!(*advice, "  {} [bad object]\n", hash);
        return;
    };
    match ty {
        ObjectType::Commit => {
            let desc = crate::commit::lookup_commit(r, oid).map_or_else(|| b" - ".to_vec(), format_date_and_subject);
            addf!(*advice, "  {} commit {}\n", hash, b(&desc));
        }
        ObjectType::Tag => match lookup_tag(r, oid).filter(|tag| tag.parse(r) == 0) {
            Some(tag) if tag.tag().is_some() => {
                let date = show_date(tag.date(), 0, &DateModeType::Short.into());
                addf!(*advice, "  {} tag {} - {}\n", hash, b(&date), b(tag.tag().unwrap_or_default()));
            }
            _ => addf!(*advice, "  {} [bad tag, could not parse it]\n", hash),
        },
        _ => addf!(*advice, "  {} {}\n", hash, ty.name()),
    }
}

fn sort_ambiguous_oid_array(r: &'static Repository, a: &mut [ObjectId]) {
    // Sorts by hash within the same object type, just as
    // for_each_unique() would do.
    //
    // Between object types show tags, then commits, and finally
    // trees and blobs.
    a.sort_by_cached_key(|oid| {
        let ty = match r.objects().object_type(oid) {
            None => -1,
            Some(ObjectType::Tag) => 0,
            Some(ObjectType::Commit) => 1,
            Some(ObjectType::Tree) => 2,
            Some(_) => 3,
        };
        (ty, oid.algo().format_id() != HashAlgo::Sha1.format_id(), *oid)
    });
}

fn get_short_oid(r: &'static Repository, name: &[u8], flags: u32) -> Result<ObjectId, GetOidError> {
    let algo = (flags & GET_OID_HASH_ANY == 0).then(|| r.hash_algo());
    if (name.len() as i32) < MINIMUM_ABBREV.get() || name.len() > 2 * MAX_RAWSZ {
        return Err(GetOidError::MissingObject);
    }
    let prefix = parse_oid_prefix(name, algo).ok_or(GetOidError::MissingObject)?;
    if (flags & GET_OID_DISAMBIGUATORS).count_ones() > 1 {
        BUG!("multiple get_short_oid disambiguator flags");
    }
    let hint = match flags & GET_OID_DISAMBIGUATORS {
        GET_OID_COMMIT => DisambiguateHint::Commit,
        GET_OID_COMMITTISH => DisambiguateHint::Committish,
        GET_OID_TREE => DisambiguateHint::Tree,
        GET_OID_TREEISH => DisambiguateHint::Treeish,
        GET_OID_BLOB => DisambiguateHint::Blob,
        _ => DEFAULT_DISAMBIGUATE_HINT.get(),
    };
    let mut ds = DisambiguateState::new(r, hint);
    let opts = ForEachObjectOptions { prefix: Some(prefix), ..Default::default() };
    r.objects().for_each_object(None, &opts, &mut |oid, _| i32::from(ds.update(oid)));
    let mut status = ds.finish();

    // If we didn't find it, do the usual reprepare() slow-path,
    // since the object may have recently been added to the repository
    // or migrated from loose to packed.
    if status == Err(GetOidError::MissingObject) {
        r.objects().reprepare();
        r.objects().for_each_object(None, &opts, &mut |oid, _| i32::from(ds.update(oid)));
        status = ds.finish();
    }

    if flags & GET_OID_QUIETLY == 0 && status == Err(GetOidError::ShortNameAmbiguous) {
        let hex_pfx = name.to_ascii_lowercase();
        error!("short object ID {} is ambiguous", b(&hex_pfx));

        // We may still have ambiguity if we simply saw a series of
        // candidates that did not satisfy our hint function. In
        // that case, we still want to show them, so disable the hint
        // function entirely.
        if !ds.ambiguous {
            ds.hint = DisambiguateHint::None;
        }
        let mut collect = Vec::new();
        repo_for_each_abbrev(r, &hex_pfx, algo, &mut |oid| {
            collect.push(*oid);
            0
        });
        sort_ambiguous_oid_array(r, &mut collect);
        let mut advice = Vec::new();
        for oid in &collect {
            show_ambiguous_object(&ds, oid, &mut advice);
        }
        advise!("The candidates are:\n{}", b(&advice));
    }
    status
}

/// Calls `f` once for each object whose name starts with `prefix` until it does
/// not return 0. Returns -1 if the prefix is invalid.
pub fn repo_for_each_abbrev(
    r: &'static Repository,
    prefix: &[u8],
    algo: Option<HashAlgo>,
    f: &mut dyn FnMut(&ObjectId) -> i32,
) -> i32 {
    let Some(prefix) = parse_oid_prefix(prefix, algo) else { return -1 };
    let opts = ForEachObjectOptions { prefix: Some(prefix), ..Default::default() };
    let mut collect = OidArray::default();
    let ret = r.objects().for_each_object(None, &opts, &mut |oid, _| {
        collect.append(*oid);
        0
    });
    if ret < 0 { -1 } else { collect.for_each_unique(f) }
}

/// `repo_peel_to_type()`: follows tags, and commits to their tree, until there
/// is an object of the expected type. If that is not possible, and `name` is
/// given, reports an error.
pub fn repo_peel_to_type(
    r: &'static Repository,
    name: Option<&[u8]>,
    o: Option<ObjectRef>,
    expected_type: ObjectType,
) -> Option<ObjectRef> {
    let mut o = o?;
    loop {
        if !o.parsed() {
            r.parse_object(&o.oid)?;
        }
        if expected_type == ObjectType::Any || o.type_() == expected_type {
            return Some(o);
        }
        o = if let Some(tag) = o.as_tag() {
            tag.tagged()?
        } else if let Some(commit) = o.as_commit() {
            commit.tree(r)?.obj()
        } else {
            if let Some(name) = name {
                error!(
                    "{}: expected {} type, but the object dereferences to {} type",
                    b(name),
                    expected_type.name(),
                    o.type_().name()
                );
            }
            return None;
        };
    }
}

/// `repo_find_unique_abbrev()`: the shortest unambiguous name with at least
/// `len` digits, or for a negative `len` with the default number of them.
pub fn repo_find_unique_abbrev(r: &'static Repository, oid: &ObjectId, len: i32) -> String {
    let hexsz = oid.algo().hexsz();
    let len = r.objects().find_abbrev_len(oid, u32::try_from(len).ok());
    let mut hex = oid.to_string();
    hex.truncate(len.map_or(hexsz, |len| len as usize));
    hex
}

/// Bits of [`InterpretBranchNameOptions::allowed`].
pub const INTERPRET_BRANCH_LOCAL: u32 = 1 << 0;
pub const INTERPRET_BRANCH_REMOTE: u32 = 1 << 1;
pub const INTERPRET_BRANCH_HEAD: u32 = 1 << 2;

#[derive(Clone, Copy, Default)]
pub struct InterpretBranchNameOptions {
    /// Allowable expansions; 0 for any, even outside of these namespaces.
    pub allowed: u32,
    /// Fail instead of dying if there is no upstream or push branch.
    pub nonfatal_dangling_mark: bool,
}

/// Whether the path has no other components than "." at its start.
fn ambiguous_path(path: &[u8]) -> bool {
    let mut slash = true;
    for &c in path {
        match c {
            b'/' if slash => break,
            b'/' => slash = true,
            b'.' => {}
            _ => slash = false,
        }
    }
    slash
}

/// The length of the first of `suffixes` that `string` starts with, or 0.
fn at_mark(string: &[u8], suffixes: [&[u8]; 2]) -> usize {
    suffixes.into_iter().find(|suffix| istarts_with(string, suffix)).map_or(0, <[u8]>::len)
}

fn upstream_mark(string: &[u8]) -> usize {
    at_mark(string, [b"@{upstream}", b"@{u}"])
}

fn push_mark(string: &[u8]) -> usize {
    at_mark(string, [b"@{push}", b"@{p}"])
}

fn get_oid_basic(r: &'static Repository, mut str: &[u8], flags: u32) -> Option<ObjectId> {
    let warn_ambiguous = |str: &[u8]| warning!("refname '{}' is ambiguous.", b(str));
    let quietly = flags & GET_OID_QUIETLY != 0;
    let algo = r.hash_algo();

    if str.len() == algo.hexsz()
        && let Some(oid) = get_oid_hex(str, algo)
    {
        if flags & GET_OID_SKIP_AMBIGUITY_CHECK == 0
            && r.warn_ambiguous_refs()
            && the_repository().cfg().warn_on_object_refname_ambiguity.get()
            && repo_dwim_ref(r, str, false).0 > 0
        {
            warn_ambiguous(str);
            if advice_enabled(Advice::ObjectNameWarning) {
                eprintf!(
                    "{}\n",
                    "Git normally never creates a ref that ends with 40 hex characters\n\
                     because it will be ignored when you just specify 40-hex. These refs\n\
                     may be created by mistake. For example,\n\
                     \n\
                     \x20 git switch -c $br $(git rev-parse ...)\n\
                     \n\
                     where \"$br\" is somehow empty and a 40-hex ref is created. Please\n\
                     examine these refs and maybe delete them. Turn this message off by\n\
                     running \"git config set advice.objectNameWarning false\""
                );
            }
        }
        return Some(oid);
    }

    // basic@{time or number or -number} format to query ref-log
    let mut reflog: &[u8] = b"";
    let mut nth_prior = false;
    if str.ends_with(b"}") {
        for at in (0..(str.len() + 1).saturating_sub(4)).rev() {
            if !str[at..].starts_with(b"@{") {
                continue;
            }
            if str[at + 2] == b'-' {
                if at != 0 {
                    // @{-N} not at start
                    return None;
                }
                nth_prior = true;
                continue;
            }
            if upstream_mark(&str[at..]) == 0 && push_mark(&str[at..]) == 0 {
                reflog = &str[at + 2..str.len() - 1];
                str = &str[..at];
            }
            break;
        }
    }

    // Accept only unambiguous ref paths.
    if !str.is_empty() && ambiguous_path(str) {
        return None;
    }

    if nth_prior {
        let mut buf = Vec::new();
        if interpret_nth_prior_checkout(r, str, &mut buf) > 0
            && buf.len() == algo.hexsz()
            && let Some(oid) = get_oid_hex(&buf, algo)
        {
            return Some(oid);
        }
    }

    let (refs_found, found) = if str.is_empty() && !reflog.is_empty() {
        // allow "@{...}" to mean the current branch reflog
        repo_dwim_ref(r, b"HEAD", quietly)
    } else if !reflog.is_empty() {
        repo_dwim_log(r, str)
    } else {
        repo_dwim_ref(r, str, quietly)
    };
    let (mut oid, real_ref) = found?;

    if r.warn_ambiguous_refs() && !quietly && (refs_found > 1 || get_short_oid(r, str, GET_OID_QUIETLY).is_ok()) {
        warn_ambiguous(str);
    }
    if reflog.is_empty() {
        return Some(oid);
    }

    // Is it asking for N-th entry, or approxidate?
    let mut nth = 0i32;
    for ch in reflog {
        if nth < 0 {
            break;
        }
        nth = if ch.is_ascii_digit() { nth.wrapping_mul(10).wrapping_add(i32::from(ch - b'0')) } else { -1 };
    }
    let mut at_time = 0;
    if nth >= 100_000_000 {
        at_time = nth as u64;
        nth = -1;
    } else if nth < 0 {
        let (time, errors) = approxidate_careful(reflog);
        if errors {
            return None;
        }
        at_time = time;
    }
    let mut cutoff = ReflogCutoff::default();
    if get_main_ref_store(r).read_ref_at(&real_ref, quietly, at_time, nth, &mut oid, &mut cutoff) != 0 {
        let str = if str.is_empty() { real_ref.strip_prefix(b"refs/heads/").unwrap_or(b"HEAD") } else { str };
        if at_time != 0 {
            if !quietly {
                let date = show_date(cutoff.time, cutoff.tz, &DateModeType::Rfc2822.into());
                warning!("log for '{}' only goes back to {}", b(str), b(&date));
            }
        } else if nth == cutoff.cnt && !oid.is_null() {
            // We were asked for the Nth reflog (counting
            // from 0), but there were only N entries.
            // read_ref_at() will have returned "1" to tell
            // us it did not find an entry, but it did
            // still fill in the oid with the "old" value,
            // which we can use.
        } else if flags & GET_OID_GENTLY == 0 {
            if quietly {
                crate::stdio::exit(128);
            }
            die!("log for '{}' only has {} entries", b(str), cutoff.cnt);
        }
        if flags & GET_OID_GENTLY != 0 {
            return None;
        }
    }
    Some(oid)
}

fn get_parent(r: &'static Repository, name: &[u8], idx: usize) -> Result<ObjectId, GetOidError> {
    let oid = get_oid_1(r, name, GET_OID_COMMITTISH)?;
    let commit = lookup_commit_reference(r, &oid).filter(|c| c.parse(r) == 0).ok_or(GetOidError::MissingObject)?;
    if idx == 0 {
        return Ok(commit.object.oid);
    }
    list_iter(commit.parents()).nth(idx - 1).map(|p| p.object.oid).ok_or(GetOidError::MissingObject)
}

fn get_nth_ancestor(r: &'static Repository, name: &[u8], generation: usize) -> Result<ObjectId, GetOidError> {
    let oid = get_oid_1(r, name, GET_OID_COMMITTISH)?;
    let mut commit = lookup_commit_reference(r, &oid).ok_or(GetOidError::MissingObject)?;
    for _ in 0..generation {
        if commit.parse(r) != 0 {
            return Err(GetOidError::MissingObject);
        }
        commit = list_iter(commit.parents()).next().ok_or(GetOidError::MissingObject)?;
    }
    Ok(commit.object.oid)
}

/// "ref^{type}" dereferences ref repeatedly until you cannot
/// dereference anymore, or you get an object of given type,
/// whichever comes first.  "ref^{}" means just dereference
/// tags until you get a non-tag.  "ref^0" is a shorthand for
/// "ref^{commit}".  "commit^{tree}" could be used to find the
/// top-level tree of the given commit.
fn peel_onion(r: &'static Repository, name: &[u8], lookup_flags: u32) -> Option<ObjectId> {
    if name.len() < 4 || !name.ends_with(b"}") {
        return None;
    }
    let caret = name.windows(2).rposition(|w| w == b"^{")?;
    // The type name, or the closing brace for empty
    let sp = &name[caret + 2..];
    let types: [(&[u8], ObjectType); 5] = [
        (b"commit}", ObjectType::Commit),
        (b"tag}", ObjectType::Tag),
        (b"tree}", ObjectType::Tree),
        (b"blob}", ObjectType::Blob),
        (b"object}", ObjectType::Any),
    ];
    let expected_type = match types.iter().find(|(prefix, _)| sp.starts_with(prefix)) {
        Some((_, ty)) => Some(*ty),
        None if sp[0] == b'}' => None,
        None if sp[0] == b'/' => Some(ObjectType::Commit),
        None => return None,
    };

    let lookup_flags = lookup_flags & !GET_OID_DISAMBIGUATORS
        | match expected_type {
            Some(ObjectType::Commit) => GET_OID_COMMITTISH,
            Some(ObjectType::Tree) => GET_OID_TREEISH,
            _ => 0,
        };
    let outer_name = &name[..caret];
    let o = r.parse_object(&get_oid_1(r, outer_name, lookup_flags).ok()?)?;
    let Some(expected_type) = expected_type else {
        let o = deref_tag(r, Some(o), Some(outer_name))?;
        return if o.parsed() { Some(o.oid) } else { r.parse_object(&o.oid).map(|_| o.oid) };
    };

    // At this point, the syntax look correct, so
    // if we do not get the needed object, we should
    // barf.
    let o = repo_peel_to_type(r, Some(name), Some(o), expected_type)?;
    // "$commit^{/foo}"; $commit^{/}: Some regex implementation may reject.
    // We don't need regex anyway. '' pattern always matches.
    if let Some(prefix) = sp.strip_prefix(b"/").filter(|p| *p != b"}")
        && let Some(commit) = o.as_commit()
    {
        return get_oid_oneline(r, &prefix[..prefix.len() - 1], &[commit]);
    }
    Some(o.oid)
}

/// Documentation/revisions.adoc says:
///    '<describeOutput>', e.g. 'v1.7.4.2-679-g3bee7fb'::
///      Output from `git describe`; i.e. a closest tag, optionally
///      followed by a dash and a number of commits, followed by a dash, a
///      'g', and an abbreviated object name.
///
/// which means that the stuff before '-g${HASH}' needs to be a valid
/// refname, a dash, and a non-negative integer.  This function verifies
/// that.
///
/// In particular, we do not want to treat
///   branchname:path/to/file/named/i-gaffed
/// as a request for commit affed.
///
/// More generally, we should probably not treat
///   'refs/heads/./../.../ ~^:/?*[////\\\&}/busted.lock-g050e0ef6ead'
/// as a request for object 050e0ef6ead either.
///
/// `name` is the ${REFNAME}-{INTEGER} part of the name.
fn ref_and_count_parts_valid(name: &[u8]) -> bool {
    // Ensure we have at least one digit after the dash
    let Some(dash) = name.iter().rposition(|c| !c.is_ascii_hexdigit()) else { return false };
    name[dash] == b'-' && dash + 1 < name.len() && check_refname_format(&name[..dash], REFNAME_ALLOW_ONELEVEL)
}

fn get_describe_name(r: &'static Repository, name: &[u8]) -> Option<ObjectId> {
    for i in (2..name.len()).rev() {
        // We must be looking at g in "SOMETHING-g"
        // for it to be describe output.
        if name[i] == b'g' && name[i - 1] == b'-' && ref_and_count_parts_valid(&name[..i - 1]) {
            return get_short_oid(r, &name[i + 1..], GET_OID_QUIETLY | GET_OID_COMMIT).ok();
        }
    }
    None
}

fn get_oid_1(r: &'static Repository, name: &[u8], lookup_flags: u32) -> Result<ObjectId, GetOidError> {
    // "name~3" is "name^^^", "name~" is "name~1", and "name^" is "name^1".
    if let Some(at) = name.iter().rposition(|c| !c.is_ascii_digit()).filter(|&at| matches!(name[at], b'~' | b'^')) {
        let (outer, digits) = (&name[..at], &name[at + 1..]);
        let mut num = 0u32;
        for digit in digits {
            num = num
                .checked_mul(10)
                .and_then(|num| num.checked_add(u32::from(digit - b'0')))
                .ok_or(GetOidError::MissingObject)?;
        }
        if digits.is_empty() {
            num = 1;
        } else if num > i32::MAX as u32 {
            return Err(GetOidError::MissingObject);
        }
        return if name[at] == b'^' {
            get_parent(r, outer, num as usize)
        } else {
            get_nth_ancestor(r, outer, num as usize)
        };
    }

    peel_onion(r, name, lookup_flags)
        .or_else(|| get_oid_basic(r, name, lookup_flags))
        // It could be describe output that is "SOMETHING-gXXXX"
        .or_else(|| get_describe_name(r, name))
        .map_or_else(|| get_short_oid(r, name, lookup_flags), Ok)
}

fn handle_one_ref(r: &'static Repository, ref_: &Reference<'_>, list: &mut Vec<CommitRef>) -> i32 {
    let object = r
        .parse_object(&ref_.oid)
        .and_then(|o| if o.as_tag().is_some() { deref_tag(r, Some(o), Some(ref_.name)) } else { Some(o) });
    list.extend(object.and_then(ObjectRef::as_commit));
    0
}

/// This interprets names like ':/Initial revision of "git"' by searching
/// through history and returning the first commit whose message starts
/// the given regular expression.
///
/// For negative-matching, prefix the pattern-part with '!-', like: ':/!-WIP'.
///
/// For a literal '!' character at the beginning of a pattern, you have to repeat
/// that, like: ':/!!foo'
///
/// For future extension, all other sequences beginning with ':/!' are reserved.
fn get_oid_oneline(r: &'static Repository, prefix: &[u8], list: &[CommitRef]) -> Option<ObjectId> {
    let (negative, prefix) = match prefix.strip_prefix(b"!") {
        None => (false, prefix),
        Some(rest) if rest.starts_with(b"-") => (true, &rest[1..]),
        Some(rest) if rest.starts_with(b"!") => (false, rest),
        Some(_) => return None,
    };
    let regex = Regex::new(prefix, REG_EXTENDED).ok()?;

    let mut copy = PrioQueue::new(|a: &CommitRef, b: &CommitRef| compare_commits_by_commit_date(*a, *b));
    for commit in list {
        commit.object.set_flags(ONELINE_SEEN);
        copy.put(*commit);
    }
    let mut found = None;
    while found.is_none() && !copy.is_empty() {
        let commit = pop_most_recent_commit(r, &mut copy, ONELINE_SEEN);
        if r.parse_object(&commit.object.oid).is_none() {
            continue;
        }
        let buf = commit.buffer(r);
        let text = buf.split(|&c| c == 0).next().unwrap_or_default();
        let body = text.windows(2).position(|w| w == b"\n\n").map(|p| &text[p + 2..]);
        if negative ^ body.is_some_and(|body| regex.is_match(body)) {
            found = Some(commit.object.oid);
        }
    }
    for commit in list {
        clear_commit_marks(*commit, ONELINE_SEEN);
    }
    found
}

/// Parse @{-N} syntax, return the number of characters parsed
/// if successful, 0 if there are not enough switches; otherwise signal an
/// error with negative value.
fn interpret_nth_prior_checkout(r: &'static Repository, name: &[u8], buf: &mut Vec<u8>) -> isize {
    let Some(number) = name.strip_prefix(b"@{-").filter(|n| !n.is_empty()) else { return -1 };
    let Some(brace) = number.iter().position(|&c| c == b'}') else { return -1 };
    let (nth, num_end) = strtol(number);
    if num_end != brace || nth <= 0 {
        return -1;
    }
    let mut remaining = nth as i32;
    let found = get_main_ref_store(r).for_each_reflog_ent_reverse(b"HEAD", &mut |ent| {
        let Some(from) = ent.msg.strip_prefix(b"checkout: moving from ") else { return 0 };
        let Some(len) = from.windows(4).position(|w| w == b" to ") else { return 0 };
        remaining = remaining.wrapping_sub(1);
        if remaining != 0 {
            return 0;
        }
        *buf = from[..len].to_vec();
        1 // we are done
    });
    if found > 0 { (brace + 4) as isize } else { 0 }
}

/// Like [`repo_get_oid`], and `A...B` is the only merge base of A and B.
pub fn repo_get_oid_mb(r: &'static Repository, name: &[u8]) -> Option<ObjectId> {
    let Some(dots) = name.windows(3).position(|w| w == b"...") else { return repo_get_oid(r, name) };
    let or_head = |name: &[u8], flags| {
        if name.is_empty() { repo_get_oid_with_flags(r, b"HEAD", flags).ok() } else { repo_get_oid_committish(r, name) }
    };
    let one = lookup_commit_reference_gently(r, &or_head(&name[..dots], 0)?, false)?;
    let two = lookup_commit_reference_gently(r, &or_head(&name[dots + 3..], GET_OID_COMMITTISH)?, false)?;
    match repo_get_merge_bases(r, one, two)?.as_slice() {
        [base] => Some(base.object.oid),
        _ => None,
    }
}

/// parse @something syntax, when 'something' is not {.*}
fn interpret_empty_at(name: &[u8], at: usize, buf: &mut Vec<u8>) -> isize {
    // make sure it's a single @, or @@{.*}, not @foo
    if at != 0 || !(name.len() == 1 || name[1..].starts_with(b"@{")) {
        return -1;
    }
    *buf = b"HEAD".to_vec();
    1
}

/// We have extra data after the first `len` bytes, which might need further
/// processing.
fn reinterpret(r: &'static Repository, name: &[u8], len: usize, buf: &mut Vec<u8>, allowed: u32) -> isize {
    let used = buf.len();
    let options = InterpretBranchNameOptions { allowed, nonfatal_dangling_mark: false };
    buf.extend_from_slice(&name[len..]);
    let mut tmp = Vec::new();
    let ret = repo_interpret_branch_name(r, buf, &mut tmp, &options);
    // that data was not interpreted, remove our cruft
    if ret < 0 {
        buf.truncate(used);
        return len as isize;
    }
    *buf = tmp;
    // tweak for size of {-N} versus expanded ref name
    ret - used as isize + len as isize
}

fn branch_interpret_allowed(refname: &[u8], allowed: u32) -> bool {
    allowed == 0
        || allowed & INTERPRET_BRANCH_LOCAL != 0 && refname.starts_with(b"refs/heads/")
        || allowed & INTERPRET_BRANCH_REMOTE != 0 && refname.starts_with(b"refs/remotes/")
}

/// `branch_get()` and `branch_get_upstream()` of remote.c. `None` is the current
/// branch; the error is a message.
fn branch_get_upstream(_branch: Option<&[u8]>) -> Result<Vec<u8>, Vec<u8>> {
    die!("not ported: finding the upstream branch")
}

/// `branch_get()` and `branch_get_push()` of remote.c.
fn branch_get_push(_branch: Option<&[u8]>) -> Result<Vec<u8>, Vec<u8>> {
    die!("not ported: finding the push destination of a branch")
}

fn interpret_branch_mark(
    r: &'static Repository,
    name: &[u8],
    at: usize,
    buf: &mut Vec<u8>,
    get_mark: fn(&[u8]) -> usize,
    get_data: fn(Option<&[u8]>) -> Result<Vec<u8>, Vec<u8>>,
    options: &InterpretBranchNameOptions,
) -> isize {
    let len = get_mark(&name[at..]);
    if len == 0 || name[..at].contains(&b':') {
        return -1;
    }
    let value = match get_data((at != 0).then_some(&name[..at])) {
        Ok(value) => value,
        Err(_) if options.nonfatal_dangling_mark => return -1,
        Err(err) => die!("{}", b(&err)),
    };
    if !branch_interpret_allowed(&value, options.allowed) {
        return -1;
    }
    *buf = get_main_ref_store(r).shorten_unambiguous_ref(&value, false);
    (len + at) as isize
}

/// This reads short-hand syntax that not only evaluates to a commit
/// object name, but also can act as if the end user spelled the name
/// of the branch from the command line.
///
/// - "@{-N}" finds the name of the Nth previous branch we were on, and
///   places the name of the branch in the given buf and returns the
///   number of characters parsed if successful.
///
/// - "<branch>@{upstream}" finds the name of the other ref that
///   <branch> is configured to merge with (missing <branch> defaults
///   to the current branch), and places the name of the branch in the
///   given buf and returns the number of characters parsed if
///   successful.
///
/// If the input is not of the accepted format, it returns a negative
/// number to signal an error.
///
/// If the input was ok but there are not N branch switches in the
/// reflog, it returns 0.
pub fn repo_interpret_branch_name(
    r: &'static Repository,
    name: &[u8],
    buf: &mut Vec<u8>,
    options: &InterpretBranchNameOptions,
) -> isize {
    let allowed = options.allowed;
    if allowed == 0 || allowed & INTERPRET_BRANCH_LOCAL != 0 {
        let len = interpret_nth_prior_checkout(r, name, buf);
        // Syntax Ok, but not enough switches, or consumed all
        if len == 0 || len == name.len() as isize {
            return len;
        }
        if len > 0 {
            return reinterpret(r, name, len as usize, buf, allowed);
        }
    }
    for at in (0..name.len()).filter(|&at| name[at] == b'@') {
        if allowed == 0 || allowed & INTERPRET_BRANCH_HEAD != 0 {
            let len = interpret_empty_at(name, at, buf);
            if len > 0 {
                return reinterpret(r, name, len as usize, buf, allowed);
            }
        }
        let len = interpret_branch_mark(r, name, at, buf, upstream_mark, branch_get_upstream, options);
        if len > 0 {
            return len;
        }
        let len = interpret_branch_mark(r, name, at, buf, push_mark, branch_get_push, options);
        if len > 0 {
            return len;
        }
    }
    -1
}

/// This is like `get_oid_basic()`, except it allows "object ID expressions",
/// notably "xyz^" for "parent of xyz". Accepts `GET_OID_*` flags.
pub fn repo_get_oid_with_flags(r: &'static Repository, name: &[u8], flags: u32) -> Result<ObjectId, GetOidError> {
    get_oid_with_context(r, name, flags).map(|(oid, _)| oid)
}

pub fn repo_get_oid(r: &'static Repository, name: &[u8]) -> Option<ObjectId> {
    repo_get_oid_with_flags(r, name, 0).ok()
}

/// Many callers know that the user meant to name a commit-ish by
/// syntactical positions where the object name appears.  Calling this
/// function allows the machinery to disambiguate shorter-than-unique
/// abbreviated object names between commit-ish and others.
///
/// Note that this does NOT error out when the named object is not a
/// commit-ish. It is merely to give a hint to the disambiguation
/// machinery.
pub fn repo_get_oid_committish(r: &'static Repository, name: &[u8]) -> Option<ObjectId> {
    repo_get_oid_with_flags(r, name, GET_OID_COMMITTISH).ok()
}

pub fn repo_get_oid_treeish(r: &'static Repository, name: &[u8]) -> Option<ObjectId> {
    repo_get_oid_with_flags(r, name, GET_OID_TREEISH).ok()
}

pub fn repo_get_oid_commit(r: &'static Repository, name: &[u8]) -> Option<ObjectId> {
    repo_get_oid_with_flags(r, name, GET_OID_COMMIT).ok()
}

pub fn repo_get_oid_tree(r: &'static Repository, name: &[u8]) -> Option<ObjectId> {
    repo_get_oid_with_flags(r, name, GET_OID_TREE).ok()
}

pub fn repo_get_oid_blob(r: &'static Repository, name: &[u8]) -> Option<ObjectId> {
    repo_get_oid_with_flags(r, name, GET_OID_BLOB).ok()
}

/// Must be called only when object_name:filename doesn't exist.
fn diagnose_invalid_oid_path(
    r: &'static Repository,
    prefix: &[u8],
    filename: &[u8],
    tree_oid: &ObjectId,
    object_name: &[u8],
) {
    if repo_file_exists(r, filename) {
        die!("path '{}' exists on disk, but not in '{}'", b(filename), b(object_name));
    }
    if is_missing_file_error(errno()) {
        let fullname = [prefix, filename].concat();
        if get_tree_entry(r, tree_oid, &fullname).is_some() {
            die!(
                "path '{}' exists, but not '{}'\nhint: Did you mean '{}:{}' aka '{}:./{}'?",
                b(&fullname),
                b(filename),
                b(object_name),
                b(&fullname),
                b(object_name),
                b(filename)
            );
        }
        die!("path '{}' does not exist in '{}'", b(filename), b(object_name));
    }
}

/// Must be called only when `:stage:filename` doesn't exist.
fn diagnose_invalid_index_path(istate: &IndexState, stage: u32, prefix: &[u8], filename: &[u8]) {
    let find = |name: &[u8]| {
        let (Ok(pos) | Err(pos)) = istate.name_pos(name);
        istate.get(pos).filter(|ce| !ce.is_sparse_dir() && ce.name() == name)
    };
    // Wrong stage number?
    if let Some(ce) = find(filename) {
        die!(
            "path '{}' is in the index, but not at stage {}\nhint: Did you mean ':{}:{}'?",
            b(filename),
            stage,
            ce.stage(),
            b(filename)
        );
    }
    // Confusion between relative and absolute filenames?
    let fullname = [prefix, filename].concat();
    if let Some(ce) = find(&fullname) {
        die!(
            "path '{}' is in the index, but not '{}'\nhint: Did you mean ':{}:{}' aka ':{}:./{}'?",
            b(&fullname),
            b(filename),
            ce.stage(),
            b(&fullname),
            ce.stage(),
            b(filename)
        );
    }
    if repo_file_exists(istate.repo, filename) {
        die!("path '{}' exists on disk, but not in the index", b(filename));
    }
    if is_missing_file_error(errno()) {
        die!("path '{}' does not exist (neither on disk nor in the index)", b(filename));
    }
}

fn resolve_relative_path(r: &'static Repository, rel: &[u8]) -> Option<Vec<u8>> {
    if !rel.starts_with(b"./") && !rel.starts_with(b"../") {
        return None;
    }
    if !r.is_the_repository() || !is_inside_work_tree(r) {
        die!("relative path syntax can't be used outside working tree");
    }
    // die() inside prefix_path() if resolved path is outside worktree
    Some(prefix_path(r, r.prefix.get(), rel))
}

/// `struct object_context`
#[derive(Clone, Debug, Default)]
pub struct ObjectContext {
    /// `S_IFINVALID` if the name has no path, and 0 for a symlink that points
    /// outside the repository.
    pub mode: u32,
    /// Only used for symlinks that point outside the repository, whose object
    /// name is null.
    pub symlink_path: Vec<u8>,
    /// The path (if any) found when resolving the name with
    /// [`GET_OID_RECORD_PATH`].
    pub path: Option<Vec<u8>>,
}

fn get_oid_with_context_1(
    r: &'static Repository,
    name: &[u8],
    flags: u32,
    prefix: &[u8],
) -> Result<(ObjectId, ObjectContext), GetOidError> {
    let only_to_die = flags & GET_OID_ONLY_TO_DIE != 0;
    let mut oc = ObjectContext { mode: S_IFINVALID, ..Default::default() };
    let err = match get_oid_1(r, name, flags) {
        Ok(_) if flags & GET_OID_REQUIRE_PATH != 0 => {
            die!("<object>:<path> required, only <object> '{}' given", b(name))
        }
        Ok(oid) => return Ok((oid, oc)),
        Err(err) => err,
    };
    // tree:path --> object name of path in tree
    // :path -> object name of absolute path in index
    // :./path -> object name of path relative to cwd in index
    // :[0-3]:path -> object name of path in index at stage
    // :/foo -> recent commit matching foo
    if let Some(rest) = name.strip_prefix(b":") {
        if !only_to_die && rest.len() > 1 && rest[0] == b'/' {
            let mut list = Vec::new();
            let refs = get_main_ref_store(r);
            refs.for_each_ref(&mut |ref_| handle_one_ref(r, ref_, &mut list));
            refs.head_ref(&mut |ref_| handle_one_ref(r, ref_, &mut list));
            // The last one comes first.
            list.reverse();
            return get_oid_oneline(r, &rest[1..], &list).map(|oid| (oid, oc)).ok_or(GetOidError::MissingObject);
        }
        let (stage, path) = match rest {
            [stage @ b'0'..=b'3', b':', path @ ..] => (u32::from(stage - b'0'), path),
            _ => (0, rest),
        };
        let path = resolve_relative_path(r, path).unwrap_or_else(|| path.to_vec());
        if r.index().nr() == 0 {
            r.read_index();
        }
        let index = r.index();
        let (Ok(pos) | Err(pos)) = index.name_pos(&path);
        let mut same_name = (pos..).map_while(|pos| index.get(pos)).take_while(|ce| ce.name() == path);
        if let Some(ce) = same_name.find(|ce| ce.stage() == stage) {
            if ce.is_sparse_dir() {
                if only_to_die {
                    diagnose_invalid_index_path(&index, stage, prefix, &path);
                }
                return Err(GetOidError::MissingObject);
            }
            oc.mode = ce.mode();
            oc.path = (flags & GET_OID_RECORD_PATH != 0).then_some(path);
            return Ok((ce.oid(), oc));
        }
        if only_to_die && rest.first().is_some_and(|&c| c != b'/') {
            diagnose_invalid_index_path(&index, stage, prefix, &path);
        }
        return Err(GetOidError::MissingObject);
    }

    let mut bracket_depth = 0;
    let mut chars = name.iter().enumerate();
    let mut colon = None;
    while let Some((i, &c)) = chars.next() {
        if matches!(c, b'@' | b'^') && name.get(i + 1) == Some(&b'{') {
            chars.next();
            bracket_depth += 1;
        } else if bracket_depth != 0 {
            bracket_depth -= i32::from(c == b'}');
        } else if c == b':' {
            colon = Some(i);
            break;
        }
    }
    let Some(colon) = colon else { return Err(err) };
    let (object_name, filename) = (&name[..colon], &name[colon + 1..]);
    let Ok(tree_oid) = get_oid_1(r, object_name, flags & !GET_OID_DISAMBIGUATORS | GET_OID_TREEISH) else {
        if only_to_die {
            die!("invalid object name '{}'.", b(object_name));
        }
        return Err(err);
    };
    let filename = resolve_relative_path(r, filename).unwrap_or_else(|| filename.to_vec());
    let oid = if flags & GET_OID_FOLLOW_SYMLINKS != 0 {
        match get_tree_entry_follow_symlinks(r, &tree_oid, &filename)? {
            FollowedEntry::Inside(oid, mode) => {
                oc.mode = mode;
                oid
            }
            FollowedEntry::Outside(path) => {
                oc.mode = 0;
                oc.symlink_path = path;
                r.hash_algo().null_oid()
            }
        }
    } else {
        let Some((oid, mode)) = get_tree_entry(r, &tree_oid, &filename) else {
            if only_to_die {
                diagnose_invalid_oid_path(r, prefix, &filename, &tree_oid, object_name);
            }
            return Err(GetOidError::MissingObject);
        };
        oc.mode = mode;
        oid
    };
    if flags & GET_OID_RECORD_PATH != 0 {
        oc.path = Some(filename);
    }
    Ok((oid, oc))
}

/// Call this function when you know "name" given by the end user must
/// name an object but it doesn't; the function _may_ die with a better
/// diagnostic message than "no such object 'name'", e.g. "Path 'doc' does not
/// exist in 'HEAD'" when given "HEAD:doc", or it may return in which case
/// you have a chance to diagnose the error further.
pub fn maybe_die_on_misspelt_object_name(r: &'static Repository, name: &[u8], prefix: Option<&[u8]>) {
    let _ = get_oid_with_context_1(r, name, GET_OID_ONLY_TO_DIE | GET_OID_QUIETLY, prefix.unwrap_or_default());
}

pub fn get_oid_with_context(
    r: &'static Repository,
    str: &[u8],
    flags: u32,
) -> Result<(ObjectId, ObjectContext), GetOidError> {
    if flags & GET_OID_FOLLOW_SYMLINKS != 0 && flags & GET_OID_ONLY_TO_DIE != 0 {
        BUG!("incompatible flags for get_oid_with_context");
    }
    get_oid_with_context_1(r, str, flags, b"")
}
