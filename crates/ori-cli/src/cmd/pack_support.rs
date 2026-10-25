use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use ori_core::config::write_lockfile;
use ori_core::object::{GitObject, ObjectKind};
use ori_core::packfile::{PackIndex, PackInputObject, PackParser, PackWriteOptions, PackWriter};
use ori_core::repo::Repository;
use ori_core::{ObjectId, Result};

pub fn loose_ids(repo: &Repository) -> Result<BTreeSet<ObjectId>> {
    let mut ids = BTreeSet::new();
    let objects = repo.objects_dir();
    if !objects.is_dir() {
        return Ok(ids);
    }
    for entry in fs::read_dir(&objects).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let Some(prefix) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if prefix.len() != 2
            || !prefix.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !entry.path().is_dir()
        {
            continue;
        }
        for item in fs::read_dir(entry.path()).map_err(|error| error.to_string())? {
            let item = item.map_err(|error| error.to_string())?;
            let Some(suffix) = item.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let hex = format!("{prefix}{suffix}");
            if hex.len() == repo.hash.size() * 2
                && let Ok(oid) = ObjectId::from_hex(repo.hash, &hex)
            {
                ids.insert(oid);
            }
        }
    }
    Ok(ids)
}

pub fn validate_packs(repo: &Repository) -> Result<()> {
    let directory = repo.objects_dir().join("pack");
    if !directory.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(directory).map_err(|error| error.to_string())? {
        let index_path = entry.map_err(|error| error.to_string())?.path();
        if index_path
            .extension()
            .and_then(|extension| extension.to_str())
            != Some("idx")
        {
            continue;
        }
        let index_bytes = fs::read(&index_path).map_err(|error| error.to_string())?;
        let index = PackIndex::parse(&index_bytes, repo.hash)?;
        let pack_path = index_path.with_extension("pack");
        let bytes = fs::read(&pack_path).map_err(|error| error.to_string())?;
        let parsed = parse_pack(repo, &bytes)?;
        if !index_matches_pack(
            &index,
            &parsed,
            index_bytes.starts_with(b"\xfftOc"),
            repo.hash,
        )? {
            return Err(ori_core::Error::fatal(format!(
                "pack index does not match pack: {}",
                index_path.display()
            )));
        }
    }
    Ok(())
}

pub fn index_matches_pack(
    index: &PackIndex,
    pack: &ori_core::packfile::ParsedPack,
    check_crc: bool,
    hash: ori_core::hash::HashKind,
) -> Result<bool> {
    if index.pack_checksum() != pack.checksum || index.entries().len() != pack.objects.len() {
        return Ok(false);
    }
    let expected = PackIndex::from_pack(pack, hash)?;
    Ok(index
        .entries()
        .iter()
        .zip(expected.entries())
        .all(|(left, right)| {
            left.oid == right.oid
                && left.offset == right.offset
                && (!check_crc || left.crc32 == right.crc32)
        }))
}

pub fn ensure_ref_integrity(repo: &Repository) -> Result<()> {
    if std::env::var("GIT_REF_PARANOIA").is_ok_and(|value| value == "0") {
        return Ok(());
    }
    for directory in [repo.git_dir.join("refs"), repo.common_dir.join("refs")] {
        let mut pending = vec![directory];
        while let Some(path) = pending.pop() {
            let Ok(entries) = fs::read_dir(&path) else {
                continue;
            };
            for entry in entries {
                let entry = entry.map_err(|error| error.to_string())?;
                let path = entry.path();
                if entry
                    .file_type()
                    .map_err(|error| error.to_string())?
                    .is_dir()
                {
                    pending.push(path);
                    continue;
                }
                let relative = path
                    .strip_prefix(&repo.common_dir)
                    .or_else(|_| path.strip_prefix(&repo.git_dir))
                    .unwrap_or(&path);
                let name = relative
                    .to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/");
                if !name.ends_with(".lock") && !ori_core::refs::valid_refname(&name, false, false) {
                    return Err(ori_core::Error::fatal(format!("invalid refname: {name}")));
                }
            }
        }
    }
    Ok(())
}

