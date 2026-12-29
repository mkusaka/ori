//! The backend-independent part of the reference module. Ported from refs.c.
//!
//! Functions on a store are methods of [`RefStore`] and lose the `refs_`
//! prefix; those of a transaction are methods of [`RefTransaction`]. Errors of
//! transactions are appended to an `err` buffer, as upstream.

use crate::advice::Advice;
use crate::config::{config_error_nonbool, git_config_bool, parse_config_key};
use crate::cstdlib::StrCase;
use crate::ctype::{is_glob_special, isspace};
use crate::date::{DateModeType, Timestamp, show_date};
use crate::hash::ObjectId;
use crate::hook::{RunHooksOpt, run_hooks_opt};
use crate::lockfile::LOCK_SUFFIX;
use crate::object::{ObjectType, PEEL_OBJECT_VERIFY_TAGGED_OBJECT_TYPE, PeelStatus};
use crate::object_name::{InterpretBranchNameOptions, repo_interpret_branch_name};
use crate::odb::{ODB_HAS_OBJECT_FETCH_PROMISOR, ODB_HAS_OBJECT_RECHECK_PACKED, split_uri};
use crate::repository::{RefStorageFormat, Repository};
use crate::stdio::Stream;
use crate::string_list::StringList;
use crate::strmap::StrMap;
use crate::usage::{b, errno, set_errno, strerror};
use crate::wildmatch::wildmatch;
use crate::worktree::{Worktree, get_worktrees};
use crate::wrapper::{getenv, rename, rmdir, unlink};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::sync::OnceLock;

mod debug;
mod dispatch;
mod files_backend;
pub mod internal;
pub mod iterator;
mod packed_backend;
mod ref_cache;
mod reftable_backend;

use internal::*;
pub use internal::{RefResult, RefStore, RefTransaction, RefTransactionError, RefTransactionState, Refs};
use iterator::*;

/// Fails if the reference does not resolve to an object.
pub const RESOLVE_REF_READING: u32 = 1 << 0;
/// Only resolves the first level of a symbolic reference.
pub const RESOLVE_REF_NO_RECURSE: u32 = 1 << 1;
/// Allows badly named but safe references.
pub const RESOLVE_REF_ALLOW_BAD_NAME: u32 = 1 << 2;

pub const REF_ISSYMREF: u32 = 0x01;
pub const REF_ISPACKED: u32 = 0x02;
/// The reference cannot be resolved to an object name.
pub const REF_ISBROKEN: u32 = 0x04;
/// The name is not well-formed. A broken one also has `REF_ISBROKEN`.
pub const REF_BAD_NAME: u32 = 0x08;

/// Include broken references in an iteration.
pub const REFS_FOR_EACH_INCLUDE_BROKEN: u32 = 1 << 0;
/// Only traverse per-worktree references of the store.
pub const REFS_FOR_EACH_PER_WORKTREE_ONLY: u32 = 1 << 1;
/// Omit symbolic references that point nowhere; only with `INCLUDE_BROKEN`.
pub const REFS_FOR_EACH_OMIT_DANGLING_SYMREFS: u32 = 1 << 2;
/// Include root references like HEAD.
pub const REFS_FOR_EACH_INCLUDE_ROOT_REFS: u32 = 1 << 3;

/// The store is still being created and nobody else can use it.
pub const REF_TRANSACTION_FLAG_INITIAL: u32 = 1 << 0;
/// Individual updates may fail without failing the whole transaction.
pub const REF_TRANSACTION_ALLOW_FAILURE: u32 = 1 << 1;

/// Act on the reference directly instead of what it refers to.
pub const REF_NO_DEREF: u32 = 1 << 0;
/// Create a reflog even if configuration says otherwise.
pub const REF_FORCE_CREATE_REFLOG: u32 = 1 << 1;
/// Do not verify that the new value is an existing object.
pub const REF_SKIP_OID_VERIFICATION: u32 = 1 << 10;
/// Do not verify the name of the reference.
pub const REF_SKIP_REFNAME_VERIFICATION: u32 = 1 << 11;
pub const REF_SKIP_CREATE_REFLOG: u32 = 1 << 12;
/// Log the given old value instead of the one read from the reference.
pub const REF_LOG_USE_PROVIDED_OIDS: u32 = 1 << 13;
const REF_TRANSACTION_UPDATE_ALLOWED_FLAGS: u32 = REF_NO_DEREF
    | REF_FORCE_CREATE_REFLOG
    | REF_SKIP_OID_VERIFICATION
    | REF_SKIP_REFNAME_VERIFICATION
    | REF_SKIP_CREATE_REFLOG
    | REF_LOG_USE_PROVIDED_OIDS;

/// Prune loose references that have been packed.
pub const REFS_OPTIMIZE_PRUNE: u32 = 1 << 0;
/// Let heuristics decide whether to do anything.
pub const REFS_OPTIMIZE_AUTO: u32 = 1 << 1;

pub const EXPIRE_REFLOGS_DRY_RUN: u32 = 1 << 0;
pub const EXPIRE_REFLOGS_UPDATE_REF: u32 = 1 << 1;
pub const EXPIRE_REFLOGS_REWRITE: u32 = 1 << 2;

pub const REPO_MIGRATE_REF_STORAGE_FORMAT_DRYRUN: u32 = 1 << 0;
pub const REPO_MIGRATE_REF_STORAGE_FORMAT_SKIP_REFLOG: u32 = 1 << 1;

/// The store of a linked worktree is created.
pub const REF_STORE_CREATE_ON_DISK_IS_WORKTREE: u32 = 1 << 0;

/// Result of `read_symbolic_ref()` for an existing reference that is not
/// symbolic.
pub const NOT_A_SYMREF: i32 = -2;

/// `struct reference`: what iterations yield.
#[derive(Clone, Copy, Debug)]
pub struct Reference<'a> {
    pub name: &'a [u8],
    /// The target of a symbolic reference.
    pub target: Option<&'a [u8]>,
    pub oid: ObjectId,
    /// The peeled value if it is known; see [`Reference::peeled_oid`].
    pub peeled_oid: Option<ObjectId>,
    pub flags: u32,
}

impl Reference<'_> {
    /// `reference_get_peeled_oid()`: the fully peeled value, or `None` if the
    /// reference does not point at a tag.
    pub fn get_peeled_oid(&self, repo: &'static Repository) -> Option<ObjectId> {
        self.peeled_oid.or_else(|| match repo.peel_object(&self.oid, 0) {
            PeelStatus::Peeled(oid, _) => Some(oid),
            _ => None,
        })
    }
}

/// An entry of a reflog.
#[derive(Clone, Copy, Debug)]
pub struct ReflogEnt<'a> {
    pub refname: &'a [u8],
    pub old_oid: ObjectId,
    pub new_oid: ObjectId,
    /// `Name <email>`
    pub committer: &'a [u8],
    pub timestamp: Timestamp,
    pub tz: i32,
    /// Ends with a newline unless it is empty.
    pub msg: &'a [u8],
}

/// Decides which entries of a reflog to expire.
pub trait ReflogExpiryPolicy {
    /// Called once with the current value while the reference is locked.
    fn prepare(&mut self, refname: &[u8], oid: &ObjectId);
    fn should_prune(&mut self, ent: &ReflogEnt<'_>) -> bool;
    fn cleanup(&mut self);
}

#[derive(Clone, Copy, Default)]
pub struct RefsForEachRefOptions<'a> {
    pub prefix: Option<&'a [u8]>,
    /// Glob; without special characters, `/*` is implied. Relative to `prefix`,
    /// or to `refs/` without one.
    pub pattern: Option<&'a [u8]>,
    /// Prepended to the prefix and the excluded patterns.
    pub namespace: Option<&'a [u8]>,
    /// Hint for what the backend may skip; it can still yield such references.
    pub exclude_patterns: &'a [Vec<u8>],
    /// Number of bytes to remove from the names.
    pub trim_prefix: usize,
    /// `REFS_FOR_EACH_*`
    pub flags: u32,
}

pub struct RefsOptimizeOpts<'a> {
    pub flags: u32,
    /// `ref_excluded()` for the configured exclusions.
    pub excluded: &'a dyn Fn(&[u8]) -> bool,
    pub includes: &'a StringList,
}

/// Problems of references that fsck reports.
pub use crate::fsck::FsckMsgId as FsckRefMsg;

/// The part of `struct fsck_options` used here; implemented by fsck.
pub trait FsckRefReporter {
    fn verbose(&self) -> bool;
    /// `fsck_report_ref()`: `path` is that of `struct fsck_ref_report`.
    fn report_ref(&mut self, path: &[u8], id: FsckRefMsg, message: &[u8]) -> i32;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ActionOnErr {
    Msg,
    Die,
    Quiet,
}

/// `enum log_refs_config`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LogRefsConfig {
    None,
    Normal,
    Always,
}

/// What a reference is set to or expected to be.
#[derive(Clone, Copy, Debug)]
pub enum RefValue<'a> {
    Oid(&'a ObjectId),
    /// The target of a symbolic reference.
    Target(&'a [u8]),
}

impl<'a> RefValue<'a> {
    pub fn oid(self) -> Option<&'a ObjectId> {
        match self {
            RefValue::Oid(oid) => Some(oid),
            RefValue::Target(_) => None,
        }
    }

    pub fn target(self) -> Option<&'a [u8]> {
        match self {
            RefValue::Oid(_) => None,
            RefValue::Target(target) => Some(target),
        }
    }
}

fn ref_store_backend_init(format: RefStorageFormat, repo: &'static Repository, gitdir: &[u8], flags: u32) -> Refs {
    let payload = repo.ref_storage_payload.get();
    match format {
        RefStorageFormat::Files => files_backend::files_ref_store_init(repo, payload, gitdir, flags),
        RefStorageFormat::Reftable => reftable_backend::reftable_be_init(repo, payload, gitdir, flags),
        RefStorageFormat::Unknown => BUG!("reference backend is unknown"),
    }
}

impl RefStorageFormat {
    pub fn by_name(name: &[u8]) -> Option<RefStorageFormat> {
        match name {
            b"files" => Some(RefStorageFormat::Files),
            b"reftable" => Some(RefStorageFormat::Reftable),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            RefStorageFormat::Unknown => "unknown",
            RefStorageFormat::Files => "files",
            RefStorageFormat::Reftable => "reftable",
        }
    }

    /// Splits `<format>[://<payload>]`; the format is `Unknown` if there is
    /// no such format.
    pub fn by_uri(uri: &[u8]) -> (RefStorageFormat, Option<Vec<u8>>) {
        let (name, payload) = split_uri(uri);
        (Self::by_name(name).unwrap_or_default(), payload.map(<[u8]>::to_vec))
    }
}

/// How to handle various characters in reference names:
/// - 0: an acceptable character
/// - 1: end of component
/// - 2: `.`, look for a preceding `.` to reject `..`
/// - 3: `{`, look for a preceding `@` to reject `@{`
/// - 4: a bad character: ASCII control characters and `:?[\\^~`, space and tab
/// - 5: `*`, reject unless `REFNAME_REFSPEC_PATTERN` is set
#[rustfmt::skip]
static REFNAME_DISPOSITION: [u8; 128] = [
    1, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4,
    4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4,
    4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 2, 1,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 0, 4,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 0, 4, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 4, 4,
];

pub const REFNAME_ALLOW_ONELEVEL: u32 = 1;
pub const REFNAME_REFSPEC_PATTERN: u32 = 2;

/// Length of the first component of `refname`; 0 if it is empty and `None` if
/// it is not legal. With `sanitized`, problems are replaced instead.
fn check_refname_component(refname: &[u8], flags: &mut u32, mut sanitized: Option<&mut Vec<u8>>) -> Option<usize> {
    let component_start = sanitized.as_ref().map_or(0, |s| s.len());
    let mut last = 0;
    let mut len = 0;
    loop {
        let ch = refname.get(len).copied().unwrap_or(0);
        let disposition = REFNAME_DISPOSITION.get(usize::from(ch)).copied().unwrap_or(0);
        if disposition == 1 {
            break;
        }
        if let Some(s) = sanitized.as_deref_mut() {
            s.push(ch);
        }
        let bad = match disposition {
            2 => last == b'.',
            3 => last == b'@',
            4 => true,
            5 => {
                // Accept only a single asterisk for one side of a refspec.
                let allowed = *flags & REFNAME_REFSPEC_PATTERN != 0;
                *flags &= !REFNAME_REFSPEC_PATTERN;
                !allowed
            }
            _ => false,
        };
        if bad {
            let s = sanitized.as_deref_mut()?;
            s.pop();
            if disposition != 2 {
                s.push(b'-');
            }
        }
        last = ch;
        len += 1;
    }
    if len == 0 {
        return Some(0);
    }
    if refname[0] == b'.' {
        sanitized.as_deref_mut()?[component_start] = b'-';
    }
    if refname[..len].ends_with(LOCK_SUFFIX) {
        let s = sanitized?;
        while s.ends_with(LOCK_SUFFIX) {
            s.truncate(s.len() - LOCK_SUFFIX.len());
        }
    }
    Some(len)
}

