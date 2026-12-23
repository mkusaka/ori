//! Notes: a mutable map from object names to blobs that is stored as a tree
//! with fan-out directories. Ported from notes.c.
//!
//! There is no default tree as in C (`default_notes_tree`); callers own theirs.

use crate::config::{config_error_nonbool, repo_config};
use crate::hash::ObjectId;
use crate::hex::hex_to_bytes;
use crate::object::ObjectType;
use crate::object_name::{repo_get_oid, repo_get_oid_treeish};
use crate::odb::{ODB_HAS_OBJECT_FETCH_PROMISOR, ODB_HAS_OBJECT_RECHECK_PACKED};
use crate::refs::{RefNamespace, RefsForEachRefOptions, get_main_ref_store, has_glob_specials, update_ref_namespace};
use crate::repository::{Repository, the_repository};
use crate::string_list::{STRING_LIST_SPLIT_NONEMPTY, StringList};
use crate::tree_walk::{TreeDesc, fill_tree_descriptor, get_tree_entry};
use crate::usage::b;
use crate::utf8::{is_encoding_utf8, reencode_string};
use crate::wrapper::getenv;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::Bound::{Excluded, Unbounded};

pub const GIT_NOTES_DEFAULT_REF: &[u8] = b"refs/notes/commits";
pub const GIT_NOTES_REF_ENVIRONMENT: &str = "GIT_NOTES_REF";
const GIT_NOTES_DISPLAY_REF_ENVIRONMENT: &str = "GIT_NOTES_DISPLAY_REF";

/// Start with an empty tree instead of the one the reference points to.
pub const NOTES_INIT_EMPTY: u32 = 1;
/// By default, the notes tree is only readable, and the notes ref can be
/// any treeish. The notes tree can however be made writable with this flag,
/// in which case only strict ref names can be used.
pub const NOTES_INIT_WRITABLE: u32 = 2;

/// Do not unpack and recurse into subtree entries, so that only the parts of
/// the tree that have been unpacked already are visited (this includes at least
/// all notes that have been added or changed).
pub const FOR_EACH_NOTE_DONT_UNPACK_SUBTREES: u32 = 1;
/// Pass subtree entries to the callback, with a trailing slash in their path.
pub const FOR_EACH_NOTE_YIELD_SUBTREES: u32 = 2;

pub const NOTES_PRUNE_VERBOSE: u32 = 1;
pub const NOTES_PRUNE_DRYRUN: u32 = 2;

/// Combines two notes for the same object into the first argument. Either of
/// them (but not both) may be null, which stands for no note; so does a null
/// result. A non-zero return value indicates failure.
pub type CombineNotesFn = fn(&mut ObjectId, &ObjectId) -> i32;

/// The key is the annotated object and the value its note. For a subtree, the
/// key is a prefix padded with zeros whose length is in the last byte, and the
/// value is a tree.
#[derive(Clone, Copy)]
struct Leaf {
    key: ObjectId,
    val: ObjectId,
}

impl Leaf {
    fn prefix_len(&self) -> usize {
        self.key.raw().last().map_or(0, |&len| usize::from(len))
    }

    /// Whether `key` belongs into this subtree.
    fn contains(&self, key: &ObjectId) -> bool {
        let len = self.prefix_len();
        key.raw()[..len] == self.key.raw()[..len]
    }
}

#[derive(Default)]
enum Node {
    #[default]
    Null,
    Internal(Box<IntNode>),
    Note(Leaf),
    /// Not read yet.
    Subtree(Leaf),
}

/// A node of a simple, non-balancing 16-tree.
#[derive(Default)]
struct IntNode([Node; 16]);

fn nibble(n: usize, key: &ObjectId) -> usize {
    usize::from(key.raw()[n >> 1] >> ((!n & 1) << 2) & 0x0f)
}

/// What is needed to unpack a subtree besides the node.
struct Loader {
    /// Entries that do not follow the naming conventions of notes, by path.
    /// They are written back by [`NotesTree::write`].
    non_notes: BTreeMap<Vec<u8>, (u32, ObjectId)>,
    ref_: Vec<u8>,
}

pub struct NotesTree {
    root: Box<IntNode>,
    loader: Loader,
    writable: bool,
    combine_notes: CombineNotesFn,
    pub dirty: bool,
}

