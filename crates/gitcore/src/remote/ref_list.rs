//! Lists of refs, how refspecs match them, and compare-and-swap for pushes.

use super::{Remote, known_hash_algo};
use crate::advice::{Advice, advice_enabled};
use crate::alloc::CommitRef;
use crate::commit::{clear_commit_marks_many, lookup_commit_reference, lookup_commit_reference_gently};
use crate::commit_reach::{get_reachable_subset, ref_newer, repo_in_merge_bases_many};
use crate::date::Timestamp;
use crate::hash::ObjectId;
use crate::hex::get_oid_hex;
use crate::object::ObjectType;
use crate::object_name::repo_get_oid;
use crate::odb::ODB_HAS_OBJECT_RECHECK_PACKED;
use crate::refs::{
    REF_ISSYMREF, REFNAME_ALLOW_ONELEVEL, RESOLVE_REF_READING, check_refname_format, expand_ref_prefix,
    get_main_ref_store, refname_match, repo_default_branch_name,
};
use crate::refspec::{Refspec, RefspecItem, apply_negative_refspecs, match_refname_with_pattern};
use crate::repository::the_repository;
use crate::strmap::StrMap;
use crate::usage::b;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const TMP_MARK: u32 = 1 << 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum MatchStatus {
    #[default]
    NotMatched,
    Matched,
    UnadvertisedNotAllowed,
}

/// Order is important here, as we write to FETCH_HEAD in numeric order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub enum FetchHeadStatus {
    Merge = -1,
    #[default]
    NotForMerge = 0,
    Ignore = 1,
}

/// What became of a pushed ref.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum RefStatus {
    #[default]
    None,
    Ok,
    RejectNonFastForward,
    RejectAlreadyExists,
    RejectNoDelete,
    RejectFetchFirst,
    RejectNeedsForce,
    RejectStale,
    RejectShallow,
    RejectRemoteUpdated,
    UpToDate,
    RemoteReject,
    ExpectingReport,
    AtomicPushFailed,
}

/// `struct ref_push_report`: what a proc-receive hook did for a ref.
#[derive(Clone, Debug, Default)]
pub struct RefPushReport {
    pub ref_name: Option<Vec<u8>>,
    pub old_oid: Option<ObjectId>,
    pub new_oid: Option<ObjectId>,
    pub forced_update: bool,
}

/// `struct ref`
#[derive(Clone, Debug)]
pub struct Ref {
    pub name: Vec<u8>,
    pub old_oid: Cell<ObjectId>,
    pub new_oid: Cell<ObjectId>,
    /// Used by expect-old.
    pub old_oid_expect: Cell<ObjectId>,
    pub symref: RefCell<Option<Vec<u8>>>,
    pub tracking_ref: RefCell<Option<Vec<u8>>>,
    pub force: Cell<bool>,
    pub forced_update: Cell<bool>,
    pub expect_old_sha1: Cell<bool>,
    pub exact_oid: Cell<bool>,
    pub deletion: Cell<bool>,
    /// Need to check if local reflog reaches the remote tip.
    pub check_reachable: Cell<bool>,
    /// Store the result of the check enabled by `check_reachable`; implies the
    /// local reflog does not reach the remote tip.
    pub unreachable: Cell<bool>,
    pub match_status: Cell<MatchStatus>,
    pub fetch_head_status: Cell<FetchHeadStatus>,
    pub status: Cell<RefStatus>,
    pub remote_status: RefCell<Option<Vec<u8>>>,
    pub report: RefCell<Vec<RefPushReport>>,
    /// When renaming: the other side.
    pub peer_ref: RefCell<Option<RefPtr>>,
}

pub type RefPtr = Rc<Ref>;
/// Takes the place of upstream's linked list of `struct ref`.
pub type RefList = Vec<RefPtr>;

impl Ref {
    pub fn peer(&self) -> Option<RefPtr> {
        self.peer_ref.borrow().clone()
    }

    fn set_peer(&self, peer: RefPtr) {
        *self.peer_ref.borrow_mut() = Some(peer);
    }
}

pub fn alloc_ref(name: impl Into<Vec<u8>>) -> RefPtr {
    let null = known_hash_algo().null_oid();
    Rc::new(Ref {
        name: name.into(),
        old_oid: Cell::new(null),
        new_oid: Cell::new(null),
        old_oid_expect: Cell::new(null),
        symref: RefCell::default(),
        tracking_ref: RefCell::default(),
        force: Cell::default(),
        forced_update: Cell::default(),
        expect_old_sha1: Cell::default(),
        exact_oid: Cell::default(),
        deletion: Cell::default(),
        check_reachable: Cell::default(),
        unreachable: Cell::default(),
        match_status: Cell::default(),
        fetch_head_status: Cell::default(),
        status: Cell::default(),
        remote_status: RefCell::default(),
        report: RefCell::default(),
        peer_ref: RefCell::default(),
    })
}

/// A copy that shares nothing with the original, including its peer.
pub fn copy_ref(ref_: &Ref) -> RefPtr {
    let copy = ref_.clone();
    *copy.peer_ref.borrow_mut() = ref_.peer().map(|peer| copy_ref(&peer));
    Rc::new(copy)
}

pub fn copy_ref_list(refs: &[RefPtr]) -> RefList {
    refs.iter().map(|r| copy_ref(r)).collect()
}

pub fn find_ref_by_name(refs: &[RefPtr], name: &[u8]) -> Option<RefPtr> {
    refs.iter().find(|r| r.name == name).cloned()
}

