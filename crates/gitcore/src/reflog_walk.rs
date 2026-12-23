//! Walking reflogs instead of history. Ported from reflog-walk.c.

use crate::alloc::CommitRef;
use crate::cstdlib::strtoumax;
use crate::date::{DateMode, Timestamp, approxidate, show_date};
use crate::hash::ObjectId;
use crate::refs::{RESOLVE_REF_READING, get_main_ref_store, repo_dwim_log};
use crate::repository::the_repository;
use crate::revision::UNINTERESTING;
use crate::usage::b;
use std::cell::{Cell, OnceCell};
use std::collections::BTreeMap;
use std::rc::Rc;

struct ReflogInfo {
    noid: ObjectId,
    email: Vec<u8>,
    timestamp: Timestamp,
    tz: i32,
    message: Vec<u8>,
}

struct CompleteReflogs {
    ref_: Vec<u8>,
    short_ref: OnceCell<Vec<u8>>,
    items: Vec<ReflogInfo>,
}

impl CompleteReflogs {
    fn read_entries(&mut self, refname: &[u8]) {
        get_main_ref_store(the_repository()).for_each_reflog_ent(refname, &mut |ent| {
            self.items.push(ReflogInfo {
                noid: ent.new_oid,
                email: ent.committer.to_vec(),
                timestamp: ent.timestamp,
                tz: ent.tz,
                message: ent.msg.to_vec(),
            });
            0
        });
    }

    /// `read_complete_reflog()`
    fn read(ref_: &[u8]) -> CompleteReflogs {
        let mut reflogs = CompleteReflogs { ref_: ref_.to_vec(), short_ref: OnceCell::new(), items: Vec::new() };
        reflogs.read_entries(ref_);
        if reflogs.items.is_empty() {
            let resolved = get_main_ref_store(the_repository()).resolve_ref_unsafe(ref_, RESOLVE_REF_READING);
            if let Ok(resolved) = resolved {
                reflogs.read_entries(&resolved.name);
            }
        }
        for prefix in [&b"refs/"[..], b"refs/heads/"] {
            if reflogs.items.is_empty() {
                reflogs.read_entries(&[prefix, ref_].concat());
            }
        }
        reflogs
    }