impl Loader {
    /// `note_tree_search()`: goes down to the location for `key`, unpacking the
    /// subtrees on the way. Returns the node, its level and the index in it.
    fn search<'a>(
        &mut self,
        mut tree: &'a mut IntNode,
        mut n: usize,
        key: &ObjectId,
    ) -> (&'a mut IntNode, usize, usize) {
        loop {
            let at = nibble(n, key);
            if let Some(i) = [0, at].into_iter().find(|&i| matches!(&tree.0[i], Node::Subtree(l) if l.contains(key))) {
                // unpack tree and resume search
                self.unpack(tree, i, n);
            } else if matches!(tree.0[at], Node::Internal(_)) {
                let Node::Internal(next) = &mut tree.0[at] else { unreachable!() };
                tree = next;
                n += 1;
            } else {
                return (tree, n, at);
            }
        }
    }

    /// Replaces a subtree entry by its contents.
    fn unpack(&mut self, tree: &mut IntNode, i: usize, n: usize) {
        if let Node::Subtree(l) = std::mem::take(&mut tree.0[i]) {
            self.load_subtree(&l, tree, n);
        }
    }

    /// `note_tree_insert()`: adds a note or a subtree. If the combination of two
    /// notes is null, the caller has to remove it.
    fn insert(&mut self, tree: &mut IntNode, n: usize, entry: Node, combine_notes: CombineNotesFn) -> i32 {
        let (Node::Note(e) | Node::Subtree(e)) = entry else { return 0 };
        let is_note = matches!(entry, Node::Note(_));
        let (tree, n, i) = self.search(tree, n, &e.key);
        match &mut tree.0[i] {
            slot @ Node::Null => {
                if !e.val.is_null() {
                    *slot = entry;
                }
                return 0;
            }
            Node::Note(l) if is_note && l.key == e.key => {
                return if l.val == e.val { 0 } else { combine_notes(&mut l.val, &e.val) };
            }
            Node::Note(l) if !is_note && e.contains(&l.key) => {
                self.load_subtree(&e, tree, n);
                return 0;
            }
            // Subtrees that contain the key have been unpacked.
            _ => {}
        }

        // non-matching leaf_node
        if e.val.is_null() {
            return 0; // skip insertion of empty note
        }
        let mut new_node = Box::<IntNode>::default();
        let ret = self.insert(&mut new_node, n + 1, std::mem::take(&mut tree.0[i]), combine_notes);
        if ret != 0 {
            return ret;
        }
        let ret = self.insert(&mut new_node, n + 1, entry, combine_notes);
        tree.0[i] = Node::Internal(new_node);
        ret
    }

    fn load_subtree(&mut self, subtree: &Leaf, node: &mut IntNode, n: usize) {
        let algo = the_repository().hash_algo();
        let hashsz = algo.rawsz();
        let buf = fill_tree_descriptor(the_repository(), Some(&subtree.val));
        let mut desc = TreeDesc::new(algo, &buf);

        let prefix_len = subtree.prefix_len();
        if prefix_len >= hashsz {
            BUG!("prefix_len ({}) is out of range", prefix_len);
        }
        if prefix_len * 2 < n {
            BUG!("prefix_len ({}) is too small", prefix_len);
        }
        while let Some(entry) = desc.next_entry() {
            let mut key = [0; crate::hash::MAX_RAWSZ];
            key[..prefix_len].copy_from_slice(&subtree.key.raw()[..prefix_len]);
            let mode = entry.mode & u32::from(libc::S_IFMT);
            let leaf = |key: &[u8]| Leaf { key: ObjectId::from_raw(key, algo), val: entry.oid };
            let l = if entry.path.len() == 2 * (hashsz - prefix_len) {
                // This is potentially the remainder of the object name; notes
                // must be blobs.
                (mode == u32::from(libc::S_IFREG) && hex_to_bytes(&mut key[prefix_len..hashsz], entry.path))
                    .then(|| Node::Note(leaf(&key)))
            } else if entry.path.len() == 2 {
                // This is potentially an internal node, which must be a tree.
                // Pad the name with zeros, except for the last byte, where we
                // write the length.
                let ok =
                    mode == u32::from(libc::S_IFDIR) && hex_to_bytes(&mut key[prefix_len..=prefix_len], entry.path);
                key[hashsz - 1] = prefix_len as u8 + 1;
                ok.then(|| Node::Subtree(leaf(&key)))
            } else {
                None
            };
            let Some(l) = l else {
                // The directory part of the path of this non-note must be
                // deduced from the subtree containing this entry based on our
                // knowledge that the overall notes tree follows a strict
                // byte-based progressive fanout structure.
                let hex = subtree.key.to_string();
                let mut path = Vec::new();
                for pair in hex.as_bytes().chunks(2).take(prefix_len) {
                    path.extend_from_slice(pair);
                    path.push(b'/');
                }
                path.extend_from_slice(entry.path);
                self.non_notes.insert(path, (entry.mode, entry.oid));
                continue;
            };
            let kind = if matches!(l, Node::Note(_)) { "note" } else { "subtree" };
            if self.insert(node, n, l, combine_notes_concatenate) != 0 {
                let oid = ObjectId::from_raw(&key, algo);
                die!("Failed to load {} {} into notes tree from {}", kind, oid, b(&self.ref_));
            }
        }
    }

    /// `for_each_note_helper()`. The callback also gets the entries that are not
    /// notes, because their number can grow during the walk.
    fn for_each(&mut self, tree: &mut IntNode, n: usize, fanout: usize, flags: u32, f: &mut EachNoteFn<'_>) -> i32 {
        let fanout = determine_fanout(tree, n, fanout);
        let mut ret = 0;
        for i in 0..16 {
            loop {
                match &mut tree.0[i] {
                    Node::Null => {}
                    Node::Internal(next) => ret = self.for_each(next, n + 1, fanout, flags, f),
                    Node::Note(l) => {
                        ret = f(self, &l.key, &l.val, &construct_path_with_fanout(&l.key, fanout));
                    }
                    Node::Subtree(l) => {
                        // Subtree entries in the note tree represent parts of
                        // the note tree that have not yet been explored. There
                        // is a direct relationship between subtree entries at
                        // level 'n' in the tree, and the 'fanout' variable:
                        // Subtree entries at level 'n < 2 * fanout' should be
                        // preserved, since they correspond exactly to a fanout
                        // directory in the on-disk structure. However, subtree
                        // entries at level 'n >= 2 * fanout' should NOT be
                        // preserved, but rather consolidated into the above
                        // notes tree level. We achieve this by unconditionally
                        // unpacking subtree entries that exist below the
                        // threshold level at 'n = 2 * fanout'.
                        if n < 2 * fanout && flags & FOR_EACH_NOTE_YIELD_SUBTREES != 0 {
                            let mut path = construct_path_with_fanout(&l.key, fanout);
                            path.truncate(l.prefix_len() * 2 + fanout);
                            crate::strbuf::complete(&mut path, b'/');
                            ret = f(self, &l.key, &l.val, &path);
                        }
                        if n >= 2 * fanout || flags & FOR_EACH_NOTE_DONT_UNPACK_SUBTREES == 0 {
                            // unpack subtree and resume traversal
                            self.unpack(tree, i, n);
                            continue;
                        }
                    }
                }
                break;
            }
            if ret != 0 {
                return ret;
            }
        }
        0
    }
}