fn check_or_sanitize_refname(mut refname: &[u8], mut flags: u32, mut sanitized: Option<&mut Vec<u8>>) -> bool {
    if refname == b"@" {
        match sanitized.as_deref_mut() {
            Some(s) => s.push(b'-'),
            None => return false,
        }
    }
    let mut component_count = 0;
    let len = loop {
        if let Some(s) = sanitized.as_deref_mut() {
            crate::strbuf::complete(s, b'/');
        }
        let Some(len) = check_refname_component(refname, &mut flags, sanitized.as_deref_mut()) else {
            return false;
        };
        if len == 0 && sanitized.is_none() {
            return false;
        }
        component_count += 1;
        if refname.get(len).is_none_or(|&c| c == 0) {
            break len;
        }
        refname = &refname[len + 1..];
    };
    if len > 0 && refname[len - 1] == b'.' && sanitized.is_none() {
        return false;
    }
    flags & REFNAME_ALLOW_ONELEVEL != 0 || component_count >= 2
}

/// Whether `refname` is well-formed.
pub fn check_refname_format(refname: &[u8], flags: u32) -> bool {
    check_or_sanitize_refname(refname, flags, None)
}

/// Appends a usable replacement for `refname`.
pub fn sanitize_refname_component(refname: &[u8], out: &mut Vec<u8>) {
    if !check_or_sanitize_refname(refname, REFNAME_ALLOW_ONELEVEL, Some(out)) {
        BUG!("sanitizing refname '{}' check returned error", crate::usage::b(refname));
    }
}

/// Namespaces of references with a special meaning to Git.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
pub enum RefNamespace {
    Head,
    Branches,
    Tags,
    /// The default refspec for new remotes copies references from refs/heads/
    /// on the remote into refs/remotes/<remote>/.
    RemoteRefs,
    /// The latest stash. Older ones can be found in the reflog.
    Stash,
    /// Allows Git to act as if one object name points to the content of
    /// another. Can be changed with `GIT_REPLACE_REF_BASE`.
    Replace,
    /// The tip of a parallel history that adds metadata to commits. Can be
    /// changed with `core.notesRef` or `GIT_NOTES_REF`.
    Notes,
    /// Written by the background fetch of maintenance.
    Prefetch,
    /// Used by the `label` command of the sequencer.
    Rewritten,
}

/// `enum decoration_type`
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum DecorationType {
    #[default]
    None,
    RefLocal,
    RefRemote,
    RefTag,
    RefStash,
    RefHead,
    Grafted,
}

#[derive(Clone, Copy, Debug)]
pub struct RefNamespaceInfo {
    pub ref_: &'static [u8],
    pub decoration: DecorationType,
    /// Match `ref_` exactly instead of as a prefix.
    pub exact: bool,
}

thread_local! {
    static REF_NAMESPACE: Cell<[RefNamespaceInfo; 9]> = Cell::new({
        let info = |ref_, decoration, exact| RefNamespaceInfo { ref_, decoration, exact };
        let replace = getenv("GIT_REPLACE_REF_BASE").unwrap_or_else(|| b"refs/replace/".to_vec());
        [
            info(b"HEAD", DecorationType::RefHead, true),
            info(b"refs/heads/", DecorationType::RefLocal, false),
            info(b"refs/tags/", DecorationType::RefTag, false),
            info(b"refs/remotes/", DecorationType::RefRemote, false),
            info(b"refs/stash", DecorationType::RefStash, true),
            info(crate::repository::leak(replace), DecorationType::Grafted, false),
            info(b"refs/notes/commit", DecorationType::None, true),
            info(b"refs/prefetch/", DecorationType::None, false),
            info(b"refs/rewritten/", DecorationType::None, false),
        ]
    });
}

/// `ref_namespace`, indexed by [`RefNamespace`].
pub fn ref_namespaces() -> [RefNamespaceInfo; 9] {
    REF_NAMESPACE.get()
}

pub fn ref_namespace(namespace: RefNamespace) -> RefNamespaceInfo {
    ref_namespaces()[namespace as usize]
}

pub fn update_ref_namespace(namespace: RefNamespace, ref_: &[u8]) {
    let mut infos = REF_NAMESPACE.get();
    infos[namespace as usize].ref_ = crate::repository::leak(ref_);
    REF_NAMESPACE.set(infos);
}

pub(crate) fn refs_fsck_ref(o: &mut dyn FsckRefReporter, path: &[u8], oid: &ObjectId) -> i32 {
    if oid.is_null() {
        return o.report_ref(path, FsckRefMsg::BadRefOid, &xstrfmt!("points to invalid object ID '{}'", oid));
    }
    0
}

pub(crate) fn refs_fsck_symref(o: &mut dyn FsckRefReporter, path: &[u8], refname: &[u8], target: &[u8]) -> i32 {
    let mut report =
        |bad: bool, id, msg: &str| bad && o.report_ref(path, id, &xstrfmt!("{} '{}'", msg, b(target))) != 0;
    let stripped_refname = parse_worktree_ref(refname).2;
    if report(
        stripped_refname == b"HEAD" && !target.starts_with(b"refs/heads/"),
        FsckRefMsg::BadHeadTarget,
        "HEAD points to non-branch",
    ) {
        return -1;
    }
    if is_root_ref(target) {
        return 0;
    }
    if report(!check_refname_format(target, 0), FsckRefMsg::BadReferentName, "points to invalid refname") {
        return -1;
    }
    if report(
        !target.starts_with(b"refs/") && !target.starts_with(b"worktrees/"),
        FsckRefMsg::SymrefTargetIsNotARef,
        "points to non-ref target",
    ) {
        return -1;
    }
    0
}

/// Whether deleting a loose reference by this name cannot do any damage. Does
/// not check that the name is legal.
///
/// A name that starts with `refs/` is safe if it has no `.`, `..` or empty
/// components. Others are safe if they consist of upper case characters and
/// `_`.
pub fn refname_is_safe(refname: &[u8]) -> bool {
    if let Some(rest) = refname.strip_prefix(b"refs/") {
        // For example, refs/foo/../bar is safe but refs/foo/../../bar is not.
        return !rest.is_empty()
            && !rest.starts_with(b"/")
            && !rest.ends_with(b"/")
            && crate::path::normalize_path(rest).as_deref() == Some(rest);
    }
    !refname.is_empty() && refname.iter().all(|c| c.is_ascii_uppercase() || *c == b'_')
}

/// Whether the reference can be resolved to an object in the database. Emits
/// an error message if that does not exist.
pub(crate) fn ref_resolves_to_object(refname: &[u8], repo: &'static Repository, oid: &ObjectId, flags: u32) -> bool {
    if flags & REF_ISBROKEN != 0 {
        return false;
    }
    if !repo.objects().has_object(oid, ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR) {
        error!("{} does not point to a valid object!", b(refname));
        return false;
    }
    true
}

pub fn has_glob_specials(pattern: &[u8]) -> bool {
    pattern.iter().any(|c| b"?*[".contains(c))
}

/// Completes a pattern for `for-each-ref`-like filters. The second value is
/// false if the pattern has glob characters.
pub fn normalize_glob_ref(prefix: Option<&[u8]>, pattern: &[u8]) -> (Vec<u8>, bool) {
    if pattern.starts_with(b"/") {
        BUG!("pattern must not start with '/'");
    }
    let mut normalized = match prefix {
        Some(prefix) => prefix.to_vec(),
        None if !pattern.starts_with(b"refs/") && pattern != b"HEAD" => b"refs/".to_vec(),
        None => Vec::new(),
    };
    normalized.extend_from_slice(pattern);
    if normalized.ends_with(b"/") {
        normalized.pop();
    }
    (normalized, !has_glob_specials(pattern))
}

pub fn prettify_refname(name: &[u8]) -> &[u8] {
    [b"refs/heads/".as_slice(), b"refs/tags/", b"refs/remotes/"]
        .iter()
        .find_map(|p| name.strip_prefix(*p))
        .unwrap_or(name)
}

/// What to put before and after an abbreviated name to look it up.
static REF_REV_PARSE_RULES: [(&[u8], &[u8]); 6] = [
    (b"", b""),
    (b"refs/", b""),
    (b"refs/tags/", b""),
    (b"refs/heads/", b""),
    (b"refs/remotes/", b""),
    (b"refs/remotes/", b"/HEAD"),
];

fn apply_parse_rule(rule: &(&[u8], &[u8]), name: &[u8]) -> Vec<u8> {
    [rule.0, name, rule.1].concat()
}

/// The part of `refname` between the prefix and the suffix of `rule`.
fn match_parse_rule<'a>(refname: &'a [u8], rule: &(&[u8], &[u8])) -> Option<&'a [u8]> {
    refname.strip_prefix(rule.0)?.strip_suffix(rule.1)
}

/// Whether the caller may have meant `full_name` with `abbrev_name`. The
/// magnitude of the result gives the precedence used for disambiguation; 0
/// means no.
pub fn refname_match(abbrev_name: &[u8], full_name: &[u8]) -> usize {
    REF_REV_PARSE_RULES
        .iter()
        .position(|rule| match_parse_rule(full_name, rule) == Some(abbrev_name))
        .map_or(0, |i| REF_REV_PARSE_RULES.len() - i)
}

/// Expands `prefix` by the rules for abbreviated names.
pub fn expand_ref_prefix(prefixes: &mut Vec<Vec<u8>>, prefix: &[u8]) {
    prefixes.extend(REF_REV_PARSE_RULES.iter().map(|rule| apply_parse_rule(rule, prefix)));
}

pub fn repo_default_branch_name(r: &'static Repository, quiet: bool) -> Vec<u8> {
    let env = getenv("GIT_TEST_DEFAULT_INITIAL_BRANCH_NAME").filter(|v| !v.is_empty());
    let name = env.or_else(|| r.config_get_string("init.defaultbranch")).unwrap_or_else(|| {
        if !quiet {
            advise_if_enabled!(
                Advice::DefaultBranchName,
                "Using '{}' as the name for the initial branch. This default branch name\n\
                 will change to \"main\" in Git 3.0. To configure the initial branch name\n\
                 to use in all of your new repositories, which will suppress this warning,\n\
                 call:\n\
                 \n\
                 \tgit config --global init.defaultBranch <name>\n\
                 \n\
                 Names commonly chosen instead of 'master' are 'main', 'trunk' and\n\
                 'development'. The just-created branch can be renamed via this command:\n\
                 \n\
                 \tgit branch -m <name>\n",
                "master"
            );
        }
        b"master".to_vec()
    });
    if !check_refname_format(&[b"refs/heads/", name.as_slice()].concat(), 0) {
        die!("invalid branch name: {} = {}", "init.defaultBranch", b(&name));
    }
    name
}

/// The expansion of a magic short-hand form to name a branch, or `string`.
fn substitute_branch_name(r: &'static Repository, string: &[u8], nonfatal_dangling_mark: bool) -> Vec<u8> {
    let options = InterpretBranchNameOptions { allowed: 0, nonfatal_dangling_mark };
    let mut buf = Vec::new();
    if repo_interpret_branch_name(r, string, &mut buf, &options) == string.len() as isize {
        return buf;
    }
    string.to_vec()
}

/// Appends the branch name after expanding short-hand forms. `allowed` is a
/// combination of `INTERPRET_BRANCH_*`.
pub fn copy_branchname(repo: &'static Repository, sb: &mut Vec<u8>, name: &[u8], allowed: u32) {
    let options = InterpretBranchNameOptions { allowed, nonfatal_dangling_mark: false };
    let used = usize::try_from(repo_interpret_branch_name(repo, name, sb, &options)).unwrap_or(0);
    sb.extend_from_slice(&name[used..]);
}

/// Writes the full name of the branch to `sb`, also if it is invalid.
pub fn check_branch_ref(repo: &'static Repository, sb: &mut Vec<u8>, name: &[u8]) -> bool {
    if crate::setup::have_repository() {
        copy_branchname(repo, sb, name, crate::object_name::INTERPRET_BRANCH_LOCAL);
    } else {
        sb.extend_from_slice(name);
    }
    // This must be done even if we end up rejecting the name; "branch -m" can
    // be used to correct earlier mistakes.
    sb.splice(0..0, *b"refs/heads/");
    !name.starts_with(b"-") && sb != b"refs/heads/HEAD" && check_refname_format(sb, 0)
}

pub fn check_tag_ref(sb: &mut Vec<u8>, name: &[u8]) -> bool {
    if name.starts_with(b"-") || name == b"HEAD" {
        return false;
    }
    *sb = [b"refs/tags/", name].concat();
    check_refname_format(sb, 0)
}

/// Looks up an abbreviated reference name. Returns the number of references
/// it can mean, and the value and the full name of the first one.
pub fn repo_dwim_ref(
    r: &'static Repository,
    str: &[u8],
    nonfatal_dangling_mark: bool,
) -> (usize, Option<(ObjectId, Vec<u8>)>) {
    expand_ref(r, &substitute_branch_name(r, str, nonfatal_dangling_mark))
}

pub fn expand_ref(repo: &'static Repository, str: &[u8]) -> (usize, Option<(ObjectId, Vec<u8>)>) {
    let refs = get_main_ref_store(repo);
    let mut found = None;
    let mut refs_found = 0;
    for rule in &REF_REV_PARSE_RULES {
        let fullref = apply_parse_rule(rule, str);
        match refs.resolve_ref_unsafe(&fullref, RESOLVE_REF_READING) {
            Ok(r) => {
                refs_found += 1;
                if found.is_none() {
                    found = Some((r.oid, r.name));
                }
                if !repo.warn_ambiguous_refs() {
                    break;
                }
            }
            Err(flag) if flag & REF_ISSYMREF != 0 && fullref != b"HEAD" => {
                warning!("ignoring dangling symref {}", b(&fullref));
            }
            Err(flag) if flag & REF_ISBROKEN != 0 && fullref.contains(&b'/') => {
                warning!("ignoring broken ref {}", b(&fullref));
            }
            Err(_) => {}
        }
    }
    (refs_found, found)
}

