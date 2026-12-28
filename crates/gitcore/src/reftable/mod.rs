// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! The reftable library. Ported from upstream's reftable/ directory.
//!
//! As upstream, this is a self-contained library: everything it needs from the
//! rest of Git goes through [`system`].
//!
//! Return value conventions, compared to C:
//!
//! * negative codes become `Err(Error)`;
//! * for functions that also return a positive value, `Ok(true)` is C's `0`
//!   (a record was read, the wanted position exists) and `Ok(false)` is C's
//!   positive value (end of iteration, not found);
//! * releasing and destroying is `Drop`.
//!
//! Strings are byte slices without a terminating NUL. Strings read from disk
//! are cut at an embedded NUL, which is how C sees them.

pub mod basics;
pub mod block;
pub mod blocksource;
pub mod constants;
pub mod entries;
pub mod error;
pub mod fsck;
pub mod iter;
pub mod key;
pub mod merge;
pub mod merged;
pub mod pq;
pub mod record;
pub mod search;
pub mod segment;
pub mod stack;
pub mod system;
pub mod table;
pub mod tree;
pub mod writer;

#[cfg(test)]
mod tests;

pub use basics::Hash;
pub use error::{Error, Result};
pub use iter::RecordIterator;
pub use merged::MergedTable;
pub use record::{LogRecord, LogUpdate, LogValue, RefRecord, RefValue};
pub use stack::{Addition, LogExpiryConfig, Stack, StackOptions};
pub use table::Table;
pub use writer::{WriteOptions, Writer};
