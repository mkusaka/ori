use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::MetadataExt;

use ori_core::packfile::PackIndex;
use ori_core::repo::Repository;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git count-objects [-v] [-H | --human-readable]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::count(Some('v'), "verbose", false, "be verbose"),
    Opt::boolean(
        Some('H'),
        "human-readable",
        false,
        "print sizes in human readable format",
    ),
    Opt::boolean(Some('h'), "help", false, "show the help"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    let objects = repo.objects_dir();
    let mut loose = BTreeSet::new();
    let mut loose_size = 0_u64;
    let mut garbage = 0_u64;
    let mut garbage_size = 0_u64;
    let mut packed = BTreeSet::new();
    let mut packs = Vec::new();
    let mut pack_size_bytes = 0_u64;
    if objects.is_dir() {
        for entry in fs::read_dir(&objects).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name();
            let Some(prefix) = name.to_str() else {
                continue;
            };
            if prefix == "pack" || prefix == "info" {
                if prefix == "pack" && entry.path().is_dir() {
                    for file in fs::read_dir(entry.path()).map_err(|e| e.to_string())? {
                        let file = file.map_err(|e| e.to_string())?;
                        let path = file.path();
                        match path.extension().and_then(|s| s.to_str()) {
                            Some("idx") => {
                                pack_size_bytes +=
                                    file.metadata().map_err(|e| e.to_string())?.len();
                                let bytes = fs::read(&path).map_err(|e| e.to_string())?;
                                let index = PackIndex::parse(&bytes, repo.hash)?;
                                packed.extend(index.entries().iter().map(|row| row.oid));
                            }
                            Some("pack") => {
                                pack_size_bytes +=
                                    file.metadata().map_err(|e| e.to_string())?.len();
                                packs.push(path);
                            }
                            _ => {}
                        }
                    }
                }
                continue;
            }
            if prefix.len() == 2
                && prefix.bytes().all(|b| b.is_ascii_hexdigit())
                && entry.path().is_dir()
            {
                for item in fs::read_dir(entry.path()).map_err(|e| e.to_string())? {
                    let item = item.map_err(|e| e.to_string())?;
                    let suffix = item.file_name();
                    let Some(suffix) = suffix.to_str() else {
                        continue;
                    };
                    let hex = format!("{prefix}{suffix}");
                    let meta = item.metadata().map_err(|e| e.to_string())?;
                    if hex.len() == repo.hash.size() * 2
                        && hex.bytes().all(|b| b.is_ascii_hexdigit())
                        && ori_core::ObjectId::from_hex(repo.hash, &hex).is_ok()
                    {
                        loose.insert(hex);
                        loose_size += allocated_kib(&meta);
                    } else {
                        garbage += 1;
                        garbage_size += allocated_kib(&meta);
                    }
                }
            }
        }
    }
    let prune_packable = loose
        .iter()
        .filter(|hex| {
            ori_core::ObjectId::from_hex(repo.hash, hex).is_ok_and(|oid| packed.contains(&oid))
        })
        .count();
    let human = parsed.is_set("human-readable");
    let size = |value| format_size(value, human);
    if parsed.count("verbose") == 0 {
        println!("{} objects, {} kilobytes", loose.len(), size(loose_size));
        return Ok(());
    }
    println!("count: {}", loose.len());
    println!("size: {}", size(loose_size));
    println!("in-pack: {}", packed.len());
    println!("packs: {}", packs.len());
    println!("size-pack: {}", size(pack_size_bytes / 1024));
    println!("prune-packable: {prune_packable}");
    println!("garbage: {garbage}");
    println!("size-garbage: {}", size(garbage_size));
    for alternate in repo.object_directories()?.into_iter().skip(1) {
        println!("alternate: {}", alternate.display());
    }
    Ok(())
}

fn allocated_kib(metadata: &fs::Metadata) -> u64 {
    metadata.blocks().div_ceil(2)
}

fn format_size(size: u64, human: bool) -> String {
    if !human {
        return size.to_string();
    }
    let units = ["KiB", "MiB", "GiB", "TiB"];
    let mut value = size as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < units.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{size} KiB")
    } else if value.fract() == 0.0 {
        format!("{value:.0} {}", units[unit])
    } else {
        format!("{value:.1} {}", units[unit])
    }
}