/// Like [`repo_dwim_ref`] for names of reflogs.
pub fn repo_dwim_log(r: &'static Repository, str: &[u8]) -> (usize, Option<(ObjectId, Vec<u8>)>) {
    let refs = get_main_ref_store(r);
    let str = substitute_branch_name(r, str, false);
    let mut found = None;
    let mut logs_found = 0;
    for rule in &REF_REV_PARSE_RULES {
        let path = apply_parse_rule(rule, &str);
        let Ok(ref_) = refs.resolve_ref_unsafe(&path, RESOLVE_REF_READING) else { continue };
        let it = if refs.reflog_exists(&path) {
            path
        } else if ref_.name != path && refs.reflog_exists(&ref_.name) {
            ref_.name
        } else {
            continue;
        };
        logs_found += 1;
        if found.is_none() {
            found = Some((ref_.oid, it));
        }
        if !r.warn_ambiguous_refs() {
            break;
        }
    }
    (logs_found, found)
}

pub fn is_per_worktree_ref(refname: &[u8]) -> bool {
    refname.starts_with(b"refs/worktree/")
        || refname.starts_with(b"refs/bisect/")
        || refname.starts_with(b"refs/rewritten/")
}

/// Files in the git directory that look like references but have special
/// contents.
pub fn is_pseudo_ref(refname: &[u8]) -> bool {
    refname == b"FETCH_HEAD" || refname == b"MERGE_HEAD"
}

fn is_root_ref_syntax(refname: &[u8]) -> bool {
    refname.iter().all(|c| c.is_ascii_uppercase() || *c == b'-' || *c == b'_')
}

/// Whether this is a reference that lives in the root of the git directory.
pub fn is_root_ref(refname: &[u8]) -> bool {
    const IRREGULAR_ROOT_REFS: [&[u8]; 6] = [
        b"HEAD",
        b"AUTO_MERGE",
        b"BISECT_EXPECTED_REV",
        b"NOTES_MERGE_PARTIAL",
        b"NOTES_MERGE_REF",
        b"MERGE_AUTOSTASH",
    ];
    is_root_ref_syntax(refname)
        && !is_pseudo_ref(refname)
        && (refname.ends_with(b"_HEAD") || IRREGULAR_ROOT_REFS.contains(&refname))
}

fn is_current_worktree_ref(ref_: &[u8]) -> bool {
    is_root_ref_syntax(ref_) || is_per_worktree_ref(ref_)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RefWorktreeType {
    /// Per-worktree reference of the current worktree.
    Current,
    /// `main-worktree/`
    Main,
    /// `worktrees/<name>/`
    Other,
    /// Shared by all worktrees.
    Shared,
}

/// Splits a worktree reference into the kind, the name of the worktree and the
/// name within it, which is empty for `worktrees/<name>`.
pub fn parse_worktree_ref(refname: &[u8]) -> (RefWorktreeType, Option<&[u8]>, &[u8]) {
    if let Some(rest) = refname.strip_prefix(b"worktrees/") {
        let Some(slash) = rest.iter().position(|&c| c == b'/') else {
            // An error condition; callers can tell because the name is empty.
            return (RefWorktreeType::Other, Some(rest), b"");
        };
        let bare = &rest[slash + 1..];
        if is_current_worktree_ref(bare) {
            return (RefWorktreeType::Other, Some(&rest[..slash]), bare);
        }
    }
    if let Some(bare) = refname.strip_prefix(b"main-worktree/")
        && is_current_worktree_ref(bare)
    {
        return (RefWorktreeType::Main, None, bare);
    }
    if is_current_worktree_ref(refname) {
        return (RefWorktreeType::Current, None, refname);
    }
    (RefWorktreeType::Shared, None, refname)
}

/// How long to retry acquiring the lock of a loose reference.
pub(crate) fn get_files_ref_lock_timeout_ms(repo: &'static Repository) -> i64 {
    static TIMEOUT_MS: OnceLock<i32> = OnceLock::new();
    i64::from(*TIMEOUT_MS.get_or_init(|| repo.config_get_int("core.filesreflocktimeout").unwrap_or(100)))
}

/// Collapses white space and removes it from both ends.
fn normalize_reflog_message(msg: Option<&[u8]>) -> Vec<u8> {
    let mut sb = Vec::new();
    let mut wasspace = true;
    for &c in msg.unwrap_or_default().iter().take_while(|c| **c != 0) {
        if wasspace && isspace(c) {
            continue;
        }
        wasspace = isspace(c);
        sb.push(if wasspace { b' ' } else { c });
    }
    crate::strbuf::rtrim(&mut sb);
    sb
}

pub fn refs_parse_log_all_ref_updates_config(value: Option<&[u8]>) -> LogRefsConfig {
    if value.is_some_and(|v| v.strcaseeq(b"always")) {
        LogRefsConfig::Always
    } else if git_config_bool(b"core.logallrefupdates", value) {
        LogRefsConfig::Normal
    } else {
        LogRefsConfig::None
    }
}

pub fn should_autocreate_reflog(log_all_ref_updates: LogRefsConfig, refname: &[u8]) -> bool {
    match log_all_ref_updates {
        LogRefsConfig::Always => true,
        LogRefsConfig::Normal => {
            refname.starts_with(b"refs/heads/")
                || refname.starts_with(b"refs/remotes/")
                || refname.starts_with(b"refs/notes/")
                || refname == b"HEAD"
        }
        LogRefsConfig::None => false,
    }
}

pub fn is_branch(refname: &[u8]) -> bool {
    refname == b"HEAD" || refname.starts_with(b"refs/heads/")
}

/// The reflog entry [`RefStore::read_ref_at`] stopped at.
#[derive(Default, Clone, Debug)]
pub struct ReflogCutoff {
    pub msg: Vec<u8>,
    pub time: Timestamp,
    pub tz: i32,
    /// Number of entries that were skipped.
    pub cnt: i32,
}

/// Adds a `transfer.hideRefs` or `<section>.hideRefs` value to `hide_refs`.
pub fn parse_hide_refs_config(var: &[u8], value: Option<&[u8]>, section: &[u8], hide_refs: &mut Vec<Vec<u8>>) -> i32 {
    if var == b"transfer.hiderefs" || parse_config_key(var, section) == Some((None, b"hiderefs")) {
        let Some(mut ref_) = value else { return config_error_nonbool(var) };
        while let Some(rest) = ref_.strip_suffix(b"/") {
            ref_ = rest;
        }
        hide_refs.push(ref_.to_vec());
    }
    0
}

/// Whether the reference should be hidden. `refname` is without the namespace,
/// and `None` if it is outside of it.
pub fn ref_is_hidden(refname: Option<&[u8]>, refname_full: &[u8], hide_refs: &[Vec<u8>]) -> bool {
    for pattern in hide_refs.iter().rev() {
        let mut m = pattern.as_slice();
        let neg = m.starts_with(b"!");
        m = &m[usize::from(neg)..];
        let mut subject = refname;
        if let Some(rest) = m.strip_prefix(b"^") {
            subject = Some(refname_full);
            m = rest;
        }
        if subject.and_then(|s| s.strip_prefix(m)).is_some_and(|p| p.is_empty() || p[0] == b'/') {
            return !neg;
        }
    }
    false
}

/// The hidden references as a hint for what an iteration may skip.
pub fn hidden_refs_to_excludes(hide_refs: &[Vec<u8>]) -> &[Vec<u8>] {
    // Later rules may override previous ones: with "refs/foo" and
    // "!refs/foo/bar", the latter must be shown. Neither is the stripping of
    // namespaces for '^' implemented. So do not skip anything if there are
    // such rules.
    if hide_refs.iter().any(|p| p.starts_with(b"!") || p.starts_with(b"^")) { &[] } else { hide_refs }
}

fn get_namespaced_exclude_patterns(exclude_patterns: &[Vec<u8>], namespace: &[u8]) -> Vec<Vec<u8>> {
    exclude_patterns.iter().map(|p| [namespace, p].concat()).collect()
}

/// An entry of `extras` within the directory `dirname`, which has a trailing
/// slash, that is not in `skip`. Both lists must be sorted.
pub(crate) fn find_descendant_ref<'a, T>(
    dirname: &[u8],
    extras: Option<&'a StringList<T>>,
    skip: Option<&StringList>,
) -> Option<&'a [u8]> {
    let extras = extras?;
    let (Ok(pos) | Err(pos)) = extras.find_insert_index(dirname);
    extras.items[pos..]
        .iter()
        .map(|i| i.string.as_slice())
        .take_while(|name| name.starts_with(dirname))
        .find(|name| !skip.is_some_and(|s| s.has_string(name)))
}

/// Groups the sorted patterns by their longest common literal prefixes.
fn find_longest_prefixes_1(out: &mut Vec<Vec<u8>>, prefix: &mut Vec<u8>, patterns: &[&[u8]]) {
    let at = prefix.len();
    let next = |p: &[u8]| p.get(at).copied();
    if patterns.iter().any(|p| next(p).is_none_or(is_glob_special)) {
        out.push(prefix.clone());
        return;
    }
    for group in patterns.chunk_by(|x, y| next(x) == next(y)) {
        prefix.push(group[0][at]);
        find_longest_prefixes_1(out, prefix, group);
        prefix.pop();
    }
}

fn find_longest_prefixes(patterns: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut sorted: Vec<&[u8]> = patterns.iter().map(Vec::as_slice).collect();
    sorted.sort_unstable();
    let mut out = Vec::new();
    find_longest_prefixes_1(&mut out, &mut Vec::new(), &sorted);
    out
}

/// What [`RefStore::resolve_ref_unsafe`] found.
#[derive(Clone, Debug)]
pub struct ResolvedRef {
    /// The non-symbolic reference that ultimately pointed at the object.
    pub name: Vec<u8>,
    /// Null if there is no value.
    pub oid: ObjectId,
    /// `REF_ISSYMREF`, `REF_ISPACKED`, `REF_ISBROKEN`, `REF_BAD_NAME`
    pub flags: u32,
}

impl RefStore {
    pub fn fsck(&'static self, o: &mut dyn FsckRefReporter, wt: &Worktree) -> i32 {
        if o.verbose() {
            eprintf!("{}\n", tr!("Checking references consistency"));
        }
        self.be.fsck(self, o, wt)
    }

    /// The value of a reference that exists.
    pub fn read_ref(&'static self, refname: &[u8]) -> Option<ObjectId> {
        self.resolve_ref_unsafe(refname, RESOLVE_REF_READING).ok().map(|r| r.oid)
    }

    pub fn ref_exists(&'static self, refname: &[u8]) -> bool {
        self.read_ref(refname).is_some()
    }

    /// Warns about symbolic references that point to one of the deleted
    /// `refnames`, which must be sorted.
    pub fn warn_dangling_symrefs(&'static self, fp: &mut Stream, indent: &str, dry_run: bool, refnames: &StringList) {
        let opts = RefsForEachRefOptions { flags: REFS_FOR_EACH_INCLUDE_BROKEN, ..Default::default() };
        self.for_each_ref_ext(&opts, &mut |ref_| {
            if ref_.flags & REF_ISSYMREF != 0
                && let Ok(target) = self.resolve_ref_unsafe(ref_.name, 0)
                && refnames.has_string(&target.name)
            {
                let (name, target) = (b(ref_.name), b(&target.name));
                if dry_run {
                    fp.printf(fmt!(_("{indent}{name} will become dangling after {target} is deleted\n")));
                } else {
                    fp.printf(fmt!(_("{indent}{name} has become dangling after {target} was deleted\n")));
                }
            }
            0
        });
    }

