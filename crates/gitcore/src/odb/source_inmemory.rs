//! Objects that are readable but never stored. Ported from
//! odb/source-inmemory.c.

use super::source::{OdbSource, SourceBase};
use super::streaming::{OdbStream, StreamReader};
use super::transaction::OdbTransaction;
use super::{
    ForEachObjectCb, ForEachObjectOptions, FsckOptions, ODB_FOR_EACH_OBJECT_LOCAL_ONLY,
    ODB_FOR_EACH_OBJECT_PROMISOR_ONLY, ObjectInfo, Odb, ReadError, SourceInfo, WANT_CONTENT, WANT_DELTA_BASE,
    WANT_SOURCE,
};
use crate::hash::ObjectId;
use crate::object::ObjectType;
use crate::object_file::hash_object_file;
use crate::oidtree::{OidPrefix, OidTree};
use std::cell::RefCell;
use std::rc::Rc;

pub struct OdbSourceInmemory {
    base: SourceBase,
    objects: RefCell<OidTree<(ObjectType, Rc<Vec<u8>>)>>,
}

struct Reader {
    buf: Rc<Vec<u8>>,
    offset: usize,
}

impl StreamReader for Reader {
    fn read(&mut self, buf: &mut [u8]) -> isize {
        let n = buf.len().min(self.buf.len() - self.offset);
        buf[..n].copy_from_slice(&self.buf[self.offset..self.offset + n]);
        self.offset += n;
        n as isize
    }
}

/// The number of leading digits that the names have in common.
pub(crate) fn common_prefix_hexlen(a: &ObjectId, b: &ObjectId) -> u32 {
    match a.raw().iter().zip(b.raw()).position(|(x, y)| x != y) {
        None => a.algo().hexsz() as u32,
        Some(i) => 2 * i as u32 + u32::from((a.raw()[i] ^ b.raw()[i]) & 0xf0 == 0),
    }
}

/// `find_abbrev_len_cb()`: how many digits distinguish `oid` from `other`, but at
/// least `len`.
pub(crate) fn extend_abbrev_len(oid: &ObjectId, other: &ObjectId, len: u32) -> u32 {
    let common = common_prefix_hexlen(other, oid);
    if common != other.algo().hexsz() as u32 && common >= len { common + 1 } else { len }
}

impl OdbSourceInmemory {
    pub fn new(odb: &'static Odb) -> &'static OdbSourceInmemory {
        Box::leak(Box::new(OdbSourceInmemory { base: SourceBase::new(odb, b"source"), objects: RefCell::default() }))
    }

    fn find_cached_object(&self, oid: &ObjectId) -> Option<(ObjectType, Rc<Vec<u8>>)> {
        let cached = self.objects.borrow().get(oid).cloned();
        cached.or_else(|| oid.is_empty_tree().then(|| (ObjectType::Tree, Rc::default())))
    }

    fn populate_object_info(&'static self, oi: &mut ObjectInfo, (ty, buf): (ObjectType, Rc<Vec<u8>>)) {
        oi.type_ = ty;
        oi.size = buf.len();
        oi.disk_size = 0;
        oi.mtime = 0;
        if oi.wants(WANT_DELTA_BASE) {
            oi.delta_base_oid = Some(self.base.odb.repo.hash_algo().null_oid());
        }
        if oi.wants(WANT_CONTENT) {
            oi.content = Some(buf.to_vec());
        }
        if oi.wants(WANT_SOURCE) {
            oi.source = Some(SourceInfo { source: self, packed: None });
        }
    }
}

impl OdbSource for OdbSourceInmemory {
    fn base(&self) -> &SourceBase {
        &self.base
    }

    fn type_name(&self) -> &'static str {
        "in-memory"
    }

