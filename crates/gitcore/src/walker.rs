//! Fetching commits with everything they need, one object after the other.
//! Ported from walker.c.

use crate::alloc::{CommitRef, ObjectRef, TagRef, TreeRef};
use crate::blob::lookup_blob;
use crate::commit::{
    SAVE_COMMIT_BUFFER, compare_commits_by_commit_date, list_iter, lookup_commit_reference_gently,
    pop_most_recent_commit,
};
use crate::cstdlib::c_str;
use crate::hash::ObjectId;
use crate::hex::get_oid_hex;
use crate::object::{ObjectType, s_isdir, s_isgitlink};
use crate::odb::{ODB_HAS_OBJECT_FETCH_PROMISOR, ODB_HAS_OBJECT_RECHECK_PACKED};
use crate::prio_queue::PrioQueue;
use crate::progress::{Progress, start_delayed_progress};
use crate::refs::{RefValue, check_refname_format, get_main_ref_store};
use crate::repository::{Repository, the_repository};
use crate::stdio;
use crate::tree::lookup_tree;
use crate::tree_walk::TreeDesc;
use crate::usage::b;
use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::Ordering;

#[derive(Clone, Copy, Default)]
pub struct WalkerOptions {
    pub get_verbosely: bool,
    pub get_progress: bool,
    pub get_recover: bool,
}

/// `struct walker`: a way to get objects.
pub trait Walker {
    fn options(&self) -> WalkerOptions;
    fn fetch_ref(&self, name: &[u8]) -> Option<ObjectId>;
    /// Announces that the object will be fetched.
    fn prefetch(&self, oid: &ObjectId);
    /// 0 if the object is there now.
    fn fetch(&self, oid: &ObjectId) -> i32;
}

/// Reports what we got under `get_verbosely`.
pub fn walker_say(options: WalkerOptions, args: fmt::Arguments<'_>) {
    if options.get_verbosely {
        stdio::eprint_fmt(args);
    }
}

/// A commit or reference to fetch, and where to store it below `refs/`.
pub struct Target {
    pub name: Vec<u8>,
    pub write_ref: Option<Vec<u8>>,
}

/// Loads pull targets from stdin.
pub fn walker_targets_stdin() -> Vec<Target> {
    let mut targets = Vec::new();
    let mut buf = Vec::new();
    while stdio::stdin().read_until(b'\n', &mut buf) {
        let line = c_str(buf.strip_suffix(b"\n").unwrap_or(&buf));
        let mut parts = line.splitn(2, |&c| c == b'\t').map(<[u8]>::to_vec);
        targets.push(Target { name: parts.next().unwrap_or_default(), write_ref: parts.next() });
        buf.clear();
    }
    targets
}

// Remember to update object flag allocation in object.rs
const COMPLETE: u32 = 1 << 0;
const SEEN: u32 = 1 << 1;
const TO_SCAN: u32 = 1 << 2;

struct State<'a> {
    r: &'static Repository,
    walker: &'a dyn Walker,
    current_commit_oid: Option<ObjectId>,
    complete: PrioQueue<'static, CommitRef>,
    process_queue: VecDeque<ObjectRef>,
}

