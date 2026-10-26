use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;

use ori_core::config::{Config, is_true};
use ori_core::date::format_date;
use ori_core::object::typed::Commit;
use ori_core::repo::Repository;
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git blame [<options>] [<rev-opts>] [<rev>] [--] <file>";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(
        Some('p'),
        "porcelain",
        false,
        "show in a machine-readable format",
    ),
    Opt::boolean(
        None,
        "line-porcelain",
        false,
        "show porcelain format with per-line headers",
    ),
    Opt::boolean(
        Some('s'),
        "short",
        false,
        "suppress author name and timestamp",
    ),
    Opt::boolean(
        Some('e'),
        "show-email",
        false,
        "show author email instead of name",
    ),
    Opt::boolean(
        Some('w'),
        "ignore-space-change",
        false,
        "ignore whitespace when comparing lines",
    ),
    Opt::string_list(
        Some('L'),
        "L",
        "range",
        false,
        "annotate only the specified line range",
    ),
    Opt::boolean(
        Some('M'),
        "find-moves",
        false,
        "detect moved lines within a file",
    ),
    Opt::boolean(
        Some('C'),
        "find-copies",
        false,
        "detect copied lines from other files",
    ),
    Opt::boolean(
        None,
        "root",
        false,
        "do not treat root commits as boundaries",
    ),
    Opt::boolean(Some('l'), "long", false, "show long object names"),
    Opt::boolean(Some('t'), "show-timestamps", false, "show raw timestamps"),
    Opt::boolean(None, "show-name", false, "show filename in the output"),
    Opt::boolean(None, "show-number", false, "show line numbers"),
    Opt::boolean(
        None,
        "reverse",
        false,
        "walk history forward instead of backward",
    ),
    Opt::string(
        None,
        "ignore-rev",
        "rev",
        false,
        "ignore revision when assigning blame",
    ),
    Opt::string(
        None,
        "ignore-revs-file",
        "file",
        false,
        "ignore revisions listed in file",
    ),
    Opt::string(None, "contents", "file", false, "annotate file contents"),
    Opt::boolean(None, "incremental", false, "show incremental blame output"),
];

