use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use ori_core::config::write_lockfile;
use ori_core::packfile::{
    MidxPack, MultiPackIndex, PackIndex, PackInputObject, PackWriteOptions, PackWriter,
};
use ori_core::repo::Repository;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};
use super::pack_support::write_pack_pair;

pub(super) const USAGE: &str =
    "usage: git multi-pack-index [--object-dir=<dir>] <write|verify|expire|repack>";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::string(
        None,
        "object-dir",
        "dir",
        false,
        "use this object directory",
    ),
    Opt::boolean(None, "progress", true, "show progress"),
    Opt::boolean(
        None,
        "stdin-packs",
        false,
        "read pack index names from standard input",
    ),
    Opt::string(
        None,
        "preferred-pack",
        "pack",
        false,
        "prefer this pack for duplicate objects",
    ),
    Opt::boolean(None, "bitmap", true, "write a multi-pack bitmap"),
    Opt::boolean(
        None,
        "incremental",
        true,
        "write an incremental multi-pack index",
    ),
    Opt::boolean(Some('h'), "help", false, "show the help"),
    Opt::integer(None, "batch-size", "size", false, "repack batch size"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    let objects = parsed
        .value("object-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo.objects_dir());
    let directory = objects.join("pack");
    fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    if parsed.boolean("progress") == Some(true) {
        eprintln!("Preparing multi-pack-index");
    }
    let action = parsed
        .arguments
        .first()
        .and_then(|value| value.to_str())
        .ok_or_else(|| Error::Usage(format!("{USAGE}\n")))?;
    let midx_path = directory.join("multi-pack-index");
    match action {
        "write" => {
            let stdin_packs = if parsed.is_set("stdin-packs") {
                let mut input = String::new();
                std::io::stdin()
                    .read_to_string(&mut input)
                    .map_err(|error| error.to_string())?;
                Some(input.lines().map(str::to_owned).collect::<Vec<_>>())
            } else {
                None
            };
            write_midx(
                &directory,
                &midx_path,
                repo.hash,
                parsed.is_set("bitmap"),
                parsed
                    .value("preferred-pack")
                    .and_then(|value| value.to_str()),
                stdin_packs.as_deref(),
            )?;
        }

        "verify" => {
            let bytes = fs::read(&midx_path).map_err(|error| error.to_string())?;
            let midx = MultiPackIndex::parse(&bytes, repo.hash)?;
            let mut object_count = 0_usize;
            for name in midx.pack_names {
                let name = String::from_utf8(name)
                    .map_err(|_| Error::fatal("invalid pack name in multi-pack-index"))?;
                let index = PackIndex::parse(
                    &fs::read(directory.join(name)).map_err(|error| error.to_string())?,
                    repo.hash,
                )?;
                if index.hash_kind() != repo.hash {
                    return Err(Error::fatal("multi-pack-index pack hash mismatch"));
                }
                object_count += index.entries().len();
            }
            if object_count == 0 {
                return Err(Error::fatal("multi-pack-index contains no objects"));
            }
        }
        "expire" => expire_packs(&directory, &midx_path, repo.hash)?,
        "repack" => repack(&repo, &directory, &midx_path)?,
        _ => {
            return Err(Error::Usage(format!(
                "unknown subcommand: {action}\n{USAGE}"
            )));
        }
    }
    Ok(())
}

fn read_packs(
    directory: &Path,
    hash: ori_core::hash::HashKind,
    selected_names: Option<&[String]>,
) -> Result<Vec<MidxPack>> {
    let mut packs = Vec::new();
    for entry in fs::read_dir(directory).map_err(|error| error.to_string())? {
        let path = entry.map_err(|error| error.to_string())?.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("idx")
            || selected_names.is_some_and(|names| {
                !names.iter().any(|name| {
                    path.file_name()
                        .is_some_and(|file| file == std::ffi::OsStr::new(name))
                })
            })
        {
            continue;
        }
        let bytes = fs::read(&path).map_err(|error| error.to_string())?;
        let index = PackIndex::parse(&bytes, hash)?;
        packs.push(MidxPack::new(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .as_bytes()
                .to_vec(),
            index,
        ));
    }
    Ok(packs)
}

fn write_midx(
    directory: &Path,
    path: &Path,
    hash: ori_core::hash::HashKind,
    write_bitmap: bool,
    preferred_pack: Option<&str>,
    selected_names: Option<&[String]>,
) -> Result<()> {
    let packs = read_packs(directory, hash, selected_names)?;
    if packs.is_empty() {
        return Err(Error::fatal("no pack files to index"));
    }
    let preferred_pack = preferred_pack.map(|name| {
        if name.ends_with(".idx") {
            name.to_owned()
        } else if let Some(base) = name.strip_suffix(".pack") {
            format!("{base}.idx")
        } else {
            format!("{name}.idx")
        }
    });
    let preferred_name = preferred_pack.as_deref().map(str::as_bytes);
    let write_external_reverse_index =
        write_bitmap && std::env::var("GIT_TEST_MIDX_WRITE_REV").as_deref() == Ok("1");
    let bytes = MultiPackIndex::write_with_preferred_pack(
        hash,
        &packs,
        preferred_name,
        write_bitmap && !write_external_reverse_index,
    )?;
    write_lockfile(path, &bytes)?;
    let bitmap_files = fs::read_dir(directory)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|candidate| {
                    candidate
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| {
                            name.starts_with("multi-pack-index-") && name.ends_with(".bitmap")
                        })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if !write_bitmap {
        for candidate in bitmap_files {
            let _ = fs::remove_file(candidate);
        }
        if let Ok(entries) = fs::read_dir(directory) {
            for entry in entries.flatten() {
                let candidate = entry.path();
                if candidate
                    .extension()
                    .and_then(|extension| extension.to_str())
                    == Some("rev")
                    && candidate
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("multi-pack-index-"))
                {
                    let _ = fs::remove_file(candidate);
                }
            }
        }
        return Ok(());
    }
    let midx = MultiPackIndex::parse(&bytes, hash)?;
    let bitmap_order = midx.bitmap_order_for_preferred_pack(preferred_name);
    if bitmap_order.is_empty() {
        for candidate in bitmap_files {
            let _ = fs::remove_file(candidate);
        }
        eprintln!("warning: refusing to write bitmap without any objects");
        return Ok(());
    }
    let checksum = ori_core::ObjectId::from_bytes(hash, &bytes[bytes.len() - hash.size()..])?;
    if write_external_reverse_index {
        let reverse_index = write_midx_reverse_index(
            hash,
            checksum,
            &midx.bitmap_positions_for_preferred_pack(preferred_name),
        )?;
        write_lockfile(
            &directory.join(format!("multi-pack-index-{checksum}.rev")),
            &reverse_index,
        )?;
    }
    let bitmap_path = directory.join(format!("multi-pack-index-{checksum}.bitmap"));
    let bitmap = super::pack_support::bitmap_bytes_for_order(
        &Repository::discover()?,
        checksum,
        &bitmap_order,
    )?;
    write_lockfile(&bitmap_path, &bitmap)?;
    for candidate in bitmap_files {
        if candidate != bitmap_path {
            let _ = fs::remove_file(candidate);
        }
    }
    Ok(())
}