fn handle_duplicate(ref1: &Ref, ref2: &Ref, peer: &[u8]) {
    if ref1.name == ref2.name {
        return;
    }
    let ignored = |r: &Ref| r.fetch_head_status.get() == FetchHeadStatus::Ignore;
    match (ignored(ref1), ignored(ref2)) {
        (false, false) => die!("Cannot fetch both {} and {} to {}", b(&ref1.name), b(&ref2.name), b(peer)),
        (false, true) => warning!("{} usually tracks {}, not {}", b(peer), b(&ref2.name), b(&ref1.name)),
        (true, true) => die!("{} tracks both {} and {}", b(peer), b(&ref1.name), b(&ref2.name)),
        // This last possibility doesn't occur because `Ignore` entries always
        // appear at the end of the list.
        (true, false) => BUG!("Internal error"),
    }
}

/// Removes all but the first of any entries in the input list that map the same
/// remote reference to the same local reference. If there are two entries that
/// map different remote references to the same local reference, emits an error
/// message and dies.
pub fn ref_remove_duplicates(ref_map: RefList) -> RefList {
    let mut seen: StrMap<RefPtr> = StrMap::new();
    let mut result = RefList::new();
    for ref_ in ref_map {
        if let Some(peer) = ref_.peer() {
            if let Some(first) = seen.get(&peer.name) {
                handle_duplicate(first, &ref_, &peer.name);
                continue;
            }
            seen.put(&peer.name, ref_.clone());
        }
        result.push(ref_);
    }
    result
}

#[derive(Default)]
struct RefspecMatch {
    matched_weak: Option<RefPtr>,
    matched: Option<RefPtr>,
    weak_match: usize,
    match_: usize,
}

impl RefspecMatch {
    fn add(&mut self, pattern: &[u8], ref_: &RefPtr) {
        // A match is "weak" if it is with refs outside heads or tags, and did
        // not specify the pattern in full (e.g. "refs/remotes/origin/master") or
        // at least from the toplevel (e.g. "remotes/origin/master"); otherwise
        // "git push $URL master" would result in ambiguity between
        // remotes/origin/master and heads/master at the remote site.
        let name = &ref_.name;
        if name.len() != pattern.len()
            && pattern.len() + 5 != name.len()
            && !name.starts_with(b"refs/heads/")
            && !name.starts_with(b"refs/tags/")
        {
            // We want to catch the case where only weak matches are found and
            // there are multiple matches, and where more than one strong
            // matches are found, as ambiguous. One strong match with zero or
            // more weak matches are acceptable as a unique match.
            self.matched_weak = Some(ref_.clone());
            self.weak_match += 1;
        } else {
            self.matched = Some(ref_.clone());
            self.match_ += 1;
        }
    }

    fn finish(self) -> (usize, Option<RefPtr>) {
        if self.matched.is_none() { (self.weak_match, self.matched_weak) } else { (self.match_, self.matched) }
    }
}

/// How many refs match, and the last of them.
pub fn count_refspec_match(pattern: &[u8], refs: &[RefPtr]) -> (usize, Option<RefPtr>) {
    let mut m = RefspecMatch::default();
    refs.iter().filter(|r| refname_match(pattern, &r.name) != 0).for_each(|r| m.add(pattern, r));
    m.finish()
}

fn ref_map(refs: &[RefPtr]) -> StrMap<RefPtr> {
    let mut map = StrMap::new();
    for r in refs {
        map.put(&r.name, r.clone());
    }
    map
}

fn count_refspec_match_in_map(pattern: &[u8], refs: &StrMap<RefPtr>) -> (usize, Option<RefPtr>) {
    let mut m = RefspecMatch::default();
    let mut names = Vec::new();
    expand_ref_prefix(&mut names, pattern);
    names.iter().filter_map(|name| refs.get(name)).for_each(|r| m.add(pattern, r));
    m.finish()
}

fn alloc_delete_ref() -> RefPtr {
    alloc_ref("(delete)")
}

fn try_explicit_object_name(name: &[u8]) -> Option<RefPtr> {
    if name.is_empty() {
        return Some(alloc_delete_ref());
    }
    let oid = repo_get_oid(the_repository(), name)?;
    let ref_ = alloc_ref(name);
    ref_.new_oid.set(oid);
    Some(ref_)
}

fn guess_ref(name: &[u8], peer: &Ref) -> Option<Vec<u8>> {
    let r = get_main_ref_store(the_repository()).resolve_ref_unsafe(&peer.name, RESOLVE_REF_READING).ok()?;
    let prefix = [b"refs/heads/".as_slice(), b"refs/tags/"].into_iter().find(|prefix| r.name.starts_with(prefix))?;
    Some([prefix, name].concat())
}

/// Finds the source, and tells whether it was made up here.
fn match_explicit_lhs(src: &StrMap<RefPtr>, rs: &RefspecItem) -> Result<(RefPtr, bool), i32> {
    let name = rs.src.as_deref().unwrap_or_default();
    match count_refspec_match_in_map(name, src) {
        (1, Some(matched)) => Ok((matched, false)),
        // The source could be in the get_sha1() format not a reference name.
        // :refs/other is a way to delete 'other' ref at the remote end.
        (0, _) => match try_explicit_object_name(name) {
            Some(allocated) => Ok((allocated, true)),
            None => Err(error!("src refspec {} does not match any", b(name))),
        },
        _ => Err(error!("src refspec {} matches more than one", b(name))),
    }
}

