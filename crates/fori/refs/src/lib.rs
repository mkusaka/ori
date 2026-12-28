//! Git references and reflogs.
#![forbid(unsafe_code)]

mod files;
mod table;
pub use table::{Reftable, TablePrepared};
mod publish;
mod transaction;
pub use publish::Prepared;
pub use transaction::{Change, Edit, Expected, Follow, LogPolicy, Phase, Transaction, TransactionHook};
mod log;
pub use log::{LogEntry, Reflog};
mod store;
pub use files::{Files, parse_loose};
pub use store::{PreparedUpdate, RefStore, References, Resolved, Target};
mod name;
mod pack;
mod packed;
pub use name::{RefName, Scope};
pub use packed::{PackedRef, PackedRefs, Peel};