type EachNoteFn<'a> = dyn FnMut(&Loader, &ObjectId, &ObjectId, &[u8]) -> i32 + 'a;

/// `note_tree_consolidate()` for the nodes above level `depth` on the way to
/// `key`: replaces an internal node by its only note, or by nothing. Returns
/// false when a node had to stay.
fn consolidate(tree: &mut IntNode, n: usize, depth: usize, key: &ObjectId) -> bool {
    if n == depth {
        return true;
    }
    let slot = &mut tree.0[nibble(n, key)];
    let Node::Internal(child) = slot else { return false };
    if !consolidate(child, n + 1, depth, key) {
        return false;
    }
    let mut used = child.0.iter_mut().filter(|p| !matches!(p, Node::Null));
    let only = match (used.next(), used.next()) {
        (None, _) => Node::Null,
        (Some(p @ Node::Note(_)), None) => std::mem::take(p),
        _ => return false,
    };
    *slot = only;
    true
}

/// Determine optimal on-disk fanout for this part of the notes tree
///
/// Given a (sub)tree and the level in the internal tree structure, determine
/// whether or not the given existing fanout should be expanded for this
/// (sub)tree.
///
/// Values of the 'fanout' variable:
/// - 0: No fanout (all notes are stored directly in the root notes tree)
/// - 1: 2/38 fanout
/// - 2: 2/2/36 fanout
/// - 3: 2/2/2/34 fanout
///   etc.
fn determine_fanout(tree: &IntNode, n: usize, fanout: usize) -> usize {
    // The following is a simple heuristic that works well in practice:
    // For each even-numbered 16-tree level (remember that each on-disk
    // fanout level corresponds to _two_ 16-tree levels), peek at all 16
    // entries at that tree level. If all of them are either int_nodes or
    // subtree entries, then there are likely plenty of notes below this
    // level, so we return an incremented fanout.
    let expand = n.is_multiple_of(2)
        && n <= 2 * fanout
        && tree.0.iter().all(|p| matches!(p, Node::Subtree(_) | Node::Internal(_)));
    fanout + usize::from(expand)
}