fn show_push_unqualified_ref_name_error(dst_value: &[u8], matched_src_name: &[u8]) {
    let (dst, src) = (b(dst_value), b(matched_src_name));
    // TRANSLATORS: "matches '%s'%" is the <dst> part of "git push <remote>
    // <src>:<dst>" push, and "being pushed ('%s')" is the <src>.
    error!(
        "The destination you provided is not a full refname (i.e.,\n\
         starting with \"refs/\"). We tried to guess what you meant by:\n\
         \n\
         - Looking for a ref that matches '{}' on the remote side.\n\
         - Checking if the <src> being pushed ('{}')\n  \
           is a ref in \"refs/{{heads,tags}}/\". If so we add a corresponding\n  \
           refs/{{heads,tags}}/ prefix on the remote side.\n\
         \n\
         Neither worked, so we gave up. You must fully qualify the ref.",
        dst, src
    );
    if !advice_enabled(Advice::PushUnqualifiedRefName) {
        return;
    }
    let repo = the_repository();
    let Some(oid) = repo_get_oid(repo, matched_src_name) else {
        BUG!("'{}' is not a valid object, match_explicit_lhs() should catch this!", src);
    };
    match repo.objects().object_type(&oid) {
        Some(ObjectType::Commit) => advise!(
            "The <src> part of the refspec is a commit object.\n\
             Did you mean to create a new branch by pushing to\n\
             '{}:refs/heads/{}'?",
            src,
            dst
        ),
        Some(ObjectType::Tag) => advise!(
            "The <src> part of the refspec is a tag object.\n\
             Did you mean to create a new tag by pushing to\n\
             '{}:refs/tags/{}'?",
            src,
            dst
        ),
        Some(ObjectType::Tree) => advise!(
            "The <src> part of the refspec is a tree object.\n\
             Did you mean to tag a new tree by pushing to\n\
             '{}:refs/tags/{}'?",
            src,
            dst
        ),
        Some(ObjectType::Blob) => advise!(
            "The <src> part of the refspec is a blob object.\n\
             Did you mean to tag a new blob by pushing to\n\
             '{}:refs/tags/{}'?",
            src,
            dst
        ),
        _ => advise!("The <src> part of the refspec ('{}') is an object ID that doesn't exist.\n", src),
    }
}

fn is_explicit(item: &RefspecItem) -> bool {
    !item.pattern && !item.matching && !item.negative
}

fn match_explicit(
    src: &StrMap<RefPtr>,
    dst_map: &mut StrMap<RefPtr>,
    dst: &mut RefList,
    rs: &RefspecItem,
) -> Result<(), i32> {
    let (matched_src, allocated_src) = match_explicit_lhs(src, rs)?;
    let dst_value = rs.dst.clone().unwrap_or_else(|| {
        let store = get_main_ref_store(the_repository());
        match store.resolve_ref_unsafe(&matched_src.name, RESOLVE_REF_READING) {
            Ok(r) if r.flags & REF_ISSYMREF == 0 || r.name.starts_with(b"refs/heads/") => r.name,
            _ => die!("{} cannot be resolved to branch", b(&matched_src.name)),
        }
    });

    let matched_dst = match count_refspec_match_in_map(&dst_value, dst_map) {
        (1, matched) => matched,
        (0, _) => {
            let mut make_linked_ref = |name: &[u8]| {
                let ref_ = alloc_ref(name);
                dst.push(ref_.clone());
                // later refspecs must see the ref we just added to dst
                dst_map.put(name, ref_.clone());
                Some(ref_)
            };
            if dst_value.starts_with(b"refs/") {
                make_linked_ref(&dst_value)
            } else if matched_src.new_oid.get().is_null() {
                error!("unable to delete '{}': remote ref does not exist", b(&dst_value));
                None
            } else if let Some(guess) = guess_ref(&dst_value, &matched_src) {
                make_linked_ref(&guess)
            } else {
                show_push_unqualified_ref_name_error(&dst_value, &matched_src.name);
                None
            }
        }
        _ => {
            error!("dst refspec {} matches more than one", b(&dst_value));
            None
        }
    };
    let matched_dst = matched_dst.ok_or(-1)?;
    if matched_dst.peer().is_some() {
        return Err(error!("dst ref {} receives from more than one src", b(&matched_dst.name)));
    }
    matched_dst.set_peer(if allocated_src { matched_src } else { copy_ref(&matched_src) });
    matched_dst.force.set(rs.force);
    Ok(())
}

/// Whether all explicit refspecs could be applied.
fn match_explicit_refs(src: &[RefPtr], dst: &mut RefList, rs: &Refspec) -> bool {
    if !rs.items.iter().any(is_explicit) {
        return true;
    }
    let (src_map, mut dst_map) = (ref_map(src), ref_map(dst));
    let mut ok = true;
    for item in rs.items.iter().filter(|item| is_explicit(item)) {
        ok &= match_explicit(&src_map, &mut dst_map, dst, item).is_ok();
    }
    ok
}

/// Which side of the refspecs a ref is looked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MapDirection {
    FromSrc,
    FromDst,
}

/// The name on the other side, and the refspec it comes from.
fn get_ref_match<'a>(
    rs: &'a Refspec,
    ref_: &Ref,
    send_mirror: bool,
    direction: MapDirection,
) -> Option<(Vec<u8>, &'a RefspecItem)> {
    let mut matching = None;
    for item in rs.items.iter().filter(|item| !item.negative) {
        if item.matching && (matching.is_none() || item.force) {
            matching = Some(item);
        } else if item.pattern {
            let src = item.src.as_deref().unwrap_or_default();
            let dst = item.dst.as_deref().unwrap_or(src);
            let (key, value) = if direction == MapDirection::FromSrc { (src, dst) } else { (dst, src) };
            if let Some(name) = match_refname_with_pattern(key, &ref_.name, Some(value)) {
                return Some((name, item));
            }
        }
    }
    // "matching refs"; traditionally we pushed everything including refs outside
    // refs/heads/ hierarchy, but that does not make much sense these days.
    (send_mirror || ref_.name.starts_with(b"refs/heads/")).then(|| Some((ref_.name.clone(), matching?)))?
}

