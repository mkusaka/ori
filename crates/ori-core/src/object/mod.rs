pub mod typed;

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;

use crate::ObjectId;
use crate::Result;
use crate::fsync::{self, Component as FsyncComponent, Policy as FsyncPolicy};
use crate::hash::{HashKind, hex_encode};

/// Provisional protective limit for the initial implementation, not a Git format limit.
pub const MAX_OBJECT_SIZE: usize = 256 * 1024 * 1024;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    Blob,
    Tree,
    Commit,
    Tag,
}

impl ObjectKind {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        match bytes {
            b"blob" => Ok(Self::Blob),
            b"tree" => Ok(Self::Tree),
            b"commit" => Ok(Self::Commit),
            b"tag" => Ok(Self::Tag),
            _ => Err("unsupported Git object type".into()),
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blob => "blob",
            Self::Tree => "tree",
            Self::Commit => "commit",
            Self::Tag => "tag",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObjectInfo {
    pub kind: ObjectKind,
    pub size: usize,
}

#[derive(Clone)]
pub struct GitObject {
    pub kind: ObjectKind,
    pub data: Vec<u8>,
}

impl GitObject {
    pub fn encoded(&self) -> Vec<u8> {
        let mut data = format!("{} {}\0", self.kind.as_str(), self.data.len()).into_bytes();
        data.extend_from_slice(&self.data);
        data
    }
    pub fn oid(&self, hash: HashKind) -> ObjectId {
        ObjectId::from_bytes(hash, &hash.digest(&self.encoded()))
            .expect("hash output has the selected hash kind's length")
    }

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let nul = bytes
            .iter()
            .position(|b| *b == 0)
            .ok_or("missing Git object header terminator")?;
        let head = &bytes[..nul];
        let space = head
            .iter()
            .position(|b| *b == b' ')
            .ok_or("invalid Git object header")?;
        let kind = ObjectKind::parse(&head[..space])?;
        let size_str =
            std::str::from_utf8(&head[space + 1..]).map_err(|_| "invalid object size")?;
        if size_str.is_empty() || !size_str.bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid Git object size".into());
        }
        let size: usize = size_str.parse().map_err(|_| "object size overflow")?;
        let data = &bytes[nul + 1..];
        if size != data.len() || size > MAX_OBJECT_SIZE {
            return Err("Git object length mismatch or exceeds safety limit".into());
        }
        Ok(Self {
            kind,
            data: data.to_vec(),
        })
    }

    pub fn pretty_bytes(&self, hash: HashKind) -> Result<Vec<u8>> {
        if self.kind != ObjectKind::Tree {
            return Ok(self.data.clone());
        }
        let mut output = Vec::new();
        let mut pos = 0;
        while pos < self.data.len() {
            let mode_end = self.data[pos..]
                .iter()
                .position(|&b| b == b' ')
                .ok_or("truncated tree mode")?
                + pos;
            let name_end = self.data[mode_end + 1..]
                .iter()
                .position(|&b| b == 0)
                .ok_or("truncated tree entry name")?
                + mode_end
                + 1;
            let id_end = name_end + 1 + hash.size();
            let oid = self
                .data
                .get(name_end + 1..id_end)
                .ok_or("truncated tree entry object id")?;
            let mode = &self.data[pos..mode_end];
            let name = &self.data[mode_end + 1..name_end];
            let is_tree = mode == b"40000" || mode == b"040000";
            let is_commit = mode == b"160000";
            let kind = if is_tree {
                "tree"
            } else if is_commit {
                "commit"
            } else {
                "blob"
            };
            let mode_text = std::str::from_utf8(mode).map_err(|_| "bad tree mode")?;
            let mode_value = u32::from_str_radix(mode_text, 8).map_err(|_| "bad tree mode")?;
            let octal_mode = format!("{:06o}", mode_value);
            output.extend_from_slice(octal_mode.as_bytes());
            output.extend_from_slice(format!(" {} {}\t", kind, hex_encode(oid)).as_bytes());
            quote_tree_name(name, &mut output);
            output.push(b'\n');
            pos = id_end;
        }
        Ok(output)
    }
}

// Basic Git core.quotePath-compatible C quoting for tree names.
// Handles normal printable ASCII plus controls; UTF-8/locale nuances remain out of scope.
fn quote_tree_name(name: &[u8], output: &mut Vec<u8>) {
    let needs_quote = name
        .iter()
        .any(|&b| b == b'"' || b == b'\\' || !(0x20..0x7f).contains(&b));
    if needs_quote {
        output.push(b'"');
    }
    for &b in name {
        match b {
            b'"' => output.extend_from_slice(b"\\\""),
            b'\\' => output.extend_from_slice(b"\\\\"),
            b'\n' => output.extend_from_slice(b"\\n"),
            b'\r' => output.extend_from_slice(b"\\r"),
            b'\t' => output.extend_from_slice(b"\\t"),
            0x07 => output.extend_from_slice(b"\\a"),
            0x08 => output.extend_from_slice(b"\\b"),
            0x0b => output.extend_from_slice(b"\\v"),
            0x0c => output.extend_from_slice(b"\\f"),
            b if !(0x20..0x7f).contains(&b) => {
                output.extend_from_slice(format!("\\{:03o}", b).as_bytes())
            }
            b => output.push(b),
        }
    }
    if needs_quote {
        output.push(b'"');
    }
}

