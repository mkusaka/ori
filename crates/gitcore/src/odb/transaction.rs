//! Transactions that add objects. Ported from odb/transaction.c.

use super::Odb;
use super::source::OdbSource;
use super::streaming::OdbStream;
use crate::hash::ObjectId;
use std::rc::Rc;

/// Configures the transaction for use with git-receive-pack(1).
pub const ODB_TRANSACTION_RECEIVE: u32 = 1 << 0;

/// `struct odb_transaction_write_pack_opts`
#[derive(Default, Clone, Debug)]
pub struct WritePackOpts {
    pub fsck_msg_types: Vec<u8>,
    pub shallow_file: Option<Vec<u8>>,
    /// 0 for no limit.
    pub max_input_size: i64,
    pub fsck_objects: bool,
    pub reject_thin: bool,
    /// Where to report progress and errors, or 0.
    pub err_fd: i32,
    pub quiet: bool,
}

/// The objects written during a transaction become visible when it is committed.
pub trait OdbTransaction {
    fn source(&self) -> &'static dyn OdbSource;

    fn commit(&self) -> i32;

    /// Cleanup that has to wait until after the commit.
    fn finalize(&self) -> i32 {
        0
    }

    /// Makes the data of a loose object durable, now or at the latest when the
    /// transaction is committed; `odb_transaction_files_fsync()`.
    fn fsync_loose_object(&self, fd: i32, filename: &[u8]);

    fn write_object_stream(&self, stream: &mut OdbStream) -> Option<ObjectId>;

    /// Ingests the pack that can be read from `pack_fd`.
    fn write_pack(&self, pack_fd: i32, opts: &WritePackOpts) -> Result<(), Vec<u8>>;

    /// The environment with which a child process takes part in the transaction.
    fn env(&self) -> Vec<Vec<u8>>;
}

impl Odb {
    /// `odb_transaction_begin()`
    pub fn transaction_begin(&self, flags: u32) -> Option<Rc<dyn OdbTransaction>> {
        if self.transaction.borrow().is_some() {
            error!("object database transaction already pending");
            return None;
        }
        let transaction = self.source().begin_transaction(flags)?;
        *self.transaction.borrow_mut() = Some(transaction.clone());
        Some(transaction)
    }

    /// `odb_transaction_begin_or_die()`
    pub fn transaction_begin_or_die(&self, flags: u32) -> Rc<dyn OdbTransaction> {
        self.transaction_begin(flags).unwrap_or_else(|| die!("failed to start object transaction"))
    }

    /// `odb->transaction`
    pub fn pending_transaction(&self) -> Option<Rc<dyn OdbTransaction>> {
        self.transaction.borrow().clone()
    }
}

/// `odb_transaction_commit()`
pub fn odb_transaction_commit(transaction: Option<&Rc<dyn OdbTransaction>>) -> i32 {
    let Some(transaction) = transaction else { return 0 };
    let odb = transaction.source().base().odb;
    // Ensure the transaction ending matches the pending transaction.
    assert!(odb.transaction.borrow().as_ref().is_some_and(|t| Rc::ptr_eq(t, transaction)));
    let ret = transaction.commit();
    *odb.transaction.borrow_mut() = None;
    ret
}

/// `odb_transaction_finalize()`
pub fn odb_transaction_finalize(transaction: Option<Rc<dyn OdbTransaction>>) -> i32 {
    transaction.map_or(0, |t| t.finalize())
}

/// `odb_transaction_commit_and_finalize_or_die()`
pub fn odb_transaction_commit_and_finalize_or_die(transaction: Option<Rc<dyn OdbTransaction>>) {
    if odb_transaction_commit(transaction.as_ref()) != 0 {
        die!("failed to commit object transaction");
    }
    if odb_transaction_finalize(transaction) != 0 {
        die!("failed to finalize object transaction");
    }
}
