use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, VecDeque};
use std::io::{self, Read};

use ori_core::object::ObjectKind;
use ori_core::object::typed::Tag;
use ori_core::repo::Repository;
use ori_core::revision;
use ori_core::wildmatch::wildmatch_str;
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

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

fn describe_date(repo: &Repository, oid: ObjectId) -> Result<i64> {
    let object = repo.read_object(&oid)?;
    let field = if object.kind == ObjectKind::Tag {
        "tagger"
    } else {
        "committer"
    };
    let prefix = format!("{field} ");
    Ok(object
        .data
        .split(|byte| *byte == b'\n')
        .take_while(|line| !line.is_empty())
        .find_map(|line| line.strip_prefix(prefix.as_bytes()))
        .and_then(|value| std::str::from_utf8(value).ok())
        .and_then(|value| value.split_whitespace().rev().nth(1))
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0))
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
        for (index, parent) in revision::commit_parents(repo, oid)?.into_iter().enumerate() {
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
                out.push_str(&first_parent_steps.to_string());
                first_parent_steps = 0;
            }
            out.push('^');
            out.push_str(&parent.to_string());
        }
    }
    if first_parent_steps > 0 {
        out.push('~');
        out.push_str(&first_parent_steps.to_string());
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

pub(super) const DESCRIBE_USAGE: &str = "usage: git describe [<options>] <committish>...";
pub(super) const DESCRIBE_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(None, "tags", false, "consider lightweight tags"),
    Opt::boolean(None, "all", false, "consider all refs"),
    Opt::boolean(
        None,
        "always",
        false,
        "show abbreviated commit object as fallback",
    ),
    Opt::boolean(None, "long", false, "always output long format"),
    Opt::boolean(None, "exact-match", false, "only output exact matches"),
    Opt::integer(None, "candidates", "n", false, "consider up to n commits"),
    Opt::string_list(
        None,
        "match",
        "pattern",
        false,
        "only consider tags matching pattern",
    ),
    Opt::string_list(
        None,
        "exclude",
        "pattern",
        false,
        "do not consider tags matching pattern",
    ),
    Opt::integer(
        None,
        "abbrev",
        "n",
        false,
        "use n digits to display object names",
    ),
];
pub(super) const NAME_REV_USAGE: &str = "usage: git name-rev [<options>] <committish>...";
pub(super) const NAME_REV_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(None, "tags", false, "only use tags to name the commits"),
    Opt::boolean(None, "name-only", false, "print only the name"),
    Opt::boolean(
        None,
        "no-undefined",
        false,
        "die if a reference is undefined",
    ),
    Opt::boolean(
        None,
        "always",
        false,
        "show abbreviated commit object as fallback",
    ),
    Opt::boolean(
        None,
        "all",
        false,
        "list all commits reachable from all refs",
    ),
    Opt::boolean(
        None,
        "annotate-stdin",
        false,
        "transform object names in stdin",
    ),
    Opt::boolean(None, "stdin", false, "transform object names in stdin"),
    Opt::string_list(
        None,
        "refs",
        "pattern",
        false,
        "only use refs matching pattern",
    ),
    Opt::string_list(
        None,
        "exclude",
        "pattern",
        false,
        "exclude refs matching pattern",
    ),
];

