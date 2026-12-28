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
        let mut digits = [0; 20];
        let mut start = digits.len();
        let mut rest = size;
        loop {
            start -= 1;
            digits[start] = b'0' + (rest % 10) as u8;
            rest /= 10;
            if rest == 0 {
                break;
            }
        }
        let mut digest = H::Object::default();
        digest.update(kind.name().as_bytes());
        digest.update(b" ");
        digest.update(&digits[start..]);
        digest.update(b"\0");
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
    fn names_as_git_has_them() {
        let blob = |data| hash_object::<Sha1>(ObjectKind::Blob, data).unwrap().to_string();
        assert_eq!(blob(b""), "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
        assert_eq!(blob(b"hello world\n"), "3b18e512dba79e4c8300dd08aeb37f8e728b8dad");
        let tree = hash_object::<Sha256>(ObjectKind::Tree, b"").unwrap().to_string();
        assert_eq!(tree, "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321");
    }
}
