// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! Methods for different types of records. Ported from record.c, record.h and
//! reftable-record.h.

use super::basics::{HASH_SIZE_MAX, common_prefix_size, cstr, get_be16, get_be64};
use super::constants::*;
use super::error::{Error, Result};
use super::key::{append_update_index, compare_log_keys};
use std::cmp::Ordering;

pub type HashBytes = [u8; HASH_SIZE_MAX];

const NO_HASH: HashBytes = [0; HASH_SIZE_MAX];

/// Decodes a varint from the start of `buf`. Returns its value and length.
pub fn get_var_int(buf: &[u8]) -> Result<(u64, usize)> {
    let mut c = *buf.first().ok_or(Error::General)?;
    let mut n = 1;
    let mut val = u64::from(c & 0x7f);

    while c & 0x80 != 0 {
        // We use a micro-optimization here: whenever we see that the 0x80 bit
        // is set, we know that the remainder of the value cannot be 0. The
        // zero-values thus don't need to be encoded at all, which is why we
        // subtract 1 when encoding and add 1 when decoding.
        //
        // This allows us to save a byte in some edge cases.
        val = val.wrapping_add(1);
        if val == 0 || val & (!0 << (64 - 7)) != 0 {
            return Err(Error::General); // overflow
        }
        c = *buf.get(n).ok_or(Error::General)?;
        n += 1;
        val = (val << 7) + u64::from(c & 0x7f);
    }

    Ok((val, n))
}

/// Encodes a varint at the start of `dest`. Returns its length.
pub fn put_var_int(dest: &mut [u8], mut value: u64) -> Result<usize> {
    let mut varint = [0; 10];
    let mut pos = varint.len() - 1;
    varint[pos] = (value & 0x7f) as u8;
    loop {
        value >>= 7;
        if value == 0 {
            break;
        }
        value -= 1;
        pos -= 1;
        varint[pos] = 0x80 | (value & 0x7f) as u8;
    }
    let enc = &varint[pos..];
    dest.get_mut(..enc.len()).ok_or(Error::EntryTooBig)?.copy_from_slice(enc);
    Ok(enc.len())
}

/// Writes consecutive fields; C's `struct string_view` when encoding.
struct Encoder<'a> {
    dest: &'a mut [u8],
    pos: usize,
}

impl Encoder<'_> {
    fn new(dest: &mut [u8]) -> Encoder<'_> {
        Encoder { dest, pos: 0 }
    }

    fn var_int(&mut self, v: u64) -> Result<()> {
        self.pos += put_var_int(&mut self.dest[self.pos..], v)?;
        Ok(())
    }

    fn bytes(&mut self, b: &[u8]) -> Result<()> {
        self.dest[self.pos..].get_mut(..b.len()).ok_or(Error::EntryTooBig)?.copy_from_slice(b);
        self.pos += b.len();
        Ok(())
    }

    /// `encode_string()`.
    fn string(&mut self, s: &[u8]) -> Result<()> {
        let s = cstr(s);
        self.var_int(s.len() as u64)?;
        self.bytes(s)
    }
}

/// Reads consecutive fields; C's `struct string_view` when decoding.
struct Decoder<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> Decoder<'a> {
    fn new(src: &'a [u8]) -> Decoder<'a> {
        Decoder { src, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.src.len() - self.pos
    }

    fn var_int(&mut self) -> Result<u64> {
        let (v, n) = get_var_int(&self.src[self.pos..])?;
        self.pos += n;
        Ok(v)
    }

    fn bytes(&mut self, len: u64) -> Result<&'a [u8]> {
        let len = usize::try_from(len).map_err(|_| Error::Format)?;
        let b = self.src[self.pos..].get(..len).ok_or(Error::Format)?;
        self.pos += len;
        Ok(b)
    }

    fn hash(&mut self, dest: &mut HashBytes, hash_size: usize) -> Result<()> {
        dest[..hash_size].copy_from_slice(self.bytes(hash_size as u64)?);
        Ok(())
    }

    /// `decode_string()`, as C code would see the result.
    fn string(&mut self) -> Result<&'a [u8]> {
        let len = self.var_int().map_err(|_| Error::Format)?;
        self.bytes(len).map(cstr)
    }
}

/// Overwrites `dest`, reusing its memory.
fn assign(dest: &mut Vec<u8>, src: &[u8]) {
    dest.clear();
    dest.extend_from_slice(src);
}

/// Returns true for recognized block types. Blocks start with the block type.
pub fn is_block_type(typ: u8) -> bool {
    matches!(typ, BLOCK_TYPE_REF | BLOCK_TYPE_LOG | BLOCK_TYPE_OBJ | BLOCK_TYPE_INDEX)
}

/// Encodes `key` into `dest`. Returns the number of bytes written and whether
/// this is a restart point.
pub fn encode_key(dest: &mut [u8], prev_key: &[u8], key: &[u8], extra: u8) -> Result<(usize, bool)> {
    let prefix_len = common_prefix_size(prev_key, key);
    let suffix = &key[prefix_len..];
    let mut e = Encoder::new(dest);
    e.var_int(prefix_len as u64)?;
    e.var_int((suffix.len() as u64) << 3 | u64::from(extra))?;
    e.bytes(suffix)?;
    Ok((e.pos, prefix_len == 0))
}

#[derive(Debug, PartialEq, Eq)]
pub struct KeyLen {
    pub prefix_len: u64,
    pub suffix_len: u64,
    pub extra: u8,
    /// Number of bytes the lengths occupy.
    pub consumed: usize,
}

