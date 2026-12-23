//! Leaving objects out of a listing. Ported from list-objects-filter.c.

use crate::alloc::ObjectRef;
use crate::dir::{PatternList, PatternMatch};
use crate::hash::ObjectId;
use crate::list_objects_filter_options::{ListObjectsFilterChoice, ListObjectsFilterOptions};
use crate::object::ObjectType;
use crate::object_name::{GET_OID_BLOB, repo_get_oid_with_flags};
use crate::odb::{OBJECT_INFO_SKIP_FETCH_OBJECT, ObjectInfo, WANT_SIZE, WANT_TYPE};
use crate::oidmap::OidMap;
use crate::oidset::OidSet;
use crate::repository::{Repository, the_repository};
use crate::revision::NOT_USER_GIVEN;
use crate::usage::b;

// During list-object traversal we allow certain objects to be
// filtered (omitted) from the result.  The active filter uses
// these result values to guide list-objects.
//
// Most of the time, you want the combination (LOFR_MARK_SEEN | LOFR_DO_SHOW)
// but they can be used independently, such as when sparse-checkout
// pattern matching is being applied.
//
// A LOFR_MARK_SEEN without LOFR_DO_SHOW can be called a hard-omit -- the
// object is not shown and will never be reconsidered (unless a
// previous iteration has already shown it).
//
// A LOFR_DO_SHOW without LOFR_MARK_SEEN can be used, for example, to
// include a directory, but then revisit it to selectively include
// or omit objects within it.

/// Do nothing with the object at this time.  It may
/// be revisited if it appears in another place in
/// the tree or in another commit during the overall
/// traversal, and therefore is omitted from the results *unless* a later
/// iteration causes it to be shown.
pub const LOFR_ZERO: u8 = 0;
/// Mark this object as [`SEEN`] in the object flags.
/// This will prevent it from being revisited during
/// the remainder of the traversal.  This DOES NOT
/// imply that it will be included in the results.
pub const LOFR_MARK_SEEN: u8 = 1 << 0;
/// Show this object in the results (call show() on it).
/// In general, objects should only be shown once, but
/// this result DOES NOT imply that we mark it SEEN.
pub const LOFR_DO_SHOW: u8 = 1 << 1;
/// Used in the [`Situation::BeginTree`] situation - indicates that
/// the tree's children should not be iterated over. This
/// is used as an optimization when all children will
/// definitely be ignored.
pub const LOFR_SKIP_TREE: u8 = 1 << 2;

/// `enum list_objects_filter_situation`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Situation {
    Commit,
    Tag,
    BeginTree,
    EndTree,
    Blob,
}

// Remember to update object flag allocation in object.rs
/// We set this bit on tree objects
/// that have been shown, but should be revisited if they appear
/// in the traversal (until we mark it SEEN).  This is a way to
/// let us silently de-dup calls to show() in the caller.  This
/// is subtly different from the `SHOWN` of revisions and the
/// `ONELINE_SEEN` of object names.  And also different from
/// the non-de-dup usage in pack_bitmap.rs
const FILTER_SHOWN_BUT_REVISIT: u32 = 1 << 21;

#[derive(Default)]
struct Subfilter {
    filter: Option<Box<Filter>>,
    seen: OidSet,
    /// The tree that is being skipped.
    skip_tree: Option<ObjectId>,
}

struct Frame {
    /// The usual default include/exclude value that
    /// should be inherited as we recurse into directories based
    /// upon pattern matching of the directory itself or of a
    /// containing directory.
    default_match: PatternMatch,
    /// Whether the directory (recursively) contains any provisionally
    /// omitted objects. If not, everything (recursively) contained in this
    /// directory has been explicitly included (SHOWN) in the result and
    /// the directory may be short-cut later in the traversal.
    child_prov_omit: bool,
}

/// `filter_object_fn` with its `filter_data`
enum FilterKind {
    BlobsNone,
    /// Omits large blobs.
    BlobsLimit(u64),
    /// Omits ALL trees and blobs from the traversal from a depth on.
    TreesDepth {
        /// Maps trees to the minimum depth at which they were seen. It is not
        /// necessary to re-traverse a tree at deeper or equal depths than it has
        /// already been traversed.
        ///
        /// We can't use LOFR_MARK_SEEN for tree objects since this will prevent
        /// it from being traversed at shallower depths.
        seen_at_depth: OidMap<u64>,
        exclude_depth: u64,
        current_depth: u64,
    },
    /// A filter driven by a sparse-checkout specification to only
    /// include blobs that a sparse checkout would populate.
    Sparse {
        pl: PatternList,
        frames: Vec<Frame>,
    },
    ObjectType(ObjectType),
    /// A filter which only shows objects shown by all sub-filters.
    Combine(Vec<Subfilter>),
}