pub fn read_zlib_limited(bytes: &[u8]) -> Result<Vec<u8>> {
    read_zlib_stream_limited(bytes)
}

pub fn read_zlib_stream_limited<R: Read>(reader: R) -> Result<Vec<u8>> {
    let decoder = ZlibDecoder::new(reader);
    let mut data = Vec::new();
    decoder
        .take(MAX_OBJECT_SIZE as u64 + 1024)
        .read_to_end(&mut data)
        .map_err(|e| format!("zlib decompression failed: {e}"))?;
    if data.len() >= MAX_OBJECT_SIZE + 1024 {
        return Err("object is larger than this implementation's safety limit".into());
    }
    Ok(data)
}

pub fn read_loose_info(path: &Path) -> Result<ObjectInfo> {
    let file = File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut decoder = ZlibDecoder::new(file);
    let mut header = Vec::with_capacity(32);
    loop {
        let mut byte = [0];
        decoder
            .read_exact(&mut byte)
            .map_err(|error| format!("{}: zlib decompression failed: {error}", path.display()))?;
        if byte[0] == 0 {
            break;
        }
        if header.len() >= 64 {
            return Err("loose object header is too long".into());
        }
        header.push(byte[0]);
    }
    let separator = header
        .iter()
        .position(|byte| *byte == b' ')
        .ok_or("invalid Git object header")?;
    let kind = ObjectKind::parse(&header[..separator])?;
    let size_text =
        std::str::from_utf8(&header[separator + 1..]).map_err(|_| "invalid object size")?;
    if size_text.is_empty() || !size_text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("invalid object size".into());
    }
    let size = size_text
        .parse::<usize>()
        .map_err(|_| "object size overflow")?;
    if size > MAX_OBJECT_SIZE {
        return Err("Git object exceeds safety limit".into());
    }
    Ok(ObjectInfo { kind, size })
}

pub fn read_loose(path: &Path, expected_oid: &ObjectId, hash: HashKind) -> Result<GitObject> {
    let compressed = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let decoded = read_zlib_limited(&compressed)?;
    let object = GitObject::parse(&decoded)?;
    if object.oid(hash) != *expected_oid {
        return Err(format!("corrupt loose object {expected_oid}").into());
    }
    Ok(object)
}

pub fn write_loose(objects_dir: &Path, object: &GitObject, hash: HashKind) -> Result<ObjectId> {
    let policy = FsyncPolicy::load_validated(None)?;
    write_loose_with_policy(objects_dir, object, hash, &policy)
}

pub(crate) fn write_loose_with_policy(
    objects_dir: &Path,
    object: &GitObject,
    hash: HashKind,
    policy: &FsyncPolicy,
) -> Result<ObjectId> {
    if object.data.len() > MAX_OBJECT_SIZE {
        return Err("object is larger than this implementation's safety limit".into());
    }
    let bytes = object.encoded();
    let oid = ObjectId::from_bytes(hash, &hash.digest(&bytes))?;
    let hex = oid.to_hex();
    let folder = objects_dir.join(&hex[..2]);
    let target = folder.join(&hex[2..]);
    if target.exists() {
        // Existing content is not overwritten. Validation is performed on read.
        return Ok(oid);
    }
    fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = folder.join(format!("tmp_ori_{}_{}", std::process::id(), counter));
    let result = (|| -> Result<()> {
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| format!("temporary object file: {e}"))?;
        let mut compressor = ZlibEncoder::new(file, Compression::default());
        compressor.write_all(&bytes).map_err(|e| e.to_string())?;
        let file = compressor.finish().map_err(|e| e.to_string())?;
        // Git's default loose object permission is read-only (0444). A separate
        // sharedRepository permission policy will be required later.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o444))
                .map_err(|e| e.to_string())?;
        }
        fsync::sync(&file, FsyncComponent::LooseObject, policy)?;
        // Link, rather than rename, never replaces a concurrently-written object.
        match fs::hard_link(&tmp, &target) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(format!("install object: {e}").into()),
        }
    })();
    let _ = fs::remove_file(&tmp);
    result?;
    Ok(oid)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blob_round_trip() {
        let obj = GitObject {
            kind: ObjectKind::Blob,
            data: b"hello\n".to_vec(),
        };
        assert_eq!(GitObject::parse(&obj.encoded()).unwrap().data, b"hello\n");
        assert_eq!(
            obj.oid(HashKind::Sha1).to_hex(),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
    }
}