/// Decodes a record's key lengths.
pub fn decode_keylen(buf: &[u8]) -> Result<KeyLen> {
    let mut d = Decoder::new(buf);
    let prefix_len = d.var_int()?;
    let suffix_len = d.var_int()?;
    Ok(KeyLen { prefix_len, suffix_len: suffix_len >> 3, extra: (suffix_len & 0x7) as u8, consumed: d.pos })
}

/// Decodes into `last_key`, which is expected to contain the decoded key of the
/// preceding record, if any. Returns the number of bytes read and the extra
/// bits.
pub fn decode_key(last_key: &mut Vec<u8>, buf: &[u8]) -> Result<(usize, u8)> {
    let k = decode_keylen(buf)?;
    let mut d = Decoder { src: buf, pos: k.consumed };
    let suffix = d.bytes(k.suffix_len).map_err(|_| Error::General)?;
    if k.prefix_len > last_key.len() as u64 {
        return Err(Error::General);
    }
    last_key.truncate(k.prefix_len as usize);
    last_key.extend_from_slice(suffix);
    Ok((d.pos, k.extra))
}

/// The value of a ref record.
#[derive(Clone, Debug, Default)]
pub enum RefValue {
    /// Tombstone to hide deletions from earlier tables.
    #[default]
    Deletion,
    /// A simple ref.
    Val1(HashBytes),
    /// A tag, plus its peeled hash.
    Val2 { value: HashBytes, target_value: HashBytes },
    /// A symbolic reference.
    Symref(Vec<u8>),
}

pub const NR_REF_VALUETYPES: u8 = 4;

/// Holds a ref database entry.
#[derive(Clone, Debug, Default)]
pub struct RefRecord {
    /// Name of the ref. Empty stands for C's NULL.
    pub refname: Vec<u8>,
    /// Logical timestamp at which this value is written.
    pub update_index: u64,
    pub value: RefValue,
}

impl RefRecord {
    /// The first hash, if this is not a deletion or symref.
    pub fn val1(&self) -> Option<&HashBytes> {
        match &self.value {
            RefValue::Val1(v) | RefValue::Val2 { value: v, .. } => Some(v),
            _ => None,
        }
    }

    /// The second hash, if this is a peeled tag.
    pub fn val2(&self) -> Option<&HashBytes> {
        match &self.value {
            RefValue::Val2 { target_value, .. } => Some(target_value),
            _ => None,
        }
    }

    pub fn is_deletion(&self) -> bool {
        matches!(self.value, RefValue::Deletion)
    }

    /// `reftable_ref_record_equal()`.
    pub fn equal(&self, b: &RefRecord, hash_size: usize) -> bool {
        self.refname == b.refname
            && self.update_index == b.update_index
            && match (&self.value, &b.value) {
                (RefValue::Deletion, RefValue::Deletion) => true,
                (RefValue::Val1(a), RefValue::Val1(b)) => a[..hash_size] == b[..hash_size],
                (RefValue::Val2 { value: av, target_value: at }, RefValue::Val2 { value: bv, target_value: bt }) => {
                    av[..hash_size] == bv[..hash_size] && at[..hash_size] == bt[..hash_size]
                }
                (RefValue::Symref(a), RefValue::Symref(b)) => a == b,
                _ => false,
            }
    }

    /// Whether the record's memory in C would match `oid` as `val2`, whatever
    /// its type. Unused hashes are zero there.
    pub(super) fn matches_oid_unchecked(&self, oid: &[u8]) -> bool {
        let n = oid.len();
        match &self.value {
            RefValue::Deletion => NO_HASH[..n] == *oid,
            RefValue::Val1(v) => v[..n] == *oid || NO_HASH[..n] == *oid,
            RefValue::Val2 { value, target_value } => target_value[..n] == *oid || value[..n] == *oid,
            RefValue::Symref(_) => false,
        }
    }

    fn val_type(&self) -> u8 {
        match self.value {
            RefValue::Deletion => 0,
            RefValue::Val1(_) => 1,
            RefValue::Val2 { .. } => 2,
            RefValue::Symref(_) => 3,
        }
    }

    fn encode(&self, update_index: u64, dest: &mut [u8], hash_size: usize) -> Result<usize> {
        let mut e = Encoder::new(dest);
        e.var_int(update_index)?;
        match &self.value {
            RefValue::Symref(target) => e.string(target)?,
            RefValue::Val2 { value, target_value } => {
                e.bytes(&value[..hash_size])?;
                e.bytes(&target_value[..hash_size])?;
            }
            RefValue::Val1(v) => e.bytes(&v[..hash_size])?,
            RefValue::Deletion => {}
        }
        Ok(e.pos)
    }

    pub(super) fn decode(&mut self, key: &[u8], val_type: u8, src: &[u8], hash_size: usize) -> Result<usize> {
        let mut d = Decoder::new(src);
        let update_index = d.var_int()?;
        assign(&mut self.refname, cstr(key));
        self.value = RefValue::Deletion;
        self.update_index = update_index;
        self.value = match val_type {
            0 => RefValue::Deletion,
            1 => {
                let mut v = NO_HASH;
                d.hash(&mut v, hash_size)?;
                RefValue::Val1(v)
            }
            2 => {
                let (mut value, mut target_value) = (NO_HASH, NO_HASH);
                d.hash(&mut value, hash_size)?;
                d.hash(&mut target_value, hash_size)?;
                RefValue::Val2 { value, target_value }
            }
            3 => RefValue::Symref(d.string()?.to_vec()),
            _ => return Err(Error::Format),
        };
        Ok(d.pos)
    }
}

