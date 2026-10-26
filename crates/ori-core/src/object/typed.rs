//! Structured Git commit, tree, and annotated-tag objects.

use crate::hash::HashKind;
use crate::ident::{Identity, parse_identity};
use crate::object::{GitObject, ObjectKind};
use crate::{ObjectId, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    /// Git's permission bits, including the object class bits.
    pub mode: u32,
    pub name: Vec<u8>,
    pub oid: ObjectId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tree {
    pub entries: Vec<TreeEntry>,
}

impl Tree {
    pub fn find_entry(data: &[u8], hash: HashKind, name: &[u8]) -> Result<Option<(u32, ObjectId)>> {
        let mut offset = 0;
        while offset < data.len() {
            let mode_end = data[offset..]
                .iter()
                .position(|byte| *byte == b' ')
                .map(|n| offset + n)
                .ok_or("malformed tree entry: missing mode separator")?;
            let mode_text = std::str::from_utf8(&data[offset..mode_end])
                .map_err(|_| "malformed tree entry mode")?;
            if mode_text.is_empty() || !mode_text.bytes().all(|byte| (b'0'..=b'7').contains(&byte))
            {
                return Err("malformed tree entry mode".into());
            }
            let mode =
                u32::from_str_radix(mode_text, 8).map_err(|_| "malformed tree entry mode")?;
            let name_start = mode_end + 1;
            let name_end = data[name_start..]
                .iter()
                .position(|byte| *byte == 0)
                .map(|n| name_start + n)
                .ok_or("malformed tree entry: missing name terminator")?;
            if name_end == name_start {
                return Err("empty filename in tree entry".into());
            }
            let oid_start = name_end + 1;
            let oid_end = oid_start
                .checked_add(hash.size())
                .ok_or("tree object id overflow")?;
            let oid_bytes = data
                .get(oid_start..oid_end)
                .ok_or("truncated tree object id")?;
            if &data[name_start..name_end] == name {
                return Ok(Some((mode, ObjectId::from_bytes(hash, oid_bytes)?)));
            }
            offset = oid_end;
        }
        Ok(None)
    }

    pub fn parse(data: &[u8], hash: HashKind) -> Result<Self> {
        let mut entries = Vec::new();
        let mut offset = 0;
        while offset < data.len() {
            let mode_end = data[offset..]
                .iter()
                .position(|byte| *byte == b' ')
                .map(|n| offset + n)
                .ok_or("malformed tree entry: missing mode separator")?;
            let mode_text = std::str::from_utf8(&data[offset..mode_end])
                .map_err(|_| "malformed tree entry mode")?;
            if mode_text.is_empty() || !mode_text.bytes().all(|byte| (b'0'..=b'7').contains(&byte))
            {
                return Err("malformed tree entry mode".into());
            }
            let mode =
                u32::from_str_radix(mode_text, 8).map_err(|_| "malformed tree entry mode")?;
            let name_start = mode_end + 1;
            let name_end = data[name_start..]
                .iter()
                .position(|byte| *byte == 0)
                .map(|n| name_start + n)
                .ok_or("malformed tree entry: missing name terminator")?;
            if name_end == name_start {
                return Err("empty filename in tree entry".into());
            }
            let oid_start = name_end + 1;
            let oid_end = oid_start
                .checked_add(hash.size())
                .ok_or("tree object id overflow")?;
            let oid = ObjectId::from_bytes(
                hash,
                data.get(oid_start..oid_end)
                    .ok_or("truncated tree object id")?,
            )?;
            entries.push(TreeEntry {
                mode,
                name: data[name_start..name_end].to_vec(),
                oid,
            });
            offset = oid_end;
        }
        Ok(Self { entries })
    }

    /// Serialize entries in Git's tree order (directories sort as if their
    /// names had a trailing slash).
    pub fn serialize(&self, hash: HashKind) -> Result<Vec<u8>> {
        if self.entries.iter().any(|entry| entry.oid.kind() != hash) {
            return Err("tree entry object id hash kind mismatch".into());
        }
        let mut entries: Vec<&TreeEntry> = self.entries.iter().collect();
        entries.sort_by(|left, right| tree_name_cmp(left, right));
        let mut output = Vec::new();
        for entry in entries {
            output.extend_from_slice(format!("{:o}", entry.mode).as_bytes());
            output.push(b' ');
            output.extend_from_slice(&entry.name);
            output.push(0);
            output.extend_from_slice(entry.oid.as_bytes());
        }
        Ok(output)
    }

    pub fn into_object(self, hash: HashKind) -> Result<GitObject> {
        Ok(GitObject {
            kind: ObjectKind::Tree,
            data: self.serialize(hash)?,
        })
    }
}

fn tree_name_cmp(left: &TreeEntry, right: &TreeEntry) -> std::cmp::Ordering {
    let left_tree = left.mode & 0o170000 == 0o040000;
    let right_tree = right.mode & 0o170000 == 0o040000;
    let left_name = &left.name;
    let right_name = &right.name;
    for index in 0..=left_name.len().min(right_name.len()) {
        let a = left_name
            .get(index)
            .copied()
            .unwrap_or(if left_tree { b'/' } else { 0 });
        let b = right_name
            .get(index)
            .copied()
            .unwrap_or(if right_tree { b'/' } else { 0 });
        match a.cmp(&b) {
            std::cmp::Ordering::Equal => {}
            other => return other,
        }
    }
    left_name.len().cmp(&right_name.len())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub tree: ObjectId,
    pub parents: Vec<ObjectId>,
    pub author: Identity,
    pub committer: Identity,
    /// Additional headers, preserving their raw lines and continuation lines.
    pub extra_headers: Vec<Vec<u8>>,
    pub message: Vec<u8>,
}

impl Commit {
    pub fn parse(data: &[u8], hash: HashKind) -> Result<Self> {
        let separator = data
            .windows(2)
            .position(|window| window == b"\n\n")
            .ok_or("malformed commit: missing header/message separator")?;
        let header_lines: Vec<&[u8]> = data[..separator].split(|byte| *byte == b'\n').collect();
        let tree_line = header_lines
            .first()
            .and_then(|line| line.strip_prefix(b"tree "))
            .ok_or("malformed commit: missing tree")?;
        let tree = parse_oid(tree_line, hash)?;
        let mut parents = Vec::new();
        let mut author = None;
        let mut committer = None;
        let mut extra_headers = Vec::new();
        for line in header_lines.iter().skip(1) {
            if line.starts_with(b"parent ") {
                parents.push(parse_oid(&line[7..], hash)?);
            } else if let Some(value) = line.strip_prefix(b"author ") {
                author = Some(parse_identity(value)?);
            } else if let Some(value) = line.strip_prefix(b"committer ") {
                committer = Some(parse_identity(value)?);
            } else {
                extra_headers.push(line.to_vec());
            }
        }
        Ok(Self {
            tree,
            parents,
            author: author.ok_or("malformed commit: missing author")?,
            committer: committer.ok_or("malformed commit: missing committer")?,
            extra_headers,
            message: data[separator + 2..].to_vec(),
        })
    }

    pub fn serialize(&self, hash: HashKind) -> Result<Vec<u8>> {
        if self.tree.kind() != hash || self.parents.iter().any(|parent| parent.kind() != hash) {
            return Err("commit object id hash kind mismatch".into());
        }
        let mut output = Vec::new();
        output.extend_from_slice(b"tree ");
        output.extend_from_slice(self.tree.to_hex().as_bytes());
        output.push(b'\n');
        for parent in &self.parents {
            output.extend_from_slice(b"parent ");
            output.extend_from_slice(parent.to_hex().as_bytes());
            output.push(b'\n');
        }
        output.extend_from_slice(b"author ");
        output.extend_from_slice(&self.author.to_bytes());
        output.extend_from_slice(b"\ncommitter ");
        output.extend_from_slice(&self.committer.to_bytes());
        output.push(b'\n');
        for header in &self.extra_headers {
            output.extend_from_slice(header);
            output.push(b'\n');
        }
        output.push(b'\n');
        output.extend_from_slice(&self.message);
        Ok(output)
    }

    pub fn into_object(self, hash: HashKind) -> Result<GitObject> {
        Ok(GitObject {
            kind: ObjectKind::Commit,
            data: self.serialize(hash)?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag {
    pub object: ObjectId,
    pub target_type: ObjectKind,
    pub name: Vec<u8>,
    pub tagger: Option<Identity>,
    pub extra_headers: Vec<Vec<u8>>,
    pub message: Vec<u8>,
}

impl Tag {
    pub fn parse(data: &[u8], hash: HashKind) -> Result<Self> {
        let separator = data
            .windows(2)
            .position(|window| window == b"\n\n")
            .ok_or("malformed tag: missing header/message separator")?;
        let mut object = None;
        let mut target_type = None;
        let mut name = None;
        let mut tagger = None;
        let mut extra_headers = Vec::new();
        for line in data[..separator].split(|byte| *byte == b'\n') {
            if let Some(value) = line.strip_prefix(b"object ") {
                object = Some(parse_oid(value, hash)?);
            } else if let Some(value) = line.strip_prefix(b"type ") {
                target_type = Some(ObjectKind::parse(value)?);
            } else if let Some(value) = line.strip_prefix(b"tag ") {
                name = Some(value.to_vec());
            } else if let Some(value) = line.strip_prefix(b"tagger ") {
                tagger = Some(parse_identity(value)?);
            } else {
                extra_headers.push(line.to_vec());
            }
        }
        Ok(Self {
            object: object.ok_or("malformed tag: missing object")?,
            target_type: target_type.ok_or("malformed tag: missing type")?,
            name: name.ok_or("malformed tag: missing tag name")?,
            tagger,
            extra_headers,
            message: data[separator + 2..].to_vec(),
        })
    }

    pub fn serialize(&self, hash: HashKind) -> Result<Vec<u8>> {
        if self.object.kind() != hash {
            return Err("tag object id hash kind mismatch".into());
        }
        let mut output = Vec::new();
        output.extend_from_slice(b"object ");
        output.extend_from_slice(self.object.to_hex().as_bytes());
        output.extend_from_slice(b"\ntype ");
        output.extend_from_slice(self.target_type.as_str().as_bytes());
        output.extend_from_slice(b"\ntag ");
        output.extend_from_slice(&self.name);
        output.push(b'\n');
        if let Some(tagger) = &self.tagger {
            output.extend_from_slice(b"tagger ");
            output.extend_from_slice(&tagger.to_bytes());
            output.push(b'\n');
        }
        for header in &self.extra_headers {
            output.extend_from_slice(header);
            output.push(b'\n');
        }
        output.push(b'\n');
        output.extend_from_slice(&self.message);
        Ok(output)
    }

    pub fn into_object(self, hash: HashKind) -> Result<GitObject> {
        Ok(GitObject {
            kind: ObjectKind::Tag,
            data: self.serialize(hash)?,
        })
    }
}

fn parse_oid(bytes: &[u8], hash: HashKind) -> Result<ObjectId> {
    let text = std::str::from_utf8(bytes).map_err(|_| "invalid object id")?;
    ObjectId::from_hex(hash, text)
}

/// Parse an object using its Git type and expose the typed forms when possible.
pub fn parse_object(object: &GitObject, hash: HashKind) -> Result<ParsedObject> {
    match object.kind {
        ObjectKind::Blob => Ok(ParsedObject::Blob(object.data.clone())),
        ObjectKind::Tree => Ok(ParsedObject::Tree(Tree::parse(&object.data, hash)?)),
        ObjectKind::Commit => Ok(ParsedObject::Commit(Commit::parse(&object.data, hash)?)),
        ObjectKind::Tag => Ok(ParsedObject::Tag(Tag::parse(&object.data, hash)?)),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedObject {
    Blob(Vec<u8>),
    Tree(Tree),
    Commit(Commit),
    Tag(Tag),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::date::Date;

    fn identity() -> Identity {
        Identity::new(
            b"A U Thor".to_vec(),
            b"a@example.com".to_vec(),
            Date::new(1_112_911_993, -420),
        )
    }

    #[test]
    fn tree_parse_and_serialize_round_trip() {
        let oid =
            ObjectId::from_hex(HashKind::Sha1, "ce013625030ba8dba906f756967f9e9ca394464a").unwrap();
        let tree = Tree {
            entries: vec![TreeEntry {
                mode: 0o100644,
                name: b"file".to_vec(),
                oid,
            }],
        };
        let bytes = tree.serialize(HashKind::Sha1).unwrap();
        assert_eq!(Tree::parse(&bytes, HashKind::Sha1).unwrap(), tree);
        assert_eq!(
            Tree::find_entry(&bytes, HashKind::Sha1, b"file").unwrap(),
            Some((0o100644, oid))
        );
        assert_eq!(
            Tree::find_entry(&bytes, HashKind::Sha1, b"missing").unwrap(),
            None
        );
    }

    #[test]
    fn commit_parse_and_serialize_round_trip() {
        let tree = ObjectId::null(HashKind::Sha1);
        let commit = Commit {
            tree,
            parents: vec![],
            author: identity(),
            committer: identity(),
            extra_headers: vec![],
            message: b"subject\n".to_vec(),
        };
        let bytes = commit.serialize(HashKind::Sha1).unwrap();
        assert_eq!(Commit::parse(&bytes, HashKind::Sha1).unwrap(), commit);
    }

    #[test]
    fn tag_parse_and_serialize_round_trip() {
        let tag = Tag {
            object: ObjectId::null(HashKind::Sha1),
            target_type: ObjectKind::Commit,
            name: b"v1".to_vec(),
            tagger: Some(identity()),
            extra_headers: vec![],
            message: b"release\n".to_vec(),
        };
        let bytes = tag.serialize(HashKind::Sha1).unwrap();
        assert_eq!(Tag::parse(&bytes, HashKind::Sha1).unwrap(), tag);
    }
}