pub fn describe(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{DESCRIBE_USAGE}\n")));
    }
    let tags = parsed.is_set("tags");
    let all = parsed.is_set("all");
    let always = parsed.is_set("always");
    let long = parsed.is_set("long");
    let candidate_limit = parsed.integer("candidates").unwrap_or(10).max(0) as usize;
    let exact = parsed.is_set("exact-match") || candidate_limit == 0;
    let patterns = parsed
        .values("match")
        .into_iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let exclusions = parsed
        .values("exclude")
        .into_iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let mut revisions = parsed
        .arguments
        .iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    if revisions.is_empty() {
        revisions.push("HEAD".into());
    }
    let repo = Repository::discover()?;
    let abbrev = parsed
        .integer("abbrev")
        .map(|length| length.max(0) as usize)
        .map_or_else(|| repo.abbreviation_length(), Ok)?;
    let refs = repo.enumerate_refs()?;
    for input in revisions {
        let oid = revision::resolve(&repo, &input)?;
        let target = peel_commit(&repo, oid)?
            .ok_or_else(|| Error::fatal(format!("cannot describe '{input}'")))?;
        let distances = ancestry_distances(&repo, target)?;
        let mut candidates = Vec::new();
        for (refname, ref_oid) in &refs {
            let is_tag = refname.starts_with("refs/tags/");
            let ref_object = repo.read_object(ref_oid)?;
            if (!all && !is_tag) || (!all && !tags && is_tag && ref_object.kind != ObjectKind::Tag)
            {
                continue;
            }
            if !is_tag && !all {
                continue;
            }
            let short = if all {
                refname.strip_prefix("refs/").unwrap_or(refname).to_owned()
            } else {
                short_ref(refname, true, true)
            };
            if !ref_matches(refname, &patterns, &exclusions)
                || !ref_matches(&short, &patterns, &exclusions)
            {
                continue;
            }
            if let Some(commit) = peel_commit(&repo, *ref_oid)?
                && let Some((distance, _)) = distances.get(&commit)
            {
                candidates.push((*distance, describe_date(&repo, *ref_oid)?, short, commit));
            }
        }
        let exact_match = candidates
            .iter()
            .filter(|candidate| candidate.0 == 0)
            .max_by(|left, right| left.1.cmp(&right.1).then_with(|| right.2.cmp(&left.2)))
            .cloned();
        if let Some((_, _, name, _)) = exact_match.filter(|_| !long) {
            println!("{name}");
            continue;
        }
        if exact && candidates.iter().all(|candidate| candidate.0 != 0) {
            return Err(Error::fatal(format!("no tag exactly matches '{input}'")));
        }
        candidates.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.2.cmp(&right.2)));
        candidates.truncate(candidate_limit.max(1));
        let target_ancestors = revision::reachable_commit_ids(&repo, &[target], false)?;
        let mut measured = Vec::with_capacity(candidates.len());
        for (_, date, name, commit) in candidates {
            let candidate_ancestors = revision::reachable_commit_ids(&repo, &[commit], false)?;
            let distance = target_ancestors.difference(&candidate_ancestors).count();
            measured.push((distance, date, name));
        }
        measured.sort_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| right.1.cmp(&left.1))
                .then_with(|| left.2.cmp(&right.2))
        });
        if let Some((distance, _, name)) = measured.into_iter().next() {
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

pub fn name_rev(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{NAME_REV_USAGE}\n")));
    }
    let tags_only = parsed.is_set("tags");
    let name_only = parsed.is_set("name-only");
    let no_undefined = parsed.is_set("no-undefined");
    let always = parsed.is_set("always");
    let all = parsed.is_set("all");
    let annotate_stdin = parsed.is_set("annotate-stdin") || parsed.is_set("stdin");
    let patterns = parsed
        .values("refs")
        .into_iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let exclusions = parsed
        .values("exclude")
        .into_iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let revisions = parsed
        .arguments
        .iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let repo = Repository::discover()?;
    let refs = repo.enumerate_refs()?;
    let mut named_tips = Vec::new();
    for (refname, oid) in refs {
        if tags_only && !refname.starts_with("refs/tags/") {
            continue;
        }
        if !ref_matches(&refname, &patterns, &exclusions) {
            continue;
        }
        if let Some(commit) = peel_commit(&repo, oid)? {
            named_tips.push((short_ref(&refname, tags_only, name_only), commit));
        }
    }
    let names = shared_name_walk(&repo, &named_tips)?;
    if all {
        let tips = named_tips.iter().map(|(_, oid)| *oid).collect::<Vec<_>>();
        for (oid, _) in revision::reachable_commits(&repo, &tips, false)? {
            if let Some((_, _, name)) = names.get(&oid) {
                println!("{} {}", oid, name);
            }
        }
        return Ok(());
    }
    if annotate_stdin {
        let mut input = String::new();
        io::stdin().read_to_string(&mut input)?;
        print!("{}", annotate(&repo, &input, &names, name_only)?);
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
                if let Some((_, _, name)) = names.get(&oid) {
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

fn shared_name_walk(
    repo: &Repository,
    named_tips: &[(String, ObjectId)],
) -> Result<BTreeMap<ObjectId, (usize, usize, String)>> {
    let mut pending = BinaryHeap::new();
    for (base, oid) in named_tips {
        pending.push(Reverse((
            0_usize,
            0_usize,
            base.clone(),
            *oid,
            Vec::<usize>::new(),
            base.clone(),
        )));
    }
    let mut names = BTreeMap::<ObjectId, (usize, usize, String)>::new();
    while let Some(Reverse((secondary_parents, distance, name, oid, path, base))) = pending.pop() {
        let candidate = (secondary_parents, distance, name.clone());
        if names.get(&oid).is_some_and(|current| current < &candidate) {
            continue;
        }
        let improved = names.get(&oid) != Some(&candidate);
        if !improved {
            continue;
        }
        names.insert(oid, candidate);
        for (index, parent) in revision::commit_parents(repo, oid)?.into_iter().enumerate() {
            let mut parent_path = path.clone();
            parent_path.push(index + 1);
            let suffix = suffix(&parent_path);
            let parent_name = if suffix.is_empty() {
                base.clone()
            } else {
                format!("{base}{suffix}")
            };
            pending.push(Reverse((
                secondary_parents + usize::from(index > 0),
                distance + 1,
                parent_name,
                parent,
                parent_path,
                base.clone(),
            )));
        }
    }
    Ok(names)
}

fn annotate(
    repo: &Repository,
    input: &str,
    names: &BTreeMap<ObjectId, (usize, usize, String)>,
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
            .and_then(|oid| names.get(&oid).map(|(_, _, name)| name.clone()));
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