    fn for_each_in(&'static self, prefix: &[u8], f: &mut dyn FnMut(&Reference<'_>) -> i32) -> i32 {
        let opts = RefsForEachRefOptions { prefix: Some(prefix), trim_prefix: prefix.len(), ..Default::default() };
        self.for_each_ref_ext(&opts, f)
    }

    /// Names are passed without `refs/tags/`.
    pub fn for_each_tag_ref(&'static self, f: &mut dyn FnMut(&Reference<'_>) -> i32) -> i32 {
        self.for_each_in(b"refs/tags/", f)
    }

    pub fn for_each_branch_ref(&'static self, f: &mut dyn FnMut(&Reference<'_>) -> i32) -> i32 {
        self.for_each_in(b"refs/heads/", f)
    }

    pub fn for_each_remote_ref(&'static self, f: &mut dyn FnMut(&Reference<'_>) -> i32) -> i32 {
        self.for_each_in(b"refs/remotes/", f)
    }

    pub fn head_ref_namespaced(&'static self, f: &mut dyn FnMut(&Reference<'_>) -> i32) -> i32 {
        self.call_for_ref(&[crate::environment::get_git_namespace(), b"HEAD"].concat(), f)
    }

    /// Calls `f` for HEAD if it exists.
    pub fn head_ref(&'static self, f: &mut dyn FnMut(&Reference<'_>) -> i32) -> i32 {
        self.call_for_ref(b"HEAD", f)
    }

    pub(crate) fn call_for_ref(&'static self, name: &[u8], f: &mut dyn FnMut(&Reference<'_>) -> i32) -> i32 {
        match self.resolve_ref_unsafe(name, RESOLVE_REF_READING) {
            Ok(r) => f(&Reference { name, target: None, oid: r.oid, peeled_oid: None, flags: r.flags }),
            Err(_) => 0,
        }
    }

    pub fn delete_ref(
        &'static self,
        msg: Option<&[u8]>,
        refname: &[u8],
        old_oid: Option<&ObjectId>,
        flags: u32,
    ) -> i32 {
        let mut err = Vec::new();
        let mut transaction = self.transaction_begin(0);
        let ret = transaction
            .delete(refname, old_oid.map(RefValue::Oid), flags, msg, &mut err)
            .and_then(|()| transaction.commit(&mut err));
        if ret.is_err() {
            error!("{}", b(&err));
            return 1;
        }
        0
    }

    /// The value of the reference at `at_time`, or before the last `cnt`
    /// updates. Returns 0 if there is such an entry, and 1 if the oldest one
    /// was used. If `cnt` is 0 and the reflog is empty, returns 1 and leaves
    /// `oid` alone, which should have the current value.
    pub fn read_ref_at(
        &'static self,
        refname: &[u8],
        quietly: bool,
        at_time: Timestamp,
        mut cnt: i32,
        oid: &mut ObjectId,
        cutoff: &mut ReflogCutoff,
    ) -> i32 {
        let requested = cnt;
        let mut reccnt = 0;
        let mut found_it = false;
        // The old value of the previous record.
        let mut prev_ooid = self.repo.hash_algo().null_oid();
        self.for_each_reflog_ent_reverse(refname, &mut |e| {
            let found = e.timestamp <= at_time || cnt == 0;
            if found {
                *cutoff = ReflogCutoff { msg: e.msg.to_vec(), time: e.timestamp, tz: e.tz, cnt: reccnt };
                let date = || show_date(e.timestamp, e.tz, &DateModeType::Rfc2822.into());
                if !prev_ooid.is_null() {
                    *oid = e.new_oid;
                    if prev_ooid != e.new_oid {
                        warning!("log for ref {} has gap after {}", b(refname), b(&date()));
                    }
                } else if e.timestamp == at_time {
                    *oid = e.new_oid;
                } else if e.new_oid != *oid {
                    warning!("log for ref {} unexpectedly ended on {}", b(refname), b(&date()));
                }
                found_it = true;
            } else if cnt > 0 {
                cnt -= 1;
            }
            reccnt += 1;
            prev_ooid = e.old_oid;
            i32::from(found)
        });
        if reccnt == 0 {
            if requested == 0 {
                // The current value of the reference is the most reasonable
                // fallback.
                *cutoff = ReflogCutoff { msg: b"empty reflog".to_vec(), ..Default::default() };
                return 1;
            }
            if quietly {
                crate::stdio::exit(128);
            }
            die!("log for {} is empty", b(refname));
        }
        if found_it {
            return 0;
        }
        self.for_each_reflog_ent(refname, &mut |e| {
            *cutoff = ReflogCutoff { msg: e.msg.to_vec(), time: e.timestamp, tz: e.tz, cnt: reccnt };
            *oid = if at_time != 0 && e.old_oid.is_null() { e.new_oid } else { e.old_oid };
            // We just want the first entry.
            1
        });
        1
    }

    /// `ref_store_transaction_begin()`; `flags` are `REF_TRANSACTION_*`.
    pub fn transaction_begin(&'static self, flags: u32) -> RefTransaction {
        RefTransaction {
            ref_store: self,
            updates: Vec::new(),
            refnames: StringList::new(),
            state: RefTransactionState::Open,
            rejections: Vec::new(),
            backend_data: None,
            flags,
            max_index: 0,
        }
    }

    pub fn update_ref(
        &'static self,
        msg: Option<&[u8]>,
        refname: &[u8],
        new_oid: &ObjectId,
        old_oid: Option<&ObjectId>,
        flags: u32,
        onerr: ActionOnErr,
    ) -> i32 {
        let mut err = Vec::new();
        let mut t = self.transaction_begin(0);
        let ret = t
            .update(refname, Some(RefValue::Oid(new_oid)), old_oid.map(RefValue::Oid), flags, msg, &mut err)
            .and_then(|()| t.commit(&mut err));
        if ret.is_ok() {
            return 0;
        }
        drop(t);
        match onerr {
            ActionOnErr::Msg => {
                error!("update_ref failed for ref '{}': {}", b(refname), b(&err));
            }
            ActionOnErr::Die => die!("update_ref failed for ref '{}': {}", b(refname), b(&err)),
            ActionOnErr::Quiet => {}
        }
        1
    }

    /// The shortest name that still resolves to `refname`. If `strict`, all
    /// other rules must fail to resolve it.
    pub fn shorten_unambiguous_ref(&'static self, refname: &[u8], strict: bool) -> Vec<u8> {
        // Skip the first rule, it will always match.
        for (i, rule) in REF_REV_PARSE_RULES.iter().enumerate().skip(1).rev() {
            let Some(short_name) = match_parse_rule(refname, rule) else { continue };
            let rules_to_fail = if strict { REF_REV_PARSE_RULES.len() } else { i };
            // The short name is ambiguous if it resolves with a previous rule.
            let ambiguous = REF_REV_PARSE_RULES[..rules_to_fail]
                .iter()
                .enumerate()
                .any(|(j, rule)| i != j && self.ref_exists(&apply_parse_rule(rule, short_name)));
            if !ambiguous {
                return short_name.to_vec();
            }
        }
        refname.to_vec()
    }

    /// `refs_ref_iterator_begin()`: iterates over the references that start
    /// with `prefix`, removing `trim` bytes from their names.
    pub fn ref_iterator_begin(
        &'static self,
        prefix: &[u8],
        exclude_patterns: &[Vec<u8>],
        trim: usize,
        mut flags: u32,
    ) -> Box<dyn RefIterator> {
        let exclude_patterns: Vec<Vec<u8>> = exclude_patterns
            .iter()
            .filter(|p| !p.is_empty())
            .map(|p| {
                let mut p = p.clone();
                crate::strbuf::complete(&mut p, b'/');
                p
            })
            .collect();
        if flags & REFS_FOR_EACH_INCLUDE_BROKEN == 0 {
            static REF_PARANOIA: OnceLock<bool> = OnceLock::new();
            if *REF_PARANOIA.get_or_init(|| crate::parse::git_env_bool("GIT_REF_PARANOIA", true)) {
                flags |= REFS_FOR_EACH_INCLUDE_BROKEN | REFS_FOR_EACH_OMIT_DANGLING_SYMREFS;
            }
        }
        // This already takes care of the prefix, but we might need to trim.
        let iter = self.be.iterator_begin(self, prefix, &exclude_patterns, flags);
        if trim > 0 { prefix_ref_iterator_begin(iter, b"", trim) } else { iter }
    }

    /// Calls `f` for each selected reference in order of their names, until it
    /// returns nonzero, which is returned.
    pub fn for_each_ref_ext(
        &'static self,
        opts: &RefsForEachRefOptions<'_>,
        f: &mut dyn FnMut(&Reference<'_>) -> i32,
    ) -> i32 {
        if opts.trim_prefix > 0 {
            let Some(prefix) = opts.prefix else { BUG!("trimming only allowed with a prefix") };
            if prefix.len() == opts.trim_prefix && !prefix.ends_with(b"/") {
                BUG!("ref pattern must end in a trailing slash when trimming");
            }
        }
        let mut exclude_patterns = opts.exclude_patterns;
        let namespaced_exclude_patterns;
        let prefix = match opts.namespace {
            Some(namespace) => {
                namespaced_exclude_patterns = get_namespaced_exclude_patterns(exclude_patterns, namespace);
                exclude_patterns = &namespaced_exclude_patterns;
                [namespace, opts.prefix.unwrap_or(b"refs/")].concat()
            }
            None => opts.prefix.unwrap_or_default().to_vec(),
        };
        let Some(pattern) = opts.pattern else {
            let iter = self.ref_iterator_begin(&prefix, exclude_patterns, opts.trim_prefix, opts.flags);
            return do_for_each_ref_iterator(iter, f);
        };
        let mut real_pattern = match opts.prefix {
            Some(prefix) => prefix.to_vec(),
            None if !pattern.starts_with(b"refs/") => b"refs/".to_vec(),
            None => Vec::new(),
        };
        real_pattern.extend_from_slice(pattern);
        if !has_glob_specials(pattern) {
            // Append implied '/' '*' if not present.
            crate::strbuf::complete(&mut real_pattern, b'/');
            real_pattern.push(b'*');
        }
        // The pattern is expected to match on the full name, so trim here.
        let iter = self.ref_iterator_begin(&prefix, exclude_patterns, 0, opts.flags);
        do_for_each_ref_iterator(iter, &mut |ref_| {
            if !wildmatch(&real_pattern, ref_.name, 0) {
                return 0;
            }
            if opts.trim_prefix > 0 && ref_.name.len() <= opts.trim_prefix {
                BUG!("attempt to trim too many characters");
            }
            f(&Reference { name: &ref_.name[opts.trim_prefix..], ..*ref_ })
        })
    }

    pub fn for_each_ref(&'static self, f: &mut dyn FnMut(&Reference<'_>) -> i32) -> i32 {
        self.for_each_ref_ext(&RefsForEachRefOptions::default(), f)
    }

    pub fn for_each_replace_ref(&'static self, f: &mut dyn FnMut(&Reference<'_>) -> i32) -> i32 {
        let base = ref_namespace(RefNamespace::Replace).ref_;
        let opts = RefsForEachRefOptions {
            prefix: Some(base),
            trim_prefix: base.len(),
            flags: REFS_FOR_EACH_INCLUDE_BROKEN,
            ..Default::default()
        };
        self.for_each_ref_ext(&opts, f)
    }

    /// Iterates over the references below the longest literal prefixes of the
    /// given patterns. `opts` must not have a prefix.
    pub fn for_each_ref_in_prefixes(
        &'static self,
        prefixes: &[Vec<u8>],
        opts: &RefsForEachRefOptions<'_>,
        f: &mut dyn FnMut(&Reference<'_>) -> i32,
    ) -> i32 {
        if opts.prefix.is_some() {
            BUG!("refs_for_each_ref_in_prefixes called with specific prefix");
        }
        for prefix in find_longest_prefixes(prefixes) {
            let ret = self.for_each_ref_ext(&RefsForEachRefOptions { prefix: Some(&prefix), ..*opts }, f);
            if ret != 0 {
                return ret;
            }
        }
        0
    }

    fn read_special_head(
        &self,
        refname: &[u8],
        oid: &mut ObjectId,
        referent: &mut Vec<u8>,
        type_: &mut u32,
    ) -> Result<(), i32> {
        let mut content = Vec::new();
        if crate::strbuf::read_file(&mut content, &[self.gitdir(), b"/", refname].concat()) < 0 {
            return Err(errno());
        }
        files_backend::parse_loose_ref_contents(self.repo.hash_algo(), &content, oid, referent, type_).map(|_| ())
    }

    /// `refs_read_raw_ref()`: see the method of the backend.
    pub(crate) fn read_raw_ref(
        &'static self,
        refname: &[u8],
        oid: &mut ObjectId,
        referent: &mut Vec<u8>,
        type_: &mut u32,
    ) -> Result<(), i32> {
        if is_pseudo_ref(refname) {
            return self.read_special_head(refname, oid, referent, type_);
        }
        self.be.read_raw_ref(self, refname, oid, referent, type_)
    }

    /// Whether the reference can be read, without resolving it.
    fn raw_ref_exists(&'static self, refname: &[u8]) -> bool {
        self.read_raw_ref(refname, &mut self.repo.hash_algo().null_oid(), &mut Vec::new(), &mut 0).is_ok()
    }

    /// Appends the target of a symbolic reference to `referent` and returns 0,
    /// [`NOT_A_SYMREF`] or -1.
    pub fn read_symbolic_ref(&'static self, refname: &[u8], referent: &mut Vec<u8>) -> i32 {
        self.be.read_symbolic_ref(self, refname, referent)
    }

    /// Resolves a reference, recursively following symbolic ones;
    /// `resolve_flags` are `RESOLVE_REF_*`. If it cannot be resolved to an
    /// object, this fails with `RESOLVE_REF_READING`. Otherwise the value is
    /// null, and the name is that of the last reference that was tried, which
    /// is what an update should create.
    ///
    /// The error is the flags seen so far. They tell a missing reference from
    /// a dangling symbolic or a broken one.
    pub fn resolve_ref_unsafe(&'static self, refname: &[u8], resolve_flags: u32) -> Result<ResolvedRef, u32> {
        let null = self.repo.hash_algo().null_oid();
        let mut r = ResolvedRef { name: refname.to_vec(), oid: null, flags: 0 };
        let bad_name_allowed = |name: &[u8]| resolve_flags & RESOLVE_REF_ALLOW_BAD_NAME != 0 && refname_is_safe(name);
        if !check_refname_format(refname, REFNAME_ALLOW_ONELEVEL) {
            if !bad_name_allowed(refname) {
                return Err(0);
            }
            // We do not know whether the reference exists, so do not set
            // REF_ISBROKEN yet. It distinguishes invalid from missing ones.
            r.flags |= REF_BAD_NAME;
        }
        for _ in 0..SYMREF_MAXDEPTH {
            let mut read_flags = 0;
            let mut target = Vec::new();
            let result = self.read_raw_ref(&r.name, &mut r.oid, &mut target, &mut read_flags);
            r.flags |= read_flags;
            if let Err(failure_errno) = result {
                // In reading mode, references must eventually resolve.
                // Otherwise a missing one is OK. But the files backend may show
                // errors besides ENOENT if there are similarly-named ones.
                if resolve_flags & RESOLVE_REF_READING != 0
                    || ![libc::ENOENT, libc::EISDIR, libc::ENOTDIR].contains(&failure_errno)
                {
                    return Err(r.flags);
                }
                r.oid = null;
                if r.flags & REF_BAD_NAME != 0 {
                    r.flags |= REF_ISBROKEN;
                }
                return Ok(r);
            }
            if read_flags & REF_ISSYMREF == 0 {
                if r.flags & REF_BAD_NAME != 0 {
                    r.oid = null;
                    r.flags |= REF_ISBROKEN;
                }
                return Ok(r);
            }
            r.name = target;
            if resolve_flags & RESOLVE_REF_NO_RECURSE != 0 {
                r.oid = null;
                return Ok(r);
            }
            if !check_refname_format(&r.name, REFNAME_ALLOW_ONELEVEL) {
                if !bad_name_allowed(&r.name) {
                    return Err(r.flags);
                }
                r.flags |= REF_ISBROKEN | REF_BAD_NAME;
            }
        }
        Err(r.flags)
    }

    /// `ref_store_create_on_disk()`
    pub fn create_on_disk(&'static self, flags: u32, err: &mut Vec<u8>) -> i32 {
        let ret = self.be.create_on_disk(self, flags, err);
        if ret == 0 {
            // Stubs for linked worktrees are handled in the worktree code.
            if flags & REF_STORE_CREATE_ON_DISK_IS_WORKTREE == 0 && self.repo.ref_storage_payload.get().is_some() {
                let msg = b"repository uses alternate refs storage";
                refs_create_refdir_stubs(self.repo, self.repo.git_dir(), Some(msg));
            } else if self.be.name() != RefStorageFormat::Files.name() {
                let msg = xstrfmt!("this repository uses the {} format", self.be.name());
                refs_create_refdir_stubs(self.repo, self.gitdir(), Some(&msg));
            }
        }
        ret
    }

    /// `ref_store_remove_on_disk()`
    pub fn remove_on_disk(&'static self, err: &mut Vec<u8>) -> i32 {
        let mut ret = self.be.remove_on_disk(self, err);
        // Backends apart from the files backend create stubs; alternate ones
        // need those in the git directory.
        if ret != 0 || self.be.name() == RefStorageFormat::Files.name() || self.repo.ref_storage_payload.get().is_some()
        {
            return ret;
        }
        for (name, what, remove) in [
            ("HEAD", "stub HEAD", unlink as fn(&[u8]) -> i32),
            ("refs/heads", "stub heads", unlink),
            ("refs", "refs directory", rmdir),
        ] {
            if remove(&xstrfmt!("{}/{}", b(self.gitdir()), name)) < 0 {
                addf!(*err, "could not delete {}: {}", what, strerror(errno()));
                ret = -1;
            }
        }
        ret
    }

    /// `ref_store_release()`: closes files; the store must not be used again.
    pub(crate) fn release(&'static self) {
        self.be.release(self);
    }

    pub fn optimize(&'static self, opts: &RefsOptimizeOpts<'_>) -> i32 {
        self.be.optimize(self, opts)
    }

    pub fn optimize_required(&'static self, opts: &RefsOptimizeOpts<'_>) -> Result<bool, i32> {
        self.be.optimize_required(self, opts)
    }

    pub fn update_symref(&'static self, ref_: &[u8], target: &[u8], logmsg: Option<&[u8]>) -> i32 {
        self.update_symref_extended(ref_, target, logmsg, None, false)
    }

    /// Also writes the previous target to `referent`, or the value if the
    /// reference was not symbolic, in which case [`NOT_A_SYMREF`] is returned.
    /// With `create_only`, an existing reference is left alone.
    pub fn update_symref_extended(
        &'static self,
        ref_: &[u8],
        target: &[u8],
        logmsg: Option<&[u8]>,
        referent: Option<&mut Vec<u8>>,
        create_only: bool,
    ) -> i32 {
        let mut err = Vec::new();
        let mut transaction = self.transaction_begin(0);
        let value = RefValue::Target(target);
        let prepared = if create_only {
            transaction.create(ref_, value, REF_NO_DEREF, logmsg, &mut err)
        } else {
            transaction.update(ref_, Some(value), None, REF_NO_DEREF, logmsg, &mut err)
        }
        .map_err(|_| RefTransactionError::Generic)
        .and_then(|()| transaction.prepare(&mut err));
        let exists = create_only && prepared.is_err_and(|e| e.same_code(RefTransactionError::CreateExists));
        if prepared.is_err() && !exists {
            return error!("{}", b(&err));
        }
        let mut ret = 0;
        if let Some(referent) = referent
            && self.read_symbolic_ref(ref_, referent) == NOT_A_SYMREF
            && let Some(oid) = self.read_ref(ref_)
        {
            addf!(*referent, "{}", oid);
            ret = NOT_A_SYMREF;
        }
        if !exists && transaction.commit(&mut err).is_err() {
            return error!("{}", b(&err));
        }
        ret
    }

    /// Checks that none of the references conflicts with an existing one or
    /// another update, because one would be a directory of the other. Those in
    /// `skip`, which must be sorted, are ignored.
    ///
    /// `refnames` have the index of their update, so that updates of a batch
    /// can be rejected on their own; that needs `transaction`. The updates to
    /// compare with are `extras`, or those of the transaction without it.
    pub(crate) fn verify_refnames_available(
        &'static self,
        refnames: &StringList<usize>,
        extras: Option<&StringList<usize>>,
        skip: Option<&StringList>,
        mut transaction: Option<&mut RefTransaction>,
        initial_transaction: bool,
        err: &mut Vec<u8>,
    ) -> RefResult {
        let conflict = Err(RefTransactionError::NameConflict);
        let skipped = |name: &[u8]| skip.is_some_and(|s| s.has_string(name));
        let mut iter: Option<Box<dyn RefIterator>> = None;
        let mut conflicting_dirnames: HashSet<&[u8]> = HashSet::new();
        let mut dirnames: HashSet<&[u8]> = HashSet::new();
        // For the sake of comments, suppose that refname is "refs/foo/bar".
        'next_ref: for item in refnames.iter() {
            let refname = item.string.as_slice();
            let update_idx = item.util.unwrap_or(0);
            let reject = |transaction: &mut Option<&mut RefTransaction>, err: &mut Vec<u8>| {
                transaction
                    .as_deref_mut()
                    .is_some_and(|t| t.maybe_set_rejected(update_idx, RefTransactionError::NameConflict, err))
            };
            for (slash, _) in refname.iter().enumerate().filter(|(_, c)| **c == b'/') {
                // We are still at a leading directory of the name (e.g.,
                // "refs/foo"). A reference with that name is a conflict,
                // unless it is in skip.
                let dirname = &refname[..slash];
                if skipped(dirname) {
                    continue;
                }
                // Avoid checking common prefixes like "refs/heads/" repeatedly.
                if !dirnames.insert(dirname) {
                    continue;
                }
                if !initial_transaction && (conflicting_dirnames.contains(dirname) || self.raw_ref_exists(dirname)) {
                    addf!(*err, _("'{}' exists; cannot create '{}'"), b(dirname), b(refname));
                    if reject(&mut transaction, err) {
                        dirnames.remove(dirname);
                        conflicting_dirnames.insert(dirname);
                        continue 'next_ref;
                    }
                    return conflict;
                }
                let extras = extras.or_else(|| transaction.as_deref().map(|t| &t.refnames));
                if extras.is_some_and(|e| e.has_string(dirname)) {
                    addf!(*err, _("cannot process '{}' and '{}' at the same time"), b(refname), b(dirname));
                    if reject(&mut transaction, err) {
                        dirnames.remove(dirname);
                        continue 'next_ref;
                    }
                    return conflict;
                }
            }
            // We are at the leaf (e.g., "refs/foo/bar"). A name does not
            // conflict with itself, but those in "refs/foo/bar/" do.
            let dirname = [refname, b"/"].concat();
            if !initial_transaction {
                let iter = match &mut iter {
                    Some(iter) => {
                        if !iter.seek(&dirname, REF_ITERATOR_SEEK_SET_PREFIX) {
                            return conflict;
                        }
                        iter
                    }
                    None => iter.insert(self.ref_iterator_begin(&dirname, &[], 0, REFS_FOR_EACH_INCLUDE_BROKEN)),
                };
                loop {
                    match iter.advance() {
                        IterStatus::Done => break,
                        IterStatus::Error => BUG!("error while iterating over references"),
                        IterStatus::Ok => {}
                    }
                    let name = iter.current().name;
                    if skipped(name) {
                        continue;
                    }
                    addf!(*err, _("'{}' exists; cannot create '{}'"), b(name), b(refname));
                    if reject(&mut transaction, err) {
                        continue 'next_ref;
                    }
                    return conflict;
                }
            }
            let extras = extras.or_else(|| transaction.as_deref().map(|t| &t.refnames));
            if let Some(extra_refname) = find_descendant_ref(&dirname, extras, skip) {
                addf!(*err, _("cannot process '{}' and '{}' at the same time"), b(refname), b(extra_refname));
                if !reject(&mut transaction, err) {
                    return conflict;
                }
            }
        }
        Ok(())
    }

    /// `refs_verify_refname_available()`
    pub fn verify_refname_available(
        &'static self,
        refname: &[u8],
        extras: Option<&StringList<usize>>,
        skip: Option<&StringList>,
        err: &mut Vec<u8>,
    ) -> RefResult {
        let mut refnames = StringList::new();
        refnames.append(refname);
        self.verify_refnames_available(&refnames, extras, skip, None, false, err)
    }

    /// Calls `f` with the name of each reference that has a reflog.
    pub fn for_each_reflog(&'static self, f: &mut dyn FnMut(&[u8]) -> i32) -> i32 {
        do_for_each_ref_iterator(self.be.reflog_iterator_begin(self), &mut |ref_| f(ref_.name))
    }

    /// Newest entry first.
    pub fn for_each_reflog_ent_reverse(&'static self, refname: &[u8], f: &mut dyn FnMut(&ReflogEnt<'_>) -> i32) -> i32 {
        self.be.for_each_reflog_ent_reverse(self, refname, f)
    }

    /// Oldest entry first. Returns -1 if there is no reflog, or the first
    /// nonzero result of `f`.
    pub fn for_each_reflog_ent(&'static self, refname: &[u8], f: &mut dyn FnMut(&ReflogEnt<'_>) -> i32) -> i32 {
        self.be.for_each_reflog_ent(self, refname, f)
    }

    pub fn reflog_exists(&'static self, refname: &[u8]) -> bool {
        self.be.reflog_exists(self, refname)
    }

    pub fn create_reflog(&'static self, refname: &[u8], err: &mut Vec<u8>) -> i32 {
        self.be.create_reflog(self, refname, err)
    }

    pub fn delete_reflog(&'static self, refname: &[u8]) -> i32 {
        self.be.delete_reflog(self, refname)
    }

    /// Expires the entries `policy` selects; `flags` are `EXPIRE_REFLOGS_*`.
    pub fn reflog_expire(&'static self, refname: &[u8], flags: u32, policy: &mut dyn ReflogExpiryPolicy) -> i32 {
        self.be.reflog_expire(self, refname, flags, policy)
    }

    /// Deletes the references in one transaction.
    pub fn delete_refs(&'static self, logmsg: Option<&[u8]>, refnames: &StringList, flags: u32) -> i32 {
        if refnames.is_empty() {
            return 0;
        }
        let mut err = Vec::new();
        let mut failures = false;
        // The old values are not checked, so the individual updates can't
        // fail, and all of them fit into a single transaction.
        let mut transaction = self.transaction_begin(0);
        for refname in refnames.strings() {
            if transaction.delete(refname, None, flags, logmsg, &mut err).is_err() {
                warning!("could not delete reference {}: {}", b(refname), b(&err));
                err.clear();
                failures = true;
            }
        }
        if let Err(ret) = transaction.commit(&mut err) {
            if refnames.len() == 1 {
                error!("could not delete reference {}: {}", b(&refnames.items[0].string), b(&err));
            } else {
                error!("could not delete references: {}", b(&err));
            }
            return ret.code();
        }
        -i32::from(failures)
    }

    pub fn rename_ref(&'static self, oldref: &[u8], newref: &[u8], logmsg: Option<&[u8]>) -> i32 {
        self.be.rename_ref(self, oldref, newref, &normalize_reflog_message(logmsg))
    }

    pub fn copy_existing_ref(&'static self, oldref: &[u8], newref: &[u8], logmsg: Option<&[u8]>) -> i32 {
        self.be.copy_ref(self, oldref, newref, &normalize_reflog_message(logmsg))
    }
}