fn construct_path_with_fanout(oid: &ObjectId, fanout: usize) -> Vec<u8> {
    let hex = oid.to_string();
    let (dirs, rest) = hex.as_bytes().split_at(2 * fanout);
    let mut path = Vec::with_capacity(hex.len() + fanout);
    for pair in dirs.chunks(2) {
        path.extend_from_slice(pair);
        path.push(b'/');
    }
    path.extend_from_slice(rest);
    path
}

/// The directories that are being written, starting at the root: their contents
/// so far and the name of the next one, if any.
struct TreeWriteStack(Vec<(Vec<u8>, [u8; 2])>);

impl TreeWriteStack {
    fn add(buf: &mut Vec<u8>, mode: u32, path: &[u8], oid: &ObjectId) {
        addf!(*buf, "{:o} {}\0", mode, b(path));
        buf.extend_from_slice(oid.raw());
    }

    /// `tree_write_stack_finish_subtree()`: writes the directories below the
    /// first `len`. False after an error.
    fn finish(&mut self, len: usize) -> bool {
        while self.0.len() > len
            && let Some((buf, _)) = self.0.pop()
        {
            let Some(oid) = the_repository().objects().write_object(&buf, ObjectType::Tree) else { return false };
            if let Some((parent, path)) = self.0.last_mut() {
                TreeWriteStack::add(parent, 0o40000, path, &oid);
            }
        }
        true
    }

    /// `write_each_note_helper()`
    fn write(&mut self, path: &[u8], mode: u32, oid: &ObjectId) -> bool {
        let dir = |n: usize| path.get(3 * n..3 * n + 3).filter(|p| p[2] == b'/').map(|p| [p[0], p[1]]);
        // Determine common part of tree write stack
        let mut n = 0;
        while n + 1 < self.0.len() && dir(n) == Some(self.0[n].1) {
            n += 1;
        }
        if !self.finish(n + 1) {
            return false;
        }
        // Start subtrees needed to satisfy path
        while let Some(name) = dir(n) {
            self.0[n].1 = name;
            self.0.push((Vec::new(), [0; 2]));
            n += 1;
        }
        // Finally add given entry to the current tree object
        TreeWriteStack::add(&mut self.0[n].0, mode, &path[3 * n..], oid);
        true
    }
}

