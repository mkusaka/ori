//! The part of the object database that stores the actual objects. Ported from
//! odb/source.c and odb/source.h.

use super::source_files::OdbSourceFiles;
use super::source_loose::OdbSourceLoose;
use super::source_packed::OdbSourcePacked;
use super::streaming::OdbStream;
use super::transaction::OdbTransaction;
use super::{
    ForEachObjectCb, ForEachObjectOptions, FsckOptions, GeneratePackOptions, ObjectInfo, Odb, OptimizeOptions,
    PackGenerator, ReadError, SourcePath,
};
use crate::hash::ObjectId;
use crate::object::ObjectType;
use crate::repository::ObjectStorageFormat;
use std::rc::Rc;

/// What every source has; `struct odb_source`.
pub struct SourceBase {
    pub odb: &'static Odb,
    path: SourcePath,
}

impl SourceBase {
    pub fn new(odb: &'static Odb, path: &[u8]) -> SourceBase {
        SourceBase { odb, path: SourcePath::new(path) }
    }

    /// If this is a relative path, it is relative to the current directory.
    pub fn path(&self) -> &'static [u8] {
        self.path.get()
    }

    /// Keeps a relative path valid when the current directory changes.
    pub fn track_path(&'static self) {
        self.path.track();
    }
}

/// Sources live until exit. Functions returning `i32` return 0 on success and a
/// negative value after reporting an error.
pub trait OdbSource {
    fn base(&self) -> &SourceBase;

    /// `odb_source_type_to_name()`
    fn type_name(&self) -> &'static str;

    fn as_files(&'static self) -> Option<&'static OdbSourceFiles> {
        None
    }

    fn as_loose(&'static self) -> Option<&'static OdbSourceLoose> {
        None
    }

    fn as_packed(&'static self) -> Option<&'static OdbSourcePacked> {
        None
    }

    /// Closes files. The source stays usable and reopens them when needed.
    fn close(&'static self);

    /// Creates the directories and files that the source needs, listing the
    /// given alternates.
    fn create_on_disk(&'static self, _alternates: &[Vec<u8>]) -> i32 {
        0
    }

    fn prepare(&'static self, flags: u32);

    /// Only `OBJECT_INFO_QUICK` needs to be handled: caches may be used without
    /// verifying them. A failure other than a missing object is described in
    /// `errmsg`.
    fn read_object_info(
        &'static self,
        oid: &ObjectId,
        oi: Option<&mut ObjectInfo>,
        flags: u32,
        errmsg: Option<&mut Vec<u8>>,
    ) -> Result<(), ReadError>;

    fn read_object_stream(&'static self, oid: &ObjectId) -> Option<OdbStream>;

    /// May yield the same object more than once.
    fn for_each_object(
        &'static self,
        request: Option<&ObjectInfo>,
        cb: &mut ForEachObjectCb<'_>,
        opts: &ForEachObjectOptions<'_>,
    ) -> i32;

    /// May count an object more than once.
    fn count_objects(&'static self, flags: u32) -> Option<u64>;

    /// How many digits, but at least `min_len`, make the name unique.
    fn find_abbrev_len(&'static self, oid: &ObjectId, min_len: u32) -> Option<u32>;

    /// Updates the time of an object so that it does not get pruned. False if
    /// it does not exist.
    fn freshen_object(&'static self, oid: &ObjectId, mtime: Option<i64>) -> bool;

    fn write_object(
        &'static self,
        buf: &[u8],
        ty: ObjectType,
        oid: &ObjectId,
        compat_oid: Option<&ObjectId>,
        mtime: Option<i64>,
        flags: u32,
    ) -> i32;

    fn write_object_stream(&'static self, stream: &mut OdbStream) -> Option<ObjectId>;

    fn begin_transaction(&'static self, flags: u32) -> Option<Rc<dyn OdbTransaction>>;

    fn optimize(&'static self, _opts: &OptimizeOptions) -> i32 {
        BUG!("source '{}' cannot be optimized", self.type_name())
    }

    fn optimize_required(&'static self, _opts: &OptimizeOptions) -> bool {
        BUG!("source '{}' cannot be optimized", self.type_name())
    }

    fn generate_pack(&'static self, _opts: &GeneratePackOptions) -> Option<PackGenerator> {
        error!("primary object source does not support generating packfiles");
        None
    }

    fn fsck(&'static self, opts: &mut FsckOptions<'_>) -> i32;
}

impl dyn OdbSource {
    /// `odb_source_files_downcast()`
    pub fn files(&'static self) -> &'static OdbSourceFiles {
        self.as_files()
            .unwrap_or_else(|| BUG!("trying to downcast source of type '{}' to '{}'", self.type_name(), "files"))
    }
}

/// `odb_source_new()`
pub fn odb_source_new(
    odb: &'static Odb,
    format: ObjectStorageFormat,
    payload: Option<&[u8]>,
    flags: u32,
) -> &'static dyn OdbSource {
    match format {
        ObjectStorageFormat::Files => OdbSourceFiles::new(odb, payload, flags),
        ObjectStorageFormat::Unknown => BUG!("unknown object storage format"),
    }
}
