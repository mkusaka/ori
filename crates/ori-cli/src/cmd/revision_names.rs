use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::io::{self, Read};

use ori_core::object::ObjectKind;
use ori_core::object::typed::Tag;
use ori_core::repo::Repository;
use ori_core::revision;
use ori_core::wildmatch::wildmatch_str;
use ori_core::{Error, ObjectId, Result};

type NameDistances = BTreeMap<ObjectId, (usize, Vec<usize>)>;
type NamedRef = (String, ObjectId, NameDistances);

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!("error: {}", message.into()))
}

fn peel_commit(repo: &Repository, mut oid: ObjectId) -> Result<Option<ObjectId>> {
    for _ in 0..32 {
        let object = repo.read_object(&oid)?;
        match object.kind {
            ObjectKind::Commit => return Ok(Some(oid)),
            ObjectKind::Tag => oid = Tag::parse(&object.data, repo.hash)?.object,
            _ => return Ok(None),
        }
    }
    Err(Error::fatal("tag peeling exceeded maximum depth"))
}

fn shortest_abbreviation(repo: &Repository, oid: ObjectId, minimum: usize) -> Result<String> {
    let hex = oid.to_hex();
    let all = repo.all_object_ids()?;
    for length in minimum.max(4)..=hex.len() {
        let prefix = &hex[..length];
        if all
            .iter()
            .filter(|candidate| candidate.to_hex().starts_with(prefix))
            .count()
            == 1
        {
            return Ok(prefix.to_owned());
        }
    }
    Ok(hex)
}

fn ancestry_distances(
    repo: &Repository,
    start: ObjectId,
) -> Result<BTreeMap<ObjectId, (usize, Vec<usize>)>> {
    let mut result = BTreeMap::new();
    let mut queue = VecDeque::from([(start, Vec::new())]);
    while let Some((oid, path)) = queue.pop_front() {
        if result.contains_key(&oid) {
            continue;
        }
        result.insert(oid, (path.len(), path.clone()));
        let commit = revision::read_commit(repo, oid)?;
        for (index, parent) in commit.parents.into_iter().enumerate() {
            let mut next = path.clone();
            next.push(index + 1);
            queue.push_back((parent, next));
        }
    }
    Ok(result)
}

fn suffix(path: &[usize]) -> String {
    let mut out = String::new();
    let mut first_parent_steps = 0;
    for parent in path {
        if *parent == 1 {
            first_parent_steps += 1;
        } else {
            if first_parent_steps > 0 {
                out.push('~');
                if first_parent_steps > 1 {
                    out.push_str(&first_parent_steps.to_string());
                }
                first_parent_steps = 0;
            }
            out.push('^');
            out.push_str(&parent.to_string());
        }
    }
    if first_parent_steps > 0 {
        out.push('~');
        if first_parent_steps > 1 {
            out.push_str(&first_parent_steps.to_string());
        }
    }
    out
}

fn short_ref(name: &str, tags_only: bool, name_only: bool) -> String {
    if let Some(tag) = name.strip_prefix("refs/tags/") {
        if tags_only || name_only {
            tag.to_owned()
        } else {
            format!("tags/{tag}")
        }
    } else if let Some(branch) = name.strip_prefix("refs/heads/") {
        branch.to_owned()
    } else if let Some(remote) = name.strip_prefix("refs/remotes/") {
        remote.to_owned()
    } else {
        name.to_owned()
    }
}

fn ref_matches(name: &str, patterns: &[String], exclusions: &[String]) -> bool {
    let short = name.strip_prefix("refs/").unwrap_or(name);
    let included = patterns.is_empty()
        || patterns
            .iter()
            .any(|pattern| wildmatch_str(pattern, name, 0) || wildmatch_str(pattern, short, 0));
    included
        && !exclusions
            .iter()
            .any(|pattern| wildmatch_str(pattern, name, 0) || wildmatch_str(pattern, short, 0))
}