fn add_missing_tags(src: &[RefPtr], dst: &mut RefList) {
    let repo = the_repository();
    let commit_of = |oid: &ObjectId| {
        if oid.is_null() { None } else { lookup_commit_reference_gently(repo, oid, true) }
    };

    // Collect everything we know they would have at the end of this push, and
    // collect all tags they have.
    let mut sent_tips: Vec<CommitRef> = Vec::new();
    let mut dst_tags: StrMap<()> = StrMap::new();
    for ref_ in dst.iter() {
        let pushed = ref_.peer().map(|peer| peer.new_oid.get()).filter(|oid| !oid.is_null());
        if let Some(commit) = commit_of(&pushed.unwrap_or(ref_.old_oid.get()))
            && !commit.object.has(TMP_MARK)
        {
            commit.object.set_flags(TMP_MARK);
            sent_tips.push(commit);
        }
        if ref_.name.starts_with(b"refs/tags/") {
            dst_tags.put(&ref_.name, ());
        }
    }
    clear_commit_marks_many(&sent_tips, TMP_MARK);

    // Collect tags they do not have; be conservative about what is no tag object.
    let src_tags: Vec<&RefPtr> = src
        .iter()
        .filter(|r| r.name.starts_with(b"refs/tags/") && !dst_tags.contains(&r.name))
        .filter(|r| repo.objects().object_type(&r.new_oid.get()) == Some(ObjectType::Tag))
        .collect();

    // At this point, src_tags lists tags that are missing from dst, and sent_tips
    // lists the tips we are pushing or those that we know they already have. An
    // element in the src_tags that is an ancestor of any of the sent_tips needs
    // to be sent to the other side.
    if sent_tips.is_empty() {
        return;
    }
    const REACHABLE_FLAG: u32 = 1;
    // Not pushing a commit is not an error.
    let candidates: Vec<(&RefPtr, CommitRef)> =
        src_tags.into_iter().filter_map(|r| Some((r, commit_of(&r.new_oid.get())?))).collect();
    let src_commits: Vec<CommitRef> = candidates.iter().map(|(_, commit)| *commit).collect();
    get_reachable_subset(&sent_tips, &src_commits, REACHABLE_FLAG);
    for (ref_, commit) in candidates {
        // Is this tag, which they do not have, reachable from any of the commits
        // we are sending?
        if commit.object.has(REACHABLE_FLAG) {
            let dst_ref = alloc_ref(ref_.name.as_slice());
            dst_ref.new_oid.set(ref_.new_oid.get());
            dst_ref.set_peer(copy_ref(ref_));
            dst.push(dst_ref);
        }
    }
    clear_commit_marks_many(&src_commits, REACHABLE_FLAG);
}

/// Given only the set of local refs, sanity-check the set of push
/// refspecs. We can't catch all errors that match_push_refs would,
/// but we can catch some errors early before even talking to the
/// remote side.
pub fn check_push_refs(src: &[RefPtr], rs: &Refspec) -> i32 {
    if !rs.items.iter().any(is_explicit) {
        return 0;
    }
    let src_map = ref_map(src);
    let mut ret = 0;
    for item in rs.items.iter().filter(|item| is_explicit(item)) {
        ret |= match_explicit_lhs(&src_map, item).err().unwrap_or(0);
    }
    ret
}

/// Flags to `match_push_refs()`.
pub const MATCH_REFS_NONE: u32 = 0;
pub const MATCH_REFS_ALL: u32 = 1 << 0;
pub const MATCH_REFS_MIRROR: u32 = 1 << 1;
pub const MATCH_REFS_PRUNE: u32 = 1 << 2;
pub const MATCH_REFS_FOLLOW_TAGS: u32 = 1 << 3;

/// Given the set of refs the local repository has, the set of refs the
/// remote repository has, and the refspec used for push, determine
/// what remote refs we will update and with what value by setting
/// peer_ref (which object is being pushed) and force (if the push is
/// forced) in elements of "dst". The function may add new elements to
/// dst (e.g. pushing to a new branch, done in match_explicit_refs).
pub fn match_push_refs(src: &[RefPtr], dst: &mut RefList, rs: &mut Refspec, flags: u32) -> i32 {
    let send_all = flags & MATCH_REFS_ALL != 0;
    let send_mirror = flags & MATCH_REFS_MIRROR != 0;

    // If no refspec is provided, use the default ":"
    if rs.items.is_empty() {
        rs.append(b":");
    }
    let ok = match_explicit_refs(src, dst, rs);

    // pick the remainder
    let mut dst_index = None;
    for ref_ in src {
        let Some((dst_name, pat)) = get_ref_match(rs, ref_, send_mirror, MapDirection::FromSrc) else { continue };
        let dst_index = dst_index.get_or_insert_with(|| ref_map(dst));
        let dst_peer = match dst_index.get(&dst_name) {
            // We're already sending something to this ref.
            Some(dst_peer) if dst_peer.peer().is_some() => continue,
            Some(dst_peer) => dst_peer.clone(),
            // Remote doesn't have it, and we have no explicit pattern, and we
            // don't have --all or --mirror.
            None if pat.matching && !(send_all || send_mirror) => continue,
            None => {
                // Create a new one and link it
                let dst_peer = alloc_ref(dst_name.as_slice());
                dst_peer.new_oid.set(ref_.new_oid.get());
                dst.push(dst_peer.clone());
                dst_index.put(&dst_name, dst_peer.clone());
                dst_peer
            }
        };
        dst_peer.set_peer(copy_ref(ref_));
        dst_peer.force.set(pat.force);
    }

    if flags & MATCH_REFS_FOLLOW_TAGS != 0 {
        add_missing_tags(src, dst);
    }

    if flags & MATCH_REFS_PRUNE != 0 {
        // check for missing refs on the remote
        let src_index = ref_map(src);
        for ref_ in dst.iter().filter(|r| r.peer().is_none()) {
            if let Some((src_name, _)) = get_ref_match(rs, ref_, send_mirror, MapDirection::FromDst)
                && !src_index.contains(&src_name)
            {
                ref_.set_peer(alloc_delete_ref());
            }
        }
    }

    apply_negative_refspecs(dst, rs);
    if ok { 0 } else { -1 }
}