/// Makes a directory look like a repository to older programs although its
/// references are stored elsewhere.
pub(crate) fn refs_create_refdir_stubs(repo: &'static Repository, refdir: &[u8], refs_heads_content: Option<&[u8]>) {
    let write_stub = |name: &str, content: &[u8]| {
        let path = xstrfmt!("{}/{}", b(refdir), name);
        crate::wrapper::write_file_buf(&path, &[content, b"\n"].concat());
        crate::path::adjust_shared_perm(repo, &path);
    };
    write_stub("HEAD", b"ref: refs/heads/.invalid");
    crate::path::safe_create_dir(repo, &[refdir, b"/refs"].concat(), true);
    if let Some(content) = refs_heads_content {
        write_stub("refs/heads", content);
    }
}

/// The value of a reference in the submodule at `submodule`.
pub fn repo_resolve_gitlink_ref(r: &'static Repository, submodule: &[u8], refname: &[u8]) -> Option<ObjectId> {
    let r = repo_get_submodule_ref_store(r, submodule)?.resolve_ref_unsafe(refname, 0).ok()?;
    (!r.oid.is_null()).then_some(r.oid)
}

pub fn get_main_ref_store(r: &'static Repository) -> Refs {
    thread_local!(static INITIALIZING: Cell<bool> = const { Cell::new(false) });
    if let Some(refs) = r.refs_private.get() {
        return refs;
    }
    if !r.has_git_dir() {
        BUG!("attempting to get main_ref_store outside of repository");
    }
    if INITIALIZING.replace(true) {
        BUG!("initialization of main ref store is recursing");
    }
    let refs = ref_store_backend_init(r.ref_storage_format.get(), r, r.git_dir(), REF_STORE_ALL_CAPS);
    let refs = debug::maybe_debug_wrap_ref_store(r.git_dir(), refs);
    r.refs_private.set(Some(refs));
    INITIALIZING.set(false);
    refs
}