pub fn run(parsed: ParsedArgs, _annotate: bool) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    let args = parsed
        .arguments
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let mut range = None;
    for value in parsed.values("L") {
        range = parse_range(&value.to_string_lossy()).or(range);
    }
    let mut revision = "HEAD".to_owned();
    let mut reverse_end = None;
    let mut file = None;
    for arg in args {
        if arg == "--" {
            continue;
        }
        if parsed.is_set("reverse")
            && let Some((start, end)) = arg.split_once("..")
        {
            revision = start.to_owned();
            reverse_end = Some(ori_core::revision::resolve(&repo, end)?);
        } else if let Some(r) = parse_range(&arg) {
            range = Some(r);
        } else if file.is_none() {
            if ori_core::revision::resolve(&repo, &arg).is_ok() {
                revision = arg;
            } else {
                file = Some(arg);
            }
        } else {
            file = Some(arg);
        }
    }
    let file = file.ok_or_else(|| Error::Usage(format!("error: no file specified\n{USAGE}")))?;
    let tip = ori_core::revision::resolve(&repo, &revision)?;
    let (target_path, final_data) = target_blob(&repo, tip, &file)?;
    let final_lines = split_lines(&final_data);
    let mut chain = Vec::<(ObjectId, Commit, ObjectId)>::new();
    let mut current = tip;
    let mut seen = BTreeSet::new();
    loop {
        if !seen.insert(current) {
            break;
        }
        let commit = ori_core::revision::read_commit(&repo, current)?;
        let Some((_, _, blob_oid)) =
            ori_core::tree_diff::tree_entry_oid(&repo, commit.tree, &target_path)?
        else {
            break;
        };
        chain.push((current, commit.clone(), blob_oid));
        let Some(parent) = commit.parents.first().copied() else {
            break;
        };
        current = parent;
    }
    chain.reverse();
    let indent_heuristic = Config::read_all(Some(&repo))?
        .value("diff.indentHeuristic")
        .is_none_or(is_true);
    let mut previous_blob = None;
    let mut previous_data = Vec::new();
    let mut origins: Vec<ObjectId> = Vec::new();
    for (oid, _commit, blob_oid) in &chain {
        if previous_blob == Some(*blob_oid) {
            continue;
        }
        let content = repo.read_object(blob_oid)?.data;
        origins = map_lines(
            &content,
            &previous_data,
            &origins,
            *oid,
            parsed.is_set("ignore-space-change"),
            indent_heuristic,
        );
        previous_data = content;
        previous_blob = Some(*blob_oid);
    }
    if origins.len() != final_lines.len() {
        origins = vec![tip; final_lines.len()];
    }
    let abbreviation_lengths = if parsed.is_set("long") {
        HashMap::new()
    } else {
        short_oid_lengths(&repo, &origins)?
    };
    if let Some(end) = reverse_end {
        origins = vec![end; final_lines.len()];
    }
    let ignored = ignored_revisions(&repo, &parsed)?;
    for origin in &mut origins {
        if ignored.contains(origin) {
            *origin = tip;
        }
    }
    let first = range.map(|r| r.0.max(1)).unwrap_or(1);
    let last = range
        .map(|r| r.1.min(final_lines.len()))
        .unwrap_or(final_lines.len());
    let mut output = Vec::new();
    let line_width = final_lines.len().to_string().len();
    let mut previous_group = None;
    for (idx, line) in final_lines.iter().enumerate() {
        let line_no = idx + 1;
        if line_no < first || line_no > last {
            continue;
        }
        let oid = origins.get(idx).copied().unwrap_or(tip);
        let commit = ori_core::revision::read_commit(&repo, oid)?;
        if parsed.is_set("line-porcelain") || parsed.is_set("porcelain") {
            let line_porcelain = parsed.is_set("line-porcelain");
            let group_start = previous_group != Some(oid);
            let group_count = origins
                .iter()
                .enumerate()
                .skip(idx)
                .take_while(|(n, id)| *n < last && **id == oid)
                .count();
            if group_start {
                output.extend_from_slice(
                    format!("{} {} {} {}\n", oid, line_no, line_no, group_count).as_bytes(),
                );
            } else {
                output.extend_from_slice(format!("{} {} {}\n", oid, line_no, line_no).as_bytes());
            }
            if group_start || line_porcelain {
                output.extend_from_slice(
                    format!("author {}\n", String::from_utf8_lossy(&commit.author.name)).as_bytes(),
                );
                output.extend_from_slice(
                    format!(
                        "author-mail <{}>\n",
                        String::from_utf8_lossy(&commit.author.email)
                    )
                    .as_bytes(),
                );
                output.extend_from_slice(
                    format!("author-time {}\n", commit.author.date.timestamp).as_bytes(),
                );
                output.extend_from_slice(
                    format!(
                        "author-tz {}\n",
                        timezone(commit.author.date.offset_minutes)
                    )
                    .as_bytes(),
                );
                output.extend_from_slice(
                    format!(
                        "committer {}\n",
                        String::from_utf8_lossy(&commit.committer.name)
                    )
                    .as_bytes(),
                );
                output.extend_from_slice(
                    format!(
                        "committer-mail <{}>\n",
                        String::from_utf8_lossy(&commit.committer.email)
                    )
                    .as_bytes(),
                );
                output.extend_from_slice(
                    format!("committer-time {}\n", commit.committer.date.timestamp).as_bytes(),
                );
                output.extend_from_slice(
                    format!(
                        "committer-tz {}\n",
                        timezone(commit.committer.date.offset_minutes)
                    )
                    .as_bytes(),
                );
                output.extend_from_slice(
                    format!(
                        "summary {}\n",
                        String::from_utf8_lossy(
                            commit
                                .message
                                .split(|b| *b == b'\n')
                                .next()
                                .unwrap_or_default()
                        )
                    )
                    .as_bytes(),
                );
                if commit.parents.is_empty() {
                    output.extend_from_slice(b"boundary\n");
                } else if let Some(parent) = commit.parents.first() {
                    output.extend_from_slice(
                        format!(
                            "previous {} {}\n",
                            parent,
                            String::from_utf8_lossy(&target_path)
                        )
                        .as_bytes(),
                    );
                }
                output.extend_from_slice(
                    format!("filename {}\n", String::from_utf8_lossy(&target_path)).as_bytes(),
                );
            }
            output.push(b'\t');
            output.extend_from_slice(line);
            output.push(b'\n');
            previous_group = Some(oid);
        } else if _annotate {
            let full = oid.to_hex();
            let hash = if parsed.is_set("long") {
                full.clone()
            } else {
                full[..7.min(full.len())].to_owned()
            };
            let date = format_date(commit.author.date, "iso", commit.author.date.timestamp)?;
            output.extend_from_slice(
                format!(
                    "{hash}\t(  {}\t{date}\t{line_no})",
                    String::from_utf8_lossy(&commit.author.name)
                )
                .as_bytes(),
            );
            output.extend_from_slice(line);
            output.push(b'\n');
        } else if parsed.is_set("show-number") {
            output.extend_from_slice(
                format!(
                    "{} {}\t",
                    short_oid(
                        &abbreviation_lengths,
                        oid,
                        parsed.is_set("long"),
                        commit.parents.is_empty(),
                    ),
                    line_no
                )
                .as_bytes(),
            );
            output.extend_from_slice(line);
            output.push(b'\n');
        } else {
            let mut hash = if parsed.is_set("reverse") && !parsed.is_set("long") {
                let hex = oid.to_hex();
                hex[..7.min(hex.len())].to_owned()
            } else {
                short_oid(
                    &abbreviation_lengths,
                    oid,
                    parsed.is_set("long"),
                    commit.parents.is_empty(),
                )
            };
            if commit.parents.is_empty() && !parsed.is_set("root") && !parsed.is_set("reverse") {
                hash.insert(0, '^');
            }
            output.extend_from_slice(hash.as_bytes());
            output.push(b' ');
            output.push(b'(');
            if parsed.is_set("show-email") {
                output.extend_from_slice(
                    format!("<{}>", String::from_utf8_lossy(&commit.author.email)).as_bytes(),
                );
            } else if !parsed.is_set("short") {
                output.extend_from_slice(String::from_utf8_lossy(&commit.author.name).as_bytes());
            }
            if !parsed.is_set("short") {
                output.push(b' ');
                let date = if parsed.is_set("show-timestamps") {
                    commit.author.date.timestamp.to_string()
                } else {
                    format_date(commit.author.date, "iso", commit.author.date.timestamp)?
                };
                output.extend_from_slice(date.as_bytes());
                output.push(b' ');
            }
            output.extend_from_slice(format!("{line_no:>line_width$}) ").as_bytes());
            output.extend_from_slice(line);
            output.push(b'\n');
        }
    }
    use std::io::Write;
    std::io::stdout().lock().write_all(&output)?;
    Ok(())
}