pub fn set_ref_status_for_push(remote_refs: &[RefPtr], send_mirror: bool, force_update: bool) {
    let repo = the_repository();
    for ref_ in remote_refs {
        let mut force_ref_update = ref_.force.get() || force_update;
        let mut reject_reason = RefStatus::None;

        if let Some(peer) = ref_.peer() {
            ref_.new_oid.set(peer.new_oid.get());
        } else if !send_mirror {
            continue;
        }
        let (old, new) = (ref_.old_oid.get(), ref_.new_oid.get());
        ref_.deletion.set(new.is_null());
        if !new.is_null() && old == new {
            ref_.status.set(RefStatus::UpToDate);
            continue;
        }

        // If the remote ref has moved and is now different from what we expect,
        // reject any push.
        //
        // It also is an error if the user told us to check with the
        // remote-tracking branch to find the value to expect, but we did not
        // have such a tracking branch.
        //
        // If the tip of the remote-tracking ref is unreachable from any reflog
        // entry of its local ref indicating a possible update since checkout;
        // reject the push.
        if ref_.expect_old_sha1.get() {
            if old != ref_.old_oid_expect.get() {
                reject_reason = RefStatus::RejectStale;
            } else if ref_.check_reachable.get() && ref_.unreachable.get() {
                reject_reason = RefStatus::RejectRemoteUpdated;
            } else {
                // If the ref isn't stale, and is reachable from one of the reflog
                // entries of the local branch, force the update.
                force_ref_update = true;
            }
        }

        // If the update isn't already rejected then check the usual "must
        // fast-forward" rules.
        //
        // Decide whether an individual refspec A:B can be pushed. The push will
        // succeed if any of the following are true:
        //
        // (1) the remote reference B does not exist
        //
        // (2) the remote reference B is being removed (i.e., pushing :B where no
        //     source is specified)
        //
        // (3) the destination is not under refs/tags/, and if the old and new
        //     value is a commit, the new is a descendant of the old.
        //
        // (4) it is forced using the +A:B notation, or by passing the --force
        //     argument
        if reject_reason == RefStatus::None && !new.is_null() && !old.is_null() {
            let is_commit = |oid| lookup_commit_reference_gently(repo, oid, true).is_some();
            if ref_.name.starts_with(b"refs/tags/") {
                reject_reason = RefStatus::RejectAlreadyExists;
            } else if !repo.objects().has_object(&old, ODB_HAS_OBJECT_RECHECK_PACKED) {
                reject_reason = RefStatus::RejectFetchFirst;
            } else if !is_commit(&old) || !is_commit(&new) {
                reject_reason = RefStatus::RejectNeedsForce;
            } else if !ref_newer(&new, &old) {
                reject_reason = RefStatus::RejectNonFastForward;
            }
        }

        // "--force" will defeat any rejection implemented by the rules above.
        if !force_ref_update {
            ref_.status.set(reject_reason);
        } else if reject_reason != RefStatus::None {
            ref_.forced_update.set(true);
        }
    }
}

/// Copies of each remote ref that matches `refspec`, which must be a pattern.
/// Fills in the copies' peer to describe the local tracking refs to which they
/// map. Omits any references that would map to an existing local symbolic ref.
fn get_expanded_map(remote_refs: &[RefPtr], refspec: &RefspecItem) -> RefList {
    let store = get_main_ref_store(the_repository());
    let src = refspec.src.as_deref().unwrap_or_default();
    let mut result = RefList::new();
    for ref_ in remote_refs {
        if ref_.name.contains(&b'^') {
            continue; // a dereference item
        }
        let Some(name) = match_refname_with_pattern(src, &ref_.name, refspec.dst.as_deref()) else { continue };
        if store.read_symbolic_ref(&name, &mut Vec::new()) == 0 {
            continue;
        }
        let copy = copy_ref(ref_);
        let peer = alloc_ref(name);
        peer.force.set(refspec.force);
        copy.set_peer(peer);
        result.push(copy);
    }
    result
}

fn find_ref_by_name_abbrev<'a>(refs: &'a [RefPtr], name: &[u8]) -> Option<&'a RefPtr> {
    let mut best: (usize, Option<&RefPtr>) = (0, None);
    for ref_ in refs {
        let score = refname_match(name, &ref_.name);
        if best.0 < score {
            best = (score, Some(ref_));
        }
    }
    best.1
}

pub fn get_remote_ref(remote_refs: &[RefPtr], name: &[u8]) -> Option<RefPtr> {
    find_ref_by_name_abbrev(remote_refs, name).map(|r| copy_ref(r))
}

fn get_local_ref(name: &[u8]) -> Option<RefPtr> {
    if name.is_empty() {
        return None;
    }
    let prefix: &[u8] = if name.starts_with(b"refs/") {
        b""
    } else if [b"heads/".as_slice(), b"tags/", b"remotes/"].iter().any(|p| name.starts_with(p)) {
        b"refs/"
    } else {
        b"refs/heads/"
    };
    Some(alloc_ref([prefix, name].concat()))
}