impl State<'_> {
    fn report_missing(&self, obj: ObjectRef) {
        let kind = if obj.type_() == ObjectType::None { "object" } else { obj.type_().name() };
        eprintf!("Cannot obtain needed {} {}\n", kind, obj.oid);
        if let Some(oid) = self.current_commit_oid {
            eprintf!("while processing commit {}.\n", oid);
        }
    }

    fn process_tree(&mut self, tree: TreeRef) -> i32 {
        if tree.parse(self.r) != 0 {
            return -1;
        }
        let buffer = tree.buffer().unwrap_or_default();
        let mut desc = TreeDesc::new(self.r.hash_algo(), &buffer);
        while let Some(entry) = desc.next_entry() {
            // submodule commits are not stored in the superproject
            if s_isgitlink(entry.mode) {
                continue;
            }
            let obj = if s_isdir(entry.mode) {
                lookup_tree(self.r, &entry.oid).map(TreeRef::obj)
            } else {
                lookup_blob(self.r, &entry.oid).map(|blob| blob.obj())
            };
            if obj.is_none_or(|obj| self.process(obj) != 0) {
                return -1;
            }
        }
        tree.free_buffer();
        0
    }

    fn process_commit(&mut self, commit: CommitRef) -> i32 {
        if commit.parse(self.r) != 0 {
            return -1;
        }
        while self.complete.peek().is_some_and(|item| item.date() >= commit.date()) {
            pop_most_recent_commit(self.r, &mut self.complete, COMPLETE);
        }
        if commit.object.has(COMPLETE) {
            return 0;
        }
        self.current_commit_oid = Some(commit.object.oid);
        walker_say(self.walker.options(), format_args!("walk {}\n", commit.object.oid));

        if commit.tree(self.r).is_none_or(|tree| self.process(tree.obj()) != 0) {
            return -1;
        }
        if list_iter(commit.parents()).any(|parent| self.process(parent.obj()) != 0) {
            return -1;
        }
        0
    }

    fn process_tag(&mut self, tag: TagRef) -> i32 {
        if tag.parse(self.r) != 0 {
            return -1;
        }
        tag.tagged().map_or(-1, |tagged| self.process(tagged))
    }

    fn process_object(&mut self, obj: ObjectRef) -> i32 {
        if let Some(commit) = obj.as_commit() {
            self.process_commit(commit)
        } else if let Some(tree) = obj.as_tree() {
            self.process_tree(tree)
        } else if obj.as_blob().is_some() {
            0
        } else if let Some(tag) = obj.as_tag() {
            self.process_tag(tag)
        } else {
            error!(raw "Unable to determine requirements of type {} for {}", "(null)", obj.oid)
        }
    }

    fn process(&mut self, obj: ObjectRef) -> i32 {
        if obj.has(SEEN) {
            return 0;
        }
        obj.set_flags(SEEN);
        let flags = ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR;
        if self.r.objects().has_object(&obj.oid, flags) {
            // We already have it, so we should scan it now.
            obj.set_flags(TO_SCAN);
        } else {
            if obj.has(COMPLETE) {
                return 0;
            }
            self.walker.prefetch(&obj.oid);
        }
        self.process_queue.push_back(obj);
        0
    }

    /// Handles the queue. An error names the object that could not be fetched,
    /// unless it has been reported.
    fn process_all(&mut self, mut progress: Option<&mut Progress>) -> Result<(), Option<ObjectRef>> {
        let mut nr = 0;
        while let Some(obj) = self.process_queue.pop_front() {
            // If we are not scanning this object, we placed it in the queue
            // because we needed to fetch it first.
            if !obj.has(TO_SCAN) && self.walker.fetch(&obj.oid) != 0 {
                return Err(Some(obj));
            }
            if obj.type_() == ObjectType::None {
                self.r.parse_object(&obj.oid);
            }
            if self.process_object(obj) != 0 {
                return Err(None);
            }
            nr += 1;
            if let Some(progress) = &mut progress {
                progress.display(nr);
            }
        }
        Ok(())
    }

    /// `loop()`
    fn work(&mut self) -> i32 {
        let get_progress = self.walker.options().get_progress;
        let mut progress = get_progress.then(|| start_delayed_progress(self.r, tr!("Fetching objects"), 0));
        let result = self.process_all(progress.as_mut());
        if let Some(progress) = progress {
            progress.stop();
        }
        match result {
            Ok(()) => 0,
            Err(missing) => {
                if let Some(obj) = missing {
                    self.report_missing(obj);
                }
                -1
            }
        }
    }

    fn interpret_target(&self, target: &[u8]) -> Option<ObjectId> {
        let algo = self.r.hash_algo();
        // As in C, what follows the hexadecimal digits does not matter.
        if let Some(oid) = target.get(..algo.hexsz()).and_then(|hex| get_oid_hex(hex, algo)) {
            return Some(oid);
        }
        check_refname_format(target, 0).then(|| self.walker.fetch_ref(target)).flatten()
    }
}

/// Fetches the targets. If `write_ref` is set, they are stored as far as they
/// say where, with `write_ref_log_details` in the reflogs.
pub fn walker_fetch(
    walker: &dyn Walker,
    targets: &[Target],
    write_ref: bool,
    write_ref_log_details: Option<&[u8]>,
) -> i32 {
    let r = the_repository();
    SAVE_COMMIT_BUFFER.store(false, Ordering::Relaxed);
    let refs = get_main_ref_store(r);
    let mut transaction = write_ref.then(|| refs.transaction_begin(0));
    let mut state = State {
        r,
        walker,
        current_commit_oid: None,
        complete: PrioQueue::new(|a: &CommitRef, b: &CommitRef| compare_commits_by_commit_date(*a, *b)),
        process_queue: VecDeque::new(),
    };
    if !walker.options().get_recover {
        refs.for_each_ref(&mut |ref_| {
            if let Some(commit) = lookup_commit_reference_gently(r, &ref_.oid, true) {
                commit.object.set_flags(COMPLETE);
                state.complete.put(commit);
            }
            0
        });
    }

    let mut oids = Vec::new();
    for target in targets {
        let Some(oid) = state.interpret_target(&target.name) else {
            error!("Could not interpret response from server '{}' as something to pull", b(&target.name));
            return -1;
        };
        if state.process(r.lookup_unknown_object(&oid)) != 0 {
            return -1;
        }
        oids.push(oid);
    }
    if state.work() != 0 {
        return -1;
    }

    let Some(transaction) = &mut transaction else { return 0 };
    let msg = match write_ref_log_details {
        Some(details) => xstrfmt!("fetch from {}", b(details)),
        None => b"fetch (unknown)".to_vec(),
    };
    let mut err = Vec::new();
    for (target, oid) in targets.iter().zip(&oids) {
        let Some(write_ref) = &target.write_ref else { continue };
        let refname = [b"refs/", &write_ref[..]].concat();
        if transaction.update(&refname, Some(RefValue::Oid(oid)), None, 0, Some(&msg), &mut err).is_err() {
            return error!("{}", b(&err));
        }
    }
    if transaction.commit(&mut err).is_err() {
        return error!("{}", b(&err));
    }
    0
}