/// `struct filter`
pub struct Filter {
    kind: FilterKind,
    /// If `Some`, the filter collects a list of the omitted objects here.
    omits: Option<OidSet>,
}

fn filter_sparse_oid(name: &[u8]) -> FilterKind {
    let Ok(sparse_oid) = repo_get_oid_with_flags(the_repository(), name, GET_OID_BLOB) else {
        die!("unable to access sparse blob in '{}'", b(name));
    };
    let mut pl = PatternList::default();
    if !pl.add_from_blob(&sparse_oid, b"") {
        die!("unable to parse sparse filter data in {}", sparse_oid);
    }
    let frames = vec![Frame { default_match: PatternMatch::NotMatched, child_prov_omit: false }];
    FilterKind::Sparse { pl, frames }
}

impl Filter {
    /// `list_objects_filter__init()`: `None` if nothing is to be filtered.
    /// `omits` receives the objects that the filter excludes, for
    /// [`Filter::finish`].
    pub fn new(options: &ListObjectsFilterOptions, omits: Option<OidSet>) -> Option<Filter> {
        let kind = match &options.choice {
            ListObjectsFilterChoice::Disabled => return None,
            ListObjectsFilterChoice::BlobNone => FilterKind::BlobsNone,
            ListObjectsFilterChoice::BlobLimit(limit) => FilterKind::BlobsLimit(*limit),
            ListObjectsFilterChoice::TreeDepth(depth) => {
                FilterKind::TreesDepth { seen_at_depth: OidMap::default(), exclude_depth: *depth, current_depth: 0 }
            }
            ListObjectsFilterChoice::SparseOid(name) => filter_sparse_oid(name),
            ListObjectsFilterChoice::ObjectType(ty) => FilterKind::ObjectType(*ty),
            ListObjectsFilterChoice::Combine(subs) => {
                let filters =
                    subs.iter().map(|sub| Filter::new(sub, omits.as_ref().map(|_| OidSet::default())).map(Box::new));
                FilterKind::Combine(filters.map(|filter| Subfilter { filter, ..Default::default() }).collect())
            }
            ListObjectsFilterChoice::Auto => {
                BUG!("LOFC_AUTO should have been resolved before initializing the filter")
            }
        };
        Some(Filter { kind, omits })
    }

    /// `list_objects_filter__free()`: returns the omitted objects.
    ///
    /// A tree filter can add and remove objects as an object graph is traversed,
    /// so the sets of the parts of a combined filter must be separate, and can
    /// only be united after the traversal is completed.
    pub fn finish(self) -> OidSet {
        let mut omits = self.omits.unwrap_or_default();
        if let FilterKind::Combine(subs) = self.kind {
            let mut filters: Vec<_> = subs.into_iter().filter_map(|sub| sub.filter).collect();
            for sub_omits in filters.iter_mut().filter_map(|filter| filter.omits.as_mut()) {
                omits.extend(std::mem::take(sub_omits).iter().copied());
            }
            for filter in filters {
                // As in C, only now a combined filter in this one unites its sets.
                if !filter.finish().is_empty() {
                    BUG!("expected oidset to be cleared already");
                }
            }
        }
        omits
    }

    fn omit(&mut self, obj: ObjectRef) {
        if let Some(omits) = &mut self.omits {
            omits.insert(obj.oid);
        }
    }

    fn include(&mut self, obj: ObjectRef) -> u8 {
        if let Some(omits) = &mut self.omits {
            omits.remove(&obj.oid);
        }
        LOFR_MARK_SEEN | LOFR_DO_SHOW
    }

    fn filter_trees_depth(&mut self, situation: Situation, obj: ObjectRef) -> u8 {
        let FilterKind::TreesDepth { seen_at_depth, exclude_depth, current_depth } = &mut self.kind else {
            unreachable!("only called for this kind")
        };
        let depth = *current_depth;
        let include_it = depth < *exclude_depth;
        // Returns whether the object was in the omits set before.
        let mut update_omits = || match &mut self.omits {
            None => false,
            Some(omits) if include_it => omits.remove(&obj.oid),
            Some(omits) => !omits.insert(obj.oid),
        };

        // Note that we do not use LOFR_MARK_SEEN in order to allow re-traversal in
        // case we encounter a tree or blob again at a shallower depth.
        match situation {
            // always include all tag and commit objects
            Situation::Tag | Situation::Commit => LOFR_MARK_SEEN | LOFR_DO_SHOW,
            Situation::EndTree => {
                *current_depth -= 1;
                LOFR_ZERO
            }
            Situation::Blob => {
                update_omits();
                if include_it { LOFR_MARK_SEEN | LOFR_DO_SHOW } else { LOFR_ZERO }
            }
            Situation::BeginTree => {
                *current_depth += 1;
                match seen_at_depth.get_mut(&obj.oid) {
                    Some(seen) if depth >= *seen => return LOFR_SKIP_TREE,
                    Some(seen) => *seen = depth,
                    None => _ = seen_at_depth.put(obj.oid, depth),
                }
                let been_omitted = update_omits();
                if include_it {
                    LOFR_DO_SHOW
                } else if self.omits.is_some() && !been_omitted {
                    // Must update omit information of children
                    // recursively; they have not been omitted yet.
                    LOFR_ZERO
                } else {
                    LOFR_SKIP_TREE
                }
            }
        }
    }

