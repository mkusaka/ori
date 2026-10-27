use ori_core::config::{Config, is_true};
use ori_core::packfile::{PackInputObject, PackWriteOptions, PackWriter};
use ori_core::repo::Repository;
use ori_core::{Error, Result};
use std::collections::BTreeSet;
use std::fs;

use super::options::{DeclarativeOption as Opt, ParsedArgs};
use super::pack_support::{loose_ids, packed_ids, write_pack_pair};

pub(super) const USAGE: &str =
    "usage: git repack [-a | -A] [-d] [-f] [-F] [-l] [-q] [-b] [-m] [--window=<n>] [--depth=<n>]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('a'), "all", false, "pack all referenced objects"),
    Opt::optional(
        Some('A'),
        "unpack-unreachable",
        "approxidate",
        false,
        "leave unreachable objects unpacked",
    ),
    Opt::boolean(
        Some('d'),
        "delete-redundant",
        false,
        "remove redundant packs",
    ),
    Opt::boolean(Some('f'), "no-reuse-delta", false, "recompute deltas"),
    Opt::boolean(Some('F'), "no-reuse-object", false, "recompute objects"),
    Opt::boolean(Some('l'), "local", false, "exclude alternate objects"),
    Opt::boolean(Some('q'), "quiet", false, "suppress progress output"),
    Opt::boolean(
        Some('k'),
        "keep-unreachable",
        false,
        "preserve unreachable objects",
    ),
    Opt::boolean(None, "cruft", false, "pack unreachable objects separately"),
    Opt::boolean(Some('m'), "write-midx", true, "write a multi-pack-index"),
    Opt::boolean(
        None,
        "keep-largest-pack",
        false,
        "keep the largest existing pack",
    ),
    Opt::boolean(
        Some('b'),
        "write-bitmap-index",
        true,
        "write a bitmap index",
    ),
    Opt::boolean(None, "path-walk", true, "enumerate objects by path"),
    Opt::integer(None, "window", "n", true, "delta compression window size"),
    Opt::integer(None, "depth", "n", true, "maximum delta depth"),
    Opt::boolean(Some('h'), "help", false, "show the help"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    if parsed.is_set("cruft") && parsed.is_set("keep-unreachable") {
        return Err(Error::fatal("--cruft and -k are incompatible"));
    }
    let repo = Repository::discover()?;
    super::pack_support::ensure_ref_integrity(&repo)?;
    let config = Config::read_all(Some(&repo))?;
    let all_into_one =
        parsed.is_set("all") || parsed.is_set("unpack-unreachable") || parsed.is_set("cruft");
    let explicit_bitmap = parsed.boolean("write-bitmap-index").or_else(|| {
        config
            .value("repack.writeBitmaps")
            .or_else(|| config.value("pack.writeBitmaps"))
            .map(is_true)
    });
    if explicit_bitmap == Some(true) && !all_into_one && !parsed.is_set("write-midx") {
        return Err(Error::fatal(
            "Incremental repacks are incompatible with bitmap indexes.  Use\n\
             --no-write-bitmap-index or disable the pack.writeBitmaps configuration.",
        ));
    }
    let bitmap_requested = explicit_bitmap.unwrap_or(all_into_one && repo.is_bare());
    let has_kept_pack = repo
        .objects_dir()
        .join("pack")
        .read_dir()
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .any(|entry| entry.path().extension().is_some_and(|ext| ext == "keep"));
    let split_pack_limit = config
        .value("pack.packSizeLimit")
        .is_some_and(|value| !matches!(value.trim(), "0" | "0k" | "0m" | "0g"));
    let bitmap_enabled = bitmap_requested && !has_kept_pack && !split_pack_limit;
    let packed = packed_ids(&repo)?;
    let loose = loose_ids(&repo)?;
    // `gc` combines `--all` with `--cruft`; include unreachable objects too.
    let mut selected: BTreeSet<_> = if parsed.is_set("cruft")
        || (parsed.is_set("unpack-unreachable") && parsed.is_set("delete-redundant"))
    {
        repo.all_object_ids()?.into_iter().collect()
    } else if parsed.is_set("all") {
        let roots = repo.enumerate_refs()?.into_values().collect::<Vec<_>>();
        super::pack_support::collect_objects(&repo, &roots, true)?
            .into_iter()
            .map(|object| object.oid(repo.hash))
            .collect::<Result<BTreeSet<_>>>()?
    } else if parsed.is_set("unpack-unreachable") {
        loose.clone()
    } else {
        loose.difference(&packed).copied().collect()
    };
    if parsed.is_set("local") {
        let mut local = loose_ids(&repo)?;
        local.extend(packed_ids(&repo)?);
        selected.retain(|oid| local.contains(oid));
    }
    let mut inputs = Vec::new();
    for oid in &selected {
        let object = repo.read_object(oid)?;
        inputs.push(PackInputObject::new(object.kind, object.data));
    }
    let pack_dir = repo.objects_dir().join("pack");
    let keep_largest = if parsed.is_set("keep-largest-pack") && pack_dir.is_dir() {
        fs::read_dir(&pack_dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.extension().and_then(|extension| extension.to_str()) == Some("pack")
            })
            .filter_map(|path| {
                fs::metadata(&path).ok().map(|metadata| {
                    (
                        metadata.len(),
                        path.file_stem()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                    )
                })
            })
            .max_by_key(|(size, _)| *size)
            .map(|(_, name)| name)
    } else {
        None
    };
    let mut new_pack = None;
    if !inputs.is_empty() {
        let options = PackWriteOptions {
            window: parsed.integer("window").unwrap_or(10).max(0) as usize,
            depth: parsed.integer("depth").unwrap_or(50).max(0) as usize,
            ..PackWriteOptions::default()
        };
        let bytes = PackWriter::new(repo.hash, options).write(&inputs)?.bytes;
        let parsed_pack = super::pack_support::parse_pack(&repo, &bytes)?;
        let base = pack_dir.join(format!("pack-{}", parsed_pack.checksum));
        let (checksum, pack_path, _) = write_pack_pair(&repo, &base, &bytes)?;
        if bitmap_enabled && !parsed.is_set("write-midx") {
            super::pack_support::write_pack_bitmap(&repo, &base, &parsed_pack)?;
        } else {
            // An identical earlier pack may have left its bitmap behind.
            let _ = fs::remove_file(base.with_extension("bitmap"));
        }
        new_pack = Some((checksum, pack_path));
    }
    let mut removed_packs = Vec::new();
    if parsed.is_set("delete-redundant") {
        removed_packs = remove_redundant_packs(
            &repo,
            &selected,
            new_pack.as_ref().map(|(checksum, _)| *checksum),
            keep_largest.as_deref(),
        )?;
    }
    // Loose copies of packed objects are always redundant after a successful repack.
    if parsed.is_set("delete-redundant") {
        super::prune_packed::run(ParsedArgs::default())?;
    }
    if parsed.is_set("write-midx") {
        let mut args = ParsedArgs::default();
        args.arguments.push("write".into());
        if bitmap_enabled {
            args.options.push(super::options::ParsedOption {
                name: "bitmap".into(),
                value: None,
                negated: false,
            });
        }
        super::multi_pack_index::run(args)?;
    } else if !removed_packs.is_empty() {
        remove_multi_pack_index(&repo, &pack_dir, &removed_packs)?;
    }
    super::pack_support::write_pack_info(&repo)?;
    Ok(())
}

