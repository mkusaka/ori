//! Keeping objects that are only reachable from some references from being the
//! bases of deltas of others. Ported from delta-islands.c.

use crate::alloc::{CommitRef, ObjectRef};
use crate::commit::list_iter;
use crate::config::{config_error_nonbool, git_config_string, repo_config};
use crate::hash::ObjectId;
use crate::khash::Khash;
use crate::object::{ObjectType, s_isgitlink};
use crate::oidset::KhOidMap;
use crate::pack_bitmap::NEEDS_BITMAP;
use crate::pack_objects::PackingData;
use crate::progress::start_progress;
use crate::qsort::qsort_by_key;
use crate::refs::{Reference, get_main_ref_store};
use crate::regex::{RegMatch, Regex};
use crate::repository::Repository;
use crate::tree::lookup_tree;
use crate::tree_walk::TreeDesc;
use crate::usage::b;
use std::cmp::Ordering;
use std::sync::Arc;

/// `struct island_bitmap`; copied when a shared one is changed.
type IslandBitmap = Arc<Vec<u32>>;

fn island_bitmap_is_subset(this: &IslandBitmap, superset: &IslandBitmap) -> bool {
    Arc::ptr_eq(this, superset) || this.iter().zip(superset.iter()).all(|(a, b)| a & b == *a)
}

/// Without this, everything goes together. The threads that search for deltas
/// share it.
pub struct DeltaIslands {
    marks: KhOidMap<IslandBitmap>,
    bitmap_size: usize,
    counter: usize,
    counter_core: usize,
    has_core_name: bool,
}

/// `struct remote_island`
#[derive(Default)]
struct RemoteIsland {
    hash: u64,
    oids: Vec<ObjectId>,
}

impl DeltaIslands {
    /// Whether the target may be a delta against the source.
    pub fn in_same_island(&self, trg_oid: &ObjectId, src_oid: &ObjectId) -> bool {
        match (self.marks.get(trg_oid), self.marks.get(src_oid)) {
            // If we don't have a bitmap for the target, we can delta it
            // against anything -- it's not an important object
            (None, _) => true,
            // if the source (our delta base) doesn't have a bitmap,
            // we don't want to base any deltas on it!
            (Some(_), None) => false,
            (Some(trg), Some(src)) => island_bitmap_is_subset(trg, src),
        }
    }

