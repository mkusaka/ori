use std::io::{self, Cursor, Read};

use ori_core::packfile::{BaseObject, PackParser};
use ori_core::repo::Repository;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git unpack-objects [-n] [-q] [-r] [--strict]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('n'), "dry-run", false, "do not write objects"),
    Opt::boolean(Some('q'), "quiet", false, "suppress progress output"),
    Opt::boolean(
        Some('r'),
        "recover",
        false,
        "attempt to recover from corruption",
    ),
    Opt::boolean(None, "strict", false, "enable strict checking"),
    Opt::integer(
        None,
        "max-input-size",
        "size",
        false,
        "limit the input pack size",
    ),
    Opt::boolean(Some('h'), "help", false, "show the help"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    let mut bytes = Vec::new();
    io::stdin()
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if let Some(limit) = parsed.integer("max-input-size")
        && limit >= 0
        && bytes.len() as u64 > limit as u64
    {
        return Err(Error::fatal("pack exceeds maximum allowed size"));
    }
    let parsed_pack = PackParser::new(repo.hash).parse(Cursor::new(bytes), |oid| {
        match repo.read_object(oid) {
            Ok(object) => Ok(Some(BaseObject {
                kind: object.kind,
                data: object.data,
            })),
            Err(_) => Ok(None),
        }
    })?;
    if !parsed.is_set("dry-run") {
        for object in parsed_pack.objects {
            let value = ori_core::object::GitObject {
                kind: object.kind,
                data: object.data,
            };
            let oid = value.oid(repo.hash);
            let hex = oid.to_hex();
            if !repo.objects_dir().join(&hex[..2]).join(&hex[2..]).exists() {
                repo.write_object(&value)?;
            }
        }
    }
    Ok(())
}