/// A MIDX naming a deleted pack is stale; Git drops it with its bitmap and
/// reverse index.
fn remove_multi_pack_index(
    repo: &Repository,
    directory: &std::path::Path,
    removed_packs: &[Vec<u8>],
) -> Result<()> {
    let Ok(bytes) = fs::read(directory.join("multi-pack-index")) else {
        return Ok(());
    };
    if ori_core::packfile::MultiPackIndex::parse(&bytes, repo.hash).is_ok_and(|midx| {
        !midx
            .pack_names
            .iter()
            .any(|name| removed_packs.contains(name))
    }) {
        return Ok(());
    }
    for entry in fs::read_dir(directory).map_err(|error| error.to_string())? {
        let path = entry.map_err(|error| error.to_string())?.path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("multi-pack-index"))
        {
            let _ = fs::remove_file(path);
        }
    }
    Ok(())
}

fn remove_redundant_packs(
    repo: &Repository,
    packed_new: &BTreeSet<ori_core::ObjectId>,
    keep_checksum: Option<ori_core::ObjectId>,
    keep_largest: Option<&str>,
) -> Result<Vec<Vec<u8>>> {
    let directory = repo.objects_dir().join("pack");
    if !directory.is_dir() {
        return Ok(Vec::new());
    }
    let mut removed = Vec::new();
    for entry in fs::read_dir(&directory).map_err(|error| error.to_string())? {
        let idx = entry.map_err(|error| error.to_string())?.path();
        if idx.extension().and_then(|extension| extension.to_str()) != Some("idx") {
            continue;
        }
        let name = idx.file_stem().unwrap_or_default().to_string_lossy();
        if directory.join(format!("{name}.keep")).exists()
            || directory.join(format!("{name}.promisor")).exists()
        {
            continue;
        }
        if keep_checksum.is_some_and(|checksum| name == format!("pack-{checksum}"))
            || keep_largest == Some(name.as_ref())
        {
            continue;
        }
        let index = ori_core::packfile::PackIndex::parse(
            &fs::read(&idx).map_err(|error| error.to_string())?,
            repo.hash,
        )?;
        if index
            .entries()
            .iter()
            .all(|row| packed_new.contains(&row.oid))
        {
            let _ = fs::remove_file(&idx);
            let _ = fs::remove_file(idx.with_extension("pack"));
            let _ = fs::remove_file(idx.with_extension("rev"));
            let _ = fs::remove_file(idx.with_extension("bitmap"));
            removed.push(format!("{name}.idx").into_bytes());
        }
    }
    Ok(removed)
}