pub fn write_pack_info(repo: &Repository) -> Result<()> {
    let directory = repo.objects_dir().join("pack");
    fs::create_dir_all(repo.objects_dir().join("info")).map_err(|error| error.to_string())?;
    let mut names = fs::read_dir(&directory)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| {
                    path.extension().and_then(|extension| extension.to_str()) == Some("pack")
                })
                .filter_map(|path| {
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    names.sort();
    let content = names
        .into_iter()
        .map(|name| format!("P {name}\n"))
        .collect::<String>();
    write_lockfile(&repo.objects_dir().join("info/packs"), content.as_bytes())?;
    Ok(())
}

pub fn packed_ids(repo: &Repository) -> Result<BTreeSet<ObjectId>> {
    let mut ids = BTreeSet::new();
    let directory = repo.objects_dir().join("pack");
    if !directory.is_dir() {
        return Ok(ids);
    }
    for entry in fs::read_dir(directory).map_err(|error| error.to_string())? {
        let path = entry.map_err(|error| error.to_string())?.path();
        if path.extension().and_then(|extension| extension.to_str()) == Some("idx") {
            let index = PackIndex::parse(
                &fs::read(path).map_err(|error| error.to_string())?,
                repo.hash,
            )?;
            ids.extend(index.entries().iter().map(|entry| entry.oid));
        }
    }
    Ok(ids)
}

pub fn collect_objects(
    repo: &Repository,
    roots: &[ObjectId],
    walk_commits: bool,
) -> Result<Vec<PackInputObject>> {
    let mut pending = VecDeque::from(roots.to_vec());
    let mut seen = BTreeSet::new();
    let mut result = Vec::new();
    while let Some(oid) = pending.pop_front() {
        if !seen.insert(oid) {
            continue;
        }
        let object = repo.read_object(&oid)?;
        if walk_commits {
            pending.extend(references(&object, repo.hash)?);
        }
        result.push(PackInputObject::new(object.kind, object.data));
    }
    Ok(result)
}

pub fn references(object: &GitObject, hash: ori_core::hash::HashKind) -> Result<Vec<ObjectId>> {
    let mut ids = Vec::new();
    match object.kind {
        ObjectKind::Blob => {}
        ObjectKind::Commit => {
            for line in object.data.split(|byte| *byte == b'\n') {
                if line.is_empty() {
                    break;
                }
                if let Some(value) = line
                    .strip_prefix(b"tree ")
                    .or_else(|| line.strip_prefix(b"parent "))
                {
                    ids.push(parse_oid(value, hash)?);
                }
            }
        }
        ObjectKind::Tag => {
            if let Some(line) = object
                .data
                .split(|byte| *byte == b'\n')
                .find(|line| line.starts_with(b"object "))
            {
                ids.push(parse_oid(&line[7..], hash)?);
            }
        }
        ObjectKind::Tree => {
            let mut position = 0;
            while position < object.data.len() {
                let space = object.data[position..]
                    .iter()
                    .position(|byte| *byte == b' ')
                    .ok_or("malformed tree object")?
                    + position;
                let nul = object.data[space + 1..]
                    .iter()
                    .position(|byte| *byte == 0)
                    .ok_or("malformed tree object")?
                    + space
                    + 1;
                let start = nul + 1;
                let end = start
                    .checked_add(hash.size())
                    .ok_or("malformed tree object")?;
                let mode = &object.data[position..space];
                let oid = ObjectId::from_bytes(
                    hash,
                    object.data.get(start..end).ok_or("truncated tree object")?,
                )?;
                // A gitlink points into a submodule object database and is not part of this pack.
                if mode != b"160000" {
                    ids.push(oid);
                }
                position = end;
            }
        }
    }
    Ok(ids)
}

fn parse_oid(bytes: &[u8], hash: ori_core::hash::HashKind) -> Result<ObjectId> {
    let text = std::str::from_utf8(bytes).map_err(|_| "invalid object id")?;
    ObjectId::from_hex(hash, text)
}

pub fn write_pack(
    repo: &Repository,
    objects: &[PackInputObject],
    options: PackWriteOptions,
) -> Result<Vec<u8>> {
    Ok(PackWriter::new(repo.hash, options).write(objects)?.bytes)
}

pub fn parse_pack(repo: &Repository, bytes: &[u8]) -> Result<ori_core::packfile::ParsedPack> {
    PackParser::new(repo.hash).parse(Cursor::new(bytes), |oid| match repo.read_object(oid) {
        Ok(object) => Ok(Some(ori_core::packfile::BaseObject {
            kind: object.kind,
            data: object.data,
        })),
        Err(_) => Ok(None),
    })
}

pub fn write_pack_pair(
    repo: &Repository,
    base: &Path,
    bytes: &[u8],
) -> Result<(ObjectId, PathBuf, PathBuf)> {
    write_pack_pair_version(repo, base, bytes, 2)
}

pub fn write_pack_pair_version(
    repo: &Repository,
    base: &Path,
    bytes: &[u8],
    index_version: u32,
) -> Result<(ObjectId, PathBuf, PathBuf)> {
    let pack = parse_pack(repo, bytes)?;
    let index = PackIndex::from_pack(&pack, repo.hash)?;
    let index_bytes = match index_version {
        1 => index.write_v1()?,
        2 => index.write_v2()?,
        _ => return Err(ori_core::Error::fatal("unsupported pack index version")),
    };
    let pack_path = base.with_extension("pack");
    let index_path = base.with_extension("idx");
    if let Some(parent) = pack_path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    write_lockfile(&pack_path, bytes)?;
    write_lockfile(&index_path, &index_bytes)?;
    Ok((pack.checksum, pack_path, index_path))
}
