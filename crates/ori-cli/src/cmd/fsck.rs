use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::Path;

use ori_core::config::Config;
use ori_core::index::Index;
use ori_core::object::{GitObject, ObjectKind};
use ori_core::packfile::PackIndex;
use ori_core::repo::Repository;
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git fsck [--full] [--strict] [--connectivity-only] [--unreachable] [--no-reflogs] [<object>...]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(None, "full", true, "check the full object database"),
    Opt::boolean(None, "root", false, "report root nodes"),
    Opt::boolean(None, "tags", false, "report tag objects"),
    Opt::boolean(None, "name-objects", true, "show object names"),
    Opt::boolean(None, "references", true, "check reference consistency"),
    Opt::boolean(None, "strict", false, "enable strict checking"),
    Opt::boolean(
        None,
        "connectivity-only",
        false,
        "check only object connectivity",
    ),
    Opt::boolean(None, "unreachable", false, "show unreachable objects"),
    Opt::boolean(None, "dangling", true, "show dangling objects"),
    Opt::boolean(None, "no-reflogs", false, "do not use reflogs as roots"),
    Opt::boolean(None, "cache", false, "use index objects as roots"),
    Opt::boolean(
        None,
        "lost-found",
        false,
        "write dangling objects to lost-found",
    ),
    Opt::boolean(None, "verbose", false, "be verbose"),
    Opt::boolean(None, "no-progress", false, "do not show progress"),
    Opt::boolean(None, "progress", true, "show progress"),
    Opt::boolean(Some('h'), "help", false, "show the help"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    let all = repo.all_object_ids()?;
    let connectivity_only = parsed.is_set("connectivity-only");
    let mut roots = Vec::new();
    if parsed.arguments.is_empty() {
        roots.extend(repo.enumerate_refs()?.into_values());
        if !parsed.is_set("no-reflogs") {
            roots.extend(reflog_oids(&repo.git_dir, repo.hash));
            if repo.git_dir != repo.common_dir {
                roots.extend(reflog_oids(&repo.common_dir, repo.hash));
            }
        }
        if parsed.is_set("cache")
            && let Ok(index) = Index::read(repo.git_dir.join("index"))
        {
            roots.extend(index.entries.iter().map(|entry| entry.oid));
        }
        if let Ok(head) = repo.resolve_ref("HEAD") {
            roots.push(head);
        }
    } else {
        for argument in &parsed.arguments {
            let name = argument.to_string_lossy();
            roots.push(ori_core::revision::resolve(&repo, &name)?);
        }
    }

    let mut reachable = BTreeSet::new();
    let mut used = BTreeSet::new();
    let mut pending = roots;
    let mut problems = Vec::new();
    let mut gitmodules_update_problems = Vec::new();
    while let Some(oid) = pending.pop() {
        if !reachable.insert(oid) {
            continue;
        }
        if connectivity_only {
            match repo.object_info(&oid) {
                Ok(info) if info.kind == ObjectKind::Blob => continue,
                Err(error) => {
                    problems.push(format!("missing object {oid}: {error}"));
                    continue;
                }
                _ => {}
            }
        }
        let object = match repo.read_object(&oid) {
            Ok(object) => object,
            Err(error) => {
                problems.push(format!("missing object {oid}: {error}"));
                continue;
            }
        };
        for warning in tree_warnings(&object, oid, repo.hash) {
            eprintln!("warning: {warning}");
        }
        if let Some(error) = gitmodules_update_problem(&repo, &object) {
            gitmodules_update_problems.push(error);
        }
        let references = match object_references(&object, repo.hash) {
            Ok(references) => references,
            Err(error) => {
                problems.push(format!("error in object {oid}: {error}"));
                Vec::new()
            }
        };
        for child in references {
            used.insert(child);
            if !all.contains(&child) {
                let kind = expected_kind(&object, child).unwrap_or("object");
                problems.push(format!("missing {kind} {child}"));
            } else {
                pending.push(child);
            }
        }
    }

    if parsed.is_set("unreachable") || parsed.boolean("dangling") != Some(false) {
        let mut unreachable = all.difference(&reachable).copied().collect::<Vec<_>>();
        let pack_order = packed_object_order(&repo)?;
        unreachable.sort_by_key(|oid| {
            pack_order
                .get(oid)
                .copied()
                .unwrap_or((usize::MAX, u64::MAX))
        });
        let mut objects = Vec::new();
        for oid in unreachable {
            if connectivity_only
                && repo
                    .object_info(&oid)
                    .is_ok_and(|info| info.kind == ObjectKind::Blob)
            {
                continue;
            }
            let Ok(object) = repo.read_object(&oid) else {
                continue;
            };
            if parsed.boolean("dangling") != Some(false)
                && let Ok(references) = object_references(&object, repo.hash)
            {
                used.extend(references);
            }
            objects.push((oid, object));
        }
        for (oid, object) in objects {
            if parsed.is_set("unreachable") {
                println!("unreachable {} {}", object.kind.as_str(), oid);
            }
            if parsed.boolean("dangling") != Some(false) && !used.contains(&oid) {
                println!("dangling {} {}", object.kind.as_str(), oid);
                if parsed.is_set("lost-found") {
                    let dir = repo.git_dir.join("lost-found").join(
                        if object.kind == ObjectKind::Commit {
                            "commit"
                        } else {
                            "other"
                        },
                    );
                    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                    let contents = if object.kind == ObjectKind::Blob {
                        object.data
                    } else {
                        oid.to_hex().into_bytes()
                    };
                    fs::write(dir.join(oid.to_hex()), contents).map_err(|e| e.to_string())?;
                }
            }
        }
    }
    if !problems.is_empty() || !gitmodules_update_problems.is_empty() {
        for problem in problems {
            eprintln!("error: {problem}");
        }
        for problem in &gitmodules_update_problems {
            eprintln!("{problem}");
        }
        return Err(Error::Exit(
            if gitmodules_update_problems.is_empty() {
                2
            } else {
                1
            },
            String::new(),
        ));
    }
    Ok(())
}

