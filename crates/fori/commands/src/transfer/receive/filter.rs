//! Validate omissions while the fetch-pack result is still private.
use fori_core::{Error, HashKind, Id, ObjectKind, Reason, Result};
use fori_net::protocol::{BlobFilter, FilterPart};
use fori_odb::{Connectivity, Received, Verified};
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Clone, Copy, Default)]
pub(crate) struct Omissions {
    blobs: bool,
    trees: bool,
    pub(super) parents: bool,
    depth: Option<usize>,
}

impl Omissions {
    pub(crate) fn keeps_history(&self) -> bool {
        !self.parents
    }

    pub(crate) fn blobs_only(&self) -> bool {
        self.keeps_history() && !self.trees && self.depth.is_none()
    }

    pub(crate) fn parse(filter: BlobFilter) -> Result<Self> {
        let mut policy = Self::default();
        let spec = filter.to_string();
        for part in BlobFilter::parts(spec.as_bytes()) {
            match part? {
                FilterPart::BlobLimit(_) => policy.blobs = true,
                FilterPart::Tree(n) => policy.depth = Some(n.min(policy.depth.unwrap_or(n))),
                FilterPart::Type(kind) => {
                    // Combined filters intersect what is sent, so omissions accumulate.
                    policy.blobs |= kind != ObjectKind::Blob;
                    policy.trees |= kind != ObjectKind::Tree;
                    policy.parents |= kind != ObjectKind::Commit;
                }
                // The server resolves the pattern blob. Never read a local path or revision.
                FilterPart::Sparse(_) => policy.blobs = true,
            }
        }
        Ok(policy)
    }

    pub(super) fn verify<'a, H: HashKind>(
        self,
        incoming: Received<'a, H>,
        links: &mut impl Connectivity<H>,
        wants: &[Id<H>],
    ) -> Result<Verified<'a, H>> {
        let mut check = FilterLinks::new(links, self);
        let verified = incoming.verify_tips(&mut check, wants)?;
        if let Some(walk) = check.walk {
            walk.validate(wants)?;
        }
        Ok(verified)
    }
}

// Pack order need not be topological. A shared subtree must satisfy the
// shallowest path to it, not the first path encountered on the wire.
struct TreeWalk<H: HashKind> {
    limit: usize,
    roots: VecDeque<(Id<H>, usize)>,
    children: HashMap<Id<H>, Vec<Id<H>>>,
    incomplete: HashSet<Id<H>>,
    malformed: bool,
}

impl<H: HashKind> TreeWalk<H> {
    fn record(&mut self, id: Id<H>, kind: ObjectKind, body: &[u8]) {
        let result = crate::fsck::links::<H>(kind, body, true, |child, expected| {
            if expected == ObjectKind::Tree {
                if kind == ObjectKind::Tree {
                    self.children.entry(id).or_default().push(child);
                } else {
                    self.roots.push_back((child, 0));
                }
            }
        });
        self.malformed |= result.is_err();
    }

    fn validate(mut self, wants: &[Id<H>]) -> Result<()> {
        if self.malformed {
            return Err(Error::corrupt("invalid tree filter graph"));
        }
        if self.incomplete.is_empty() {
            return Ok(());
        }
        self.roots.extend(wants.iter().map(|&id| (id, 0)));
        while let Some((id, depth)) = self.roots.pop_front() {
            if depth + 1 >= self.limit {
                break;
            }
            if self.incomplete.contains(&id) {
                return Err(Error::corrupt(format!("incomplete tree {id} before filter boundary")));
            }
            if let Some(children) = self.children.remove(&id) {
                self.roots.extend(children.into_iter().map(|child| (child, depth + 1)));
            }
        }
        Ok(())
    }
}

pub(super) struct FilterLinks<'a, C, H: HashKind> {
    links: &'a mut C,
    policy: Omissions,
    tree: Option<Id<H>>,
    tag: bool,
    walk: Option<TreeWalk<H>>,
}

impl<'a, C, H: HashKind> FilterLinks<'a, C, H> {
    pub(super) fn new(links: &'a mut C, policy: Omissions) -> Self {
        let walk = policy.depth.filter(|&n| n > 1).map(|limit| TreeWalk {
            limit,
            roots: VecDeque::new(),
            children: HashMap::new(),
            incomplete: HashSet::new(),
            malformed: false,
        });
        Self { links, policy, tree: None, tag: false, walk }
    }
}