#[derive(Clone, Debug, Default)]
pub struct LogUpdate {
    pub new_hash: HashBytes,
    pub old_hash: HashBytes,
    pub name: Vec<u8>,
    pub email: Vec<u8>,
    pub time: u64,
    pub tz_offset: i16,
    /// `None` is written as an empty string without the newline that is
    /// otherwise added. Always set in records that have been read.
    pub message: Option<Vec<u8>>,
}

/// The value of a log record.
#[derive(Clone, Debug, Default)]
pub enum LogValue {
    /// Tombstone to hide deletions from earlier tables.
    #[default]
    Deletion,
    /// A simple update.
    Update(LogUpdate),
}

/// Holds a reflog entry.
#[derive(Clone, Debug, Default)]
pub struct LogRecord {
    /// Empty stands for C's NULL.
    pub refname: Vec<u8>,
    /// Logical timestamp of a transactional update.
    pub update_index: u64,
    pub value: LogValue,
}

impl LogRecord {
    pub fn is_deletion(&self) -> bool {
        matches!(self.value, LogValue::Deletion)
    }

    pub fn update(&self) -> Option<&LogUpdate> {
        match &self.value {
            LogValue::Update(u) => Some(u),
            LogValue::Deletion => None,
        }
    }

    /// `reftable_log_record_equal()`.
    pub fn equal(&self, b: &LogRecord, hash_size: usize) -> bool {
        self.refname == b.refname
            && self.update_index == b.update_index
            && match (&self.value, &b.value) {
                (LogValue::Deletion, LogValue::Deletion) => true,
                (LogValue::Update(a), LogValue::Update(b)) => {
                    a.name == b.name
                        && a.time == b.time
                        && a.tz_offset == b.tz_offset
                        && a.email == b.email
                        && a.message.as_deref().unwrap_or_default() == b.message.as_deref().unwrap_or_default()
                        && a.old_hash[..hash_size] == b.old_hash[..hash_size]
                        && a.new_hash[..hash_size] == b.new_hash[..hash_size]
                }
                _ => false,
            }
    }

    fn key(&self, dest: &mut Vec<u8>) {
        assign(dest, cstr(&self.refname));
        append_update_index(dest, self.update_index);
    }

    fn encode(&self, message: Option<&[u8]>, dest: &mut [u8], hash_size: usize) -> Result<usize> {
        let LogValue::Update(u) = &self.value else { return Ok(0) };
        let mut e = Encoder::new(dest);
        e.bytes(&u.old_hash[..hash_size])?;
        e.bytes(&u.new_hash[..hash_size])?;
        e.string(&u.name)?;
        e.string(&u.email)?;
        e.var_int(u.time)?;
        e.bytes(&u.tz_offset.to_be_bytes())?;
        e.string(message.unwrap_or_default())?;
        Ok(e.pos)
    }

    fn decode(&mut self, key: &[u8], val_type: u8, src: &[u8], hash_size: usize) -> Result<usize> {
        if key.len() <= 9 || key[key.len() - 9] != 0 {
            return Err(Error::Format);
        }
        let (name, ts) = key.split_at(key.len() - 8);
        assign(&mut self.refname, cstr(name));
        self.update_index = !get_be64(ts)?;

        if val_type == 0 {
            self.value = LogValue::Deletion;
            return Ok(0);
        }
        // Like upstream, treat every other type as an update.
        if self.is_deletion() {
            self.value = LogValue::Update(LogUpdate::default());
        }
        let LogValue::Update(u) = &mut self.value else { return Err(Error::Format) };
        let mut d = Decoder::new(src);
        d.hash(&mut u.old_hash, hash_size)?;
        d.hash(&mut u.new_hash, hash_size)?;
        assign(&mut u.name, d.string()?);
        assign(&mut u.email, d.string()?);
        u.time = d.var_int().map_err(|_| Error::Format)?;
        u.tz_offset = get_be16(d.bytes(2)?)? as i16;
        assign(u.message.get_or_insert_default(), d.string()?);
        Ok(d.pos)
    }

    /// `reftable_log_record_compare_key()`, for sorting: by name, then newest
    /// first.
    pub fn compare_key(&self, b: &LogRecord) -> Ordering {
        compare_log_keys(&self.refname, self.update_index, &b.refname, b.update_index)
    }
}

/// Stores an object ID => ref mapping.
#[derive(Clone, Debug, Default)]
pub struct ObjRecord {
    /// Leading bytes of the object ID. The length is constant across a single
    /// table.
    pub hash_prefix: Vec<u8>,
    /// File offsets of the blocks with refs that point to the object.
    pub offsets: Vec<u64>,
}

/// Used internally to speed up lookups.
#[derive(Clone, Debug, Default)]
pub struct IndexRecord {
    /// Offset of the block.
    pub offset: u64,
    /// Last key of the block.
    pub last_key: Vec<u8>,
}

fn encode_obj_offsets(offsets: &[u64], dest: &mut [u8]) -> Result<usize> {
    let mut e = Encoder::new(dest);
    if offsets.is_empty() || offsets.len() >= 8 {
        e.var_int(offsets.len() as u64)?;
    }
    let mut last = 0u64;
    for &off in offsets {
        e.var_int(off.wrapping_sub(last))?;
        last = off;
    }
    Ok(e.pos)
}

