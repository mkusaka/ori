// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! Error codes. Ported from error.c and reftable-error.h.

use std::fmt;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The unspecific `-1` that some functions return.
    General,
    /// Unexpected file system behavior.
    Io,
    /// Format inconsistency on reading data.
    Format,
    /// File does not exist. Needs special handling in the stack.
    NotExist,
    /// Trying to access locked data.
    Lock,
    /// Misuse of the API:
    ///  - on writing a record without refname;
    ///  - on writing a record before setting the writer limits;
    ///  - on writing a ref record outside the table limits;
    ///  - on writing a ref or log record before the stack's next update index;
    ///  - on writing a log record with a multi-line message while
    ///    `exact_log_message` is unset;
    ///  - on reading a ref record from a log iterator, or vice versa.
    Api,
    /// Decompression error.
    Zlib,
    /// Wrote a table without blocks.
    EmptyTable,
    /// Invalid ref name.
    Refname,
    /// Entry does not fit. This can happen when writing outsize reflog
    /// messages.
    EntryTooBig,
    /// Trying to write out-of-date data.
    Outdated,
    /// An allocation has failed due to an out-of-memory situation.
    OutOfMemory,
    /// Any other negative code, as returned by a caller's table writer.
    Other(i32),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// The value of upstream's `enum reftable_error`.
    pub const fn code(self) -> i32 {
        match self {
            Error::General => -1,
            Error::Io => -2,
            Error::Format => -3,
            Error::NotExist => -4,
            Error::Lock => -5,
            Error::Api => -6,
            Error::Zlib => -7,
            Error::EmptyTable => -8,
            Error::Refname => -10,
            Error::EntryTooBig => -11,
            Error::Outdated => -12,
            Error::OutOfMemory => -13,
            Error::Other(e) => e,
        }
    }

    pub const fn from_code(code: i32) -> Error {
        match code {
            -1 => Error::General,
            -2 => Error::Io,
            -3 => Error::Format,
            -4 => Error::NotExist,
            -5 => Error::Lock,
            -6 => Error::Api,
            -7 => Error::Zlib,
            -8 => Error::EmptyTable,
            -10 => Error::Refname,
            -11 => Error::EntryTooBig,
            -12 => Error::Outdated,
            -13 => Error::OutOfMemory,
            e => Error::Other(e),
        }
    }
}

/// `reftable_error_str()`.
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Error::Io => "I/O error",
            Error::Format => "corrupt reftable file",
            Error::NotExist => "file does not exist",
            Error::Lock => "data is locked",
            Error::Api => "misuse of the reftable API",
            Error::Zlib => "zlib failure",
            Error::EmptyTable => "wrote empty table",
            Error::Refname => "invalid refname",
            Error::EntryTooBig => "entry too large",
            Error::Outdated => "data concurrently modified",
            Error::OutOfMemory => "out of memory",
            Error::General => "general error",
            Error::Other(e) => return write!(f, "unknown error code {e}"),
        })
    }
}

impl std::error::Error for Error {}
