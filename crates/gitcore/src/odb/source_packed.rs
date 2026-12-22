//! Packed objects. To be ported from odb/source-packed.c.
//!
//! Until then a repository with packs is refused.

use super::source::{OdbSource, SourceBase};
use super::streaming::OdbStream;
use super::transaction::OdbTransaction;
use super::{ForEachObjectCb, ForEachObjectOptions, FsckOptions, ObjectInfo, Odb, ReadError};
use crate::hash::ObjectId;
use crate::object::ObjectType;
use crate::usage::b;
use std::rc::Rc;

pub struct OdbSourcePacked {
    base: SourceBase,
    pub local: bool,
}

impl OdbSourcePacked {
    /// `odb_source_packed_new()`: `path` is the object directory.
    pub fn new(odb: &'static Odb, path: &[u8], local: bool) -> &'static OdbSourcePacked {
        let source: &'static OdbSourcePacked =
            Box::leak(Box::new(OdbSourcePacked { base: SourceBase::new(odb, path), local }));
        source.base.track_path();
        source
    }

    fn refuse_packs(&self) {
        let dir = xstrfmt!("{}/pack", b(self.base.path()));
        let entries = std::fs::read_dir(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&dir));
        if entries.is_ok_and(|mut e| e.any(|e| e.is_ok_and(|e| e.path().extension().is_some_and(|x| x == "pack")))) {
            die!("not ported: reading the packs in {}", b(&dir));
        }
    }
}

impl OdbSource for OdbSourcePacked {
    fn base(&self) -> &SourceBase {
        &self.base
    }

    fn type_name(&self) -> &'static str {
        "packed"
    }

    fn as_packed(&'static self) -> Option<&'static OdbSourcePacked> {
        Some(self)
    }

    fn close(&'static self) {}

    fn prepare(&'static self, _flags: u32) {}

    fn read_object_info(
        &'static self,
        _oid: &ObjectId,
        _oi: Option<&mut ObjectInfo>,
        _flags: u32,
        _errmsg: Option<&mut Vec<u8>>,
    ) -> Result<(), ReadError> {
        self.refuse_packs();
        Err(ReadError::NotFound)
    }

    fn read_object_stream(&'static self, _oid: &ObjectId) -> Option<OdbStream> {
        self.refuse_packs();
        None
    }

    fn for_each_object(
        &'static self,
        _request: Option<&ObjectInfo>,
        _cb: &mut ForEachObjectCb<'_>,
        _opts: &ForEachObjectOptions<'_>,
    ) -> i32 {
        self.refuse_packs();
        0
    }

    fn count_objects(&'static self, _flags: u32) -> Option<u64> {
        self.refuse_packs();
        Some(0)
    }

    fn find_abbrev_len(&'static self, _oid: &ObjectId, min_len: u32) -> Option<u32> {
        self.refuse_packs();
        Some(min_len)
    }

    fn freshen_object(&'static self, _oid: &ObjectId, _mtime: Option<i64>) -> bool {
        self.refuse_packs();
        false
    }

    fn write_object(
        &'static self,
        _buf: &[u8],
        _ty: ObjectType,
        _oid: &ObjectId,
        _compat_oid: Option<&ObjectId>,
        _mtime: Option<i64>,
        _flags: u32,
    ) -> i32 {
        error!("packed backend cannot write objects")
    }

    fn write_object_stream(&'static self, _stream: &mut OdbStream) -> Option<ObjectId> {
        error!("packed backend cannot write object streams");
        None
    }

    fn begin_transaction(&'static self, _flags: u32) -> Option<Rc<dyn OdbTransaction>> {
        error!("packed backend cannot begin transactions");
        None
    }

    fn fsck(&'static self, _opts: &mut FsckOptions<'_>) -> i32 {
        self.refuse_packs();
        0
    }
}