fn decode_obj_offsets(offsets: &mut Vec<u64>, val_type: u8, src: &[u8]) -> Result<usize> {
    let mut d = Decoder::new(src);
    offsets.clear();
    let count = if val_type == 0 { d.var_int()? } else { u64::from(val_type) };
    // Every offset takes at least one byte.
    if count > d.remaining() as u64 {
        return Err(Error::General);
    }
    offsets.reserve(count as usize);
    let mut last = 0u64;
    for _ in 0..count {
        last = last.wrapping_add(d.var_int()?);
        offsets.push(last);
    }
    Ok(d.pos)
}

impl ObjRecord {
    pub(super) fn decode(&mut self, key: &[u8], val_type: u8, src: &[u8]) -> Result<usize> {
        assign(&mut self.hash_prefix, key);
        decode_obj_offsets(&mut self.offsets, val_type, src)
    }
}

impl IndexRecord {
    pub(super) fn decode(&mut self, key: &[u8], src: &[u8]) -> Result<usize> {
        assign(&mut self.last_key, key);
        let (offset, n) = get_var_int(src)?;
        self.offset = offset;
        Ok(n)
    }
}

/// What a block writer needs from a record.
pub trait EncodeRecord {
    fn typ(&self) -> u8;
    /// Stores the record's key in `dest`.
    fn key(&self, dest: &mut Vec<u8>);
    /// A value of `[0..7]`, indicating record subvariants (e.g. ref vs. symref
    /// vs. ref deletion).
    fn val_type(&self) -> u8;
    /// Encodes the record into `dest`, returning how much space was used.
    fn encode(&self, dest: &mut [u8], hash_size: usize) -> Result<usize>;
}

/// A ref record with a different update index.
pub(super) struct RefView<'a> {
    pub rec: &'a RefRecord,
    pub update_index: u64,
}

impl EncodeRecord for RefView<'_> {
    fn typ(&self) -> u8 {
        BLOCK_TYPE_REF
    }
    fn key(&self, dest: &mut Vec<u8>) {
        assign(dest, cstr(&self.rec.refname));
    }
    fn val_type(&self) -> u8 {
        self.rec.val_type()
    }
    fn encode(&self, dest: &mut [u8], hash_size: usize) -> Result<usize> {
        self.rec.encode(self.update_index, dest, hash_size)
    }
}

/// A log record with a different message.
pub(super) struct LogView<'a> {
    pub rec: &'a LogRecord,
    pub message: Option<&'a [u8]>,
}

impl EncodeRecord for LogView<'_> {
    fn typ(&self) -> u8 {
        BLOCK_TYPE_LOG
    }
    fn key(&self, dest: &mut Vec<u8>) {
        self.rec.key(dest);
    }
    fn val_type(&self) -> u8 {
        u8::from(!self.rec.is_deletion())
    }
    fn encode(&self, dest: &mut [u8], hash_size: usize) -> Result<usize> {
        self.rec.encode(self.message, dest, hash_size)
    }
}

/// An object record that borrows its parts from the writer's tree.
pub(super) struct ObjView<'a> {
    pub hash_prefix: &'a [u8],
    pub offsets: &'a [u64],
}

impl EncodeRecord for ObjView<'_> {
    fn typ(&self) -> u8 {
        BLOCK_TYPE_OBJ
    }
    fn key(&self, dest: &mut Vec<u8>) {
        assign(dest, self.hash_prefix);
    }
    fn val_type(&self) -> u8 {
        if self.offsets.len() < 8 { self.offsets.len() as u8 } else { 0 }
    }
    fn encode(&self, dest: &mut [u8], _hash_size: usize) -> Result<usize> {
        encode_obj_offsets(self.offsets, dest)
    }
}

impl EncodeRecord for IndexRecord {
    fn typ(&self) -> u8 {
        BLOCK_TYPE_INDEX
    }
    fn key(&self, dest: &mut Vec<u8>) {
        assign(dest, &self.last_key);
    }
    fn val_type(&self) -> u8 {
        0
    }
    fn encode(&self, dest: &mut [u8], _hash_size: usize) -> Result<usize> {
        put_var_int(dest, self.offset)
    }
}

/// A generic wrapper for different types of records.
#[derive(Clone, Debug)]
pub enum Record {
    Ref(RefRecord),
    Log(LogRecord),
    Obj(ObjRecord),
    Index(IndexRecord),
}

impl Record {
    /// `reftable_record_init()`.
    pub fn new(typ: u8) -> Result<Record> {
        Ok(match typ {
            BLOCK_TYPE_REF => Record::Ref(RefRecord::default()),
            BLOCK_TYPE_LOG => Record::Log(LogRecord::default()),
            BLOCK_TYPE_OBJ => Record::Obj(ObjRecord::default()),
            BLOCK_TYPE_INDEX => Record::Index(IndexRecord::default()),
            _ => return Err(Error::Api),
        })
    }

    fn with_encoder<R>(&self, f: impl FnOnce(&dyn EncodeRecord) -> R) -> R {
        match self {
            Record::Ref(rec) => f(&RefView { rec, update_index: rec.update_index }),
            Record::Log(rec) => f(&LogView { rec, message: rec.update().and_then(|u| u.message.as_deref()) }),
            Record::Obj(r) => f(&ObjView { hash_prefix: &r.hash_prefix, offsets: &r.offsets }),
            Record::Index(r) => f(r),
        }
    }

    /// Decodes data from `src` into the record. Returns the number of bytes
    /// read.
    pub fn decode(&mut self, key: &[u8], extra: u8, src: &[u8], hash_size: usize) -> Result<usize> {
        match self {
            Record::Ref(r) => r.decode(key, extra, src, hash_size),
            Record::Log(r) => r.decode(key, extra, src, hash_size),
            Record::Obj(r) => r.decode(key, extra, src),
            Record::Index(r) => r.decode(key, src),
        }
    }

