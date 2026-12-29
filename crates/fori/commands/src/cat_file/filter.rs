//! Per-object selection, unlike traversal filters in rev-list. A blob with
//! size exactly equal to the limit is excluded (Git builtin/cat-file.c).
use fori_core::{Error, ObjectKind, Result};

#[derive(Clone, Copy)]
pub(crate) enum Filter {
    BlobLimit(u64),
    Type(ObjectKind),
}

impl Filter {
    pub(crate) fn excludes(&self, kind: ObjectKind, size: u64) -> bool {
        match self {
            Self::BlobLimit(limit) => kind == ObjectKind::Blob && size >= *limit,
            Self::Type(want) => kind != *want,
        }
    }

    pub(crate) fn parse(value: &[u8]) -> Result<Option<Self>> {
        if value == b"blob:none" {
            return Ok(Some(Self::BlobLimit(0)));
        }
        if let Some(kind) = value.strip_prefix(b"object:type=") {
            let want = ObjectKind::from_name(kind).ok_or_else(|| {
                Error::invalid(format!(
                    "'{}' for 'object:type=<type>' is not a valid object type",
                    String::from_utf8_lossy(kind)
                ))
            })?;
            return Ok(Some(Self::Type(want)));
        }
        if value.starts_with(b"sparse:path=") {
            return Err(Error::invalid("sparse:path filters support has been dropped"));
        }
        if let Some(raw) = value.strip_prefix(b"blob:limit=")
            && let Some(limit) = size(raw)
        {
            return Ok(Some(Self::BlobLimit(limit)));
        }
        let unsupported = if value.strip_prefix(b"tree:").and_then(size).is_some() {
            "tree"
        } else if value.starts_with(b"sparse:oid=") {
            "sparse:oid"
        } else if value.starts_with(b"combine:") {
            return Err(Error::unsupported("combined cat-file filter"));
        } else {
            return Err(Error::invalid(format!("invalid filter-spec '{}'", String::from_utf8_lossy(value))));
        };
        eprintln!("usage: objects filter not supported: '{unsupported}'");
        Ok(None)
    }
}

fn size(raw: &[u8]) -> Option<u64> {
    let (digits, unit) = match raw {
        [n @ .., b'k' | b'K'] => (n, 1024),
        [n @ .., b'm' | b'M'] => (n, 1024 * 1024),
        [n @ .., b'g' | b'G'] => (n, 1024 * 1024 * 1024),
        _ => (raw, 1),
    };
    std::str::from_utf8(digits).ok()?.parse::<u64>().ok()?.checked_mul(unit)
}
