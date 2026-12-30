use crate::{HashKind, Id, ObjectDigest, Result};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum ObjectKind {
    Commit,
    Tree,
    Blob,
    Tag,
}

impl ObjectKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Tree => "tree",
            Self::Blob => "blob",
            Self::Tag => "tag",
        }
    }

    /// Canonical loose-object prefix, including the NUL hashed before the body.
    pub fn header(self, mut size: u64, buf: &mut [u8; 32]) -> &[u8] {
        // At most 6 name bytes, a space, 20 decimal digits and a terminator.
        let mut start = buf.len() - 1;
        buf[start] = 0;
        loop {
            start -= 1;
            buf[start] = b'0' + (size % 10) as u8;
            size /= 10;
            if size == 0 {
                break;
            }
        }
        start -= 1;
        buf[start] = b' ';
        let name = self.name().as_bytes();
        buf[start - name.len()..start].copy_from_slice(name);
        &buf[start - name.len()..]
    }

    pub fn from_name(name: &[u8]) -> Option<Self> {
        match name {
            b"commit" => Some(Self::Commit),
            b"tree" => Some(Self::Tree),
            b"blob" => Some(Self::Blob),
            b"tag" => Some(Self::Tag),
            _ => None,
        }
    }
}

/// Computes the name of an object whose size is known, from its contents in parts.
#[derive(Clone)]
pub struct ObjectHasher<H: HashKind>(H::Object);

impl<H: HashKind> ObjectHasher<H> {
    pub fn new(kind: ObjectKind, size: u64) -> Self {
        let mut digest = H::Object::default();
        digest.update(kind.header(size, &mut [0; 32]));
        Self(digest)
    }

    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    pub fn finish(self) -> Result<Id<H>> {
        self.0.finish()
    }
}

pub fn hash_object<H: HashKind>(kind: ObjectKind, data: &[u8]) -> Result<Id<H>> {
    let mut hasher = ObjectHasher::new(kind, data.len() as u64);
    hasher.update(data);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Sha1, Sha256};

    #[test]
    fn canonical_header_matches_formatted_object_bytes() -> Result<()> {
        fn check<H: HashKind>() -> Result<()> {
            let mut buf = [0xff; 32];
            for kind in [ObjectKind::Commit, ObjectKind::Tree, ObjectKind::Blob, ObjectKind::Tag] {
                for size in [0, 1, 9, 10, 99, 100, 999, 1000, u32::MAX as u64, u64::MAX] {
                    let expected = format!("{} {size}\0", kind.name());
                    assert_eq!(kind.header(size, &mut buf), expected.as_bytes());
                }
                for len in 0..=128 {
                    let mut expected = H::Object::default();
                    let mut input = format!("{} {len}\0", kind.name()).into_bytes();
                    let body = &[0x9a; 128][..len];
                    input.extend_from_slice(body);
                    expected.update(&input);
                    let mut streamed = ObjectHasher::<H>::new(kind, len as u64);
                    for chunk in body.chunks(7) {
                        streamed.update(chunk);
                    }
                    let id = expected.finish()?;
                    assert_eq!(streamed.finish()?, id);
                    assert_eq!(hash_object::<H>(kind, body)?, id);
                }
            }
            Ok(())
        }
        check::<Sha1>()?;
        check::<Sha256>()
    }

    #[test]
    fn names_as_git_has_them() {
        let blob = |data| hash_object::<Sha1>(ObjectKind::Blob, data).unwrap().to_string();
        assert_eq!(blob(b""), "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
        assert_eq!(blob(b"hello world\n"), "3b18e512dba79e4c8300dd08aeb37f8e728b8dad");
        let tree = hash_object::<Sha256>(ObjectKind::Tree, b"").unwrap().to_string();
        assert_eq!(tree, "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321");
    }
}