    /// `get_reflog_recno_by_time()`
    fn recno_by_time(&self, timestamp: Timestamp) -> Option<usize> {
        self.items.iter().rposition(|item| timestamp >= item.timestamp)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Selector {
    None,
    Index,
    Date,
}

struct CommitReflog {
    /// Number of entries that are left; `recno + 1` in C.
    left: Cell<usize>,
    selector: Selector,
    reflogs: Rc<CompleteReflogs>,
}

impl CommitReflog {
    /// `next_reflog_commit()`
    fn next_commit(&self) -> Option<CommitRef> {
        while self.left.get() > 0 {
            let entry = &self.reflogs.items[self.left.get() - 1];
            if let Some(commit) = the_repository().parse_object(&entry.noid).and_then(|obj| obj.as_commit()) {
                return Some(commit);
            }
            self.left.set(self.left.get() - 1);
        }
        None
    }

    fn timestamp(&self) -> Timestamp {
        self.reflogs.items[self.left.get() - 1].timestamp
    }

    /// The entry that was returned last.
    fn current(&self) -> &ReflogInfo {
        &self.reflogs.items[self.left.get()]
    }
}

/// `struct reflog_walk_info`
#[derive(Default)]
pub struct ReflogWalkInfo {
    logs: Vec<CommitReflog>,
    complete_reflogs: BTreeMap<Vec<u8>, Rc<CompleteReflogs>>,
    last_commit_reflog: Option<usize>,
}

impl ReflogWalkInfo {
    /// `add_reflog_for_walk()`: returns whether there is something to walk.
    pub fn add(&mut self, commit: CommitRef, name: &[u8]) -> bool {
        if commit.object.has(UNINTERESTING) {
            die!("cannot walk reflogs for {}", b(name));
        }
        let mut branch = name.to_vec();
        let mut selector = Selector::None;
        let mut recno = Some(0);
        let mut timestamp = 0;
        if let Some(at) = name.iter().position(|&c| c == b'@').filter(|at| name.get(at + 1) == Some(&b'{')) {
            branch.truncate(at);
            let text = &name[at + 2..];
            let (n, used) = strtoumax(text);
            if text.get(used) == Some(&b'}') {
                // An int in C.
                recno = usize::try_from(n as i32).ok();
                selector = Selector::Index;
            } else {
                recno = None;
                timestamp = approxidate(text);
                selector = Selector::Date;
            }
        }

        let reflogs = match self.complete_reflogs.get(&branch) {
            Some(reflogs) => reflogs.clone(),
            None => {
                if branch.is_empty() {
                    match get_main_ref_store(the_repository()).resolve_ref_unsafe(b"HEAD", 0) {
                        Ok(resolved) => branch = resolved.name,
                        Err(_) => die!("no current branch"),
                    }
                }
                let mut reflogs = CompleteReflogs::read(&branch);
                if reflogs.items.is_empty()
                    && let (1, Some((_, full))) = repo_dwim_log(the_repository(), &branch)
                {
                    branch = full;
                    reflogs = CompleteReflogs::read(&branch);
                }
                if reflogs.items.is_empty() {
                    return false;
                }
                let reflogs = Rc::new(reflogs);
                self.complete_reflogs.insert(branch, reflogs.clone());
                reflogs
            }
        };

        let left = match recno {
            // Beyond the oldest entry there is nothing left to walk.
            Some(recno) => reflogs.items.len().saturating_sub(recno),
            None => match reflogs.recno_by_time(timestamp) {
                Some(recno) => recno + 1,
                None => return false,
            },
        };
        self.logs.push(CommitReflog { left: Cell::new(left), selector, reflogs });
        true
    }

    fn last(&self) -> Option<&CommitReflog> {
        self.last_commit_reflog.map(|i| &self.logs[i])
    }

    /// `get_reflog_selector()`
    pub fn selector(&self, sb: &mut Vec<u8>, dmode: &DateMode, force_date: bool, shorten: bool) {
        let Some(log) = self.last() else { return };
        let printed_ref = if shorten {
            log.reflogs
                .short_ref
                .get_or_init(|| get_main_ref_store(the_repository()).shorten_unambiguous_ref(&log.reflogs.ref_, false))
        } else {
            &log.reflogs.ref_
        };
        sb.extend_from_slice(printed_ref);
        sb.extend_from_slice(b"@{");
        if log.selector == Selector::Date || (log.selector == Selector::None && force_date) {
            let info = log.current();
            sb.extend_from_slice(&show_date(info.timestamp, info.tz, dmode));
        } else {
            addf!(*sb, "{}", log.reflogs.items.len() - 1 - log.left.get());
        }
        sb.push(b'}');
    }

    /// `get_reflog_message()`
    pub fn message(&self, sb: &mut Vec<u8>) {
        if let Some(log) = self.last() {
            let message = &log.current().message;
            // strip away trailing newline
            sb.extend_from_slice(&message[..message.len().saturating_sub(1)]);
        }
    }

    /// `get_reflog_ident()`
    pub fn ident(&self) -> Option<&[u8]> {
        self.last().map(|log| &log.current().email[..])
    }

    /// `get_reflog_timestamp()`
    pub fn timestamp(&self) -> Timestamp {
        self.last().map_or(0, |log| log.current().timestamp)
    }

    /// `show_reflog_message()`
    pub fn show_message(&self, oneline: bool, dmode: &DateMode, force_date: bool) {
        let Some(log) = self.last() else { return };
        let info = log.current();
        let mut selector = Vec::new();
        self.selector(&mut selector, dmode, force_date, false);
        if oneline {
            printf!("{}: {}", b(&selector), b(&info.message));
        } else {
            printf!("Reflog: {} ({})\nReflog message: {}", b(&selector), b(&info.email), b(&info.message));
        }
    }

    /// `reflog_walk_empty()`
    pub fn is_empty(&self) -> bool {
        self.logs.is_empty()
    }

    /// `next_reflog_entry()`
    pub fn next_entry(&mut self) -> Option<CommitRef> {
        let mut best: Option<(usize, CommitRef)> = None;
        for (i, log) in self.logs.iter().enumerate() {
            let Some(commit) = log.next_commit() else { continue };
            if best.is_none_or(|(best, _)| log.timestamp() > self.logs[best].timestamp()) {
                best = Some((i, commit));
            }
        }
        let (i, commit) = best?;
        let log = &self.logs[i];
        log.left.set(log.left.get() - 1);
        self.last_commit_reflog = Some(i);
        Some(commit)
    }
}
