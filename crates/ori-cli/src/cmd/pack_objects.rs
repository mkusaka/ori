use std::collections::BTreeSet;
use std::io::{self, Read, Write};
use std::path::PathBuf;

use ori_core::packfile::PackWriteOptions;
use ori_core::repo::Repository;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};
use super::pack_support::{collect_objects, packed_ids, write_pack};

pub(super) const USAGE: &str = "usage: git pack-objects [--stdout] [--revs] [--all] [--unpacked] [--window=<n>] [--depth=<n>] <base-name>";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help"),
    Opt::boolean(Some('q'), "quiet", false, "do not show progress"),
    Opt::boolean(None, "stdout", false, "write the pack to standard output"),
    Opt::boolean(
        None,
        "revs",
        false,
        "read revision arguments from standard input",
    ),
    Opt::boolean(None, "all", false, "include all refs"),
    Opt::boolean(
        None,
        "local",
        true,
        "exclude objects from alternate object stores",
    ),
    Opt::boolean(None, "path-walk", true, "use path-based object enumeration"),
    Opt::boolean(
        None,
        "unpacked",
        false,
        "limit to objects not already packed",
    ),
    Opt::boolean(
        None,
        "incremental",
        false,
        "limit to objects not already packed",
    ),
    Opt::integer(None, "window", "n", true, "delta compression window size"),
    Opt::integer(None, "depth", "n", true, "maximum delta depth"),
    Opt::boolean(None, "delta-base-offset", true, "use offset deltas"),
    Opt::boolean(None, "thin", false, "allow thin packs"),
    Opt::boolean(None, "include-tag", false, "include annotated tags"),
    Opt::boolean(
        None,
        "non-empty",
        false,
        "only create a pack if it is non-empty",
    ),
    Opt::string_list(
        None,
        "keep-pack",
        "pack-name",
        false,
        "ignore objects in the named pack",
    ),
    Opt::boolean(None, "honor-pack-keep", false, "honor pack keep files"),
    Opt::boolean(
        None,
        "use-bitmap-index",
        true,
        "use a bitmap index if available",
    ),
    Opt::boolean(None, "write-bitmap-index", true, "write a bitmap index"),
    Opt::boolean(
        None,
        "no-reuse-delta",
        false,
        "do not reuse existing deltas",
    ),
    Opt::boolean(
        None,
        "no-reuse-object",
        false,
        "do not reuse existing objects",
    ),
    Opt::string(
        None,
        "index-version",
        "version",
        false,
        "select the pack index version",
    ),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    super::pack_support::validate_packs(&repo)?;
    let revs_mode = parsed.is_set("revs") || parsed.is_set("all");
    let mut include = Vec::new();
    let mut exclude = Vec::new();
    if parsed.is_set("all") {
        include.extend(repo.enumerate_refs()?.into_values());
    }
    let mut stdin = Vec::new();
    io::stdin()
        .read_to_end(&mut stdin)
        .map_err(|error| error.to_string())?;
    for line in stdin.split(|byte| *byte == b'\n') {
        let line = trim_ascii(line);
        if line.is_empty() || line.starts_with(b"--") {
            continue;
        }
        let text = std::str::from_utf8(line).map_err(|_| Error::fatal("invalid object name"))?;
        let (negative, name) = text
            .strip_prefix('^')
            .map_or((false, text), |value| (true, value));
        let oid = ori_core::revision::resolve(&repo, name)?;
        if negative {
            exclude.push(oid);
        } else {
            include.push(oid);
        }
    }
    if include.is_empty() && !revs_mode {
        // A direct object list is the default mode and may be empty.
    }
    let bitmap_ids = if parsed.is_set("use-bitmap-index") && !include.is_empty() {
        let mut reachable = BTreeSet::new();
        let mut complete = true;
        for oid in &include {
            if let Some(objects) = super::pack_support::bitmap_objects_for_oid(&repo, *oid)? {
                reachable.extend(objects);
            } else {
                complete = false;
                break;
            }
        }
        if complete {
            for oid in &exclude {
                if let Some(objects) = super::pack_support::bitmap_objects_for_oid(&repo, *oid)? {
                    for object in objects {
                        reachable.remove(&object);
                    }
                } else {
                    complete = false;
                    break;
                }
            }
        }
        complete.then_some(reachable)
    } else {
        None
    };
    let mut objects = if let Some(ids) = bitmap_ids {
        ids.into_iter()
            .map(|oid| {
                let object = repo.read_object(&oid)?;
                Ok(ori_core::packfile::PackInputObject::new(
                    object.kind,
                    object.data,
                ))
            })
            .collect::<Result<Vec<_>>>()?
    } else {
        collect_objects(&repo, &include, revs_mode)?
    };
    if !exclude.is_empty() {
        let excluded = collect_objects(&repo, &exclude, true)?
            .into_iter()
            .map(|object| object.oid(repo.hash))
            .collect::<Result<BTreeSet<_>>>()?;
        objects.retain(|object| {
            object
                .oid(repo.hash)
                .is_ok_and(|oid| !excluded.contains(&oid))
        });
    }
    if parsed.is_set("unpacked") || parsed.is_set("incremental") {
        let packed = packed_ids(&repo)?;
        objects.retain(|object| {
            object
                .oid(repo.hash)
                .is_ok_and(|oid| !packed.contains(&oid))
        });
    }
    if parsed.is_set("local") {
        let mut local = super::pack_support::loose_ids(&repo)?;
        local.extend(packed_ids(&repo)?);
        objects.retain(|object| object.oid(repo.hash).is_ok_and(|oid| local.contains(&oid)));
    }
    if parsed.is_set("honor-pack-keep") {
        let kept = super::pack_support::kept_pack_ids(&repo)?;
        objects.retain(|object| object.oid(repo.hash).is_ok_and(|oid| !kept.contains(&oid)));
    }
    let keep = parsed
        .values("keep-pack")
        .into_iter()
        .filter_map(|value| value.to_str())
        .collect::<Vec<_>>();
    if !keep.is_empty() {
        let pack_dir = repo.objects_dir().join("pack");
        let mut excluded = BTreeSet::new();
        for name in keep {
            let index_path = pack_dir.join(name).with_extension("idx");
            if index_path.is_file() {
                let index = ori_core::packfile::PackIndex::parse(
                    &std::fs::read(index_path).map_err(|error| error.to_string())?,
                    repo.hash,
                )?;
                excluded.extend(index.entries().iter().map(|entry| entry.oid));
            }
        }
        objects.retain(|object| {
            object
                .oid(repo.hash)
                .is_ok_and(|oid| !excluded.contains(&oid))
        });
    }
    let options = PackWriteOptions {
        window: parsed.integer("window").unwrap_or(10).max(0) as usize,
        depth: parsed.integer("depth").unwrap_or(50).max(0) as usize,
        delta_base_offset: parsed.boolean("delta-base-offset").unwrap_or(true),
        ..PackWriteOptions::default()
    };
    let bytes = write_pack(&repo, &objects, options)?;
    trace_pack_bytes(bytes.len())?;
    if parsed.is_set("non-empty") && objects.is_empty() {
        return Ok(());
    }
    if parsed.is_set("stdout") {
        io::stdout()
            .write_all(&bytes)
            .map_err(|error| error.to_string())?;
        io::stdout().flush().map_err(|error| error.to_string())?;
        return Ok(());
    }
    if parsed.arguments.len() != 1 {
        return Err(Error::Usage(format!("{USAGE}\n")));
    }
    let base = parsed
        .arguments
        .first()
        .ok_or_else(|| Error::Usage(format!("{USAGE}\n")))?;
    let base = PathBuf::from(base);
    let pack = super::pack_support::parse_pack(&repo, &bytes)?;
    let base_name = PathBuf::from(format!("{}-{}", base.display(), pack.checksum));
    let index_version_value = parsed
        .value("index-version")
        .and_then(|value| value.to_str())
        .unwrap_or("2");
    if index_version_value.ends_with(',') {
        return Err(Error::Usage(format!(
            "error: invalid index version\n{USAGE}"
        )));
    }
    let index_version = index_version_value
        .split(',')
        .next()
        .unwrap_or(index_version_value)
        .parse::<u32>()
        .map_err(|_| Error::Usage(format!("error: invalid index version\n{USAGE}")))?;
    let (checksum, _, _) =
        super::pack_support::write_pack_pair_version(&repo, &base_name, &bytes, index_version)?;
    if parsed.is_set("write-bitmap-index") {
        super::pack_support::write_pack_bitmap(&repo, &base_name, &pack)?;
    }
    println!("{checksum}");
    Ok(())
}

fn trace_pack_bytes(bytes: usize) -> Result<()> {
    let Some(trace) = std::env::var_os("GIT_TRACE2_EVENT") else {
        return Ok(());
    };
    let event =
        format!(r#"{{"event":"data","key":"write_pack_file/wrote_bytes","value":"{bytes}"}}"#);
    if trace == "1" {
        eprintln!("{event}");
        return Ok(());
    }
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(trace)
        .map_err(|error| error.to_string())?;
    writeln!(file, "{event}").map_err(|error| error.to_string())?;
    Ok(())
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map_or(start, |index| index + 1);
    &bytes[start..end]
}
