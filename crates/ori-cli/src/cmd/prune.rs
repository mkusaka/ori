use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::MetadataExt;

use ori_core::index::Index;
use ori_core::repo::Repository;
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};
use super::pack_support::{collect_objects, loose_ids, packed_ids};

pub(super) const USAGE: &str = "usage: git prune [-n] [-v] [--expire <time>] [--] [<head>...]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('n'), "dry-run", false, "do not remove anything"),
    Opt::boolean(Some('v'), "verbose", false, "report removed objects"),
    Opt::string(
        None,
        "expire",
        "time",
        true,
        "expire objects older than this time",
    ),
    Opt::boolean(None, "no-expire", false, "do not prune objects"),
    Opt::boolean(None, "progress", true, "show progress"),
    Opt::boolean(Some('h'), "help", false, "show the help"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    super::pack_support::ensure_ref_integrity(&repo)?;
    let mut roots = repo.enumerate_refs()?.into_values().collect::<Vec<_>>();
    if let Ok(head) = repo.resolve_ref("HEAD") {
        roots.push(head);
    }
    if let Ok(index) = Index::read(repo.git_dir.join("index")) {
        roots.extend(index.entries.iter().map(|entry| entry.oid));
    }
    if !parsed.is_set("no-reflogs") {
        roots.extend(reflog_oids(&repo.git_dir, repo.hash));
        if repo.git_dir != repo.common_dir {
            roots.extend(reflog_oids(&repo.common_dir, repo.hash));
        }
    }
    for argument in &parsed.arguments {
        if argument == "--" {
            continue;
        }
        roots.push(ori_core::revision::resolve(
            &repo,
            &argument.to_string_lossy(),
        )?);
    }
    let mut reachable = collect_objects(&repo, &roots, true)?
        .into_iter()
        .map(|object| object.oid(repo.hash))
        .collect::<Result<BTreeSet<_>>>()?;
    if parsed.boolean("expire") == Some(false) || parsed.is_set("no-expire") {
        return Ok(());
    }
    let expire = parsed
        .value("expire")
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "now".to_owned());
    let expire_at = parse_expire(&expire)?;
    // Objects created recently are temporary roots; keep their dependency closure
    // to avoid racing an in-flight object-producing command.
    let packed = packed_ids(&repo)?;
    let loose = loose_ids(&repo)?;
    let mut fresh = Vec::new();
    for oid in loose.difference(&packed) {
        let hex = oid.to_hex();
        let path = repo.objects_dir().join(&hex[..2]).join(&hex[2..]);
        if fs::metadata(path).is_ok_and(|metadata| metadata.mtime() >= expire_at) {
            fresh.push(*oid);
        }
    }
    reachable.extend(
        collect_objects(&repo, &fresh, true)?
            .into_iter()
            .map(|object| object.oid(repo.hash))
            .collect::<Result<Vec<_>>>()?,
    );
    for entry in fs::read_dir(repo.objects_dir()).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        if !entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_file()
        {
            continue;
        }
        if entry
            .metadata()
            .is_ok_and(|metadata| metadata.mtime() < expire_at)
            && !parsed.is_set("dry-run")
        {
            fs::remove_file(entry.path()).map_err(|error| error.to_string())?;
        }
    }
    for oid in loose.difference(&packed) {
        if reachable.contains(oid) {
            continue;
        }
        let hex = oid.to_hex();
        let path = repo.objects_dir().join(&hex[..2]).join(&hex[2..]);
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        if metadata.mtime() >= expire_at {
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

fn parse_expire(value: &str) -> Result<i64> {
    if value == "now" {
        return Ok(std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64
            + 1);
    }
    if value == "never" {
        return Ok(i64::MIN);
    }
    if value == "2 weeks ago" {
        return Ok(std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64
            - 14 * 24 * 60 * 60);
    }
    if let Some((amount, unit)) = value.split_once('.') {
        let amount = amount
            .parse::<i64>()
            .map_err(|_| Error::fatal("malformed expiration"))?;
        let unit = unit.trim_end_matches(".ago").trim_end_matches('s');
        let seconds = match unit {
            "minute" => 60,
            "hour" => 60 * 60,
            "day" => 24 * 60 * 60,
            "week" => 7 * 24 * 60 * 60,
            "month" => 30 * 24 * 60 * 60,
            "year" => 365 * 24 * 60 * 60,
            _ => return Err(Error::fatal("malformed expiration")),
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        return Ok(now.saturating_sub(amount.saturating_mul(seconds)));
    }
    if let Some(raw) = value.strip_prefix('@') {
        return raw
            .parse::<i64>()
            .map_err(|_| Error::fatal("invalid expire date"));
    }
    if value.bytes().all(|byte| byte.is_ascii_digit()) {
        return value
            .parse::<i64>()
            .map_err(|_| Error::fatal("invalid expire date"));
    }
    Ok(ori_core::date::parse(value)?.timestamp)
}

fn reflog_oids(git_dir: &std::path::Path, hash: ori_core::hash::HashKind) -> Vec<ObjectId> {
    let mut result = Vec::new();
    let mut pending = vec![git_dir.join("logs")];
    while let Some(path) = pending.pop() {
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        if metadata.is_dir() {
            if let Ok(entries) = fs::read_dir(path) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            }
        } else if let Ok(bytes) = fs::read(path) {
            for line in bytes.split(|byte| *byte == b'\n') {
                let mut fields = line.split(|byte| *byte == b' ');
                for _ in 0..2 {
                    if let Some(field) = fields.next()
                        && field.len() == hash.size() * 2
                        && let Ok(text) = std::str::from_utf8(field)
                        && let Ok(oid) = ObjectId::from_hex(hash, text)
                        && oid != ObjectId::null(hash)
                    {
                        result.push(oid);
                    }
                }
            }
        }
    }
    result
}
