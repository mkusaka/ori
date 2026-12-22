//! Tracing of all operations on a store with `GIT_TRACE_REFS`. Ported from
//! refs/debug.c.

use super::internal::*;
use super::iterator::{IterStatus, RefIterator};
use super::{
    FsckRefReporter, REF_FORCE_CREATE_REFLOG, REF_NO_DEREF, Reference, ReflogEnt, ReflogExpiryPolicy, RefsOptimizeOpts,
    ret_of,
};
use crate::hash::ObjectId;
use crate::trace::TraceKey;
use crate::usage::b;
use crate::worktree::Worktree;
use std::any::Any;

static TRACE_REFS: TraceKey = TraceKey::new("GIT_TRACE_REFS");

macro_rules! trace {
    ($($arg:tt)*) => { trace_printf_key!(&TRACE_REFS, $($arg)*) };
}

struct DebugRefStore(Refs);

pub(crate) fn maybe_debug_wrap_ref_store(gitdir: &[u8], refs: Refs) -> Refs {
    if !TRACE_REFS.want() {
        return refs;
    }
    trace!("ref_store for {}\n", b(gitdir));
    RefStore::alloc(refs.repo, gitdir, Box::new(DebugRefStore(refs)))
}

fn print_transaction(transaction: &RefTransaction) {
    trace!("transaction {{\n");
    for (i, u) in transaction.updates.iter().enumerate() {
        let flags = u.flags & (REF_HAVE_NEW | REF_HAVE_OLD | REF_NO_DEREF | REF_FORCE_CREATE_REFLOG);
        trace!(
            "{}: {} {} -> {} (F=0x{:x}, T=0x{:x}) \"{}\"\n",
            i,
            b(&u.refname),
            u.old_oid,
            u.new_oid,
            flags,
            u.type_ & 0xf,
            b(&u.msg)
        );
    }
    trace!("}}\n");
}

struct DebugRefIterator(Box<dyn RefIterator>);

impl RefIterator for DebugRefIterator {
    fn advance(&mut self) -> IterStatus {
        let res = self.0.advance();
        match res {
            IterStatus::Ok => trace!("iterator_advance: {} (0)\n", b(self.0.current().name)),
            IterStatus::Done => trace!("iterator_advance: (-1)\n"),
            IterStatus::Error => trace!("iterator_advance: (-2)\n"),
        }
        res
    }

    fn seek(&mut self, refname: &[u8], flags: u32) -> bool {
        let res = self.0.seek(refname, flags);
        trace!("iterator_seek: {} flags: {}: {}\n", b(refname), flags, if res { 0 } else { -1 });
        res
    }

    fn current(&self) -> Reference<'_> {
        self.0.current()
    }
}

impl Drop for DebugRefIterator {
    fn drop(&mut self) {
        trace!("iterator_abort\n");
    }
}

/// Traces each entry and passes it on.
fn print_reflog_ent(ent: &ReflogEnt<'_>, f: &mut dyn FnMut(&ReflogEnt<'_>) -> i32) -> i32 {
    let ret = f(ent);
    let msg = ent.msg.split(|&c| c == b'\n').next().unwrap_or_default();
    trace!(
        "reflog_ent {} (ret {}): {} -> {}, {} {} \"{}\"\n",
        b(ent.refname),
        ret,
        ent.old_oid,
        ent.new_oid,
        b(ent.committer),
        ent.timestamp as i64,
        b(msg)
    );
    ret
}

struct DebugExpiryPolicy<'a>(&'a mut dyn ReflogExpiryPolicy);

impl ReflogExpiryPolicy for DebugExpiryPolicy<'_> {
    fn prepare(&mut self, refname: &[u8], oid: &ObjectId) {
        trace!("reflog_expire_prepare: {}\n", b(refname));
        self.0.prepare(refname, oid);
    }

    fn should_prune(&mut self, ent: &ReflogEnt<'_>) -> bool {
        let result = self.0.should_prune(ent);
        trace!("reflog_expire_should_prune: {} {}: {}\n", b(ent.msg), ent.timestamp as i64, i32::from(result));
        result
    }

    fn cleanup(&mut self) {
        self.0.cleanup();
    }
}

impl RefStorageBe for DebugRefStore {
    fn name(&self) -> &'static str {
        self.0.be.name()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn release(&self, _refs: Refs) {
        self.0.be.release(self.0);
        trace!("release\n");
    }

    fn create_on_disk(&self, _refs: Refs, flags: u32, err: &mut Vec<u8>) -> i32 {
        let res = self.0.be.create_on_disk(self.0, flags, err);
        trace!("create_on_disk: {}\n", res);
        res
    }

    fn remove_on_disk(&self, _refs: Refs, err: &mut Vec<u8>) -> i32 {
        let res = self.0.be.remove_on_disk(self.0, err);
        trace!("remove_on_disk: {}\n", res);
        res
    }

    fn transaction_prepare(&self, _refs: Refs, transaction: &mut RefTransaction, err: &mut Vec<u8>) -> RefResult {
        transaction.ref_store = self.0;
        let res = self.0.be.transaction_prepare(self.0, transaction, err);
        trace!("transaction_prepare: {} \"{}\"\n", ret_of(res), b(err));
        res
    }

    fn transaction_finish(&self, _refs: Refs, transaction: &mut RefTransaction, err: &mut Vec<u8>) -> RefResult {
        transaction.ref_store = self.0;
        let res = self.0.be.transaction_finish(self.0, transaction, err);
        print_transaction(transaction);
        trace!("finish: {}\n", ret_of(res));
        res
    }

