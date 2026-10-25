use std::fs;

use ori_core::packfile::PackIndex;
use ori_core::repo::Repository;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str =
    "usage: git prune-packed [-n | --dry-run] [-q | --quiet] [-v | --verbose]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('n'), "dry-run", false, "do not remove anything"),
    Opt::boolean(Some('q'), "quiet", false, "suppress progress reporting"),
    Opt::boolean(Some('v'), "verbose", false, "report all removed objects"),
    Opt::boolean(Some('h'), "help", false, "show the help"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    let objects = repo.objects_dir();
    let pack_dir = objects.join("pack");
    if !pack_dir.is_dir() {
        return Ok(());
    }
    let mut packed = Vec::new();
    for entry in fs::read_dir(&pack_dir).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().and_then(|s| s.to_str()) != Some("idx") {
            continue;
        }
        let index = PackIndex::parse(&fs::read(path).map_err(|e| e.to_string())?, repo.hash)?;
        packed.extend(index.entries().iter().map(|entry| entry.oid));
    }
    for oid in packed {
        let hex = oid.to_hex();
        let path = objects.join(&hex[..2]).join(&hex[2..]);
        if !path.is_file() {
            continue;
        }
        if parsed.is_set("verbose") {
            println!("{hex}");
        }
        if !parsed.is_set("dry-run") {
            fs::remove_file(path).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}