/// Given a list of the remote refs and the specification of things to
/// fetch, adds the refs to fetch and the local refs to store into to `tail`.
/// Note that negative refspecs are ignored here, and should be handled
/// separately.
///
/// `missing_ok` is usually false, but when we are adding branch.$name.merge
/// it is Ok if the branch is not at the remote anymore.
pub fn get_fetch_map(remote_refs: &[RefPtr], refspec: &RefspecItem, tail: &mut RefList, missing_ok: bool) {
    if refspec.negative {
        return;
    }
    let mut ref_map = if refspec.pattern {
        get_expanded_map(remote_refs, refspec)
    } else {
        let name = refspec.src.as_deref().filter(|src| !src.is_empty()).unwrap_or(b"HEAD");
        let found = if refspec.exact_sha1 {
            let ref_ = alloc_ref(name);
            if let Some(oid) = get_oid_hex(name, known_hash_algo()) {
                ref_.old_oid.set(oid);
            }
            ref_.exact_oid.set(true);
            Some(ref_)
        } else {
            get_remote_ref(remote_refs, name)
        };
        if !missing_ok && found.is_none() {
            die!("couldn't find remote ref {}", b(name));
        }
        if let Some(ref_) = &found {
            let peer = refspec.dst.as_deref().and_then(get_local_ref);
            if let Some(peer) = &peer {
                peer.force.set(refspec.force);
            }
            *ref_.peer_ref.borrow_mut() = peer;
        }
        found.into_iter().collect()
    };
    ref_map.retain(|ref_| {
        let Some(peer) = ref_.peer() else { return true };
        let valid = peer.name.starts_with(b"refs/") && check_refname_format(&peer.name, 0);
        if !valid {
            error!("* Ignoring funny ref '{}' locally", b(&peer.name));
        }
        valid
    });
    tail.append(&mut ref_map);
}

/// Fills in the object name of a symbolic ref from the ref it points to. Returns
/// false if that is not in the list.
pub fn resolve_remote_symref(ref_: &Ref, list: &[RefPtr]) -> bool {
    let symref = ref_.symref.borrow();
    let Some(symref) = symref.as_deref() else { return true };
    let Some(target) = list.iter().find(|r| r.name == symref) else { return false };
    ref_.old_oid.set(target.old_oid.get());
    true
}

pub fn get_local_heads() -> RefList {
    let mut local_refs = RefList::new();
    get_main_ref_store(the_repository()).for_each_ref(&mut |ref_| {
        // we already know it starts with refs/ to get here
        if check_refname_format(&ref_.name[5..], 0) {
            let local_ref = alloc_ref(ref_.name);
            local_ref.new_oid.set(ref_.oid);
            local_refs.push(local_ref);
        }
        0
    });
    local_refs
}

pub const REMOTE_GUESS_HEAD_ALL: u32 = 1 << 0;
pub const REMOTE_GUESS_HEAD_QUIET: u32 = 1 << 1;

/// Finds refs from a list which are likely to be pointed to by the given HEAD
/// ref. If `REMOTE_GUESS_HEAD_ALL` is set, returns a list of all candidate refs;
/// otherwise, returns the most likely ref.
pub fn guess_remote_head(head: Option<&RefPtr>, refs: &[RefPtr], flags: u32) -> RefList {
    let Some(head) = head else { return RefList::new() };

    // Some transports support directly peeking at where HEAD points; if that is
    // the case, then we don't have to guess.
    if let Some(symref) = head.symref.borrow().as_deref() {
        return find_ref_by_name(refs, symref).iter().map(|r| copy_ref(r)).collect();
    }
    let same_oid = |r: &RefPtr| r.old_oid.get() == head.old_oid.get();

    // If a remote branch exists with the default branch name, let's use it.
    if flags & REMOTE_GUESS_HEAD_ALL == 0 {
        let default_branch = repo_default_branch_name(the_repository(), flags & REMOTE_GUESS_HEAD_QUIET != 0);
        // Fall back to the hard-coded historical default
        for name in [[b"refs/heads/", default_branch.as_slice()].concat(), b"refs/heads/master".to_vec()] {
            if let Some(r) = find_ref_by_name(refs, &name).filter(same_oid) {
                return vec![copy_ref(&r)];
            }
        }
    }

    // Look for another ref that points there
    let limit = if flags & REMOTE_GUESS_HEAD_ALL != 0 { usize::MAX } else { 1 };
    refs.iter()
        .filter(|r| !Rc::ptr_eq(r, head) && r.name.starts_with(b"refs/heads/") && same_oid(r))
        .take(limit)
        .map(|r| copy_ref(r))
        .collect()
}

/// Returns refs which no longer exist on the remote.
pub fn get_stale_heads(rs: &Refspec, fetch_map: &[RefPtr]) -> RefList {
    let ref_names = ref_map(fetch_map);
    let mut stale_refs = RefList::new();
    get_main_ref_store(the_repository()).for_each_ref(&mut |ref_| {
        let query = RefspecItem { dst: Some(ref_.name.to_vec()), ..Default::default() };
        let matches = rs.find_all_matches(&query);
        // If we did find a suitable refspec and it's not a symref and it's not in
        // the list of refs that currently exist in that remote, we consider it
        // to be stale. In order to deal with overlapping refspecs, we need to go
        // over all of the matching refs.
        if !matches.is_empty() && ref_.flags & REF_ISSYMREF == 0 && !matches.iter().any(|name| ref_names.contains(name))
        {
            let stale = alloc_ref(ref_.name);
            stale.new_oid.set(ref_.oid);
            stale_refs.push(stale);
        }
        0
    });
    stale_refs
}