    fn transaction_abort(&self, _refs: Refs, transaction: &mut RefTransaction, err: &mut Vec<u8>) -> RefResult {
        transaction.ref_store = self.0;
        self.0.be.transaction_abort(self.0, transaction, err)
    }

    fn optimize(&self, _refs: Refs, opts: &RefsOptimizeOpts<'_>) -> i32 {
        let res = self.0.be.optimize(self.0, opts);
        trace!("optimize: {}\n", res);
        res
    }

    fn optimize_required(&self, _refs: Refs, opts: &RefsOptimizeOpts<'_>) -> Result<bool, i32> {
        let res = self.0.be.optimize_required(self.0, opts);
        let required = if res == Ok(true) { "yes" } else { "no" };
        trace!("optimize_required: {}, res: {}\n", required, res.err().unwrap_or(0));
        res
    }

    fn rename_ref(&self, _refs: Refs, oldref: &[u8], newref: &[u8], logmsg: &[u8]) -> i32 {
        let res = self.0.be.rename_ref(self.0, oldref, newref, logmsg);
        trace!("rename_ref: {} -> {} \"{}\": {}\n", b(oldref), b(newref), b(logmsg), res);
        res
    }

    fn copy_ref(&self, _refs: Refs, oldref: &[u8], newref: &[u8], logmsg: &[u8]) -> i32 {
        let res = self.0.be.copy_ref(self.0, oldref, newref, logmsg);
        trace!("copy_ref: {} -> {} \"{}\": {}\n", b(oldref), b(newref), b(logmsg), res);
        res
    }

    fn iterator_begin(
        &self,
        _refs: Refs,
        prefix: &[u8],
        exclude_patterns: &[Vec<u8>],
        flags: u32,
    ) -> Box<dyn RefIterator> {
        let res = self.0.be.iterator_begin(self.0, prefix, exclude_patterns, flags);
        trace!("ref_iterator_begin: \"{}\" (0x{:x})\n", b(prefix), flags);
        Box::new(DebugRefIterator(res))
    }

    fn read_raw_ref(
        &self,
        _refs: Refs,
        refname: &[u8],
        oid: &mut ObjectId,
        referent: &mut Vec<u8>,
        type_: &mut u32,
    ) -> Result<(), i32> {
        *oid = self.0.repo.hash_algo().null_oid();
        let res = self.0.be.read_raw_ref(self.0, refname, oid, referent, type_);
        match res {
            Ok(()) => trace!("read_raw_ref: {}: {} (=> {}) type {:x}: 0\n", b(refname), oid, b(referent), type_),
            Err(e) => trace!("read_raw_ref: {}: -1 (errno {})\n", b(refname), e),
        }
        res
    }

    fn read_symbolic_ref(&self, _refs: Refs, refname: &[u8], referent: &mut Vec<u8>) -> i32 {
        let res = self.0.be.read_symbolic_ref(self.0, refname, referent);
        if res == 0 {
            trace!("read_symbolic_ref: {}: ({})\n", b(refname), b(referent));
        } else {
            trace!("read_symbolic_ref: {}: {}\n", b(refname), res);
        }
        res
    }

    fn reflog_iterator_begin(&self, _refs: Refs) -> Box<dyn RefIterator> {
        let res = self.0.be.reflog_iterator_begin(self.0);
        trace!("for_each_reflog_iterator_begin\n");
        res
    }

    fn for_each_reflog_ent(&self, _refs: Refs, refname: &[u8], f: &mut dyn FnMut(&ReflogEnt<'_>) -> i32) -> i32 {
        let res = self.0.be.for_each_reflog_ent(self.0, refname, &mut |ent| print_reflog_ent(ent, f));
        trace!("for_each_reflog: {}: {}\n", b(refname), res);
        res
    }

    fn for_each_reflog_ent_reverse(
        &self,
        _refs: Refs,
        refname: &[u8],
        f: &mut dyn FnMut(&ReflogEnt<'_>) -> i32,
    ) -> i32 {
        let res = self.0.be.for_each_reflog_ent_reverse(self.0, refname, &mut |ent| print_reflog_ent(ent, f));
        trace!("for_each_reflog_reverse: {}: {}\n", b(refname), res);
        res
    }

    fn reflog_exists(&self, _refs: Refs, refname: &[u8]) -> bool {
        let res = self.0.be.reflog_exists(self.0, refname);
        trace!("reflog_exists: {}: {}\n", b(refname), i32::from(res));
        res
    }

    fn create_reflog(&self, _refs: Refs, refname: &[u8], err: &mut Vec<u8>) -> i32 {
        let res = self.0.be.create_reflog(self.0, refname, err);
        trace!("create_reflog: {}: {}\n", b(refname), res);
        res
    }

    fn delete_reflog(&self, _refs: Refs, refname: &[u8]) -> i32 {
        let res = self.0.be.delete_reflog(self.0, refname);
        trace!("delete_reflog: {}: {}\n", b(refname), res);
        res
    }

    fn reflog_expire(&self, _refs: Refs, refname: &[u8], flags: u32, policy: &mut dyn ReflogExpiryPolicy) -> i32 {
        let res = self.0.be.reflog_expire(self.0, refname, flags, &mut DebugExpiryPolicy(policy));
        trace!("reflog_expire: {}: {}\n", b(refname), res);
        res
    }

    fn fsck(&self, _refs: Refs, o: &mut dyn FsckRefReporter, wt: &Worktree) -> i32 {
        let res = self.0.be.fsck(self.0, o, wt);
        trace!("fsck: {}\n", res);
        res
    }
}
