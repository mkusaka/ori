//! Object kinds. Ported from object.c; parsed objects are not ported yet.

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum ObjectType {
    Commit = 1,
    Tree = 2,
    Blob = 3,
    Tag = 4,
}

impl ObjectType {
    /// `type_name()`.
    pub fn name(self) -> &'static str {
        match self {
            ObjectType::Commit => "commit",
            ObjectType::Tree => "tree",
            ObjectType::Blob => "blob",
            ObjectType::Tag => "tag",
        }
    }

    /// `type_from_string_gently()`.
    pub fn from_name(name: &[u8]) -> Option<ObjectType> {
        [ObjectType::Commit, ObjectType::Tree, ObjectType::Blob, ObjectType::Tag]
            .into_iter()
            .find(|t| t.name().as_bytes() == name)
    }
}
