use std::fs;
use std::io::{self, Cursor, Read};
use std::path::PathBuf;

use ori_core::config::write_lockfile;
use ori_core::packfile::{
    BaseObject, PackIndex, PackInputObject, PackParser, PackWriteOptions, PackWriter,
};
use ori_core::repo::Repository;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str =
    "usage: git index-pack [--stdin] [--fix-thin] [--keep[=<msg>]] [-o <index-file>] [<pack-file>]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help"),
    Opt::boolean(Some('v'), "verbose", false, "be verbose"),
    Opt::boolean(None, "stdin", false, "read the pack from standard input"),
    Opt::boolean(None, "fix-thin", false, "fix a thin pack"),
    Opt::optional(None, "keep", "message", false, "keep the resulting pack"),
    Opt::string(
        Some('o'),
        "index-output",
        "index-file",
        false,
        "write the index to this file",
    ),
    Opt::boolean(None, "verify", false, "verify the pack and index"),
    Opt::boolean(None, "strict", false, "enable strict checking"),
    Opt::string(
        None,
        "index-version",
        "version",
        false,
        "select the pack index version",
    ),
    Opt::boolean(None, "rev-index", true, "write a reverse index"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    let from_stdin = parsed.is_set("stdin");
    if !from_stdin && parsed.arguments.is_empty() {
        return Err(Error::Usage(format!("{USAGE}\n")));
    }
    let pack_path = parsed.arguments.first().map(PathBuf::from);
    let mut bytes = Vec::new();
    if from_stdin {
        io::stdin()
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
    } else {
        bytes = fs::read(pack_path.as_ref().unwrap()).map_err(|error| error.to_string())?;
    }
    let parser = PackParser::new(repo.hash);
    let parsed_pack = parser.parse(Cursor::new(&bytes), |oid| match repo.read_object(oid) {
        Ok(object) => Ok(Some(BaseObject {
            kind: object.kind,
            data: object.data,
        })),
        Err(_) => Ok(None),
    })?;
    if parsed.is_set("fix-thin") {
        let inputs = parsed_pack
            .objects
            .iter()
            .map(|object| PackInputObject::new(object.kind, object.data.clone()))
            .collect::<Vec<_>>();
        bytes = PackWriter::new(repo.hash, PackWriteOptions::default())
            .write(&inputs)?
            .bytes;
    }
    let verified = if parsed.is_set("fix-thin") {
        parser.parse(Cursor::new(&bytes), |_| Ok(None))?
    } else {
        parsed_pack
    };
    let index = PackIndex::from_pack(&verified, repo.hash)?;
    let checksum = verified.checksum;
    let pack_out = if from_stdin {
        if let Some(path) = pack_path.as_ref() {
            path.clone()
        } else {
            let directory = repo.objects_dir().join("pack");
            fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
            directory.join(format!("pack-{checksum}.pack"))
        }
    } else {
        pack_path.clone().unwrap()
    };
    if from_stdin || parsed.is_set("fix-thin") {
        write_lockfile(&pack_out, &bytes)?;
    }
    let index_out = parsed
        .value("index-output")
        .map(PathBuf::from)
        .unwrap_or_else(|| pack_out.with_extension("idx"));
    let index_version = parsed
        .value("index-version")
        .and_then(|value| value.to_str())
        .map(|value| value.split(',').next().unwrap_or(value))
        .unwrap_or("2")
        .parse::<u32>()
        .map_err(|_| Error::Usage(format!("error: invalid index version\n{USAGE}")))?;
    let index_bytes = match index_version {
        1 => index.write_v1()?,
        2 => index.write_v2()?,
        _ => {
            return Err(Error::Usage(format!(
                "error: invalid index version\n{USAGE}"
            )));
        }
    };
    if !parsed.is_set("verify") {
        write_lockfile(&index_out, &index_bytes)?;
    } else if index_out.is_file() {
        let existing_bytes = fs::read(&index_out).map_err(|error| error.to_string())?;
        let existing = PackIndex::parse(&existing_bytes, repo.hash)?;
        if !super::pack_support::index_matches_pack(
            &existing,
            &verified,
            existing_bytes.starts_with(b"\xfftOc"),
            repo.hash,
        )? {
            return Err(Error::fatal("pack index does not match pack"));
        }
    }
    if parsed.boolean("rev-index").unwrap_or(true) && !parsed.is_set("verify") {
        write_lockfile(
            &index_out.with_extension("rev"),
            &ori_core::packfile::write_reverse_index(&index)?,
        )?;
    }
    if parsed.is_set("keep") {
        let mut data = parsed
            .value("keep")
            .map(|message| message.to_string_lossy().as_bytes().to_vec())
            .unwrap_or_default();
        if !data.is_empty() {
            data.push(b'\n');
        }
        write_lockfile(&pack_out.with_extension("keep"), &data)?;
    }
    if !parsed.is_set("verify") {
        if from_stdin {
            println!(
                "{}\t{checksum}",
                if parsed.is_set("keep") {
                    "keep"
                } else {
                    "pack"
                }
            );
        } else {
            println!("{checksum}");
        }
    }
    Ok(())
}