fn write_midx_reverse_index(
    hash: ori_core::hash::HashKind,
    checksum: ori_core::ObjectId,
    positions: &[u32],
) -> Result<Vec<u8>> {
    let mut output = Vec::with_capacity(12 + positions.len() * 4 + 2 * hash.size());
    output.extend_from_slice(b"RIDX");
    output.extend_from_slice(&1_u32.to_be_bytes());
    output.extend_from_slice(
        &match hash {
            ori_core::hash::HashKind::Sha1 => 1_u32,
            ori_core::hash::HashKind::Sha256 => 2_u32,
        }
        .to_be_bytes(),
    );
    for position in positions {
        output.extend_from_slice(&position.to_be_bytes());
    }
    output.extend_from_slice(checksum.as_bytes());
    let trailer = hash.digest(&output);
    output.extend_from_slice(&trailer);
    Ok(output)
}

fn expire_packs(directory: &Path, midx_path: &Path, hash: ori_core::hash::HashKind) -> Result<()> {
    let bytes = fs::read(midx_path).map_err(|error| error.to_string())?;
    let midx = MultiPackIndex::parse(&bytes, hash)?;
    let packs = read_packs(directory, hash, None)?;
    for pack in packs {
        let name =
            String::from_utf8(pack.name.clone()).map_err(|_| Error::fatal("invalid pack name"))?;
        let keep = directory
            .join(name.trim_end_matches(".idx"))
            .with_extension("keep")
            .exists()
            || directory
                .join(name.trim_end_matches(".idx"))
                .with_extension("mtimes")
                .exists();
        if keep {
            continue;
        }
        let owned = pack.index.entries().iter().any(|entry| {
            midx.lookup(&entry.oid)
                .is_some_and(|location| location.pack_name == pack.name)
        });
        if !owned {
            let base = directory.join(name.trim_end_matches(".idx"));
            let _ = fs::remove_file(base.with_extension("idx"));
            let _ = fs::remove_file(base.with_extension("pack"));
            let _ = fs::remove_file(base.with_extension("rev"));
            let _ = fs::remove_file(base.with_extension("keep"));
        }
    }
    write_midx(directory, midx_path, hash, false, None, None)
}

fn repack(repo: &Repository, directory: &Path, midx_path: &Path) -> Result<()> {
    let packs = read_packs(directory, repo.hash, None)?;
    let ids = packs
        .iter()
        .flat_map(|pack| pack.index.entries().iter().map(|entry| entry.oid))
        .collect::<std::collections::BTreeSet<_>>();
    if ids.is_empty() {
        return write_midx(directory, midx_path, repo.hash, false, None, None);
    }
    let mut inputs = Vec::new();
    for oid in ids {
        let object = repo.read_object(&oid)?;
        inputs.push(PackInputObject::new(object.kind, object.data));
    }
    let bytes = PackWriter::new(repo.hash, PackWriteOptions::default())
        .write(&inputs)?
        .bytes;
    let parsed = super::pack_support::parse_pack(repo, &bytes)?;
    let base = directory.join(format!("pack-{}", parsed.checksum));
    write_pack_pair(repo, &base, &bytes)?;
    // Do not remove a kept pack; it may be protected by a concurrent process.
    for pack in packs {
        let index_name = String::from_utf8_lossy(&pack.name);
        let base_name = index_name.strip_suffix(".idx").unwrap_or(&index_name);
        if directory.join(format!("{base_name}.keep")).exists() {
            continue;
        }
        let old_pack = directory.join(format!("{base_name}.pack"));
        if old_pack != base.with_extension("pack") {
            let _ = fs::remove_file(old_pack);
        }
        let _ = fs::remove_file(directory.join(index_name.as_ref()));
    }
    write_midx(directory, midx_path, repo.hash, false, None, None)
}