fn gitmodules_update_problem(repo: &Repository, tree: &GitObject) -> Option<String> {
    if tree.kind != ObjectKind::Tree {
        return None;
    }
    let mut position = 0;
    while position < tree.data.len() {
        let space = tree.data[position..]
            .iter()
            .position(|byte| *byte == b' ')?
            + position;
        let nul = tree.data[space + 1..].iter().position(|byte| *byte == 0)? + space + 1;
        let name = &tree.data[space + 1..nul];
        let start = nul + 1;
        let end = start.checked_add(repo.hash.size())?;
        let oid = ObjectId::from_bytes(repo.hash, tree.data.get(start..end)?).ok()?;
        let mode = &tree.data[position..space];
        if name == b".gitmodules" && matches!(mode, b"100644" | b"100755") {
            let object = repo.read_object(&oid).ok()?;
            if object.kind != ObjectKind::Blob {
                return None;
            }
            let contents = std::str::from_utf8(&object.data).ok()?;
            let config = Config::parse(contents, "object", "local").ok()?;
            for entry in config.entries {
                if entry.section.eq_ignore_ascii_case("submodule")
                    && entry.key.eq_ignore_ascii_case("update")
                    && let Some(value) = entry.value.filter(|value| value.starts_with('!'))
                {
                    return Some(format!(
                        "error in blob {oid}: gitmodulesUpdate: disallowed submodule update setting: {value}"
                    ));
                }
            }
            return None;
        }
        position = end;
    }
    None
}