impl<H: HashKind, C: Connectivity<H>> Connectivity<H> for FilterLinks<'_, C, H> {
    fn received(&mut self, id: Id<H>, kind: ObjectKind, body: Option<&[u8]>) {
        self.links.received(id, kind, body);
        self.tree = (kind == ObjectKind::Tree).then_some(id);
        self.tag = kind == ObjectKind::Tag;
        if let (Some(walk), Some(bytes)) = (&mut self.walk, body) {
            walk.record(id, kind, bytes);
        }
    }

    fn shallow_cut(&self, commit: &Id<H>) -> bool {
        self.links.shallow_cut(commit)
    }

    fn local_link(&mut self, id: &Id<H>) {
        self.links.local_link(id);
    }

    fn check(&mut self, id: &Id<H>, expected: ObjectKind) -> Result<()> {
        match self.links.check(id, expected) {
            Err(e) if matches!(e.reason(), Reason::Missing(_)) => (),
            result => return result,
        }
        // Explicitly requested tags retain their peel chain regardless of the type filter.
        if !self.tag
            && (expected == ObjectKind::Blob && self.policy.blobs
                || expected == ObjectKind::Tree && (self.policy.trees || self.policy.depth == Some(0)))
        {
            return Ok(());
        }
        if matches!(expected, ObjectKind::Tree | ObjectKind::Blob)
            && self.policy.depth.is_some_and(|n| n > 0)
            && let Some(tree) = self.tree
        {
            if let Some(walk) = &mut self.walk {
                walk.incomplete.insert(tree);
            }
            return Ok(());
        }
        // The ODB normally tolerates missing blobs in any promisor pack.
        Err(Error::corrupt(format!("did not receive expected object {id}")))
    }

    fn check_parent(&mut self, commit: &Id<H>, parent: &Id<H>) -> Result<()> {
        match self.links.check_parent(commit, parent) {
            Err(e) if self.policy.parents && matches!(e.reason(), Reason::Missing(_)) => Ok(()),
            result => result,
        }
    }
}

#[test]
fn type_filters_only_waive_missing_non_explicit_edges() -> Result<()> {
    use fori_core::Sha1;
    struct Store;
    impl Connectivity<Sha1> for Store {
        fn check(&mut self, id: &Id<Sha1>, _: ObjectKind) -> Result<()> {
            if id.is_null() {
                return Err(Error::corrupt("wrong type"));
            }
            Err(Reason::Missing(id.to_string()).into())
        }
    }
    let id = Id::<Sha1>::parse(b"1111111111111111111111111111111111111111")?;
    let bad = Id::<Sha1>::null();
    for (spec, parent, tree, blob) in [
        ("object:type=commit", false, true, true),
        ("object:type=tree", true, false, true),
        ("object:type=blob", true, true, false),
        ("object:type=tag", true, true, true),
        ("combine:object:type=tree+object:type=blob", true, true, true),
        ("sparse:oid=main:rules", false, false, true),
    ] {
        let policy = Omissions::parse(BlobFilter::parse(spec.as_bytes())?)?;
        let mut store = Store;
        let mut links = FilterLinks::new(&mut store, policy);
        links.received(id, ObjectKind::Commit, None);
        assert_eq!(links.check_parent(&id, &id).is_ok(), parent, "{spec}");
        assert_eq!(links.check(&id, ObjectKind::Tree).is_ok(), tree, "{spec}");
        assert!(links.check_parent(&id, &bad).is_err());
        links.received(id, ObjectKind::Tree, None);
        assert_eq!(links.check(&id, ObjectKind::Blob).is_ok(), blob, "{spec}");
        assert!(links.check(&bad, ObjectKind::Blob).is_err());
        links.received(id, ObjectKind::Tag, None);
        for kind in [ObjectKind::Commit, ObjectKind::Tree, ObjectKind::Blob, ObjectKind::Tag] {
            assert!(links.check(&id, kind).is_err(), "{spec}: {kind:?}");
        }
    }
    Ok(())
}

#[test]
fn shared_tree_requires_its_shallowest_path() -> Result<()> {
    use fori_core::Sha1;
    struct Missing;
    impl Connectivity<Sha1> for Missing {
        fn check(&mut self, id: &Id<Sha1>, _: ObjectKind) -> Result<()> {
            Err(Reason::Missing(id.to_string()).into())
        }
    }
    let root = Id::<Sha1>::parse(b"1111111111111111111111111111111111111111")?;
    let sub = Id::<Sha1>::parse(b"2222222222222222222222222222222222222222")?;
    let blob = Id::<Sha1>::parse(b"3333333333333333333333333333333333333333")?;
    let tree = [b"40000 dir\0".as_slice(), sub.as_bytes()].concat();
    let leaf = [b"100644 file\0".as_slice(), blob.as_bytes()].concat();
    let policy = Omissions::parse(BlobFilter::parse(b"combine:tree:3+tree:2")?)?;
    for shared in [false, true] {
        let mut missing = Missing;
        let mut links = FilterLinks::new(&mut missing, policy);
        assert!(links.check(&root, ObjectKind::Tree).is_err());
        links.received(sub, ObjectKind::Tree, Some(&leaf));
        links.check(&blob, ObjectKind::Blob)?;
        assert!(links.check_parent(&root, &blob).is_err());
        assert!(links.check(&blob, ObjectKind::Tag).is_err());
        links.received(root, ObjectKind::Tree, Some(&tree));
        let mut wants = vec![root];
        if shared {
            wants.push(sub);
        }
        assert_eq!(links.walk.unwrap().validate(&wants).is_err(), shared);
    }
    Ok(())
}
