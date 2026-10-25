use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use ori_core::packfile::PackIndex;
use ori_core::repo::Repository;
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};
use super::pack_support::parse_pack;

pub(super) const USAGE: &str =
    "usage: git verify-pack [-v | --verbose] [-s | --stat-only] [--] <pack>.idx...";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('v'), "verbose", false, "show object details"),
    Opt::boolean(Some('s'), "stat-only", false, "show only pack statistics"),
    Opt::boolean(Some('h'), "help", false, "show the help"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    if parsed.arguments.is_empty() {
        return Err(Error::Usage(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    for argument in &parsed.arguments {
        let supplied = PathBuf::from(argument);
        let (index_path, pack_path) =
            if supplied.extension().and_then(|value| value.to_str()) == Some("pack") {
                (supplied.with_extension("idx"), supplied)
            } else {
                (
                    supplied.with_extension("idx"),
                    supplied.with_extension("pack"),
                )
            };
        let index_bytes = fs::read(&index_path).map_err(|error| error.to_string())?;
        let index = PackIndex::parse(&index_bytes, repo.hash)?;
        let pack_bytes = fs::read(&pack_path).map_err(|error| error.to_string())?;
        let pack = parse_pack(&repo, &pack_bytes)?;
        if pack.checksum != index.pack_checksum() || pack.objects.len() != index.entries().len() {
            return Err(Error::fatal(format!(
                "pack and index do not match: {}",
                index_path.display()
            )));
        }
        let by_oid = pack
            .objects
            .iter()
            .map(|object| (object.oid, object))
            .collect::<BTreeMap<_, _>>();
        if !super::pack_support::index_matches_pack(
            &index,
            &pack,
            index_bytes.starts_with(b"\xfftOc"),
            repo.hash,
        )? {
            return Err(Error::fatal(format!(
                "pack and index do not match: {}",
                index_path.display()
            )));
        }
        if parsed.is_set("verbose") && !parsed.is_set("stat-only") {
            let mut by_offset = pack
                .objects
                .iter()
                .map(|object| object.offset)
                .collect::<Vec<_>>();
            by_offset.sort_unstable();
            let pack_end = pack_bytes.len().saturating_sub(repo.hash.size()) as u64;
            let mut depths = BTreeMap::<usize, usize>::new();
            let mut non_delta = 0;
            for row in index.entries() {
                let object = by_oid[&row.oid];
                let end = by_offset
                    .iter()
                    .copied()
                    .find(|offset| *offset > object.offset)
                    .unwrap_or(pack_end);
                if object.is_delta {
                    *depths.entry(object.delta_depth).or_default() += 1;
                    let base = delta_base(&pack_bytes, object.offset, repo.hash, &pack.objects)?;
                    println!(
                        "{} {} {} {} {} {} {}",
                        object.oid,
                        object.kind.as_str(),
                        object.data.len(),
                        end - object.offset,
                        object.offset,
                        object.delta_depth,
                        base
                    );
                } else {
                    non_delta += 1;
                    println!(
                        "{} {} {} {} {}",
                        object.oid,
                        object.kind.as_str(),
                        object.data.len(),
                        end - object.offset,
                        object.offset
                    );
                }
            }
            println!("non delta: {non_delta} objects");
            for (depth, count) in depths {
                println!(
                    "chain length = {depth}: {count} object{}",
                    if count == 1 { "" } else { "s" }
                );
            }
        } else if pack.objects.len() > 1 {
            println!("{}: ok", pack_path.display());
        }
    }
    Ok(())
}

fn delta_base(
    bytes: &[u8],
    offset: u64,
    hash: ori_core::hash::HashKind,
    objects: &[ori_core::packfile::ParsedObject],
) -> Result<ObjectId> {
    let mut position = usize::try_from(offset).map_err(|_| Error::fatal("pack offset overflow"))?;
    let mut byte = *bytes.get(position).ok_or("truncated pack object")?;
    position += 1;
    let kind = (byte >> 4) & 7;
    while byte & 0x80 != 0 {
        byte = *bytes.get(position).ok_or("truncated pack object header")?;
        position += 1;
    }
    if kind == 7 {
        return ObjectId::from_bytes(
            hash,
            bytes
                .get(position..position + hash.size())
                .ok_or("truncated REF_DELTA base")?,
        );
    }
    if kind != 6 {
        return Err(Error::fatal("object is not delta encoded"));
    }
    byte = *bytes.get(position).ok_or("truncated OFS_DELTA base")?;
    position += 1;
    let mut distance = u64::from(byte & 0x7f);
    while byte & 0x80 != 0 {
        byte = *bytes.get(position).ok_or("truncated OFS_DELTA base")?;
        position += 1;
        distance = distance
            .checked_add(1)
            .and_then(|value| value.checked_shl(7))
            .and_then(|value| value.checked_add(u64::from(byte & 0x7f)))
            .ok_or("OFS_DELTA distance overflow")?;
    }
    let base_offset = offset
        .checked_sub(distance)
        .ok_or("invalid OFS_DELTA base")?;
    objects
        .iter()
        .find(|object| object.offset == base_offset)
        .map(|object| object.oid)
        .ok_or_else(|| Error::fatal("OFS_DELTA base is missing from pack"))
}
