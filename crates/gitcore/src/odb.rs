//! The object database. Ported from odb.c; only its location so far.

use crate::hash::ObjectId;
use crate::object::ObjectType;
use crate::repository::{ObjectStorageFormat, Repository, leak};
use crate::usage::b;
use crate::wrapper::getenv;

impl ObjectStorageFormat {
    pub fn by_name(name: &[u8]) -> Option<ObjectStorageFormat> {
        (name == b"files").then_some(ObjectStorageFormat::Files)
    }

    pub fn name(self) -> &'static str {
        match self {
            ObjectStorageFormat::Unknown => "unknown",
            ObjectStorageFormat::Files => "files",
        }
    }

    /// Splits `<format>[://<payload>]`; the format is `Unknown` if there is
    /// no such format.
    pub fn by_uri(uri: &[u8]) -> (ObjectStorageFormat, Option<Vec<u8>>) {
        let (name, payload) = split_uri(uri);
        // Unlike for references, an empty payload counts as none.
        (Self::by_name(name).unwrap_or_default(), payload.filter(|p| !p.is_empty()).map(<[u8]>::to_vec))
    }
}

pub(crate) fn split_uri(uri: &[u8]) -> (&[u8], Option<&[u8]>) {
    match uri.windows(3).position(|w| w == b"://") {
        Some(i) => (&uri[..i], Some(&uri[i + 3..])),
        None => (uri, None),
    }
}

pub struct Odb {
    source_path: &'static [u8],
}

impl Odb {
    /// The directory of the primary source.
    pub fn source_path(&self) -> &'static [u8] {
        self.source_path
    }
}

pub fn odb_new(repo: &'static Repository, honor_env: bool) -> &'static Odb {
    let env = if honor_env { getenv("GIT_OBJECT_DIRECTORY") } else { None };
    let path = env.unwrap_or_else(|| xstrfmt!("{}/objects", b(repo.common_dir())));
    Box::leak(Box::new(Odb { source_path: leak(path) }))
}

pub fn read_object(_repo: &'static Repository, oid: &ObjectId) -> Option<(ObjectType, Vec<u8>)> {
    die!("not ported: reading the object {}", oid)
}

impl Repository {
    /// `odb_close()`: closes packs before another process may remove them.
    pub fn close_object_files(&self) {}
}