    fn filter_sparse(
        &mut self,
        r: &'static Repository,
        situation: Situation,
        obj: ObjectRef,
        pathname: &[u8],
        filename: usize,
    ) -> u8 {
        let FilterKind::Sparse { pl, frames } = &mut self.kind else { unreachable!("only called for this kind") };
        let matches = |mut dtype: u8, default_match: PatternMatch| match pl.path_matches(
            pathname,
            filename,
            &mut dtype,
            &r.index(),
        ) {
            PatternMatch::Undecided => default_match,
            decided => decided,
        };
        let frame = frames.last_mut().expect("the first one stays");
        match situation {
            // always include all tag and commit objects
            Situation::Tag | Situation::Commit => LOFR_MARK_SEEN | LOFR_DO_SHOW,

            Situation::BeginTree => {
                let default_match = matches(libc::DT_DIR, frame.default_match);
                frames.push(Frame { default_match, child_prov_omit: false });

                // A directory with this tree OID may appear in multiple
                // places in the tree. (Think of a directory move or copy,
                // with no other changes, so the OID is the same, but the
                // full pathnames of objects within this directory are new
                // and may match is_excluded() patterns differently.)
                // So we cannot mark this directory as SEEN (yet), since
                // that will prevent process_tree() from revisiting this
                // tree object with other pathname prefixes.
                //
                // Only LOFR_DO_SHOW the tree object the first time we visit
                // this tree object.
                //
                // We always show all tree objects.  A future optimization
                // may want to attempt to narrow this.
                if obj.has(FILTER_SHOWN_BUT_REVISIT) {
                    return LOFR_ZERO;
                }
                obj.set_flags(FILTER_SHOWN_BUT_REVISIT);
                LOFR_DO_SHOW
            }

            Situation::EndTree => {
                let child_prov_omit = frame.child_prov_omit;
                frames.pop();
                // Tell our parent directory if any of our children were
                // provisionally omitted.
                frames.last_mut().expect("the first one stays").child_prov_omit |= child_prov_omit;

                // If there are NO provisionally omitted child objects (ALL child
                // objects in this folder were INCLUDED), then we can mark the
                // folder as SEEN (so we will not have to revisit it again).
                if child_prov_omit { LOFR_ZERO } else { LOFR_MARK_SEEN }
            }

            Situation::Blob => {
                if matches(libc::DT_REG, frame.default_match) == PatternMatch::Matched {
                    return self.include(obj);
                }

                // Provisionally omit it.  We've already established that
                // this pathname is not in the sparse-checkout specification
                // with the CURRENT pathname, so we *WANT* to omit this blob.
                //
                // However, a pathname elsewhere in the tree may also
                // reference this same blob, so we cannot reject it yet.
                // Leave the LOFR_ bits unset so that if the blob appears
                // again in the traversal, we will be asked again.
                //
                // Remember that at least 1 blob in this tree was
                // provisionally omitted.  This prevents us from short
                // cutting the tree in future iterations.
                frame.child_prov_omit = true;
                self.omit(obj);
                LOFR_ZERO
            }
        }
    }