/// Stores of submodules or worktrees by path or id.
pub(crate) type RefStoreMap = RefCell<StrMap<Refs>>;

fn register_ref_store_map(map: &RefStoreMap, type_: &str, refs: Refs, name: &[u8]) {
    if map.borrow_mut().put(name, refs).is_some() {
        BUG!("{} ref_store '{}' initialized twice", type_, b(name));
    }
}

/// The read-only store of the submodule at `submodule`, or `None` if there is
/// no such repository.
pub fn repo_get_submodule_ref_store(repo: &'static Repository, submodule: &[u8]) -> Option<Refs> {
    let mut submodule = submodule;
    while let Some(rest) = submodule.strip_suffix(b"/") {
        submodule = rest;
    }
    if submodule.is_empty() {
        return None;
    }
    if let Some(refs) = repo.submodule_ref_stores.borrow().get(submodule) {
        return Some(refs);
    }
    if !crate::setup::is_nonbare_repository_dir(submodule) {
        return None;
    }
    let gitdir = crate::submodule::submodule_to_gitdir(repo, submodule)?;
    let subrepo = Repository::submodule_init(repo, submodule, None)?;
    let format = subrepo.ref_storage_format.get();
    let refs = ref_store_backend_init(format, subrepo, &gitdir, REF_STORE_READ | REF_STORE_ODB);
    register_ref_store_map(&repo.submodule_ref_stores, "submodule", refs, submodule);
    Some(refs)
}

pub fn get_worktree_ref_store(wt: &Worktree) -> Refs {
    let repo = wt.repo;
    if wt.is_current {
        return get_main_ref_store(repo);
    }
    let id = wt.id.as_deref().unwrap_or(b"/");
    if let Some(refs) = repo.worktree_ref_stores.borrow().get(id) {
        return refs;
    }
    let gitdir = match &wt.id {
        Some(id) => crate::path::repo_common_path(repo, [b"worktrees/", id.as_slice()].concat()),
        None => repo.common_dir().to_vec(),
    };
    let refs = ref_store_backend_init(repo.ref_storage_format.get(), repo, &gitdir, REF_STORE_ALL_CAPS);
    register_ref_store_map(&repo.worktree_ref_stores, "worktree", refs, id);
    refs
}

/// Releases the stores of a repository that is cleared.
pub(crate) fn repo_release_ref_stores(repo: &Repository) {
    let stores = |map: &RefStoreMap| map.take().into_values();
    let main = repo.refs_private.take();
    for refs in main.into_iter().chain(stores(&repo.submodule_ref_stores)).chain(stores(&repo.worktree_ref_stores)) {
        refs.release();
    }
}

impl Drop for RefTransaction {
    fn drop(&mut self) {
        if self.state == RefTransactionState::Prepared && !std::thread::panicking() {
            BUG!("free called on a prepared reference transaction");
        }
    }
}

/// A failed lock attempt must leave errno available to the retry loop.
fn read_after_hold<T>(hold: impl FnOnce() -> i32, read: impl FnOnce() -> T) -> Option<T> {
    (hold() >= 0).then(read)
}

/// Reftable locks the stacks of all original updates before reading any
/// old value. Preparing those updates may enqueue further updates.
fn prepare_after_locks<C, E>(
    mut context: C,
    count: usize,
    mut lock: impl FnMut(&mut C, usize) -> Result<(), E>,
    prepare: impl FnOnce(C) -> Result<(), E>,
) -> Result<(), E> {
    for idx in 0..count {
        lock(&mut context, idx)?;
    }
    prepare(context)
}

/// The two backends report the same old-OID failures, but only reftable
/// translates these messages here. Symbolic target checks are separate.
#[derive(PartialEq, Eq)]
enum OldOidCheck {
    Match,
    Dangling,
    Exists,
    Missing,
    Different,
}

fn needs_old_oid(flags: u32) -> bool {
    flags & (REF_LOG_ONLY | REF_HAVE_OLD) == REF_HAVE_OLD
}

fn compare_old_oid(flags: u32, current: &ObjectId, old: &ObjectId, referent: &[u8]) -> OldOidCheck {
    if current == old {
        // A null OID can mean a dangling symref. Do not overwrite the
        // symref itself when the caller asked for creation.
        if flags & REF_NO_DEREF != 0 && !referent.is_empty() && current.is_null() {
            OldOidCheck::Dangling
        } else {
            OldOidCheck::Match
        }
    } else if old.is_null() {
        OldOidCheck::Exists
    } else if current.is_null() {
        OldOidCheck::Missing
    } else {
        OldOidCheck::Different
    }
}

impl RefTransactionState {
    fn check_prepare(self) {
        match self {
            Self::Open => {}
            Self::Prepared => BUG!("prepare called twice on reference transaction"),
            Self::Closed => BUG!("prepare called on a closed reference transaction"),
        }
    }

    fn abort_backend(self) -> bool {
        match self {
            Self::Open => false,
            Self::Prepared => true,
            Self::Closed => BUG!("abort called on a closed reference transaction"),
        }
    }

    fn prepare_before_commit(self) -> bool {
        match self {
            Self::Open => true,
            Self::Prepared => false,
            Self::Closed => BUG!("commit called on a closed reference transaction"),
        }
    }
}

impl RefTransaction {
    /// `ref_transaction_maybe_set_rejected()`: marks an update of a batch as
    /// rejected and takes the details. Returns false if that is not possible.
    pub(crate) fn maybe_set_rejected(
        &mut self,
        update_idx: usize,
        err: RefTransactionError,
        details: &mut Vec<u8>,
    ) -> bool {
        // Generic errors are not related to user input.
        if self.flags & REF_TRANSACTION_ALLOW_FAILURE == 0 || err.is_generic() {
            return false;
        }
        let update = &mut self.updates[update_idx];
        // Rejected names shouldn't be considered in the availability checks.
        self.refnames.remove(&update.refname);
        update.rejection = Some((err, std::mem::take(details)));
        self.rejections.push(update_idx);
        true
    }

    fn null_oid(&self) -> ObjectId {
        self.ref_store.repo.hash_algo().null_oid()
    }

    /// `ref_transaction_add_update()`: does not verify that the name is
    /// well-formed. Returns the index of the update.
    pub(crate) fn add_update(&mut self, u: &NewUpdate<'_>) -> usize {
        if self.state != RefTransactionState::Open {
            BUG!("update called for transaction that is not open");
        }
        if u.old_oid.is_some() && u.old_target.is_some() {
            BUG!("only one of old_oid and old_target should be non NULL");
        }
        if u.new_oid.is_some() && u.new_target.is_some() {
            BUG!("only one of new_oid and new_target should be non NULL");
        }
        let null = self.null_oid();
        let oid = |flag: u32, oid: Option<&ObjectId>| oid.filter(|_| u.flags & flag != 0).copied().unwrap_or(null);
        let log = u.flags & REF_SKIP_CREATE_REFLOG == 0;
        let idx = self.updates.len();
        self.updates.push(RefUpdate {
            refname: u.refname.to_vec(),
            new_oid: oid(REF_HAVE_NEW, u.new_oid),
            old_oid: oid(REF_HAVE_OLD, u.old_oid),
            peeled: oid(REF_HAVE_PEELED, u.peeled),
            new_target: u.new_target.map(<[u8]>::to_vec),
            old_target: u.old_target.map(<[u8]>::to_vec),
            flags: u.flags,
            lock: None,
            type_: 0,
            msg: if log { normalize_reflog_message(u.msg) } else { Vec::new() },
            committer_info: u.committer_info.filter(|_| log).map(<[u8]>::to_vec),
            index: 0,
            rejection: None,
            parent_update: None,
        });
        // We do support multiple log updates for a name.
        if u.flags & REF_LOG_ONLY == 0 {
            self.refnames.append(u.refname).util = Some(idx);
        }
        idx
    }

    /// Queues an update. Without `new`, the value is only verified; a null
    /// `new` deletes the reference. A null `old` means that it must not exist.
    /// `flags` are a combination of `REF_NO_DEREF`, `REF_FORCE_CREATE_REFLOG`
    /// and `REF_SKIP_*`.
    pub fn update(
        &mut self,
        refname: &[u8],
        new: Option<RefValue<'_>>,
        old: Option<RefValue<'_>>,
        mut flags: u32,
        msg: Option<&[u8]>,
        err: &mut Vec<u8>,
    ) -> RefResult {
        let repo = self.ref_store.repo;
        if flags & REF_FORCE_CREATE_REFLOG != 0 && flags & REF_SKIP_CREATE_REFLOG != 0 {
            err.extend_from_slice(&tr!("refusing to force and skip creation of reflog").0);
            return Err(RefTransactionError::Generic);
        }
        let new_oid = new.and_then(RefValue::oid);
        if !transaction_refname_valid(refname, new_oid, flags, err) {
            return Err(RefTransactionError::Generic);
        }
        if flags & !REF_TRANSACTION_UPDATE_ALLOWED_FLAGS != 0 {
            BUG!("illegal flags 0x{:x} passed to ref_transaction_update()", flags);
        }
        flags |= if new.is_some() { REF_HAVE_NEW } else { 0 } | if old.is_some() { REF_HAVE_OLD } else { 0 };
        let mut peeled = None;
        if let Some(new_oid) = new_oid
            && !new_oid.is_null()
            && flags & REF_SKIP_OID_VERIFICATION == 0
        {
            let Some(o) = repo.parse_object(new_oid) else {
                addf!(*err, _("trying to write ref '{}' with nonexistent object {}"), b(refname), new_oid);
                return Err(RefTransactionError::InvalidNewValue);
            };
            if o.type_() != ObjectType::Commit && is_branch(refname) {
                addf!(*err, _("trying to write non-commit object {} to branch '{}'"), new_oid, b(refname));
                return Err(RefTransactionError::InvalidNewValue);
            }
            if o.type_() == ObjectType::Tag
                && let PeelStatus::Peeled(oid, _) = repo.peel_object(new_oid, PEEL_OBJECT_VERIFY_TAGGED_OBJECT_TYPE)
            {
                flags |= REF_HAVE_PEELED;
                peeled = Some(oid);
            }
        }
        self.add_update(&NewUpdate {
            refname,
            flags,
            new_oid,
            old_oid: old.and_then(RefValue::oid),
            peeled: peeled.as_ref(),
            new_target: new.and_then(RefValue::target),
            old_target: old.and_then(RefValue::target),
            committer_info: None,
            msg,
        });
        Ok(())
    }

    /// Queues an entry for the reflog without updating the reference. `index`
    /// is the position among all entries that are written.
    pub fn update_reflog(
        &mut self,
        refname: &[u8],
        new_oid: &ObjectId,
        old_oid: &ObjectId,
        committer_info: &[u8],
        msg: &[u8],
        index: u64,
        err: &mut Vec<u8>,
    ) -> RefResult {
        let flags = REF_HAVE_OLD
            | REF_HAVE_NEW
            | REF_LOG_ONLY
            | REF_FORCE_CREATE_REFLOG
            | REF_NO_DEREF
            | REF_LOG_USE_PROVIDED_OIDS;
        if !transaction_refname_valid(refname, Some(new_oid), flags, err) {
            return Err(RefTransactionError::Generic);
        }
        let idx = self.add_update(&NewUpdate {
            refname,
            flags,
            new_oid: Some(new_oid),
            old_oid: Some(old_oid),
            committer_info: Some(committer_info),
            msg: Some(msg),
            ..Default::default()
        });
        self.updates[idx].index = index;
        // Backends may need the maximum to optimize their writes.
        self.max_index = self.max_index.max(index);
        Ok(())
    }

