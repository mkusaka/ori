// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! Ported from constants.h and reftable-constants.h.

#[cfg(verus_only)]
use vstd::prelude::*;

pub const BLOCK_TYPE_LOG: u8 = b'g';
pub const BLOCK_TYPE_INDEX: u8 = b'i';
pub const BLOCK_TYPE_REF: u8 = b'r';
pub const BLOCK_TYPE_OBJ: u8 = b'o';
pub const BLOCK_TYPE_ANY: u8 = 0;

pub const MAX_RESTARTS: usize = (1 << 16) - 1;
pub const DEFAULT_BLOCK_SIZE: u32 = 4096;
#[cfg_attr(verus_only, verus_verify)]
pub const DEFAULT_GEOMETRIC_FACTOR: u8 = 2;