/// One `--force-with-lease=<refname>[:<expect>]`.
#[derive(Clone, Debug)]
pub struct PushCas {
    pub expect: ObjectId,
    pub use_tracking: bool,
    pub refname: Vec<u8>,
}

/// Compare-and-swap
#[derive(Clone, Debug, Default)]
pub struct PushCasOption {
    pub use_tracking_for_rest: bool,
    pub use_force_if_includes: bool,
    pub entry: Vec<PushCas>,
}

impl PushCasOption {
    /// `parseopt_push_cas_option()`
    pub fn parse(&mut self, arg: Option<&[u8]>, unset: bool) -> i32 {
        if unset {
            // "--no-<option>"
            *self = PushCasOption::default();
            return 0;
        }
        let Some(arg) = arg else {
            // just "--<option>"
            self.use_tracking_for_rest = true;
            return 0;
        };

        // "--<option>=refname" or "--<option>=refname:value"
        let colon = arg.iter().position(|c| *c == b':');
        let refname = &arg[..colon.unwrap_or(arg.len())];
        let expect = known_hash_algo().null_oid();
        self.entry.push(PushCas { expect, use_tracking: false, refname: refname.to_vec() });
        let entry = self.entry.last_mut().expect("just added");
        if !check_refname_format(refname, REFNAME_ALLOW_ONELEVEL) {
            return error!("'{}' is not a valid refname", b(refname));
        }
        match colon.map(|colon| &arg[colon + 1..]) {
            None => entry.use_tracking = true,
            Some(b"") => {}
            Some(name) => match repo_get_oid(the_repository(), name) {
                Some(oid) => entry.expect = oid,
                None => return error!("cannot parse expected object name '{}'", b(name)),
            },
        }
        0
    }

    /// `is_empty_cas()`
    pub fn is_empty(&self) -> bool {
        !self.use_tracking_for_rest && self.entry.is_empty()
    }

    fn apply_tracking(&self, remote: Option<&Remote>, ref_: &Ref) {
        ref_.expect_old_sha1.set(true);
        match remote_tracking(remote, &ref_.name) {
            None => ref_.old_oid_expect.set(known_hash_algo().null_oid()),
            Some((oid, tracking_ref)) => {
                ref_.old_oid_expect.set(oid);
                *ref_.tracking_ref.borrow_mut() = Some(tracking_ref);
                ref_.check_reachable.set(self.use_force_if_includes);
            }
        }
    }

    /// `apply_push_cas()`
    pub fn apply(&self, remote: Option<&Remote>, remote_refs: &[RefPtr]) {
        // Apply each explicit --<option>=<name>[:<value>] entry
        if !self.entry.is_empty() {
            let ref_map = ref_map(remote_refs);
            for entry in &self.entry {
                let mut names = Vec::new();
                expand_ref_prefix(&mut names, &entry.refname);
                for ref_ in names.iter().filter_map(|name| ref_map.get(name)) {
                    if ref_.expect_old_sha1.get() {
                        continue;
                    }
                    if entry.use_tracking {
                        self.apply_tracking(remote, ref_);
                    } else {
                        ref_.expect_old_sha1.set(true);
                        ref_.old_oid_expect.set(entry.expect);
                    }
                }
            }
        }

        // Are we using "--<option>" to cover all?
        if self.use_tracking_for_rest {
            for ref_ in remote_refs.iter().filter(|r| !r.expect_old_sha1.get()) {
                self.apply_tracking(remote, ref_);
            }
        }

        // If "compare-and-swap" is in "use_tracking[_for_rest]" mode, and if
        // "--force-if-includes" was specified, run the check.
        for ref_ in remote_refs.iter().filter(|r| r.check_reachable.get()) {
            if let Some(local) = get_local_ref(&ref_.name)
                && !is_reachable_in_reflog(&local.name, ref_)
            {
                ref_.unreachable.set(true);
            }
        }
    }
}

/// Looks at the remote.fetch refspec and sees if we have a remote-tracking
/// branch for the refname there. Returns the name of the object at its tip and
/// the name of the remote-tracking branch.
fn remote_tracking(remote: Option<&Remote>, refname: &[u8]) -> Option<(ObjectId, Vec<u8>)> {
    let Some(remote) = remote else { BUG!("remote_tracking() called with NULL remote") };
    let dst = remote.fetch.borrow().apply(refname)?; // no tracking ref for refname at remote
    Some((get_main_ref_store(the_repository()).read_ref(&dst)?, dst))
}

const MERGE_BASES_BATCH_SIZE: usize = 8;