fn target_blob(repo: &Repository, commit: ObjectId, path: &str) -> Result<(Vec<u8>, Vec<u8>)> {
    if let Some(entry) = ori_core::tree_diff::tree_entry(repo, &commit.to_hex(), path.as_bytes())? {
        return Ok((entry.path, entry.data));
    }
    let tree = ori_core::tree_diff::tree_snapshot(repo, &commit.to_hex())?;
    let path_bytes = path.as_bytes();
    let entry = tree
        .iter()
        .find(|(p, _)| p.as_slice() == path_bytes || p.ends_with(path_bytes))
        .map(|(p, e)| (p.clone(), e.clone()))
        .ok_or_else(|| Error::fatal(format!("cannot stat '{path}': No such file or directory")))?;
    Ok((entry.0, repo.read_object(&entry.1.oid)?.data))
}
fn split_lines(bytes: &[u8]) -> Vec<Vec<u8>> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut lines = bytes.split(|byte| *byte == b'\n').collect::<Vec<_>>();
    if bytes.ends_with(b"\n") {
        lines.pop();
    }
    lines.into_iter().map(<[u8]>::to_vec).collect()
}
fn map_lines(
    new: &[u8],
    parent: &[u8],
    parent_origins: &[ObjectId],
    current: ObjectId,
    ignore_space: bool,
    indent_heuristic: bool,
) -> Vec<ObjectId> {
    let line_count = |bytes: &[u8]| {
        if bytes.is_empty() {
            0
        } else {
            bytes.iter().filter(|byte| **byte == b'\n').count()
                + usize::from(!bytes.ends_with(b"\n"))
        }
    };
    let new_count = line_count(new);
    if new == parent && parent_origins.len() == new_count {
        return parent_origins.to_vec();
    }
    let options = ori_core::diff::DiffOptions {
        whitespace: if ignore_space {
            ori_core::diff::Whitespace::IgnoreAll
        } else {
            ori_core::diff::Whitespace::Exact
        },
        indent_heuristic,
        ..Default::default()
    };
    let matches = ori_core::diff::matching_lines(parent, new, &options).unwrap_or_default();
    let mut origins = vec![current; new_count];
    for (old_index, new_index) in matches {
        origins[new_index] = parent_origins.get(old_index).copied().unwrap_or(current);
    }
    origins
}
fn parse_range(value: &str) -> Option<(usize, usize)> {
    let value = value.strip_prefix("-L").unwrap_or(value);
    if let Some((a, b)) = value.split_once(',') {
        Some((a.parse().ok()?, b.parse().ok()?))
    } else {
        let n = value.parse().ok()?;
        Some((n, n))
    }
}
fn short_oid_lengths(repo: &Repository, origins: &[ObjectId]) -> Result<HashMap<ObjectId, usize>> {
    let needed = origins.iter().copied().collect::<HashSet<_>>();
    let mut lengths = needed
        .iter()
        .map(|oid| (*oid, 7))
        .collect::<HashMap<_, _>>();
    if lengths.is_empty() {
        return Ok(lengths);
    }
    let mut minimum = 7;
    let mut previous: Option<(ObjectId, String)> = None;
    for oid in repo.all_object_ids()? {
        let hex = oid.to_hex();
        if let Some((_, previous_hex)) = previous.as_ref() {
            let common = previous_hex
                .bytes()
                .zip(hex.bytes())
                .take_while(|(left, right)| left == right)
                .count();
            minimum = minimum.max(common + 1);
        }
        previous = Some((oid, hex));
    }
    for length in lengths.values_mut() {
        *length = minimum;
    }
    Ok(lengths)
}