impl NotesTree {
    /// `init_notes()`: reads the notes tree at `notes_ref`, by default
    /// [`default_notes_ref`]. `combine_notes` is what [`NotesTree::add`] uses by
    /// default; without it, [`combine_notes_concatenate`] is. `flags` are
    /// `NOTES_INIT_*`.
    pub fn new(notes_ref: Option<&[u8]>, combine_notes: Option<CombineNotesFn>, flags: u32) -> NotesTree {
        let r = the_repository();
        let ref_ = notes_ref.map_or_else(|| default_notes_ref(r), <[u8]>::to_vec);
        update_ref_namespace(RefNamespace::Notes, &ref_);
        let mut t = NotesTree {
            root: Box::default(),
            loader: Loader { non_notes: BTreeMap::new(), ref_ },
            writable: flags & NOTES_INIT_WRITABLE != 0,
            combine_notes: combine_notes.unwrap_or(combine_notes_concatenate),
            dirty: false,
        };
        let ref_ = &t.loader.ref_;
        if flags & NOTES_INIT_EMPTY != 0 {
            return t;
        }
        let Some(mut object_oid) = repo_get_oid_treeish(r, ref_) else { return t };
        if t.writable {
            let Some(oid) = get_main_ref_store(r).read_ref(ref_) else { die!("Cannot use notes ref {}", b(ref_)) };
            object_oid = oid;
        }
        let Some((tree_oid, _)) = get_tree_entry(r, &object_oid, b"") else {
            die!("Failed to read notes tree referenced by {} ({})", b(ref_), object_oid);
        };
        let root_tree = Leaf { key: r.hash_algo().null_oid(), val: tree_oid };
        t.loader.load_subtree(&root_tree, &mut t.root, 0);
        t
    }

    /// The name of the reference.
    pub fn ref_(&self) -> &[u8] {
        &self.loader.ref_
    }

    /// The reference to update, if the tree is writable.
    pub fn update_ref(&self) -> Option<&[u8]> {
        self.writable.then_some(&self.loader.ref_)
    }

    /// `add_note()`: adds a note, combining it with an existing one. Adding a
    /// null note is a (potentially expensive) no-op unless this combines to a
    /// new note. Non-zero means that `combine_notes` failed.
    pub fn add(&mut self, object: &ObjectId, note: &ObjectId, combine_notes: Option<CombineNotesFn>) -> i32 {
        self.dirty = true;
        let entry = Node::Note(Leaf { key: *object, val: *note });
        let ret = self.loader.insert(&mut self.root, 0, entry, combine_notes.unwrap_or(self.combine_notes));
        if ret == 0 && self.get(object).is_some_and(|oid| oid.is_null()) {
            self.take(object);
        }
        ret
    }

    /// `note_tree_remove()`
    fn take(&mut self, object: &ObjectId) -> bool {
        let (tree, n, i) = self.loader.search(&mut self.root, 0, object);
        if !matches!(&tree.0[i], Node::Note(l) if l.key == *object) {
            return false;
        }
        tree.0[i] = Node::Null;
        // consolidate this tree level, and parent levels, if possible
        consolidate(&mut self.root, 0, n, object);
        true
    }

    /// `remove_note()`: false if there was no note.
    pub fn remove(&mut self, object: &ObjectId) -> bool {
        let removed = self.take(object);
        self.dirty |= removed;
        removed
    }

    /// `get_note()`: the note for an object.
    pub fn get(&mut self, object: &ObjectId) -> Option<ObjectId> {
        let (tree, _, i) = self.loader.search(&mut self.root, 0, object);
        match &tree.0[i] {
            Node::Note(l) if l.key == *object => Some(l.val),
            _ => None,
        }
    }

    /// `copy_note()`: 1 if there is a note for `to` already and `force` is not
    /// set; otherwise like [`NotesTree::add`].
    pub fn copy(&mut self, from: &ObjectId, to: &ObjectId, force: bool, combine_notes: Option<CombineNotesFn>) -> i32 {
        let note = self.get(from);
        let existing_note = self.get(to);
        if !force && existing_note.is_some() {
            return 1;
        }
        match note {
            Some(note) => self.add(to, &note, combine_notes),
            None if existing_note.is_some() => self.add(to, &the_repository().hash_algo().null_oid(), combine_notes),
            None => 0,
        }
    }

    /// `for_each_note()`: calls `f` with the object, its note and the path of
    /// the note until it returns non-zero. `flags` are `FOR_EACH_NOTE_*`; by
    /// default every note is visited.
    pub fn for_each(&mut self, flags: u32, f: &mut dyn FnMut(&ObjectId, &ObjectId, &[u8]) -> i32) -> i32 {
        self.loader.for_each(&mut self.root, 0, 0, flags, &mut |_, object, note, path| f(object, note, path))
    }