    /// `island_delta_cmp()`
    pub fn delta_cmp(&self, a: &ObjectId, b: &ObjectId) -> Ordering {
        let (a, b) = (self.marks.get(a), self.marks.get(b));
        let beyond = |this: Option<&IslandBitmap>, other: Option<&IslandBitmap>| {
            this.is_some_and(|this| other.is_none_or(|other| !island_bitmap_is_subset(this, other)))
        };
        if beyond(a, b) {
            Ordering::Less
        } else if beyond(b, a) {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    }

    fn mark_object(&mut self, obj: ObjectRef) {
        let marks = self.marks.get_or_insert_with(obj.oid, || Arc::new(vec![0; self.bitmap_size]));
        Arc::make_mut(marks)[self.counter / 32] |= 1 << (self.counter % 32);
    }

    fn set_island_marks(&mut self, obj: ObjectRef, marks: &IslandBitmap) {
        match self.marks.get_mut(&obj.oid) {
            Some(b) => Arc::make_mut(b).iter_mut().zip(marks.iter()).for_each(|(b, marks)| *b |= marks),
            None => _ = self.marks.insert(obj.oid, marks.clone()),
        }
    }

    fn mark_remote_island_1(&mut self, r: &'static Repository, rl: &RemoteIsland, is_core_island: bool) {
        for oid in &rl.oids {
            let Some(mut obj) = r.parse_object(oid) else { continue };
            self.mark_object(obj);
            if is_core_island && obj.type_() == ObjectType::Commit {
                obj.set_flags(NEEDS_BITMAP);
            }

            // If it was a tag, also make sure we hit the underlying object.
            while let Some(tagged) = obj.as_tag().and_then(|tag| tag.tagged()) {
                obj = tagged;
                r.parse_object(&obj.oid);
                self.mark_object(obj);
            }
        }
        if is_core_island {
            self.counter_core = self.counter;
        }
        self.counter += 1;
    }

    pub fn resolve_tree_islands(&mut self, r: &'static Repository, progress: bool, to_pack: &PackingData) {
        // We process only trees, as commits and tags have already been handled
        // (and passed their marks on to root trees, as well. We must make sure
        // to process them in descending tree-depth order so that marks
        // propagate down the tree properly, even if a sub-tree is found in
        // multiple parent trees.
        let mut todo: Vec<(u32, ObjectId)> = Vec::new();
        for (i, entry) in to_pack.objects.iter().enumerate() {
            if entry.type_ == Some(ObjectType::Tree) {
                todo.push((to_pack.tree_depth(i), entry.idx.oid));
            }
        }
        qsort_by_key(&mut todo, |(depth, _)| *depth);

        let mut progress = progress.then(|| start_progress(r, tr!("Propagating island marks"), todo.len() as u64));
        for (i, (_, oid)) in todo.iter().enumerate() {
            let Some(root_marks) = self.marks.get(oid).cloned() else { continue };
            let Some(tree) = lookup_tree(r, oid).filter(|tree| tree.parse(r) >= 0) else {
                die!("bad tree object {}", oid);
            };
            let buffer = tree.buffer().unwrap_or_default();
            let mut desc = TreeDesc::new(oid.algo(), &buffer);
            while let Some(entry) = desc.next_entry() {
                if !s_isgitlink(entry.mode)
                    && let Some(obj) = r.lookup_object(&entry.oid)
                {
                    self.set_island_marks(obj, &root_marks);
                }
            }
            tree.free_buffer();
            if let Some(progress) = &mut progress {
                progress.display(i as u64 + 1);
            }
        }
        if let Some(progress) = progress {
            progress.stop();
        }
    }

    fn deduplicate_islands(
        &mut self,
        islands: &Khash<Vec<u8>, RemoteIsland>,
        core: Option<&[u8]>,
        r: &'static Repository,
    ) {
        let mut list: Vec<&RemoteIsland> = Vec::new();
        for island in islands.values() {
            if list.iter().all(|other| other.hash != island.hash) {
                list.push(island);
            }
        }
        self.bitmap_size = list.len() / 32 + 1;
        let core = core.and_then(|name| islands.get(name));
        for island in list {
            self.mark_remote_island_1(r, island, core.is_some_and(|core| core.hash == island.hash));
        }
    }

    /// `load_delta_islands()`
    pub fn load(r: &'static Repository, progress: bool) -> DeltaIslands {
        let mut rx: Vec<Regex> = Vec::new();
        let mut core_island_name = None;
        repo_config(Some(r), &mut |k, v, _| match k {
            b"pack.island" => {
                let Some(v) = v else { return config_error_nonbool(k) };
                let mut re = if v.starts_with(b"^") { Vec::new() } else { b"^".to_vec() };
                re.extend_from_slice(v);
                match Regex::new(&re, libc::REG_EXTENDED) {
                    Ok(regex) => rx.push(regex),
                    Err(_) => die!("failed to load island regex for '{}': {}", b(k), b(&re)),
                }
                0
            }
            b"pack.islandcore" => git_config_string(&mut core_island_name, k, v),
            _ => 0,
        });

        let mut remote_islands = Khash::new();
        get_main_ref_store(r).for_each_ref(&mut |reference| {
            find_island_for_ref(&rx, reference, &mut remote_islands);
            0
        });

        let mut islands = DeltaIslands {
            marks: KhOidMap::default(),
            bitmap_size: 0,
            counter: 0,
            counter_core: 0,
            has_core_name: core_island_name.is_some(),
        };
        islands.deduplicate_islands(&remote_islands, core_island_name.as_deref(), r);
        if progress {
            let nr = islands.counter;
            eprintf!("{}", trn!(nr as u64, "Marked {} island, done.\n", "Marked {} islands, done.\n", nr));
        }
        islands
    }

    pub fn propagate_island_marks(&mut self, r: &'static Repository, commit: CommitRef) {
        let Some(root_marks) = self.marks.get(&commit.object.oid).cloned() else { return };
        commit.parse(r);
        let Some(tree) = commit.tree(r) else {
            die!("unable to load root tree for commit {}", commit.object.oid);
        };
        self.set_island_marks(tree.obj(), &root_marks);
        for parent in list_iter(commit.parents()) {
            self.set_island_marks(parent.obj(), &root_marks);
        }
    }

    /// Assigns the layers, and returns how many there are.
    pub fn compute_pack_layers(&self, to_pack: &mut PackingData) -> u8 {
        if !self.has_core_name {
            return 1;
        }
        for i in 0..to_pack.objects.len() {
            let marks = self.marks.get(&to_pack.objects[i].idx.oid);
            let is_core = marks.is_some_and(|bits| bits[self.counter_core / 32] >> (self.counter_core % 32) & 1 != 0);
            to_pack.set_layer(i, u8::from(!is_core));
        }
        2
    }
}

fn find_island_for_ref(rx: &[Regex], reference: &Reference<'_>, remote_islands: &mut Khash<Vec<u8>, RemoteIsland>) {
    // We should advertise 'matches.len() - 2' as the max,
    // so we can diagnose below a config with more capture groups
    // than we support.
    let mut matches: [Option<RegMatch>; 16] = [None; 16];
    // walk backwards to get last-one-wins ordering
    if !rx.iter().rev().any(|rx| rx.exec_buf(reference.name, &mut matches, 0)) {
        return;
    }
    if matches[matches.len() - 1].is_some() {
        warning!("island regex from config has too many capture groups (max={})", matches.len() - 2);
    }

    let mut island_name = Vec::new();
    for m in matches[1..].iter().flatten() {
        if !island_name.is_empty() {
            island_name.push(b'-');
        }
        island_name.extend_from_slice(&reference.name[m.start..m.end]);
    }

    let rl = remote_islands.get_or_insert_with(island_name, RemoteIsland::default);
    rl.oids.push(reference.oid);
    let sha_core = u64::from_ne_bytes(reference.oid.raw()[..8].try_into().expect("a name has more than eight bytes"));
    rl.hash = rl.hash.wrapping_add(sha_core);
}