    fn close(&'static self) {}

    fn prepare(&'static self, _flags: u32) {}

    fn read_object_info(
        &'static self,
        oid: &ObjectId,
        oi: Option<&mut ObjectInfo>,
        _flags: u32,
        _errmsg: Option<&mut Vec<u8>>,
    ) -> Result<(), ReadError> {
        let object = self.find_cached_object(oid).ok_or(ReadError::NotFound)?;
        if let Some(oi) = oi {
            self.populate_object_info(oi, object);
        }
        Ok(())
    }

    fn read_object_stream(&'static self, oid: &ObjectId) -> Option<OdbStream> {
        let (ty, buf) = self.find_cached_object(oid)?;
        Some(OdbStream::new(ty, buf.len(), Box::new(Reader { buf, offset: 0 })))
    }

    fn for_each_object(
        &'static self,
        request: Option<&ObjectInfo>,
        cb: &mut ForEachObjectCb<'_>,
        opts: &ForEachObjectOptions<'_>,
    ) -> i32 {
        // In-memory objects are neither promisor objects nor do they live in
        // the local object directory, so there is nothing to iterate over.
        if opts.flags & (ODB_FOR_EACH_OBJECT_PROMISOR_ONLY | ODB_FOR_EACH_OBJECT_LOCAL_ONLY) != 0 {
            return 0;
        }
        let all = || OidPrefix::new(&self.base.odb.repo.hash_algo().null_oid(), 0);
        let prefix = opts.prefix.unwrap_or_else(all);
        let found: Vec<_> = self.objects.borrow().each(prefix).map(|(oid, o)| (*oid, o.clone())).collect();
        for (oid, object) in found {
            let mut oi = request.map(ObjectInfo::fresh);
            if let Some(oi) = &mut oi {
                self.populate_object_info(oi, object);
            }
            let ret = cb(&oid, oi.as_mut());
            if ret != 0 {
                return ret;
            }
        }
        0
    }

    fn count_objects(&'static self, _flags: u32) -> Option<u64> {
        Some(self.objects.borrow().len() as u64)
    }

    fn find_abbrev_len(&'static self, oid: &ObjectId, min_len: u32) -> Option<u32> {
        let objects = self.objects.borrow();
        Some(
            objects
                .each(OidPrefix::new(oid, min_len as usize))
                .fold(min_len, |len, (o, _)| extend_abbrev_len(oid, o, len)),
        )
    }

    fn freshen_object(&'static self, oid: &ObjectId, _mtime: Option<i64>) -> bool {
        self.find_cached_object(oid).is_some()
    }

    fn write_object(
        &'static self,
        buf: &[u8],
        ty: ObjectType,
        oid: &ObjectId,
        _compat_oid: Option<&ObjectId>,
        _mtime: Option<i64>,
        _flags: u32,
    ) -> i32 {
        let mut objects = self.objects.borrow_mut();
        if !objects.contains(oid) {
            objects.insert(*oid, (ty, Rc::new(buf.to_vec())));
        }
        0
    }

    fn write_object_stream(&'static self, stream: &mut OdbStream) -> Option<ObjectId> {
        let mut data = Vec::new();
        let mut buf = [0; 16384];
        loop {
            let Ok(n) = usize::try_from(stream.read(&mut buf)) else {
                error!("failed to read object stream");
                return None;
            };
            if n == 0 {
                break;
            }
            data.extend_from_slice(&buf[..n]);
            if data.len() > stream.size {
                error!("object stream yielded more bytes than expected");
                return None;
            }
        }
        if data.len() != stream.size {
            error!("object stream yielded less bytes than expected");
            return None;
        }
        let oid = hash_object_file(self.base.odb.repo.hash_algo(), &data, stream.type_);
        (self.write_object(&data, stream.type_, &oid, None, None, 0) == 0).then_some(oid)
    }

    fn begin_transaction(&'static self, _flags: u32) -> Option<Rc<dyn OdbTransaction>> {
        error!("in-memory source does not support transactions");
        None
    }

    fn fsck(&'static self, _opts: &mut FsckOptions<'_>) -> i32 {
        0
    }
}