    /// `write_notes_tree()`: writes the tree object for the current state.
    /// `None` on failure.
    pub fn write(&mut self) -> Option<ObjectId> {
        let mut stack = TreeWriteStack(vec![(Vec::new(), [0; 2])]);
        let mut prev = None;

        // Weave non-note entries into note entries
        let mut non_notes_until = |stack: &mut TreeWriteStack, loader: &Loader, until: Option<&[u8]>| {
            let from = prev.take().map_or(Unbounded, Excluded);
            for (path, (mode, oid)) in loader.non_notes.range::<Vec<u8>, _>((from.clone(), Unbounded)) {
                if until.is_some_and(|until| path.as_slice() > until) {
                    break;
                }
                // prefer note to non-note
                if until != Some(path) && !stack.write(path, *mode, oid) {
                    return false;
                }
                prev = Some(path.clone());
            }
            if prev.is_none()
                && let Excluded(path) = from
            {
                prev = Some(path);
            }
            true
        };

        let flags = FOR_EACH_NOTE_DONT_UNPACK_SUBTREES | FOR_EACH_NOTE_YIELD_SUBTREES;
        let ret = self.loader.for_each(&mut self.root, 0, 0, flags, &mut |loader, _, note, path| {
            let (path, mode) = match path.strip_suffix(b"/") {
                Some(dir) => (dir, 0o40000),
                None => (path, 0o100644),
            };
            i32::from(!non_notes_until(&mut stack, loader, Some(path)) || !stack.write(path, mode, note))
        });
        if ret != 0 || !non_notes_until(&mut stack, &self.loader, None) || !stack.finish(1) {
            return None;
        }
        the_repository().objects().write_object(&stack.0[0].0, ObjectType::Tree)
    }

    /// `prune_notes()`: removes all notes for objects that do not exist (any
    /// more). `flags` are `NOTES_PRUNE_*`.
    pub fn prune(&mut self, flags: u32) {
        let mut missing = Vec::new();
        self.for_each(0, &mut |object, _, _| {
            let flags = ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR;
            if !the_repository().objects().has_object(object, flags) {
                missing.push(*object);
            }
            0
        });
        for object in missing.iter().rev() {
            if flags & NOTES_PRUNE_VERBOSE != 0 {
                printf!("{}\n", object);
            }
            if flags & NOTES_PRUNE_DRYRUN == 0 {
                self.remove(object);
            }
        }
    }

    /// `format_note()`: appends the note for an object, if there is one. `raw`
    /// gives the `%N` userformat; otherwise the note is given for human
    /// consumption.
    fn format(&mut self, object: &ObjectId, sb: &mut Vec<u8>, output_encoding: &[u8], raw: bool) {
        let Some(oid) = self.get(object) else { return };
        let Some((ObjectType::Blob, mut msg)) = the_repository().objects().read_object(&oid) else { return };
        let until_nul = |msg: &[u8]| msg.iter().position(|&c| c == 0).unwrap_or(msg.len());

        if !output_encoding.is_empty() && !is_encoding_utf8(Some(output_encoding)) {
            // This works with C strings.
            if let Some(mut reencoded) = reencode_string(&msg[..until_nul(&msg)], output_encoding, Some(b"utf-8")) {
                reencoded.truncate(until_nul(&reencoded));
                msg = reencoded;
            }
        }

        // we will end the annotation by a newline anyway
        let mut rest = msg.strip_suffix(b"\n").unwrap_or(&msg);

        if !raw {
            let ref_ = self.ref_();
            if ref_ == GIT_NOTES_DEFAULT_REF {
                sb.extend_from_slice(b"\nNotes:\n");
            } else {
                let ref_ = ref_.strip_prefix(b"refs/").unwrap_or(ref_);
                let ref_ = ref_.strip_prefix(b"notes/").unwrap_or(ref_);
                addf!(*sb, "\nNotes ({}):\n", b(ref_));
            }
        }

        while !rest.is_empty() {
            let len = rest.iter().position(|&c| c == b'\n' || c == 0).unwrap_or(rest.len());
            if !raw {
                sb.extend_from_slice(b"    ");
            }
            sb.extend_from_slice(&rest[..len]);
            sb.push(b'\n');
            rest = rest.get(len + 1..).unwrap_or_default();
        }
    }
}