/// Iterates through the reflog of the local ref to check if there is an entry
/// for the given remote-tracking ref; runs until the timestamp of an entry is
/// older than latest timestamp of remote-tracking ref's reflog. Any commits
/// that are seen along the way are collected into an array to check if the
/// remote-tracking ref is reachable from any of them.
fn is_reachable_in_reflog(local: &[u8], remote: &Ref) -> bool {
    let repo = the_repository();
    let store = get_main_ref_store(repo);
    let Some(remote_commit) = lookup_commit_reference(repo, &remote.old_oid.get()) else { return false };

    // Get the timestamp from the latest entry of the remote-tracking ref's
    // reflog.
    let mut date: Timestamp = 0;
    let tracking_ref = remote.tracking_ref.borrow().clone().unwrap_or_default();
    store.for_each_reflog_ent_reverse(&tracking_ref, &mut |e| {
        date = e.timestamp;
        1
    });

    let mut local_commits = Vec::new();
    let ret = store.for_each_reflog_ent_reverse(local, &mut |e| {
        // An entry was found.
        if e.new_oid == remote_commit.object.oid {
            return 1;
        }
        local_commits.extend(lookup_commit_reference(repo, &e.new_oid));
        // If the reflog entry timestamp is older than the remote ref's latest
        // reflog entry, there is no need to check or collect entries older than
        // this one.
        if e.timestamp < date { -1 } else { 0 }
    });
    // We found an entry in the reflog.
    if ret > 0 {
        return true;
    }

    // Check if the remote commit is reachable from any of the commits in the
    // collected array, in batches.
    for chunk in local_commits.chunks(MERGE_BASES_BATCH_SIZE) {
        match repo_in_merge_bases_many(repo, remote_commit, chunk, false) {
            Some(false) => {}
            found => return found == Some(true),
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::HashAlgo;

    fn list(names: &[&str]) -> RefList {
        names.iter().map(|name| alloc_ref(*name)).collect()
    }

    fn oid(n: u8) -> ObjectId {
        ObjectId::from_raw(&[n; 20], HashAlgo::Sha1)
    }

    fn pushed(dst: &RefList) -> Vec<(String, String, bool)> {
        let text = |s: &[u8]| String::from_utf8_lossy(s).into_owned();
        let with_peer = dst.iter().filter_map(|r| Some((r, r.peer()?)));
        with_peer.map(|(r, peer)| (text(&peer.name), text(&r.name), r.force.get())).collect()
    }

    fn push(src: &[&str], dst: &[&str], refspecs: &[&str], flags: u32) -> (i32, Vec<(String, String, bool)>) {
        let (src, mut dst) = (list(src), list(dst));
        src.iter().for_each(|r| r.new_oid.set(oid(1)));
        let mut rs = Refspec::new_push(HashAlgo::Sha1);
        rs.append_all(refspecs);
        let ret = match_push_refs(&src, &mut dst, &mut rs, flags);
        (ret, pushed(&dst))
    }

    fn expect(list: &[(&str, &str, bool)]) -> Vec<(String, String, bool)> {
        list.iter().map(|(a, b, force)| (a.to_string(), b.to_string(), *force)).collect()
    }

    #[test]
    fn push_matching_all_and_patterns() {
        let src = ["refs/heads/a", "refs/heads/b", "refs/remotes/o/a", "refs/tags/v1"];
        let dst = ["HEAD", "refs/heads/a", "refs/heads/gone", "refs/tags/v0"];
        let matching = expect(&[("refs/heads/a", "refs/heads/a", false)]);
        assert_eq!(push(&src, &dst, &[], 0), (0, matching));
        let all = expect(&[("refs/heads/a", "refs/heads/a", true), ("refs/heads/b", "refs/heads/b", true)]);
        assert_eq!(push(&src, &dst, &["+:"], MATCH_REFS_ALL), (0, all));
        let (_, mirrored) = push(&src, &dst, &[], MATCH_REFS_MIRROR | MATCH_REFS_PRUNE);
        assert_eq!(mirrored.len(), 7, "{mirrored:?}");
        assert!(mirrored.contains(&("(delete)".into(), "refs/heads/gone".into(), false)));
        // Pruning is limited by the refspec, and negative refspecs win.
        let refspecs = ["refs/heads/*:refs/heads/*", "^refs/heads/b"];
        let pruned = expect(&[("refs/heads/a", "refs/heads/a", false), ("(delete)", "refs/heads/gone", false)]);
        assert_eq!(push(&src, &dst, &refspecs, MATCH_REFS_PRUNE), (0, pruned));
    }

    #[test]
    fn push_explicit() {
        let src = ["refs/heads/a", "refs/tags/v1", "refs/heads/x", "refs/remotes/x"];
        let dst = ["refs/heads/a", "refs/remotes/o/a"];
        let one = |refspec: &str| push(&src, &dst, &[refspec], 0);
        // The strong match on the remote side wins over the weak one.
        assert_eq!(one("+a:a"), (0, expect(&[("refs/heads/a", "refs/heads/a", true)])));
        assert_eq!(one("x:a"), (0, expect(&[("refs/heads/x", "refs/heads/a", false)])));
        assert_eq!(one(":a"), (0, expect(&[("(delete)", "refs/heads/a", false)])));
        assert_eq!(one("a:refs/for/x"), (0, expect(&[("refs/heads/a", "refs/for/x", false)])));
        assert_eq!(one(":nothing"), (-1, vec![]));
        let twice = push(&src, &dst, &["a:refs/n", "v1:refs/n"], 0);
        assert_eq!(twice, (-1, expect(&[("refs/heads/a", "refs/n", false)])));
    }

    #[test]
    fn duplicates_are_removed() {
        let refs = list(&["refs/heads/a", "refs/heads/b", "refs/heads/a", "HEAD"]);
        for (r, peer) in refs.iter().zip(["refs/r/a", "refs/r/b", "refs/r/a"]) {
            r.set_peer(alloc_ref(peer));
        }
        let names: Vec<_> = ref_remove_duplicates(refs).iter().map(|r| r.name.clone()).collect();
        assert_eq!(names, [b"refs/heads/a".to_vec(), b"refs/heads/b".to_vec(), b"HEAD".to_vec()]);
    }

    #[test]
    fn abbreviated_names_prefer_the_closest_rule() {
        let refs = list(&["refs/heads/x", "refs/tags/x", "x"]);
        assert_eq!(get_remote_ref(&refs, b"x").unwrap().name, b"x");
        assert_eq!(get_remote_ref(&refs[..2], b"x").unwrap().name, b"refs/tags/x");
        assert!(get_remote_ref(&refs, b"y").is_none());
        assert_eq!(get_local_ref(b"tags/x").unwrap().name, b"refs/tags/x");
        assert_eq!(get_local_ref(b"x").unwrap().name, b"refs/heads/x");
        assert!(get_local_ref(b"").is_none());
    }
}
