use std::io::Read;

use ori_core::hash::HashKind;
use ori_core::packfile::PackIndex;
use ori_core::repo::Repository;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git show-index [--object-format=<hash-algorithm>]";
const HELP: &str = "usage: git show-index [--object-format=<hash-algorithm>] < <pack-idx-file>\n\n    --[no-]object-format <hash-algorithm>\n                          specify the hash algorithm to use\n\n";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::string(
        None,
        "object-format",
        "hash-algorithm",
        false,
        "hash algorithm of the index",
    ),
    Opt::boolean(Some('h'), "help", false, "show the help"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::Output(0, HELP.to_owned()));
    }
    if !parsed.arguments.is_empty() {
        return Err(Error::Usage(format!("{USAGE}\n")));
    }
    let hash = if let Some(format) = parsed.value("object-format") {
        match format.to_str() {
            Some("sha1") => HashKind::Sha1,
            Some("sha256") => HashKind::Sha256,
            _ => return Err(Error::fatal("unsupported object format")),
        }
    } else {
        Repository::discover()
            .map(|repo| repo.hash)
            .unwrap_or(HashKind::Sha1)
    };
    let mut bytes = Vec::new();
    std::io::stdin()
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    let version_two = bytes.starts_with(b"\xfftOc");
    let index = PackIndex::parse(&bytes, hash)?;
    for row in index.entries() {
        if version_two {
            println!("{} {} ({:08x})", row.offset, row.oid, row.crc32);
        } else {
            println!("{} {}", row.offset, row.oid);
        }
    }
    Ok(())
}