/// Appends the contents of the new note to the contents of the existing one.
pub fn combine_notes_concatenate(cur_oid: &mut ObjectId, new_oid: &ObjectId) -> i32 {
    let odb = the_repository().objects();
    let read = |oid: &ObjectId| match (!oid.is_null()).then(|| odb.read_object(oid)).flatten() {
        Some((ObjectType::Blob, msg)) if !msg.is_empty() => Some(msg),
        _ => None,
    };
    let Some(new_msg) = read(new_oid) else { return 0 };
    let Some(mut buf) = read(cur_oid) else {
        *cur_oid = *new_oid;
        return 0;
    };
    // we will separate the notes by two newlines anyway
    if buf.last() == Some(&b'\n') {
        buf.pop();
    }
    buf.extend_from_slice(b"\n\n");
    buf.extend_from_slice(&new_msg);
    write_note(cur_oid, &buf)
}

fn write_note(cur_oid: &mut ObjectId, buf: &[u8]) -> i32 {
    match the_repository().objects().write_object(buf, ObjectType::Blob) {
        Some(oid) => {
            *cur_oid = oid;
            0
        }
        None => -1,
    }
}

pub fn combine_notes_overwrite(cur_oid: &mut ObjectId, new_oid: &ObjectId) -> i32 {
    *cur_oid = *new_oid;
    0
}

pub fn combine_notes_ignore(_cur_oid: &mut ObjectId, _new_oid: &ObjectId) -> i32 {
    0
}

/// `string_list_add_note_lines()`: adds the lines of the named object. False if
/// it cannot be read or is no blob.
fn add_note_lines(list: &mut StringList, oid: &ObjectId) -> bool {
    if oid.is_null() {
        return true;
    }
    let Some((ObjectType::Blob, data)) = the_repository().objects().read_object(oid) else { return false };
    // C strings end at the first NUL. The empty lines are removed later.
    list.split(data.split(|&c| c == 0).next().unwrap_or_default(), b"\n", None);
    true
}

pub fn combine_notes_cat_sort_uniq(cur_oid: &mut ObjectId, new_oid: &ObjectId) -> i32 {
    // read both note blob objects into unique_lines
    let mut lines = StringList::new();
    if !add_note_lines(&mut lines, cur_oid) || !add_note_lines(&mut lines, new_oid) {
        return 1;
    }
    lines.remove_empty_items();
    lines.sort_u();
    let buf: Vec<u8> = lines.strings().flat_map(|line| line.iter().chain(b"\n")).copied().collect();
    write_note(cur_oid, &buf)
}

/// `string_list_add_refs_by_glob()`: adds all refs that match `glob`.
pub fn add_refs_by_glob(list: &mut StringList, glob: &[u8]) {
    let mut add = |name: &[u8]| {
        if !list.unsorted_has_string(name) {
            list.append(name);
        }
        0
    };
    if has_glob_specials(glob) {
        let opts = RefsForEachRefOptions { pattern: Some(glob), ..Default::default() };
        get_main_ref_store(the_repository()).for_each_ref_ext(&opts, &mut |ref_| add(ref_.name));
    } else {
        if repo_get_oid(the_repository(), glob).is_none() {
            warning!("notes ref {} is invalid", b(glob));
        }
        add(glob);
    }
}

/// `string_list_add_refs_from_colon_sep()`: adds all refs from a
/// colon-separated list of globs. Empty components are ignored. This helper is
/// used to parse GIT_NOTES_DISPLAY_REF style environment variables.
pub fn add_refs_from_colon_sep(list: &mut StringList, globs: &[u8]) {
    let mut split = StringList::<()>::new();
    split.split_f(globs, b":", None, STRING_LIST_SPLIT_NONEMPTY);
    for glob in split.strings() {
        add_refs_by_glob(list, glob);
    }
}

/// The first of $GIT_NOTES_REF (which `git notes --ref` sets), `core.notesRef`
/// and [`GIT_NOTES_DEFAULT_REF`].
pub fn default_notes_ref(repo: &'static Repository) -> Vec<u8> {
    getenv(GIT_NOTES_REF_ENVIRONMENT)
        .or_else(|| repo.config_get_string("core.notesref"))
        .unwrap_or_else(|| GIT_NOTES_DEFAULT_REF.to_vec())
}