pub fn describe(args: &[OsString]) -> Result<()> {
    let mut tags = false;
    let mut all = false;
    let mut always = false;
    let mut long = false;
    let mut exact = false;
    let mut abbrev = 7usize;
    let mut patterns = Vec::new();
    let mut exclusions = Vec::new();
    let mut revisions = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].to_string_lossy();
        match arg.as_ref() {
            "--tags" => tags = true,
            "--all" => all = true,
            "--always" => always = true,
            "--long" => long = true,
            "--exact-match" | "--candidates=0" => exact = true,
            "--match" => {
                index += 1;
                patterns.push(
                    args.get(index)
                        .ok_or_else(|| usage("--match requires a pattern"))?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "--exclude" => {
                index += 1;
                exclusions.push(
                    args.get(index)
                        .ok_or_else(|| usage("--exclude requires a pattern"))?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            value if value.starts_with("--match=") => patterns.push(value[8..].to_owned()),
            value if value.starts_with("--exclude=") => exclusions.push(value[10..].to_owned()),
            value if value.starts_with("--abbrev=") => {
                abbrev = value[9..].parse().map_err(|_| usage("invalid --abbrev"))?
            }
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown option: {value}")));
            }
            value => revisions.push(value.to_owned()),
        }
        index += 1;
    }
    if revisions.is_empty() {
        revisions.push("HEAD".into());
    }
    let repo = Repository::discover()?;
    let refs = repo.enumerate_refs()?;
    for input in revisions {
        let oid = revision::resolve(&repo, &input)?;
        let target = peel_commit(&repo, oid)?
            .ok_or_else(|| Error::fatal(format!("cannot describe '{input}'")))?;
        let distances = ancestry_distances(&repo, target)?;
        let mut candidates = Vec::new();
        for (refname, ref_oid) in &refs {
            let is_tag = refname.starts_with("refs/tags/");
            if (!all && !is_tag)
                || (!tags && is_tag && repo.read_object(ref_oid)?.kind != ObjectKind::Tag)
            {
                continue;
            }
            if !is_tag && !all {
                continue;
            }
            let short = short_ref(refname, true, true);
            if !ref_matches(refname, &patterns, &exclusions)
                || !ref_matches(&short, &patterns, &exclusions)
            {
                continue;
            }
            if let Some(commit) = peel_commit(&repo, *ref_oid)?
                && let Some((distance, _)) = distances.get(&commit)
            {
                candidates.push((*distance, short, commit));
            }
        }
        candidates.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
        if let Some((distance, name, _)) = candidates.into_iter().next() {
            if distance == 0 && !long {
                println!("{name}");
            } else {
                let short = shortest_abbreviation(&repo, target, abbrev)?;
                println!("{name}-{distance}-g{short}");
            }
        } else if always {
            println!("{}", shortest_abbreviation(&repo, target, abbrev)?);
        } else if exact {
            return Err(Error::fatal(format!("no tag exactly matches '{input}'")));
        } else {
            return Err(Error::fatal("No names found, cannot describe anything."));
        }
    }
    Ok(())
}

pub fn name_rev(args: &[OsString]) -> Result<()> {
    let mut tags_only = false;
    let mut name_only = false;
    let mut no_undefined = false;
    let mut always = false;
    let mut all = false;
    let mut annotate_stdin = false;
    let mut patterns = Vec::new();
    let mut exclusions = Vec::new();
    let mut revisions = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].to_string_lossy();
        match arg.as_ref() {
            "--tags" => tags_only = true,
            "--name-only" => name_only = true,
            "--no-undefined" => no_undefined = true,
            "--always" => always = true,
            "--all" => all = true,
            "--annotate-stdin" | "--stdin" => annotate_stdin = true,
            "--refs" => {
                index += 1;
                patterns.push(
                    args.get(index)
                        .ok_or_else(|| usage("--refs requires a pattern"))?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "--exclude" => {
                index += 1;
                exclusions.push(
                    args.get(index)
                        .ok_or_else(|| usage("--exclude requires a pattern"))?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            value if value.starts_with("--refs=") => patterns.push(value[7..].to_owned()),
            value if value.starts_with("--exclude=") => exclusions.push(value[10..].to_owned()),
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown option: {value}")));
            }
            value => revisions.push(value.to_owned()),
        }
        index += 1;
    }
    let repo = Repository::discover()?;
    let refs = repo.enumerate_refs()?;
    let mut names = Vec::new();
    for (refname, oid) in refs {
        if tags_only && !refname.starts_with("refs/tags/") {
            continue;
        }
        if !ref_matches(&refname, &patterns, &exclusions) {
            continue;
        }
        if let Some(commit) = peel_commit(&repo, oid)? {
            names.push((refname, commit, ancestry_distances(&repo, commit)?));
        }
    }
    if all {
        let tips = names.iter().map(|(_, oid, _)| *oid).collect::<Vec<_>>();
        for (oid, _) in revision::reachable_commits(&repo, &tips, false)? {
            if let Some(name) = best_name(oid, &names, tags_only, name_only) {
                println!("{} {}", oid, name);
            }
        }
        return Ok(());
    }
    if annotate_stdin {
        let mut input = String::new();
        io::stdin().read_to_string(&mut input)?;
        print!("{}", annotate(&repo, &input, &names, tags_only, name_only)?);
        return Ok(());
    }
    if revisions.is_empty() {
        return Err(usage("at least one revision is required"));
    }
    for input in revisions {
        let resolved = revision::resolve(&repo, &input).and_then(|oid| {
            peel_commit(&repo, oid)
                .and_then(|value| value.ok_or_else(|| Error::fatal("not a commit")))
        });
        match resolved {
            Ok(oid) => {
                if let Some(name) = best_name(oid, &names, tags_only, name_only) {
                    if name_only {
                        println!("{name}");
                    } else {
                        println!("{input} {name}");
                    }
                } else if always {
                    println!("{}", shortest_abbreviation(&repo, oid, 7)?);
                } else if no_undefined {
                    return Err(Error::fatal(format!("cannot find a name for '{input}'")));
                } else if name_only {
                    println!("undefined");
                } else {
                    println!("{input} undefined");
                }
            }
            Err(error) if !no_undefined => {
                if name_only {
                    println!("undefined");
                } else {
                    println!("{input} undefined");
                }
                let _ = error;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn best_name(
    target: ObjectId,
    names: &[NamedRef],
    tags_only: bool,
    name_only: bool,
) -> Option<String> {
    names
        .iter()
        .filter_map(|(refname, _, distances)| {
            distances.get(&target).map(|(distance, path)| {
                let base = short_ref(refname, tags_only, name_only);
                let suffix = suffix(path);
                let name = if suffix.is_empty() {
                    base
                } else {
                    format!("{base}{suffix}")
                };
                (*distance, name)
            })
        })
        .min_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)))
        .map(|(_, name)| name)
}

fn annotate(
    repo: &Repository,
    input: &str,
    names: &[NamedRef],
    tags_only: bool,
    name_only: bool,
) -> Result<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let remaining = bytes.len() - index;
        let length = if remaining >= 64
            && bytes[index..index + 64].iter().all(u8::is_ascii_hexdigit)
        {
            64
        } else if remaining >= 40 && bytes[index..index + 40].iter().all(u8::is_ascii_hexdigit) {
            40
        } else {
            out.push(bytes[index]);
            index += 1;
            continue;
        };
        let hex = std::str::from_utf8(&bytes[index..index + length]).unwrap_or_default();
        let replacement = ObjectId::from_hex(repo.hash, hex)
            .ok()
            .and_then(|oid| peel_commit(repo, oid).ok().flatten())
            .and_then(|oid| best_name(oid, names, tags_only, name_only));
        if let Some(name) = replacement {
            if name_only {
                out.extend_from_slice(name.as_bytes());
            } else {
                out.extend_from_slice(&bytes[index..index + length]);
                out.extend_from_slice(format!(" ({name})").as_bytes());
            }
            index += length;
        } else {
            out.extend_from_slice(&bytes[index..index + length]);
            index += length;
        }
    }
    String::from_utf8(out).map_err(|error| error.to_string().into())
}