fn short_oid(lengths: &HashMap<ObjectId, usize>, oid: ObjectId, long: bool, root: bool) -> String {
    let hex = oid.to_hex();
    if long {
        return hex;
    }
    let Some(unique_length) = lengths.get(&oid) else {
        return hex;
    };
    let minimum = if root { 7 } else { 8 };
    let length = (*unique_length).max(minimum).min(hex.len());
    hex[..length].to_owned()
}
fn timezone(offset: i32) -> String {
    let sign = if offset < 0 { '-' } else { '+' };
    let n = offset.abs();
    format!("{sign}{:02}{:02}", n / 60, n % 60)
}
fn ignored_revisions(repo: &Repository, parsed: &ParsedArgs) -> Result<BTreeSet<ObjectId>> {
    let mut out = BTreeSet::new();
    if let Some(file) = parsed.value("ignore-revs-file") {
        let bytes = fs::read(file)?;
        for line in bytes.split(|b| *b == b'\n') {
            if let Ok(s) = std::str::from_utf8(line)
                && let Ok(o) = repo.resolve_object_prefix(s.trim())
            {
                out.insert(o);
            }
        }
    }
    if let Some(value) = parsed.value("ignore-rev")
        && let Ok(o) = repo.resolve_object_prefix(&value.to_string_lossy())
    {
        out.insert(o);
    }
    Ok(out)
}