    /// Is this a tombstone?
    pub fn is_deletion(&self) -> bool {
        match self {
            Record::Ref(r) => r.is_deletion(),
            Record::Log(r) => r.is_deletion(),
            Record::Obj(_) | Record::Index(_) => false,
        }
    }

    /// `reftable_record_cmp()`: compares the keys of two records, which must
    /// have the same type.
    pub fn compare(&self, b: &Record) -> Result<Ordering> {
        Ok(match (self, b) {
            (Record::Ref(a), Record::Ref(b)) => a.refname.cmp(&b.refname),
            (Record::Log(a), Record::Log(b)) => a.refname.cmp(&b.refname).then_with(|| {
                // Note that the comparison here is reversed. This is because
                // the update index is reversed when comparing keys. For
                // reference, see how we handle this in `LogRecord::key()`.
                //
                // Upstream returns the 64-bit difference as an `int`; keep the
                // truncation so that both agree on every table.
                (b.update_index.wrapping_sub(a.update_index) as i32).cmp(&0)
            }),
            // When the prefix is the same then the object record that is longer
            // is considered to be bigger.
            (Record::Obj(a), Record::Obj(b)) => a.hash_prefix.cmp(&b.hash_prefix),
            (Record::Index(a), Record::Index(b)) => a.last_key.cmp(&b.last_key),
            _ => return Err(Error::General),
        })
    }

    /// `reftable_record_equal()`.
    pub fn equal(&self, b: &Record, hash_size: usize) -> bool {
        match (self, b) {
            (Record::Ref(a), Record::Ref(b)) => a.equal(b, hash_size),
            (Record::Log(a), Record::Log(b)) => a.equal(b, hash_size),
            (Record::Obj(a), Record::Obj(b)) => a.hash_prefix == b.hash_prefix && a.offsets == b.offsets,
            (Record::Index(a), Record::Index(b)) => a.offset == b.offset && a.last_key == b.last_key,
            _ => false,
        }
    }
}