fn object_references(object: &GitObject, hash: ori_core::hash::HashKind) -> Result<Vec<ObjectId>> {
    match object.kind {
        ObjectKind::Blob => Ok(Vec::new()),
        ObjectKind::Commit => {
            let mut result = Vec::new();
            for line in object.data.split(|b| *b == b'\n') {
                if line.is_empty() {
                    break;
                }
                if let Some(oid) = line
                    .strip_prefix(b"tree ")
                    .or_else(|| line.strip_prefix(b"parent "))
                {
                    result.push(parse_oid(oid, hash)?);
                }
            }
            Ok(result)
        }
        ObjectKind::Tag => {
            let line = object
                .data
                .split(|b| *b == b'\n')
                .find(|line| line.starts_with(b"object "))
                .ok_or("malformed tag object")?;
            Ok(vec![parse_oid(&line[7..], hash)?])
        }
        ObjectKind::Tree => {
            let mut result = Vec::new();
            let mut position = 0;
            while position < object.data.len() {
                let space = object.data[position..]
                    .iter()
                    .position(|b| *b == b' ')
                    .ok_or("malformed tree")?
                    + position;
                let nul = object.data[space + 1..]
                    .iter()
                    .position(|b| *b == 0)
                    .ok_or("malformed tree")?
                    + space
                    + 1;
                let start = nul + 1;
                let end = start.checked_add(hash.size()).ok_or("malformed tree")?;
                let raw = object.data.get(start..end).ok_or("truncated tree object")?;
                let oid = ObjectId::from_bytes(hash, raw)?;
                let mode = &object.data[position..space];
                if mode == b"40000"
                    || mode == b"040000"
                    || mode == b"100644"
                    || mode == b"100755"
                    || mode == b"120000"
                {
                    result.push(oid);
                }
                position = end;
            }
            Ok(result)
        }
    }
}

fn packed_object_order(repo: &Repository) -> Result<HashMap<ObjectId, (usize, u64)>> {
    let mut result = HashMap::new();
    let mut pack_number = 0;
    for objects in repo.object_directories()? {
        let pack_dir = objects.join("pack");
        let Ok(entries) = fs::read_dir(pack_dir) else {
            continue;
        };
        let mut indexes = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "idx"))
            .collect::<Vec<_>>();
        indexes.sort();
        for path in indexes {
            let index = PackIndex::parse(
                &fs::read(path).map_err(|error| error.to_string())?,
                repo.hash,
            )?;
            for entry in index.entries() {
                result.insert(entry.oid, (pack_number, entry.offset));
            }
            pack_number += 1;
        }
    }
    Ok(result)
}

fn parse_oid(bytes: &[u8], hash: ori_core::hash::HashKind) -> Result<ObjectId> {
    let value = std::str::from_utf8(bytes).map_err(|_| "invalid object id")?;
    ObjectId::from_hex(hash, value)
}

fn expected_kind(_parent: &GitObject, _child: ObjectId) -> Option<&'static str> {
    None
}

fn tree_warnings(object: &GitObject, oid: ObjectId, hash: ori_core::hash::HashKind) -> Vec<String> {
    if object.kind != ObjectKind::Tree {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    let mut position = 0;
    while position < object.data.len() {
        let Some(space) = object.data[position..]
            .iter()
            .position(|byte| *byte == b' ')
            .map(|n| position + n)
        else {
            break;
        };
        let Some(nul) = object
            .data
            .get(space + 1..)
            .and_then(|tail| tail.iter().position(|byte| *byte == 0))
            .map(|n| space + 1 + n)
        else {
            break;
        };
        let name = &object.data[space + 1..nul];
        if name.eq_ignore_ascii_case(b".git") {
            warnings.push(format!("tree {oid}: contains '.git' entry"));
        }
        position = nul.saturating_add(1 + hash.size());
        if position > object.data.len() {
            break;
        }
    }
    warnings
}

fn reflog_oids(git_dir: &Path, hash: ori_core::hash::HashKind) -> Vec<ObjectId> {
    let mut result = Vec::new();
    let root = git_dir.join("logs");
    let mut pending = vec![root];
    while let Some(path) = pending.pop() {
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        if metadata.is_dir() {
            if let Ok(entries) = fs::read_dir(path) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            }
        } else if let Ok(contents) = fs::read(path) {
            for line in contents.split(|b| *b == b'\n') {
                let fields = line.split(|b| *b == b' ').collect::<Vec<_>>();
                for value in fields.iter().take(2) {
                    if value.len() == hash.size() * 2
                        && let Ok(oid) = parse_oid(value, hash)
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

#[allow(dead_code)]
fn refs_as_roots(repo: &Repository) -> Result<BTreeMap<String, ObjectId>> {
    repo.enumerate_refs()
}
