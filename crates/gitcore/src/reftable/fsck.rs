// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! Consistency checks. Ported from fsck.c.

use super::stack::Stack;
use super::system::strtoull_hex;
use super::table::Table;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FsckError {
    /// Invalid table name.
    TableName,
}

/// An individual error encountered during the checks.
#[derive(Debug)]
pub struct FsckInfo<'a> {
    pub error: FsckError,
    pub msg: &'a str,
    pub path: &'a [u8],
}

fn table_has_valid_name(name: &[u8]) -> bool {
    let mut ptr = name;
    for _ in 0..2 {
        let Some(rest) = strtoull_hex(ptr).and_then(|rest| rest.strip_prefix(b"-")) else { return false };
        ptr = rest;
    }
    matches!(strtoull_hex(ptr), Some(b".ref" | b".log"))
}

fn table_check_name(table: &Table, report: &mut dyn FnMut(&FsckInfo<'_>) -> i32) -> i32 {
    if !table_has_valid_name(table.name()) {
        return report(&FsckInfo {
            error: FsckError::TableName,
            msg: "invalid reftable table name",
            path: table.name(),
        });
    }
    0
}

/// `reftable_fsck_check()`. Returns the values of `report` or'ed together.
/// `verbose` is told about the progress.
pub fn fsck_check(stack: &Stack, report: &mut dyn FnMut(&FsckInfo<'_>) -> i32, verbose: &mut dyn FnMut(&[u8])) -> i32 {
    let mut err = 0;
    for table in stack.tables() {
        let mut msg = b"Checking table: ".to_vec();
        msg.extend_from_slice(table.name());
        verbose(&msg);
        err |= table_check_name(table, report);
    }
    err
}