impl EncodeRecord for Record {
    fn typ(&self) -> u8 {
        match self {
            Record::Ref(_) => BLOCK_TYPE_REF,
            Record::Log(_) => BLOCK_TYPE_LOG,
            Record::Obj(_) => BLOCK_TYPE_OBJ,
            Record::Index(_) => BLOCK_TYPE_INDEX,
        }
    }
    fn key(&self, dest: &mut Vec<u8>) {
        self.with_encoder(|e| e.key(dest));
    }
    fn val_type(&self) -> u8 {
        self.with_encoder(|e| e.val_type())
    }
    fn encode(&self, dest: &mut [u8], hash_size: usize) -> Result<usize> {
        self.with_encoder(|e| e.encode(dest, hash_size))
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// The longest key; the lengths of longer ones are those of E07 and E08.
    const KEY: usize = 4;

    fn any_key<'a>(key: &'a [u8; KEY]) -> &'a [u8] {
        let len: usize = kani::any_where(|&len| len <= KEY);
        &key[..len]
    }

    /// Text as it stands in the memory of C: without a NUL.
    fn any_text<const N: usize>() -> Vec<u8> {
        let text: [u8; N] = kani::any();
        let i: usize = kani::any_where(|&i| i < N);
        let mut v = Vec::with_capacity(16);
        for c in text {
            kani::assume(c != 0);
            v.push(c);
        }
        assert!(v[i] != 0, "text");
        v
    }

    fn same(a: &[u8], b: &[u8]) -> bool {
        let i: usize = kani::any();
        a.len() == b.len() && (i >= a.len() || a[i] == b[i])
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn e21_key_round_trip() {
        let (prev, key): ([u8; KEY], [u8; KEY]) = (kani::any(), kani::any());
        let (prev, key) = (any_key(&prev), any_key(&key));
        let extra: u8 = kani::any_where(|&extra| extra < 8);
        let mut buf: [u8; 12] = kani::any();
        let room: usize = kani::any_where(|&room| room <= 8);
        let Ok((n, restart)) = encode_key(&mut buf[..room], prev, key, extra) else {
            assert!(room < 2 + key.len(), "there was room");
            return;
        };
        assert!(!restart || n == 2 + key.len(), "a restart point has the whole key");
        let end: usize = kani::any_where(|&end| n <= end && end <= 12);
        let mut last = Vec::with_capacity(16);
        last.extend_from_slice(prev);
        assert!(matches!(decode_key(&mut last, &buf[..end]), Ok(got) if got == (n, extra)), "length and type");
        assert!(same(&last, key), "the key");
        kani::cover!(!restart & (n == 4), "with a prefix");
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(16)]
    fn e21_key_is_total() {
        let prev: [u8; KEY] = kani::any();
        let prev = any_key(&prev);
        let buf: [u8; 12] = kani::any();
        let end: usize = kani::any_where(|&end| end <= 12);
        let mut last = Vec::with_capacity(32);
        last.extend_from_slice(prev);
        let got = decode_key(&mut last, &buf[..end]);
        if let Ok((n, extra)) = got {
            assert!(n <= end && extra < 8 && last.len() <= prev.len() + n, "within the buffer");
        }
        kani::cover!(got.is_ok() & (last.len() > KEY), "a key");
        kani::cover!(got.is_err(), "refused");
        kani::cover!(true, "the end is reached");
    }

    /// One kind of records. The harnesses do not go through `Record` and `dyn EncodeRecord`, which only choose the kind: the solver would
    /// follow all four of them.
    trait Kind: Default {
        fn put_key(&self, dest: &mut Vec<u8>);
        fn kind(&self) -> u8;
        fn write(&self, dest: &mut [u8], hash_size: usize) -> Result<usize>;
        fn read(&mut self, key: &[u8], extra: u8, src: &[u8], hash_size: usize) -> Result<usize>;
        fn check(&self, b: &Self, hash_size: usize);
    }

    impl Kind for RefRecord {
        fn put_key(&self, dest: &mut Vec<u8>) {
            RefView { rec: self, update_index: self.update_index }.key(dest);
        }
        fn kind(&self) -> u8 {
            self.val_type()
        }
        fn write(&self, dest: &mut [u8], hash_size: usize) -> Result<usize> {
            RefView { rec: self, update_index: self.update_index }.encode(dest, hash_size)
        }
        fn read(&mut self, key: &[u8], extra: u8, src: &[u8], hash_size: usize) -> Result<usize> {
            self.decode(key, extra, src, hash_size)
        }
        fn check(&self, b: &Self, hash_size: usize) {
            assert!(self.equal(b, hash_size), "the record");
        }
    }

    impl Kind for ObjRecord {
        fn put_key(&self, dest: &mut Vec<u8>) {
            ObjView { hash_prefix: &self.hash_prefix, offsets: &self.offsets }.key(dest);
        }
        fn kind(&self) -> u8 {
            ObjView { hash_prefix: &self.hash_prefix, offsets: &self.offsets }.val_type()
        }
        fn write(&self, dest: &mut [u8], hash_size: usize) -> Result<usize> {
            ObjView { hash_prefix: &self.hash_prefix, offsets: &self.offsets }.encode(dest, hash_size)
        }
        fn read(&mut self, key: &[u8], extra: u8, src: &[u8], _hash_size: usize) -> Result<usize> {
            self.decode(key, extra, src)
        }
        /// Without the loop over all bytes that `equal()` takes.
        fn check(&self, b: &Self, _hash_size: usize) {
            let i: usize = kani::any();
            assert!(same(&self.hash_prefix, &b.hash_prefix) && self.offsets.len() == b.offsets.len(), "the record");
            assert!(i >= self.offsets.len() || self.offsets[i] == b.offsets[i], "the record");
        }
    }

    impl Kind for IndexRecord {
        fn put_key(&self, dest: &mut Vec<u8>) {
            EncodeRecord::key(self, dest);
        }
        fn kind(&self) -> u8 {
            EncodeRecord::val_type(self)
        }
        fn write(&self, dest: &mut [u8], hash_size: usize) -> Result<usize> {
            EncodeRecord::encode(self, dest, hash_size)
        }
        fn read(&mut self, key: &[u8], _extra: u8, src: &[u8], _hash_size: usize) -> Result<usize> {
            self.decode(key, src)
        }
        fn check(&self, b: &Self, _hash_size: usize) {
            assert!(same(&self.last_key, &b.last_key) && self.offset == b.offset, "the record");
        }
    }

    /// `message` stands beside the record in the writer; for a record of its own it is the one that the record has.
    impl Kind for LogRecord {
        fn put_key(&self, dest: &mut Vec<u8>) {
            self.key(dest);
        }
        fn kind(&self) -> u8 {
            LogView { rec: self, message: None }.val_type()
        }
        fn write(&self, dest: &mut [u8], hash_size: usize) -> Result<usize> {
            self.encode(self.update().and_then(|u| u.message.as_deref()), dest, hash_size)
        }
        fn read(&mut self, key: &[u8], extra: u8, src: &[u8], hash_size: usize) -> Result<usize> {
            self.decode(key, extra, src, hash_size)
        }
        fn check(&self, b: &Self, hash_size: usize) {
            assert!(self.equal(b, hash_size), "the record");
        }
    }

    /// A record is written with any room, and read with anything behind it, over a record that was there before.
    fn round_trip<K: Kind, const SIZE: usize>(rec: &K, mut old: K, hash_size: usize) {
        let mut key = Vec::with_capacity(32);
        rec.put_key(&mut key);
        let mut buf: [u8; SIZE] = kani::any();
        let room: usize = kani::any_where(|&room| room <= SIZE);
        let got = rec.write(&mut buf[..room], hash_size);
        assert!(room < SIZE || got.is_ok(), "there was room");
        if let Ok(n) = got {
            assert!(n <= room, "within the buffer");
            let end: usize = kani::any_where(|&end| n <= end && end <= SIZE);
            assert!(matches!(old.read(&key, rec.kind(), &buf[..end], hash_size), Ok(used) if used == n), "length");
            rec.check(&old, hash_size);
        }
    }

    fn ref_record(value: RefValue) -> RefRecord {
        RefRecord { refname: any_text::<2>(), update_index: kani::any(), value }
    }

    fn refs(hash_size: usize) {
        let value = match kani::any_where(|&ty: &u8| ty < 3) {
            0 => RefValue::Deletion,
            1 => RefValue::Val1(kani::any()),
            _ => RefValue::Val2 { value: kani::any(), target_value: kani::any() },
        };
        round_trip::<_, 76>(&ref_record(value), RefRecord::default(), hash_size);
    }

    #[kani::proof]
    #[kani::unwind(34)]
    fn e22_ref_sha1() {
        refs(20);
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(34)]
    fn e22_ref_sha256() {
        refs(32);
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn e22_symref() {
        let target = any_text::<3>();
        round_trip::<_, 16>(&ref_record(RefValue::Symref(target)), RefRecord::default(), 20);
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn e22_empty_symref() {
        round_trip::<_, 16>(&ref_record(RefValue::Symref(Vec::new())), RefRecord::default(), 20);
        kani::cover!(true, "the end is reached");
    }

    fn log_record(value: LogValue) -> LogRecord {
        LogRecord { refname: any_text::<2>(), update_index: kani::any(), value }
    }

    fn any_update() -> LogUpdate {
        LogUpdate {
            new_hash: kani::any(),
            old_hash: kani::any(),
            name: any_text::<1>(),
            email: any_text::<2>(),
            time: kani::any(),
            tz_offset: kani::any(),
            message: if kani::any() { None } else { Some(any_text::<2>()) },
        }
    }

    /// The values that a harness does not vary. Each group of values has one of its own, since all at once take more memory than there is.
    fn one_update() -> LogUpdate {
        let text = |text: &[u8]| {
            let mut v = Vec::with_capacity(16);
            v.extend_from_slice(text);
            v
        };
        LogUpdate {
            new_hash: [1; 32],
            old_hash: [2; 32],
            name: text(b"n"),
            email: text(b"e@"),
            time: 1 << 40,
            tz_offset: -90,
            message: Some(text(b"m\n")),
        }
    }

    /// The longest record of `any_update()`: the hashes, two bytes for each of the lengths, the time and the time zone.
    const fn log_size(hash_size: usize) -> usize {
        2 * hash_size + 2 + 3 + 10 + 2 + 3
    }

    /// With enough room; each of the values is compared at any place instead of all places.
    fn log<const SIZE: usize>(hash_size: usize, update: LogUpdate) {
        let rec = log_record(LogValue::Update(update));
        let mut key = Vec::with_capacity(32);
        rec.put_key(&mut key);
        let mut buf: [u8; SIZE] = kani::any();
        let Ok(n) = rec.write(&mut buf, hash_size) else { panic!("there was room") };
        let mut old = LogRecord::default();
        assert!(matches!(old.read(&key, rec.kind(), &buf, hash_size), Ok(used) if used == n), "length");
        let (a, b) = (&rec, &old);
        assert!(same(&a.refname, &b.refname) && a.update_index == b.update_index, "the record");
        let (LogValue::Update(a), LogValue::Update(b)) = (&a.value, &b.value) else { panic!("the type") };
        let i: usize = kani::any_where(|&i| i < hash_size);
        assert!(a.new_hash[i] == b.new_hash[i] && a.old_hash[i] == b.old_hash[i], "the hashes");
        assert!(same(&a.name, &b.name) && same(&a.email, &b.email), "the person");
        assert!(a.time == b.time && a.tz_offset == b.tz_offset, "the time");
        assert!(
            same(a.message.as_deref().unwrap_or_default(), b.message.as_deref().unwrap_or_default()),
            "the message"
        );
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn e22_log_hashes_sha1() {
        log::<{ log_size(20) }>(20, LogUpdate { new_hash: kani::any(), old_hash: kani::any(), ..one_update() });
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn e22_log_hashes_sha256() {
        log::<{ log_size(32) }>(32, LogUpdate { new_hash: kani::any(), old_hash: kani::any(), ..one_update() });
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn e22_log_texts() {
        let update =
            LogUpdate { name: any_text::<1>(), email: any_text::<2>(), message: Some(any_text::<2>()), ..one_update() };
        log::<{ log_size(20) }>(20, update);
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn e22_log_without_a_message() {
        log::<{ log_size(20) }>(20, LogUpdate { message: None, ..one_update() });
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn e22_log_numbers() {
        log::<{ log_size(20) }>(20, LogUpdate { time: kani::any(), tz_offset: kani::any(), ..one_update() });
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn e22_log_deletion() {
        let rec = log_record(LogValue::Deletion);
        let mut key = Vec::with_capacity(32);
        rec.put_key(&mut key);
        assert!(rec.kind() == 0 && matches!(rec.write(&mut [], 20), Ok(0)), "it has no value");
        let mut old = LogRecord::default();
        assert!(matches!(old.read(&key, 0, &[], 20), Ok(0)), "length");
        let (a, b) = (&rec, &old);
        assert!(same(&a.refname, &b.refname) && a.update_index == b.update_index && b.is_deletion(), "the record");
        kani::cover!(true, "the end is reached");
    }

    /// With any room, too little for the record or not.
    #[kani::proof]
    #[kani::unwind(12)]
    fn e22_log_keeps_to_the_room() {
        const SIZE: usize = log_size(20);
        let rec = log_record(LogValue::Update(any_update()));
        let mut buf = [0; SIZE];
        let room: usize = kani::any_where(|&room| room <= SIZE);
        let got = rec.write(&mut buf[..room], 20);
        assert!(!matches!(got, Ok(n) if n > room), "within the buffer");
        assert!(room < SIZE || got.is_ok(), "there was room");
        kani::cover!(got.is_err(), "refused");
        kani::cover!(true, "the end is reached");
    }

    fn obj<const N: usize, const SIZE: usize>() {
        let offsets: [u64; N] = kani::any();
        let mut list = Vec::with_capacity(16);
        for offset in offsets {
            list.push(offset);
        }
        let rec = ObjRecord { hash_prefix: any_text::<2>(), offsets: list };
        round_trip::<_, SIZE>(&rec, ObjRecord::default(), 20);
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn e22_obj() {
        obj::<0, 2>();
        obj::<1, 11>();
        obj::<2, 20>();
        kani::cover!(true, "the end is reached");
    }

    /// The number of offsets stands in the type of the record up to seven, and in the record from eight on. Each offset is less than
    /// 128 behind the last one: E07 and `e22_obj()` have the longer ones.
    fn obj_many<const N: usize, const SIZE: usize>() {
        let steps: [u8; N] = kani::any();
        let (mut list, mut at) = (Vec::with_capacity(16), 0u64);
        for step in steps {
            kani::assume(step < 0x80);
            at += u64::from(step);
            list.push(at);
        }
        let rec = ObjRecord { hash_prefix: any_text::<2>(), offsets: list };
        round_trip::<_, SIZE>(&rec, ObjRecord::default(), 20);
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn e22_obj_7() {
        obj_many::<7, 7>();
        kani::cover!(true, "the end is reached");
    }

    /// The same with the number in the record. What the writer makes is compared with the bytes as they have to be, and those are read, so
    /// that the solver knows the number.
    fn obj_counted<const N: usize, const SIZE: usize>() {
        let steps: [u8; N] = kani::any();
        let mut bytes = [0; SIZE];
        bytes[0] = N as u8;
        let (mut list, mut at) = (Vec::with_capacity(16), 0u64);
        for i in 0..N {
            kani::assume(steps[i] < 0x80);
            at += u64::from(steps[i]);
            list.push(at);
            bytes[i + 1] = steps[i];
        }
        let i: usize = kani::any_where(|&i| i < N);
        let mut got = Vec::with_capacity(16);
        assert!(matches!(decode_obj_offsets(&mut got, 0, &bytes), Ok(n) if n == SIZE), "length");
        assert!(got.len() == N && got[i] == list[i], "the record");

        let mut buf = [0; SIZE];
        assert!(ObjView { hash_prefix: &[], offsets: &list }.val_type() == 0, "the number is in the record");
        assert!(matches!(encode_obj_offsets(&list, &mut buf), Ok(n) if n == SIZE), "length");
        assert!(buf[0] == bytes[0] && buf[i + 1] == bytes[i + 1], "the record");
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn e22_obj_8() {
        obj_counted::<8, 9>();
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn e22_obj_9() {
        obj_counted::<9, 10>();
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn e22_index() {
        let rec = IndexRecord { offset: kani::any(), last_key: any_text::<3>() };
        round_trip::<_, 10>(&rec, IndexRecord::default(), 20);
        kani::cover!(true, "the end is reached");
    }

    /// Any key, type and contents, whether a writer makes them or not.
    fn total<K: Kind, const SIZE: usize>(hash_size: usize) {
        let mut rec = K::default();
        let key: [u8; 11] = kani::any();
        let len: usize = kani::any_where(|&len| len <= 11);
        let extra: u8 = kani::any_where(|&extra| extra < 8);
        let src: [u8; SIZE] = kani::any();
        let end: usize = kani::any_where(|&end| end <= SIZE);
        let got = rec.read(&key[..len], extra, &src[..end], hash_size);
        if let Ok(n) = got {
            assert!(n <= end, "within the buffer");
        }
        kani::cover!(got.is_ok(), "a record");
        kani::cover!(got.is_err(), "refused");
    }

    /// Hashes of two bytes; what is within or right behind hashes of the real sizes stands in the next one.
    #[kani::proof]
    #[kani::unwind(14)]
    fn e23_ref_is_total() {
        total::<RefRecord, 12>(2);
        kani::cover!(true, "the end is reached");
    }

    /// With an update index of one byte, so that the hashes have a fixed place.
    #[kani::proof]
    #[kani::unwind(14)]
    fn e23_ref_hashes_are_total() {
        let mut rec = RefRecord::default();
        let (key, mut src): ([u8; 2], [u8; 66]) = (kani::any(), kani::any());
        src[0] &= 0x7f;
        let hash_size = if kani::any() { 20 } else { 32 };
        let end: usize = kani::any_where(|&end| end <= 2 * hash_size + 2);
        let hashes: usize = if kani::any() { 1 } else { 2 };
        let got = rec.decode(&key, hashes as u8, &src[..end], hash_size);
        if end < 1 + hashes * hash_size {
            assert!(got.is_err(), "too short");
        } else {
            assert!(matches!(got, Ok(n) if n == 1 + hashes * hash_size), "within the buffer");
        }
        kani::cover!(true, "the end is reached");
    }

    /// Hashes of two bytes: the strings behind them do not depend on their size, which stands in `e23_log_hashes_are_total()`.
    #[kani::proof]
    #[kani::unwind(14)]
    fn e23_log_is_total() {
        total::<LogRecord, 12>(2);
        kani::cover!(true, "the end is reached");
    }

    /// Whatever ends within the hashes or right behind them is refused.
    #[kani::proof]
    #[kani::unwind(14)]
    fn e23_log_hashes_are_total() {
        let mut rec = LogRecord::default();
        let key: [u8; 11] = kani::any();
        let src: [u8; 65] = kani::any();
        let hash_size = if kani::any() { 20 } else { 32 };
        let end: usize = kani::any_where(|&end| end <= 2 * hash_size + 1);
        let extra: u8 = kani::any_where(|&extra| 0 < extra && extra < 8);
        assert!(rec.decode(&key, extra, &src[..end], hash_size).is_err(), "too short");
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(14)]
    fn e23_obj_is_total() {
        total::<ObjRecord, 12>(20);
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(14)]
    fn e23_index_is_total() {
        total::<IndexRecord, 12>(20);
        kani::cover!(true, "the end is reached");
    }
}
