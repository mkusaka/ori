//! Git references and reflogs.
#![forbid(unsafe_code)]

#[cfg(all(test, unix))]
#[path = "../tests/support/interruption.rs"]
mod interruption;

#[inline]
fn published() {
    #[cfg(all(test, unix))]
    interruption::checkpoint();
}

mod files;
mod timeout;
pub use timeout::LockTimeout;
mod table;
pub use table::{Migration, Reftable, TablePrepared};
mod publish;
mod transaction;
pub use publish::Prepared;
pub use transaction::{
    Change, Edit, Expected, Follow, LogPolicy, Phase, Relocation, Transaction, TransactionHook, hook_line,
};
mod log;
pub use log::{LogCut, LogEntry, LogPlanner, Reflog};
mod page;
pub use page::{Next, Query, RefPage, RefRow};
mod store;
pub use files::{Files, parse_loose};
pub use store::{LogVisitor, PreparedUpdate, RefStore, Rejection, Resolved, Target};
mod name;
mod pack;
mod packed;
pub use name::{RefName, Scope};
pub use packed::{PackedRef, PackedRefs, Peel};
