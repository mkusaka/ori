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
}

// Validate each argument immediately, but --no-filter can still clear a valid traversal filter.
pub(super) enum Choice {
    Object(Filter),
    Traversal(&'static str),
}

impl Choice {
    pub(super) fn parse(value: &[u8]) -> Result<Self> {
        if value.starts_with(b"combine:") {
            crate::rev_list::each_filter(value, |part| Self::single(part).map(drop))?;
            return Ok(Self::Traversal("combine"));
        }
        Self::single(value)
    }

    fn single(value: &[u8]) -> Result<Self> {
        if value == b"auto" {
            return Err(Error::invalid("'auto' filter not supported by this command"));
        }
        if value == b"blob:none" {
            return Ok(Self::Object(Filter::BlobLimit(0)));
        }
        if let Some(kind) = value.strip_prefix(b"object:type=") {
            let want = ObjectKind::from_name(kind).ok_or_else(|| {
                Error::invalid(format!(
                    "'{}' for 'object:type=<type>' is not a valid object type",
                    String::from_utf8_lossy(kind)
                ))
            })?;
            return Ok(Self::Object(Filter::Type(want)));
        }
        if value.starts_with(b"sparse:path=") {
            return Err(Error::invalid("sparse:path filters support has been dropped"));
        }
        if let Some(raw) = value.strip_prefix(b"blob:limit=")
            && let Some(limit) = size(raw)
        {
            return Ok(Self::Object(Filter::BlobLimit(limit)));
        }
        if let Some(depth) = value.strip_prefix(b"tree:") {
            size(depth).ok_or_else(|| Error::invalid("expected 'tree:<depth>'"))?;
            return Ok(Self::Traversal("tree"));
        }
        if value.starts_with(b"sparse:oid=") {
            return Ok(Self::Traversal("sparse:oid"));
        }
        Err(Error::invalid(format!("invalid filter-spec '{}'", String::from_utf8_lossy(value))))
    }
}

fn size(raw: &[u8]) -> Option<u64> {
    let (digits, unit) = match raw {
        [n @ .., b'k' | b'K'] => (n, 1024),
        [n @ .., b'm' | b'M'] => (n, 1024 * 1024),
        [n @ .., b'g' | b'G'] => (n, 1024 * 1024 * 1024),
        _ => (raw, 1),
    };
    let text = std::str::from_utf8(digits).ok()?.trim_ascii_start();
    let unsigned = text.strip_prefix('+').unwrap_or(text);
    let (n, radix) = if let Some(hex) = unsigned.strip_prefix("0x").or_else(|| unsigned.strip_prefix("0X")) {
        (hex, 16)
    } else if unsigned.starts_with('0') {
        (unsigned, 8)
    } else {
        (unsigned, 10)
    };
    if n.starts_with('+') {
        return None;
    }
    u64::from_str_radix(n, radix).ok()?.checked_mul(unit)
}