    /// Queues the creation of a reference that must not exist.
    pub fn create(
        &mut self,
        refname: &[u8],
        new: RefValue<'_>,
        flags: u32,
        msg: Option<&[u8]>,
        err: &mut Vec<u8>,
    ) -> RefResult {
        if new.oid().is_some_and(ObjectId::is_null) {
            addf!(*err, "'{}' has neither a valid OID nor a target", b(refname));
            return Err(RefTransactionError::Generic);
        }
        let null = self.null_oid();
        self.update(refname, Some(new), Some(RefValue::Oid(&null)), flags, msg, err)
    }

    pub fn delete(
        &mut self,
        refname: &[u8],
        old: Option<RefValue<'_>>,
        flags: u32,
        msg: Option<&[u8]>,
        err: &mut Vec<u8>,
    ) -> RefResult {
        if old.and_then(RefValue::oid).is_some_and(ObjectId::is_null) {
            BUG!("delete called with old_oid set to zeros");
        }
        if old.and_then(RefValue::target).is_some() && flags & REF_NO_DEREF == 0 {
            BUG!("delete cannot operate on symrefs with deref mode");
        }
        let null = self.null_oid();
        self.update(refname, Some(RefValue::Oid(&null)), old, flags, msg, err)
    }

    /// Queues a check of the value.
    pub fn verify(&mut self, refname: &[u8], old: RefValue<'_>, flags: u32, err: &mut Vec<u8>) -> RefResult {
        if old.target().is_some() && flags & REF_NO_DEREF == 0 {
            BUG!("verify cannot operate on symrefs with deref mode");
        }
        self.update(refname, None, Some(old), flags, None, err)
    }

    /// Fails if the same reference is updated twice. The names must be sorted.
    fn reject_duplicates(&self, err: &mut Vec<u8>) -> RefResult {
        for pair in self.refnames.items.windows(2) {
            match pair[0].string.cmp(&pair[1].string) {
                std::cmp::Ordering::Less => {}
                std::cmp::Ordering::Equal => {
                    addf!(*err, _("multiple updates for ref '{}' not allowed"), b(&pair[1].string));
                    return Err(RefTransactionError::Generic);
                }
                std::cmp::Ordering::Greater => {
                    BUG!("ref_update_reject_duplicates() received unsorted list")
                }
            }
        }
        Ok(())
    }

    /// Runs the `reference-transaction` hook, which gets the updates on stdin.
    fn run_hook(&self, state: &str) -> i32 {
        let null = self.ref_store.repo.hash_algo().null_oid().to_string().into_bytes();
        let value = |flag: bool, target: &Option<Vec<u8>>, oid: &ObjectId| match target {
            _ if !flag => null.clone(),
            Some(target) => [b"ref:", target.as_slice()].concat(),
            None => oid.to_string().into_bytes(),
        };
        let feed_pipe = || -> crate::hook::FeedPipe<'_> {
            let mut updates = self.updates.iter();
            Box::new(move |hook_stdin_fd| {
                let Some(u) = updates.next() else { return 1 };
                if u.flags & REF_LOG_ONLY != 0 {
                    return 0;
                }
                let old = value(u.flags & REF_HAVE_OLD != 0, &u.old_target, &u.old_oid);
                let new = value(u.flags & REF_HAVE_NEW != 0, &u.new_target, &u.new_oid);
                let line = xstrfmt!("{} {} {}\n", b(&old), b(&new), b(&u.refname));
                if !crate::wrapper::write_in_full(hook_stdin_fd, &line) && errno() != libc::EPIPE {
                    return -1;
                }
                0
            })
        };
        let opt = RunHooksOpt {
            args: vec![state.as_bytes().to_vec()],
            feed_pipe: Some(Box::new(feed_pipe)),
            ..RunHooksOpt::default()
        };
        run_hooks_opt(Some(self.ref_store.repo), "reference-transaction", opt)
    }

    /// Locks the references and verifies that the updates can succeed.
    pub fn prepare(&mut self, err: &mut Vec<u8>) -> RefResult {
        dispatch::prepare(&mut TransactionEffects { refs: self.ref_store, tx: self, err })
    }

    /// Releases all locks without performing the updates.
    pub fn abort(mut self, err: &mut Vec<u8>) -> RefResult {
        dispatch::abort(&mut TransactionEffects { refs: self.ref_store, tx: &mut self, err })
    }

    /// Performs the updates, after preparing them if that was not done.
    pub fn commit(&mut self, err: &mut Vec<u8>) -> RefResult {
        dispatch::commit(&mut TransactionEffects { refs: self.ref_store, tx: self, err })
    }

    /// Calls `f` with the name, the old and the new value of each update.
    pub fn for_each_queued_update(&self, mut f: impl FnMut(&[u8], Option<&ObjectId>, Option<&ObjectId>)) {
        for u in &self.updates {
            f(&u.refname, u.old_if_set(), u.new_if_set());
        }
    }

    pub fn for_each_rejected_update(&self, mut f: impl FnMut(&RejectedUpdate<'_>)) {
        for &idx in &self.rejections {
            let u = &self.updates[idx];
            let Some((err, details)) = &u.rejection else { continue };
            f(&RejectedUpdate {
                refname: &u.refname,
                old_oid: u.old_if_set(),
                new_oid: u.new_if_set(),
                old_target: u.old_target.as_deref(),
                new_target: u.new_target.as_deref(),
                err: *err,
                details,
            });
        }
    }

    /// `ref_update_check_old_target()`: whether the expected target of the
    /// update is consistent with the current one.
    pub(crate) fn check_old_target(&self, referent: &[u8], idx: usize, err: &mut Vec<u8>) -> RefResult {
        let Some(old_target) = &self.updates[idx].old_target else { BUG!("called without old_target set") };
        if referent == old_target {
            return Ok(());
        }
        let name = b(self.original_update_refname(idx));
        if referent.is_empty() {
            let old_target = b(old_target);
            addf!(*err, "verifying symref target: '{name}': reference is missing but expected {old_target}");
            return Err(RefTransactionError::NonexistentRef);
        }
        let (referent, old_target) = (b(referent), b(old_target));
        addf!(*err, "verifying symref target: '{name}': is at {referent} but expected {old_target}");
        Err(RefTransactionError::IncorrectOldValue)
    }
}

struct TransactionEffects<'a> {
    refs: Refs,
    tx: &'a mut RefTransaction,
    err: &'a mut Vec<u8>,
}

impl dispatch::Effects for TransactionEffects<'_> {
    type Error = RefTransactionError;

    fn check_prepare(&self) {
        self.tx.state.check_prepare();
    }

    fn prepare_before_commit(&self) -> bool {
        self.tx.state.prepare_before_commit()
    }

    fn abort_backend(&self) -> bool {
        self.tx.state.abort_backend()
    }

    fn validate(&mut self) -> RefResult {
        if self.refs.repo.disable_ref_updates.get() {
            self.err.extend_from_slice(&tr!("ref updates forbidden inside quarantine environment").0);
            return Err(RefTransactionError::Generic);
        }
        self.tx.refnames.sort();
        self.tx.reject_duplicates(self.err)
    }

    fn hook(&self, phase: &str) -> bool {
        self.tx.run_hook(phase) == 0
    }

    fn committed(&self) {
        if self.tx.flags & REF_TRANSACTION_FLAG_INITIAL == 0 {
            self.tx.run_hook("committed");
        }
    }

    fn refused(&self, phase: &str) -> RefResult {
        die!("in '{}' phase, update aborted by the reference-transaction hook", phase);
    }

    fn stage(&mut self) -> RefResult {
        self.refs.be.transaction_prepare(self.refs, self.tx, self.err)
    }

    fn finish(&mut self) -> RefResult {
        self.refs.be.transaction_finish(self.refs, self.tx, self.err)
    }

    fn cancel(&mut self) -> RefResult {
        // As in the public abort path, use the transaction's current store.
        let refs = self.tx.ref_store;
        refs.be.transaction_abort(refs, self.tx, self.err)
    }
}

/// An update of a batch that failed.
pub struct RejectedUpdate<'a> {
    pub refname: &'a [u8],
    pub old_oid: Option<&'a ObjectId>,
    pub new_oid: Option<&'a ObjectId>,
    pub old_target: Option<&'a [u8]>,
    pub new_target: Option<&'a [u8]>,
    pub err: RefTransactionError,
    pub details: &'a [u8],
}

fn transaction_refname_valid(refname: &[u8], new_oid: Option<&ObjectId>, flags: u32, err: &mut Vec<u8>) -> bool {
    if flags & REF_SKIP_REFNAME_VERIFICATION != 0 {
        return true;
    }
    let log_only = flags & REF_LOG_ONLY != 0;
    if is_pseudo_ref(refname) {
        if log_only {
            addf!(*err, _("refusing to update reflog for pseudoref '{}'"), b(refname));
        } else {
            addf!(*err, _("refusing to update pseudoref '{}'"), b(refname));
        }
        return false;
    }
    let valid = if new_oid.is_some_and(|oid| !oid.is_null()) {
        check_refname_format(refname, REFNAME_ALLOW_ONELEVEL)
    } else {
        refname_is_safe(refname)
    };
    if !valid {
        if log_only {
            addf!(*err, _("refusing to update reflog with bad name '{}'"), b(refname));
        } else {
            addf!(*err, _("refusing to update ref with bad name '{}'"), b(refname));
        }
    }
    valid
}

impl RefTransactionError {
    /// `ref_transaction_error_msg()`
    pub fn msg(self) -> &'static str {
        match self {
            RefTransactionError::NameConflict => "refname conflict",
            RefTransactionError::CreateExists => "reference already exists",
            RefTransactionError::NonexistentRef => "reference does not exist",
            RefTransactionError::IncorrectOldValue => "incorrect old value provided",
            RefTransactionError::InvalidNewValue => "invalid new value provided",
            RefTransactionError::ExpectedSymref => "expected symref but found regular ref",
            RefTransactionError::CaseConflict => "reference conflict due to case-insensitive filesystem",
            RefTransactionError::Generic | RefTransactionError::Reftable(_) => "unknown failure",
        }
    }
}

/// Callback of an iteration; 0 to continue.
fn ret_of(result: RefResult) -> i32 {
    result.map_or_else(RefTransactionError::code, |()| 0)
}

fn migrate_one_ref(old_refs: Refs, transaction: &mut RefTransaction, ref_: &Reference<'_>, err: &mut Vec<u8>) -> i32 {
    if ref_.flags & REF_ISSYMREF != 0 {
        let mut target = Vec::new();
        let ret = old_refs.read_symbolic_ref(ref_.name, &mut target);
        if ret < 0 {
            return ret;
        }
        let null = transaction.ref_store.repo.hash_algo().null_oid();
        let (new, old) = (Some(RefValue::Target(&target)), Some(RefValue::Oid(&null)));
        ret_of(transaction.update(ref_.name, new, old, REF_SKIP_CREATE_REFLOG | REF_NO_DEREF, None, err))
    } else {
        let flags = REF_SKIP_CREATE_REFLOG | REF_SKIP_OID_VERIFICATION;
        ret_of(transaction.create(ref_.name, RefValue::Oid(&ref_.oid), flags, None, err))
    }
}

fn migrate_one_reflog_entry(
    transaction: &mut RefTransaction,
    e: &ReflogEnt<'_>,
    index: &mut u64,
    err: &mut Vec<u8>,
) -> i32 {
    let Some(ident) = crate::ident::split_ident_line(e.committer) else { return -1 };
    let date = show_date(e.timestamp, e.tz, &DateModeType::Normal.into());
    let whose = crate::ident::WantIdent::Blank;
    let committer = crate::ident::fmt_ident(Some(ident.name), Some(ident.mail), whose, Some(&date), 0);
    let ret = transaction.update_reflog(e.refname, &e.new_oid, &e.old_oid, &committer, e.msg, *index, err);
    *index += 1;
    ret_of(ret)
}

fn move_files(from_path: &[u8], to_path: &[u8], errbuf: &mut Vec<u8>) -> i32 {
    let Some(mut dir) = crate::dir::read_dir(from_path) else {
        addf!(*errbuf, "could not open source directory '{}': {}", b(from_path), strerror(errno()));
        return -1;
    };
    let join = |dir: &[u8], name: &[u8]| {
        let mut path = dir.to_vec();
        crate::strbuf::complete(&mut path, b'/');
        path.extend_from_slice(name);
        path
    };
    loop {
        set_errno(0);
        let Some(ent) = dir.next() else { break };
        let (from, to) = (join(from_path, &ent.name), join(to_path, &ent.name));
        if rename(&from, &to) < 0 {
            addf!(*errbuf, "could not link file '{}' to '{}': {}", b(&from), b(&to), strerror(errno()));
            return -1;
        }
    }
    if errno() != 0 {
        addf!(*errbuf, "could not read entry from directory '{}': {}", b(from_path), strerror(errno()));
        return -1;
    }
    0
}

