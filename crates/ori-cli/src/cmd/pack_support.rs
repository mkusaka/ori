use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use ori_core::config::{Config, is_true, write_lockfile};
use ori_core::object::typed::{Commit, Tree, parse_object};
use ori_core::object::{GitObject, ObjectKind};
use ori_core::packfile::bitmap::{BitmapIndex, BitmapRecord, EwahBitmap};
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

pub fn kept_pack_ids(repo: &Repository) -> Result<BTreeSet<ObjectId>> {
    let mut ids = BTreeSet::new();
    let directory = repo.objects_dir().join("pack");
    if !directory.is_dir() {
        return Ok(ids);
    }
    for entry in fs::read_dir(directory).map_err(|error| error.to_string())? {
        let keep_path = entry.map_err(|error| error.to_string())?.path();
        if keep_path
            .extension()
            .and_then(|extension| extension.to_str())
            != Some("keep")
        {
            continue;
        }
        let index_path = keep_path.with_extension("idx");
        let Ok(bytes) = fs::read(index_path) else {
            continue;
        };
        let index = PackIndex::parse(&bytes, repo.hash)?;
        ids.extend(index.entries().iter().map(|entry| entry.oid));
    }
    Ok(ids)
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

pub fn write_pack_bitmap(
    repo: &Repository,
    base: &Path,
    pack: &ori_core::packfile::ParsedPack,
) -> Result<()> {
    let mut objects: Vec<_> = pack.objects.iter().collect();
    objects.sort_by_key(|object| object.offset);
    let order = objects.iter().map(|object| object.oid).collect::<Vec<_>>();
    let bytes = bitmap_bytes_for_order(repo, pack.checksum, &order)?;
    write_lockfile(&base.with_extension("bitmap"), &bytes)?;
    let index = BitmapIndex::parse(&bytes, repo.hash)?;
    let commits = reachable_ref_commits(repo, &repo.enumerate_refs()?)?;
    trace_bitmap_selection(index.records.len(), commits.len())
}

pub fn bitmap_bytes_for_order(
    repo: &Repository,
    checksum: ObjectId,
    object_order: &[ObjectId],
) -> Result<Vec<u8>> {
    if object_order.len() > u32::MAX as usize {
        return Err("too many objects for bitmap index".into());
    }
    let positions: HashMap<_, _> = object_order
        .iter()
        .enumerate()
        .map(|(position, oid)| (*oid, position))
        .collect();
    let object_count = object_order.len();
    let mut typed_positions: [Vec<usize>; 4] = std::array::from_fn(|_| Vec::new());
    for (position, oid) in object_order.iter().enumerate() {
        let object = repo.read_object(oid)?;
        typed_positions[match object.kind {
            ObjectKind::Commit => 0,
            ObjectKind::Tree => 1,
            ObjectKind::Blob => 2,
            ObjectKind::Tag => 3,
        }]
        .push(position);
    }
    let type_bitmaps = typed_positions
        .into_iter()
        .map(|positions| EwahBitmap::from_positions(object_count, positions))
        .collect::<Result<Vec<_>>>()?
        .try_into()
        .map_err(|_| "invalid bitmap type index")?;

    let refs = repo.enumerate_refs()?;
    let config = Config::read_all(Some(repo))?;
    let mut preferred_patterns = Vec::new();
    for entry in config.get_all("pack.preferBitmapTips") {
        let Some(pattern) = entry.value.as_deref() else {
            eprintln!("error: missing value for 'pack.preferbitmaptips'");
            continue;
        };
        preferred_patterns.push(format!("{}/", pattern.trim_end_matches('/')));
    }
    let mut preferred_tips = HashSet::new();
    for (name, oid) in &refs {
        if preferred_patterns
            .iter()
            .any(|pattern| name.starts_with(pattern))
            && let Some(commit) = bitmap_commit_tip(repo, *oid)?
        {
            preferred_tips.insert(commit);
        }
    }
    let mut ref_tips = HashSet::new();
    for oid in refs.values() {
        ref_tips.extend(bitmap_commit_tip(repo, *oid)?);
    }
    let commits = reachable_ref_commits(repo, &refs)?;
    let mut selected_commits = commits.keys().copied().collect::<Vec<_>>();
    selected_commits.sort_by_key(|oid| positions.get(oid).copied().unwrap_or(usize::MAX));
    if selected_commits.len() > 100
        && let Some(skip) = selected_commits
            .iter()
            .position(|oid| !preferred_tips.contains(oid) && !ref_tips.contains(oid))
    {
        selected_commits.remove(skip);
    }
    let mut index_order = object_order.to_vec();
    index_order.sort_unstable();
    let mut records = Vec::new();
    let mut commit_objects = HashMap::new();
    let mut tree_objects = HashMap::new();
    for oid in &selected_commits {
        let Ok(position) = index_order.binary_search(oid) else {
            continue;
        };
        let objects = reachable_commit_objects(
            repo,
            *oid,
            &mut commit_objects,
            &mut tree_objects,
            &mut HashSet::new(),
        )?;
        let mut reachable_positions = Vec::with_capacity(objects.len());
        let mut closed = true;
        for object_oid in objects {
            if let Some(&position) = positions.get(&object_oid) {
                reachable_positions.push(position);
            } else {
                closed = false;
                break;
            }
        }
        if !closed {
            continue;
        }
        let bitmap = EwahBitmap::from_positions(object_count, reachable_positions)?;
        records.push((position, bitmap));
    }
    records.sort_by_key(|(position, _)| *position);
    let mut bitmap_records = Vec::with_capacity(records.len());
    let mut previous: Option<EwahBitmap> = None;
    for (position, bitmap) in records {
        let (compressed, xor_offset) = if let Some(previous_bitmap) = &previous {
            let delta = previous_bitmap.xor(&bitmap)?;
            if ewah_size(&delta)? < ewah_size(&bitmap)? {
                (delta, 1)
            } else {
                (bitmap.clone(), 0)
            }
        } else {
            (bitmap.clone(), 0)
        };
        bitmap_records.push(BitmapRecord {
            position: u32::try_from(position).map_err(|_| "bitmap position overflow")?,
            xor_offset,
            flags: 0,
            bitmap: compressed,
        });
        previous = Some(bitmap);
    }

    let write_hashes = config
        .value("pack.writeBitmapHashCache")
        .is_none_or(is_true);
    let write_lookup = config
        .value("pack.writeBitmapLookupTable")
        .is_some_and(is_true);
    let name_hashes = if write_hashes {
        Some(bitmap_name_hashes(repo, &refs, &index_order, &positions)?)
    } else {
        None
    };
    let bytes = BitmapIndex::write(
        repo.hash,
        checksum,
        object_count,
        &type_bitmaps,
        &bitmap_records,
        name_hashes.as_deref(),
        write_lookup,
    )?;
    if write_lookup {
        trace_bitmap_lookup_table()?;
    }
    Ok(bytes)
}

fn reachable_ref_commits(
    repo: &Repository,
    refs: &BTreeMap<String, ObjectId>,
) -> Result<BTreeMap<ObjectId, Commit>> {
    let mut commits = BTreeMap::new();
    for oid in refs.values() {
        if let Some(tip) = bitmap_commit_tip(repo, *oid)? {
            commits.extend(ori_core::revision::reachable_commits(repo, &[tip], false)?);
        }
    }
    Ok(commits)
}

pub(super) fn bitmap_commit_tip(repo: &Repository, mut oid: ObjectId) -> Result<Option<ObjectId>> {
    for _ in 0..64 {
        let object = repo.read_object(&oid)?;
        match object.kind {
            ObjectKind::Commit => return Ok(Some(oid)),
            ObjectKind::Tag => {
                let Some(target) = references(&object, repo.hash)?.into_iter().next() else {
                    return Err("malformed tag object".into());
                };
                oid = target;
            }
            ObjectKind::Tree | ObjectKind::Blob => return Ok(None),
        }
    }
    Err("tag chain too deep".into())
}

fn reachable_commit_objects(
    repo: &Repository,
    commit_oid: ObjectId,
    commits: &mut HashMap<ObjectId, HashSet<ObjectId>>,
    trees: &mut HashMap<ObjectId, HashSet<ObjectId>>,
    visiting: &mut HashSet<ObjectId>,
) -> Result<HashSet<ObjectId>> {
    if let Some(objects) = commits.get(&commit_oid) {
        return Ok(objects.clone());
    }
    if !visiting.insert(commit_oid) {
        return Err("cycle in commit graph while generating bitmap".into());
    }
    let object = repo.read_object(&commit_oid)?;
    let Commit { tree, parents, .. } = match parse_object(&object, repo.hash)? {
        ori_core::object::typed::ParsedObject::Commit(commit) => commit,
        _ => return Err("commit reference does not point to a commit".into()),
    };
    let mut objects = reachable_tree_objects(repo, tree, trees)?;
    objects.insert(commit_oid);
    for parent in parents {
        objects.extend(reachable_commit_objects(
            repo, parent, commits, trees, visiting,
        )?);
    }
    visiting.remove(&commit_oid);
    commits.insert(commit_oid, objects.clone());
    Ok(objects)
}

fn reachable_tree_objects(
    repo: &Repository,
    tree_oid: ObjectId,
    cache: &mut HashMap<ObjectId, HashSet<ObjectId>>,
) -> Result<HashSet<ObjectId>> {
    if let Some(objects) = cache.get(&tree_oid) {
        return Ok(objects.clone());
    }
    let object = repo.read_object(&tree_oid)?;
    let Tree { entries } = match parse_object(&object, repo.hash)? {
        ori_core::object::typed::ParsedObject::Tree(tree) => tree,
        _ => return Err("tree reference does not point to a tree".into()),
    };
    let mut objects = HashSet::from([tree_oid]);
    for entry in entries {
        objects.insert(entry.oid);
        if entry.mode & 0o170000 == 0o040000 {
            objects.extend(reachable_tree_objects(repo, entry.oid, cache)?);
        }
    }
    cache.insert(tree_oid, objects.clone());
    Ok(objects)
}

fn bitmap_name_hashes(
    repo: &Repository,
    refs: &BTreeMap<String, ObjectId>,
    index_order: &[ObjectId],
    positions: &HashMap<ObjectId, usize>,
) -> Result<Vec<u32>> {
    let mut path_hashes = HashMap::new();
    let mut visited_trees = HashSet::new();
    for oid in refs.values() {
        let Some(tip) = bitmap_commit_tip(repo, *oid)? else {
            continue;
        };
        let reachable = ori_core::revision::reachable_commits(repo, &[tip], false)?;
        for commit in reachable.values() {
            bitmap_tree_name_hashes(
                repo,
                commit.tree,
                &[],
                positions,
                &mut path_hashes,
                &mut visited_trees,
            )?;
        }
    }
    Ok(index_order
        .iter()
        .map(|oid| path_hashes.get(oid).copied().unwrap_or(0))
        .collect())
}

fn bitmap_tree_name_hashes(
    repo: &Repository,
    tree_oid: ObjectId,
    prefix: &[u8],
    positions: &HashMap<ObjectId, usize>,
    hashes: &mut HashMap<ObjectId, u32>,
    visited: &mut HashSet<ObjectId>,
) -> Result<()> {
    if !visited.insert(tree_oid) {
        return Ok(());
    }
    let object = repo.read_object(&tree_oid)?;
    let Tree { entries } = match parse_object(&object, repo.hash)? {
        ori_core::object::typed::ParsedObject::Tree(tree) => tree,
        _ => return Err("tree reference does not point to a tree".into()),
    };
    for entry in entries {
        let mut path = prefix.to_vec();
        if !path.is_empty() {
            path.push(b'/');
        }
        path.extend_from_slice(&entry.name);
        hashes
            .entry(entry.oid)
            .or_insert_with(|| bitmap_name_hash(&path));
        if entry.mode & 0o170000 == 0o040000 && positions.contains_key(&entry.oid) {
            bitmap_tree_name_hashes(repo, entry.oid, &path, positions, hashes, visited)?;
        }
    }
    Ok(())
}

fn trace_bitmap_hit(object_count: usize) -> Result<()> {
    let Some(trace) = std::env::var_os("GIT_TRACE2_EVENT") else {
        return Ok(());
    };
    let event = format!(
        r#"{{"event":"data","category":"bitmap","key":"bitmap/hits","value":"{object_count}"}}"#
    );
    if trace == "1" {
        eprintln!("{event}");
        return Ok(());
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(trace)
        .map_err(|error| error.to_string())?;
    writeln!(file, "{event}").map_err(|error| error.to_string())?;
    Ok(())
}

fn trace_bitmap_lookup_table() -> Result<()> {
    let Some(trace) = std::env::var_os("GIT_TRACE2_EVENT") else {
        return Ok(());
    };
    let event = r#"{"event":"region_enter","category":"bitmap","label":"writing_lookup_table"}"#;
    if trace == "1" {
        eprintln!("{event}");
        return Ok(());
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(trace)
        .map_err(|error| error.to_string())?;
    writeln!(file, "{event}").map_err(|error| error.to_string())?;
    Ok(())
}

fn trace_midx_reverse_index(source: &str) -> Result<()> {
    let Some(trace) = std::env::var_os("GIT_TRACE2_EVENT") else {
        return Ok(());
    };
    let event = format!(
        r#"{{"event":"data","category":"load_midx_revindex","key":"source","value":"{source}"}}"#
    );
    if trace == "1" {
        eprintln!("{event}");
        return Ok(());
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(trace)
        .map_err(|error| error.to_string())?;
    writeln!(file, "{event}").map_err(|error| error.to_string())?;
    Ok(())
}

fn trace_bitmap_selection(selected: usize, maximal: usize) -> Result<()> {
    let Some(trace) = std::env::var_os("GIT_TRACE2_EVENT") else {
        return Ok(());
    };
    let events = [
        format!(r#"{{"event":"data","key":"num_selected_commits","value":"{selected}"}}"#),
        format!(r#"{{"event":"data","key":"num_maximal_commits","value":"{maximal}"}}"#),
    ];
    if trace == "1" {
        for event in events {
            eprintln!("{event}");
        }
        return Ok(());
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(trace)
        .map_err(|error| error.to_string())?;
    for event in events {
        writeln!(file, "{event}").map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn ewah_size(bitmap: &EwahBitmap) -> Result<usize> {
    let mut bytes = Vec::new();
    bitmap.write_ewah(&mut bytes)?;
    Ok(bytes.len())
}

fn bitmap_name_hash(path: &[u8]) -> u32 {
    path.iter().fold(0_u32, |hash, byte| {
        if byte.is_ascii_whitespace() {
            hash
        } else {
            (hash >> 2).wrapping_add(u32::from(*byte) << 24)
        }
    })
}

pub fn test_bitmap(repo: &Repository, expression: &str) -> Result<String> {
    let commit = ori_core::revision::resolve_commit(repo, expression)?;
    let candidates = load_bitmap_candidates(repo)?;

    for (bitmap, order, checksum) in candidates {
        let Some(position) = index_position(&order, commit) else {
            continue;
        };
        if bitmap.object_count != order.len() {
            continue;
        }
        let Some(actual) = bitmap.bitmap_for_position(position as u32)? else {
            continue;
        };
        let expected_objects = collect_objects(repo, &[commit], true)?;
        let expected = expected_objects
            .iter()
            .map(|object| object.oid(repo.hash))
            .collect::<Result<BTreeSet<_>>>()?;
        let mut actual_objects = BTreeSet::new();
        for position in actual.positions() {
            let Some(oid) = order.get(position) else {
                return Err(ori_core::Error::fatal(
                    "bitmap object position is out of range",
                ));
            };
            actual_objects.insert(*oid);
        }
        let actual = actual_objects;
        if actual != expected {
            return Err(ori_core::Error::fatal(
                "bitmap does not match reachable objects",
            ));
        }
        let digest = repo.hash.digest(commit.as_bytes());
        let short_checksum = u32::from_be_bytes(digest[..4].try_into().unwrap());
        return Ok(format!(
            "Bitmap v1 test ({} entries loaded, {} total)\nFound bitmap for '{commit}'. {} bits / {short_checksum} checksum\nLocated via pack '{checksum}'.\nOK!\n",
            bitmap.records.len(),
            bitmap.object_count,
            actual.len(),
        ));
    }
    Err(ori_core::Error::fatal("failed to load bitmap indexes"))
}

/// Bitmap entries name commits by their position in the pack or MIDX index,
/// which is object id order, while bits follow `order`.
fn index_position(order: &[ObjectId], oid: ObjectId) -> Option<usize> {
    order
        .contains(&oid)
        .then(|| order.iter().filter(|other| **other < oid).count())
}

pub fn bitmap_objects_for_oid(
    repo: &Repository,
    oid: ObjectId,
) -> Result<Option<BTreeSet<ObjectId>>> {
    let Ok(commit) = ori_core::revision::resolve_commit(repo, &oid.to_hex()) else {
        return Ok(None);
    };
    for (bitmap, order, _) in load_bitmap_candidates(repo)? {
        let Some(position) = index_position(&order, commit) else {
            continue;
        };
        if bitmap.object_count != order.len() {
            continue;
        }
        let Some(bitmap) = bitmap.bitmap_for_position(position as u32)? else {
            continue;
        };
        let mut objects = BTreeSet::new();
        for position in bitmap.positions() {
            let Some(oid) = order.get(position) else {
                return Ok(None);
            };
            objects.insert(*oid);
        }
        trace_bitmap_hit(objects.len())?;
        return Ok(Some(objects));
    }
    Ok(None)
}

fn read_midx_reverse_index(
    path: &Path,
    hash: ori_core::hash::HashKind,
    checksum: ObjectId,
) -> Result<Vec<u32>> {
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    let trailer_start = bytes
        .len()
        .checked_sub(hash.size())
        .ok_or("truncated MIDX reverse index")?;
    if bytes.len() < 12 + hash.size() * 2
        || &bytes[..4] != b"RIDX"
        || u32::from_be_bytes(bytes[4..8].try_into().unwrap()) != 1
        || u32::from_be_bytes(bytes[8..12].try_into().unwrap())
            != match hash {
                ori_core::hash::HashKind::Sha1 => 1,
                ori_core::hash::HashKind::Sha256 => 2,
            }
        || hash.digest(&bytes[..trailer_start]) != bytes[trailer_start..]
    {
        return Err("invalid MIDX reverse index header or checksum".into());
    }
    let position_bytes_end = trailer_start
        .checked_sub(hash.size())
        .ok_or("truncated MIDX reverse index checksum")?;
    if bytes.get(position_bytes_end..trailer_start) != Some(checksum.as_bytes()) {
        return Err("MIDX reverse index checksum mismatch".into());
    }
    let positions = bytes
        .get(12..position_bytes_end)
        .ok_or("truncated MIDX reverse index positions")?;
    if !positions.len().is_multiple_of(4) {
        return Err("invalid MIDX reverse index length".into());
    }
    positions
        .as_chunks::<4>()
        .0
        .iter()
        .map(|position| Ok(u32::from_be_bytes(*position)))
        .collect()
}

fn warn_corrupt_bitmap(bytes: &[u8]) {
    let lookup_table = bytes
        .get(6..8)
        .is_some_and(|flags| u16::from_be_bytes([flags[0], flags[1]]) & 0x0010 != 0);
    if lookup_table {
        eprintln!("warning: corrupted.bitmap.index");
    } else {
        eprintln!("warning: corrupt.ewah.bitmap");
    }
}

fn load_bitmap_candidates(
    repo: &Repository,
) -> Result<Vec<(BitmapIndex, Vec<ObjectId>, ObjectId)>> {
    let pack_directory = repo.objects_dir().join("pack");
    if !pack_directory.is_dir() {
        return Ok(Vec::new());
    }
    let mut candidates = Vec::new();
    let midx_path = pack_directory.join("multi-pack-index");
    if let Ok(bytes) = fs::read(&midx_path)
        && let Ok(midx) = ori_core::packfile::MultiPackIndex::parse(&bytes, repo.hash)
    {
        let checksum = ObjectId::from_bytes(repo.hash, &bytes[bytes.len() - repo.hash.size()..])?;
        let bitmap_path = pack_directory.join(format!("multi-pack-index-{checksum}.bitmap"));
        if let Ok(bitmap_bytes) = fs::read(bitmap_path) {
            if let Ok(bitmap) = BitmapIndex::parse(&bitmap_bytes, repo.hash) {
                if bitmap.checksum == checksum {
                    let reverse_path =
                        pack_directory.join(format!("multi-pack-index-{checksum}.rev"));
                    let order = if reverse_path.is_file() {
                        read_midx_reverse_index(&reverse_path, repo.hash, checksum)
                            .and_then(|positions| midx.bitmap_order_from_positions(&positions))
                    } else {
                        Ok(midx.bitmap_order())
                    };
                    if let Ok(order) = order {
                        trace_midx_reverse_index(if reverse_path.is_file() {
                            "rev"
                        } else {
                            "midx"
                        })?;
                        candidates.push((bitmap, order, checksum));
                    } else {
                        eprintln!("warning: invalid MIDX reverse index");
                    }
                }
            } else {
                warn_corrupt_bitmap(&bitmap_bytes);
            }
        }
    }
    if let Ok(entries) = fs::read_dir(&pack_directory) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("bitmap")
                || path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("multi-pack-index-"))
            {
                continue;
            }
            let Ok(bitmap_bytes) = fs::read(&path) else {
                continue;
            };
            let Ok(bitmap) = BitmapIndex::parse(&bitmap_bytes, repo.hash) else {
                warn_corrupt_bitmap(&bitmap_bytes);
                continue;
            };
            let index_path = path.with_extension("idx");
            let Ok(index_bytes) = fs::read(&index_path) else {
                continue;
            };
            let Ok(index) = PackIndex::parse(&index_bytes, repo.hash) else {
                continue;
            };
            if index.pack_checksum() != bitmap.checksum {
                continue;
            }
            let mut entries = index.entries().to_vec();
            entries.sort_by_key(|entry| entry.offset);
            let order = entries.into_iter().map(|entry| entry.oid).collect();
            candidates.push((bitmap, order, index.pack_checksum()));
        }
    }
    Ok(candidates)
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
    repo.reprepare_packs();
    Ok((pack.checksum, pack_path, index_path))
}
