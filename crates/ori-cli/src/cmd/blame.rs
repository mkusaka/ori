use std::collections::BTreeSet;
use std::fs;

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
    let mut chain = Vec::<(ObjectId, Commit)>::new();
    let mut current = tip;
    let mut seen = BTreeSet::new();
    loop {
        if !seen.insert(current) {
            break;
        }
        let commit = ori_core::revision::read_commit(&repo, current)?;
        chain.push((current, commit.clone()));
        let Some(parent) = commit.parents.first().copied() else {
            break;
        };
        current = parent;
    }
    chain.reverse();
    let mut previous_lines: Vec<Vec<u8>> = Vec::new();
    let mut origins: Vec<ObjectId> = Vec::new();
    for (oid, commit) in &chain {
        let (path, content) =
            target_blob(&repo, *oid, &file).unwrap_or((target_path.clone(), Vec::new()));
        let new_lines = split_lines(&content);
        let parent_path_content = commit
            .parents
            .first()
            .and_then(|p| target_blob(&repo, *p, &file).ok())
            .map(|(_, b)| split_lines(&b))
            .unwrap_or_default();
        let parent_origins = if !commit.parents.is_empty() && !origins.is_empty() {
            origins.clone()
        } else {
            Vec::new()
        };
        let (mapped, mut next_origins) = map_lines(
            &new_lines,
            &parent_path_content,
            &parent_origins,
            *oid,
            parsed.is_set("ignore-space-change"),
        );
        let _ = path;
        previous_lines = mapped;
        origins = next_origins;
        if origins.len() != previous_lines.len() {
            next_origins = vec![*oid; previous_lines.len()];
            origins = next_origins;
        }
    }
    if origins.len() != final_lines.len() {
        origins = vec![tip; final_lines.len()];
    }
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
                    short_oid(&repo, oid, parsed.is_set("long"), commit.parents.is_empty()),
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
                short_oid(&repo, oid, parsed.is_set("long"), commit.parents.is_empty())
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
            output.extend_from_slice(format!("{line_no}) ").as_bytes());
            output.extend_from_slice(line);
            output.push(b'\n');
        }
    }
    let _ = previous_lines;
    use std::io::Write;
    std::io::stdout().lock().write_all(&output)?;
    Ok(())
}

fn target_blob(repo: &Repository, commit: ObjectId, path: &str) -> Result<(Vec<u8>, Vec<u8>)> {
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
    bytes
        .split(|b| *b == b'\n')
        .enumerate()
        .filter(|(i, line)| !(line.is_empty() && *i == bytes.split(|b| *b == b'\n').count() - 1))
        .map(|(_, line)| line.to_vec())
        .collect()
}
fn map_lines(
    new: &[Vec<u8>],
    parent: &[Vec<u8>],
    parent_origins: &[ObjectId],
    current: ObjectId,
    ignore_space: bool,
) -> (Vec<Vec<u8>>, Vec<ObjectId>) {
    let n = new.len();
    let m = parent.len();
    let mut lcs = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if comparable(&new[i], ignore_space) == comparable(&parent[j], ignore_space)
            {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut mapped = Vec::new();
    let mut origins = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n {
        if j < m && comparable(&new[i], ignore_space) == comparable(&parent[j], ignore_space) {
            mapped.push(new[i].clone());
            origins.push(parent_origins.get(j).copied().unwrap_or(current));
            i += 1;
            j += 1;
        } else if j < m && lcs[i][j + 1] > lcs[i + 1][j] {
            j += 1;
        } else {
            mapped.push(new[i].clone());
            origins.push(current);
            i += 1;
        }
    }
    (mapped, origins)
}
fn comparable(line: &[u8], ignore: bool) -> Vec<u8> {
    if ignore {
        line.iter()
            .copied()
            .filter(|b| !b.is_ascii_whitespace())
            .collect()
    } else {
        line.to_vec()
    }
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
fn short_oid(repo: &Repository, oid: ObjectId, long: bool, root: bool) -> String {
    let hex = oid.to_hex();
    if long {
        return hex;
    }
    let minimum = if root { 7 } else { 8 };
    for len in minimum..=hex.len() {
        if repo.all_object_ids().is_ok_and(|ids| {
            ids.iter()
                .filter(|id| id.to_hex().starts_with(&hex[..len]))
                .count()
                == 1
        }) {
            return hex[..len].to_owned();
        }
    }
    hex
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