/// Loads the notes tree of each reference.
pub fn load_notes_trees(refs: &StringList, flags: u32) -> Vec<NotesTree> {
    refs.strings().map(|ref_| NotesTree::new(Some(ref_), Some(combine_notes_ignore), flags)).collect()
}

/// `struct display_notes_opt`: which notes to show.
#[derive(Clone, Debug, Default)]
pub struct DisplayNotesOpt {
    /// `None` means that the default notes are shown iff no other notes are
    /// given.
    pub use_default_notes: Option<bool>,
    /// A list of globs (in the same style as notes.displayRef) where
    /// notes should be loaded from.
    pub extra_notes_refs: StringList,
}

impl DisplayNotesOpt {
    /// `init_display_notes()`
    pub fn new() -> DisplayNotesOpt {
        DisplayNotesOpt::default()
    }

    /// `enable_default_display_notes()`
    pub fn enable_default(&mut self, show_notes: &mut bool) {
        self.use_default_notes = Some(true);
        *show_notes = true;
    }

    /// `enable_ref_display_notes()`
    pub fn enable_ref(&mut self, show_notes: &mut bool, ref_: &[u8]) {
        let mut ref_ = ref_.to_vec();
        expand_notes_ref(&mut ref_);
        self.extra_notes_refs.append(ref_);
        *show_notes = true;
    }

    /// `disable_display_notes()`: also forgets what was enabled before.
    pub fn disable(&mut self, show_notes: &mut bool) {
        *self = DisplayNotesOpt::new();
        *show_notes = false;
    }
}

thread_local! {
    static DISPLAY_NOTES_TREES: RefCell<Option<Vec<NotesTree>>> = const { RefCell::new(None) };
}

/// Load the notes machinery for displaying several notes trees.
pub fn load_display_notes(opt: Option<&DisplayNotesOpt>) {
    let mut refs = StringList::new();
    let mut load_config_refs = false;
    assert!(DISPLAY_NOTES_TREES.with_borrow(Option::is_none));

    if opt.is_none_or(|opt| opt.use_default_notes.unwrap_or(opt.extra_notes_refs.is_empty())) {
        refs.append(default_notes_ref(the_repository()));
        match getenv(GIT_NOTES_DISPLAY_REF_ENVIRONMENT) {
            Some(env) => add_refs_from_colon_sep(&mut refs, &env),
            None => load_config_refs = true,
        }
    }

    repo_config(Some(the_repository()), &mut |k, v, _| {
        if load_config_refs && k == b"notes.displayref" {
            let Some(v) = v else { return config_error_nonbool(k) };
            add_refs_by_glob(&mut refs, v);
        }
        0
    });

    for glob in opt.iter().flat_map(|opt| opt.extra_notes_refs.strings()) {
        add_refs_by_glob(&mut refs, glob);
    }

    let trees = load_notes_trees(&refs, 0);
    DISPLAY_NOTES_TREES.set(Some(trees));
}

/// Append notes for the given object from all trees set up by
/// [`load_display_notes`], which must have been called.
///
/// If 'raw' is false the note will be indented by 4 places and
/// a 'Notes (refname):' header added.
pub fn format_display_notes(object: &ObjectId, sb: &mut Vec<u8>, output_encoding: &[u8], raw: bool) {
    DISPLAY_NOTES_TREES.with_borrow_mut(|trees| {
        for t in trees.as_mut().expect("load_display_notes() was called") {
            t.format(object, sb, output_encoding, raw);
        }
    });
}

/// Expand inplace a note ref like "foo" or "notes/foo" into "refs/notes/foo"
pub fn expand_notes_ref(sb: &mut Vec<u8>) {
    let prefix: &[u8] = if sb.starts_with(b"refs/notes/") {
        return; // we're happy
    } else if sb.starts_with(b"notes/") {
        b"refs/"
    } else {
        b"refs/notes/"
    };
    sb.splice(0..0, prefix.iter().copied());
}

/// Similar to [`expand_notes_ref`], but only used if there is no such object
/// name.
pub fn expand_loose_notes_ref(sb: &mut Vec<u8>) {
    if repo_get_oid(the_repository(), sb).is_none() {
        expand_notes_ref(sb);
    }
}