/// Converts the references of the repository to another storage format.
pub fn repo_migrate_ref_storage_format(
    repo: &'static Repository,
    format: RefStorageFormat,
    flags: u32,
    errbuf: &mut Vec<u8>,
) -> i32 {
    if repo.ref_storage_format.get() == format {
        errbuf.extend_from_slice(b"current and new ref storage format are equal");
        return -1;
    }
    let old_refs = get_main_ref_store(repo);
    // Every worktree has a separate storage. Migrating those is not supported
    // yet.
    if get_worktrees(repo).iter().any(|wt| !wt.is_main()) {
        errbuf.extend_from_slice(b"migrating repositories with worktrees is not supported yet");
        return -1;
    }
    // The overall logic looks like this:
    //
    //   1. Set up a new temporary directory with the new format.
    //   2. Write all references into it. This is safe as we do not yet modify
    //      the main repository.
    //   3. Do the same for the reflogs.
    //   4. In dry-run mode we are done and can hand over the directory to the
    //      caller for inspection. Otherwise start with the destructive part.
    //   5. Delete the old storage from disk. If we now get interrupted there is
    //      an equivalent copy of all references available.
    //   6. Move the new files into place.
    //   7. Change the repository format.
    let mut new_gitdir = xstrfmt!("{}/ref_migration.XXXXXX", b(old_refs.gitdir()));
    if !crate::wrapper::git_mkdtemp(&mut new_gitdir) {
        addf!(*errbuf, "cannot create migration directory: {}", strerror(errno()));
        return -1;
    }
    let new_refs = ref_store_backend_init(format, repo, &new_gitdir, REF_STORE_ALL_CAPS);
    let ret = migrate_refs(old_refs, new_refs, flags, errbuf);
    // Release the new store such that any potentially-open files are closed.
    new_refs.release();
    if ret < 0 {
        return ret;
    }
    if flags & REPO_MIGRATE_REF_STORAGE_FORMAT_DRYRUN != 0 {
        printf!(_("Finished dry-run migration of refs, the result can be found at '{}'\n"), b(&new_gitdir));
        return 0;
    }
    // From here on we are destructive. If there were no concurrent writes, the
    // new store has all information. If we fail, it is still possible to
    // recover by moving the remaining files of the temporary directory into
    // place manually.
    if old_refs.remove_on_disk(errbuf) < 0 || move_files(&new_gitdir, old_refs.gitdir(), errbuf) < 0 {
        crate::strbuf::complete(errbuf, b'\n');
        addf!(*errbuf, _("migrated refs can be found at '{}'"), b(&new_gitdir));
        return -1;
    }
    if rmdir(&new_gitdir) < 0 {
        warning_errno!("could not remove temporary migration directory '{}'", b(&new_gitdir));
    }
    // Clients will use the new store from now on.
    let object_format = repo.object_storage_format.get();
    crate::setup::initialize_repository_version(repo, Some(repo.hash_algo()), format, object_format, true);
    // get_main_ref_store() will initialize the store with the new format.
    old_refs.release();
    repo.refs_private.set(None);
    0
}

/// Copies everything into the new store. Ideally, this would lock the old one,
/// but the files backend has no central lock by design. It's up to the user to
/// ensure that there are no concurrent writes.
fn migrate_refs(old_refs: Refs, new_refs: Refs, flags: u32, errbuf: &mut Vec<u8>) -> i32 {
    let ret = new_refs.create_on_disk(0, errbuf);
    if ret < 0 {
        return ret;
    }
    let mut transaction = new_refs.transaction_begin(REF_TRANSACTION_FLAG_INITIAL);
    // Include broken references, which would otherwise be skipped silently.
    let opts = RefsForEachRefOptions {
        flags: REFS_FOR_EACH_INCLUDE_ROOT_REFS | REFS_FOR_EACH_INCLUDE_BROKEN,
        ..Default::default()
    };
    let ret = old_refs.for_each_ref_ext(&opts, &mut |ref_| migrate_one_ref(old_refs, &mut transaction, ref_, errbuf));
    if ret < 0 {
        return ret;
    }
    if flags & REPO_MIGRATE_REF_STORAGE_FORMAT_SKIP_REFLOG == 0 {
        let mut index = 0;
        let ret = old_refs.for_each_reflog(&mut |refname| {
            old_refs.for_each_reflog_ent(refname, &mut |e| {
                migrate_one_reflog_entry(&mut transaction, e, &mut index, errbuf)
            })
        });
        if ret < 0 {
            return ret;
        }
    }
    ret_of(transaction.commit(errbuf))
}

/// `refs_compute_filesystem_location()`: where the references of the worktree
/// are stored, the directory shared by all worktrees, and whether `gitdir` is a
/// linked worktree. For the main worktree, both directories are the same.
pub(crate) fn refs_compute_filesystem_location(gitdir: &[u8], payload: Option<&[u8]>) -> (Vec<u8>, Vec<u8>, bool) {
    let (common_dir, is_worktree) = crate::setup::get_common_dir_noenv(gitdir);
    // 'gitdir' is already the path of the worktree and differs from the common
    // directory.
    let Some(payload) = payload else { return (gitdir.to_vec(), common_dir, is_worktree) };
    let common_dir = if crate::abspath::is_absolute_path(payload) {
        crate::abspath::realpath(payload)
    } else {
        crate::abspath::realpath(&[common_dir.as_slice(), b"/", payload].concat())
    };
    let mut refdir = common_dir.clone();
    if is_worktree {
        let Some(slash) = gitdir.iter().rposition(|&c| c == b'/') else { BUG!("worktree path does not contain slash") };
        refdir.extend_from_slice(b"/worktrees/");
        refdir.extend_from_slice(&gitdir[slash + 1..]);
    }
    (refdir, common_dir, is_worktree)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Cases from upstream t1402-check-ref-format.sh.
    #[test]
    fn format() {
        for (name, flags, want) in [
            ("", 0, false),
            ("/", 0, false),
            ("foo/bar/baz", 0, true),
            ("refs///heads/foo", 0, false),
            ("heads/foo/", 0, false),
            ("///heads/foo", 0, false),
            ("foo", 0, false),
            ("foo", REFNAME_ALLOW_ONELEVEL, true),
            ("foo/bar/.", 0, false),
            ("foo/.bar/baz", 0, false),
            ("heads/foo..bar", 0, false),
            ("heads/foo?bar", 0, false),
            ("foo./bar", 0, true),
            ("heads/foo.lock", 0, false),
            ("heads///foo.lock", 0, false),
            ("foo.lock/bar", 0, false),
            ("heads/foo@bar", 0, true),
            ("heads/v@{ation", 0, false),
            ("heads/foo\\bar", 0, false),
            ("@", REFNAME_ALLOW_ONELEVEL, false),
            ("foo/*", 0, false),
            ("foo/*", REFNAME_REFSPEC_PATTERN, true),
            ("foo/*/*", REFNAME_REFSPEC_PATTERN, false),
            ("heads/foo\u{7f}", 0, false),
            ("heads/fu\u{df}", 0, true),
        ] {
            assert_eq!(check_refname_format(name.as_bytes(), flags), want, "{name:?}");
        }
    }

    #[test]
    fn sanitize() {
        let clean = |s: &str| {
            let mut out = Vec::new();
            sanitize_refname_component(s.as_bytes(), &mut out);
            String::from_utf8(out).unwrap()
        };
        assert_eq!(clean("a..b"), "a.b");
        assert_eq!(clean(".x"), "-x");
        assert_eq!(clean("a b.lock.lock"), "a-b");
        assert_eq!(clean("v@{1}"), "v@-1}");
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    crate::proofs::reporting! {
        #[kani::unwind(6)]
        fn s09_read_order() {
            use std::cell::Cell;
            let fd: i32 = kani::any();
            let held = Cell::new(false);
            let got = read_after_hold(|| { held.set(fd >= 0); fd }, || {
                assert!(held.get(), "file locked before read");
                1
            });
            assert!(got.is_some() == (fd >= 0), "read on successful hold");
            let count: usize = kani::any_where(|n| *n <= 4);
            let fail: usize = kani::any();
            let prepared = Cell::new(false);
            let result = prepare_after_locks(0usize, count, |held, i| {
                assert!(*held == i, "stack lock order");
                if i == fail { return Err(()); }
                *held += 1;
                Ok(())
            }, |held| {
                assert!(held == count, "all stacks locked before read");
                prepared.set(true);
                Ok(())
            });
            assert!(prepared.get() == (fail >= count) && result.is_ok() == prepared.get(), "stop at lock failure");
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(34)]
        fn s09_old_value() {
            use crate::hash::HashAlgo;
            let algo = if kani::any() { HashAlgo::Sha1 } else { HashAlgo::Sha256 };
            let a: [u8; 32] = kani::any();
            let b: [u8; 32] = kani::any();
            let current = ObjectId::from_raw(&a, algo);
            let expected = ObjectId::from_raw(&b, algo);
            let flags: u32 = kani::any();
            let symbolic: bool = kani::any();
            let name: [u8; 1] = kani::any();
            let referent: &[u8] = if symbolic { &name } else { b"" };
            let check = needs_old_oid(flags);
            assert!(check == (flags & REF_HAVE_OLD != 0 && flags & REF_LOG_ONLY == 0), "old value required");
            let same = a[..algo.rawsz()] == b[..algo.rawsz()];
            let dangling = symbolic && flags & REF_NO_DEREF != 0 && expected.is_null();
            let accepted = compare_old_oid(flags, &current, &expected, referent) == OldOidCheck::Match;
            assert!(accepted == (same && !dangling), "only matching old value");
            kani::cover!(check && accepted, "matching update");
            kani::cover!(true, "the end is reached");
        }

        fn s05_permitted() {
            use RefTransactionState::{Open, Prepared};
            Open.check_prepare();
            assert!(Open.prepare_before_commit() && !Prepared.prepare_before_commit(), "prepare exactly once");
            assert!(!Open.abort_backend() && Prepared.abort_backend(), "abort only prepared backend");
            kani::cover!(true, "the end is reached");
        }
    }

    static REJECTED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(u8::MAX);

    /// The report is the end that is meant, not any other panic.
    #[allow(dead_code, reason = "only named by attributes")]
    fn rejected(_: &str, _: u32, _: &str, _: std::fmt::Arguments<'_>) -> ! {
        let case = REJECTED.load(std::sync::atomic::Ordering::Relaxed);
        kani::cover!(case == 0, "prepared twice");
        kani::cover!(case == 1, "prepared after the end");
        kani::cover!(case == 2, "committed after the end");
        kani::cover!(case == 3, "aborted after the end");
        kani::cover!(true, "the end is reached");
        kani::assume(false);
        unreachable!()
    }

    #[kani::proof]
    #[kani::stub(crate::usage::bug_fl, rejected)]
    fn s05_rejected() {
        use RefTransactionState::{Closed, Prepared};
        let case: u8 = kani::any_where(|&case| case < 4);
        REJECTED.store(case, std::sync::atomic::Ordering::Relaxed);
        match case {
            0 => Prepared.check_prepare(),
            1 => Closed.check_prepare(),
            2 => _ = Closed.prepare_before_commit(),
            _ => _ = Closed.abort_backend(),
        }
        panic!("it goes on");
    }

    /// The rules of git-check-ref-format(1), written down one by one. Names of C end before a NUL, so that they have none.
    fn is_valid(name: &[u8], flags: u32) -> bool {
        let at = |i: usize| name.get(i).copied();
        let (mut slashes, mut stars) = (0, 0);
        let mut i = 0;
        while i < name.len() {
            let c = name[i];
            // 4 and 5: control characters, space, and those with a meaning elsewhere.
            if c < 0x20 || c == 0x7f || matches!(c, b' ' | b'~' | b'^' | b':' | b'?' | b'[' | b'\\') {
                return false;
            }
            let end_of_component = i + 1 == name.len() || name[i + 1] == b'/';
            let start_of_component = i == 0 || name[i - 1] == b'/';
            // 1: no component begins with a dot or ends with ".lock".
            if c == b'.' && start_of_component || end_of_component && i >= 4 && name[i - 4..=i] == *b".lock" {
                return false;
            }
            // 3 and 8: no ".." and no "@{".
            if c == b'.' && at(i + 1) == Some(b'.') || c == b'@' && at(i + 1) == Some(b'{') {
                return false;
            }
            // 6: no slash at the beginning, at the end, or behind another one.
            if c == b'/' && (start_of_component || i + 1 == name.len()) {
                return false;
            }
            slashes += u32::from(c == b'/');
            stars += u32::from(c == b'*');
            i += 1;
        }
        // 2, 5, 7 and 9.
        !name.is_empty()
            && (slashes > 0 || flags & REFNAME_ALLOW_ONELEVEL != 0)
            && (stars == 0 || stars == 1 && flags & REFNAME_REFSPEC_PATTERN != 0)
            && name[name.len() - 1] != b'.'
            && name != b"@"
    }

    fn names<const N: usize>() {
        let name: [u8; N] = kani::any();
        kani::assume(name.iter().all(|&c| c != 0));
        let flags: u32 = kani::any();
        let got = check_refname_format(&name, flags);
        assert!(got == is_valid(&name, flags), "as documented");
        kani::cover!(N == 0 || got, "accepted");
        kani::cover!(!got, "refused");
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn i06_names_of_up_to_4_bytes() {
        names::<0>();
        names::<1>();
        names::<2>();
        names::<3>();
        names::<4>();
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(9)]
    fn i06_names_of_6_bytes() {
        names::<5>();
        names::<6>();
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(10)]
    fn i06_names_of_7_bytes() {
        names::<7>();
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(11)]
    fn i06_names_of_8_bytes() {
        names::<8>();
        kani::cover!(true, "the end is reached");
    }
}