    fn filter_object_fn(
        &mut self,
        r: &'static Repository,
        situation: Situation,
        obj: ObjectRef,
        pathname: &[u8],
        filename: usize,
    ) -> u8 {
        match (&mut self.kind, situation) {
            (FilterKind::TreesDepth { .. }, _) => self.filter_trees_depth(situation, obj),
            (FilterKind::Sparse { .. }, _) => self.filter_sparse(r, situation, obj, pathname, filename),
            (FilterKind::Combine(subs), _) => {
                let mut combined = LOFR_DO_SHOW | LOFR_MARK_SEEN | LOFR_SKIP_TREE;
                for sub in subs {
                    let result = sub.process(r, situation, obj, pathname, filename);
                    combined &= result | LOFR_SKIP_TREE;
                    if sub.skip_tree.is_none() {
                        combined &= !LOFR_SKIP_TREE;
                    }
                }
                combined
            }
            (_, Situation::EndTree) => LOFR_ZERO,
            // If we only want to show commits or tags, then there is no
            // need to walk down trees.
            (FilterKind::ObjectType(ObjectType::Commit | ObjectType::Tag), Situation::BeginTree) => LOFR_SKIP_TREE,
            (FilterKind::ObjectType(ty), _) if *ty != obj.type_() => LOFR_MARK_SEEN,
            (FilterKind::BlobsNone, Situation::Blob) => {
                self.omit(obj);
                LOFR_MARK_SEEN // but not LOFR_DO_SHOW (hard omit)
            }
            // If we DO NOT have the blob locally, we cannot
            // apply the size filter criteria.  Be conservative
            // and force show it (and let the caller deal with
            // the ambiguity).
            (FilterKind::BlobsLimit(max_bytes), Situation::Blob) => match r.objects().object_info(&obj.oid) {
                Some((ObjectType::Blob, length)) if length as u64 >= *max_bytes => {
                    self.omit(obj);
                    LOFR_MARK_SEEN // but not LOFR_DO_SHOW (hard omit)
                }
                _ => self.include(obj),
            },
            _ => LOFR_MARK_SEEN | LOFR_DO_SHOW,
        }
    }
}

impl Subfilter {
    fn process(
        &mut self,
        r: &'static Repository,
        situation: Situation,
        obj: ObjectRef,
        pathname: &[u8],
        filename: usize,
    ) -> u8 {
        // Check and update skip_tree before looking into `seen` so
        // that skip_tree gets unset even when the object is
        // marked as seen.  As of this writing, no filter uses
        // LOFR_MARK_SEEN on trees that also uses LOFR_SKIP_TREE, so the
        // ordering is only theoretically important. Be cautious if you
        // change the order of the below checks and more filters have
        // been added!
        if let Some(skip_tree) = self.skip_tree {
            if situation != Situation::EndTree || obj.oid != skip_tree {
                return LOFR_ZERO;
            }
            self.skip_tree = None;
        }
        if self.seen.contains(&obj.oid) {
            return LOFR_ZERO;
        }
        let result = filter_object(r, situation, obj, pathname, filename, self.filter.as_deref_mut());
        if result & LOFR_MARK_SEEN != 0 {
            self.seen.insert(obj.oid);
        }
        if result & LOFR_SKIP_TREE != 0 {
            self.skip_tree = Some(obj.oid);
        }
        result
    }
}

/// `list_objects_filter__filter_object()`: lets `filter` decide how to handle
/// `obj`; returns `LOFR_*` flags. If `filter` is `None`, this
/// function behaves as expected if no filter is configured: all objects are
/// included. `filename` is the offset of the last component in `pathname`.
pub fn filter_object(
    r: &'static Repository,
    situation: Situation,
    obj: ObjectRef,
    pathname: &[u8],
    filename: usize,
    filter: Option<&mut Filter>,
) -> u8 {
    if let Some(filter) = filter
        && obj.has(NOT_USER_GIVEN)
    {
        return filter.filter_object_fn(r, situation, obj, pathname, filename);
    }
    // No filter is active or user gave object explicitly. In this case,
    // always show the object (except when EndTree, since this tree
    // had already been shown when BeginTree).
    if situation == Situation::EndTree { LOFR_ZERO } else { LOFR_MARK_SEEN | LOFR_DO_SHOW }
}

/// `list_objects_filter__filter_oidset()`: given a set of objects, populates
/// `omitted` with those that would be filtered by `opts`. Currently only
/// blob:limit=N is supported. Objects that cannot be read are silently skipped.
///
/// Returns 0 on success, -1 if the filter is not supported.
pub fn filter_oidset(
    r: &'static Repository,
    opts: &ListObjectsFilterOptions,
    oids: &OidSet,
    omitted: &mut OidSet,
) -> i32 {
    let ListObjectsFilterChoice::BlobLimit(limit) = opts.choice else {
        return error!("filter_oidset: only blob:limit filters are supported");
    };
    for oid in oids.iter() {
        // Use OBJECT_INFO_SKIP_FETCH_OBJECT to avoid triggering
        // a lazy fetch while inspecting candidates for removal.
        let mut info = ObjectInfo::new(WANT_TYPE | WANT_SIZE);
        if r.objects().read_object_info(oid, Some(&mut info), OBJECT_INFO_SKIP_FETCH_OBJECT).is_ok()
            && info.type_ == ObjectType::Blob
            && info.size as u64 >= limit
        {
            omitted.insert(*oid);
        }
    }
    0
}
