use std::collections::{BTreeSet, hash_map::Entry};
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
    Opt::boolean(Some('f'), "show-name", false, "show filename in the output"),
    Opt::boolean(Some('n'), "show-number", false, "show line numbers"),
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
    let mut explicit_revision = false;
    let mut revision_range = false;
    let mut reverse_end = None;
    let mut file = None;
    let mut after_separator = false;
    for arg in args {
        if arg == "--" && !after_separator {
            after_separator = true;
            continue;
        }
        if after_separator {
            file = Some(arg);
        } else if parsed.is_set("reverse")
            && let Some((start, end)) = arg.split_once("..")
        {
            revision = start.to_owned();
            explicit_revision = true;
            reverse_end = Some(ori_core::revision::resolve(&repo, end)?);
        } else if !parsed.is_set("reverse")
            && let Some((start, end)) = arg.split_once("..")
            && ori_core::revision::resolve(&repo, start).is_ok()
            && ori_core::revision::resolve(&repo, end).is_ok()
        {
            revision = end.to_owned();
            explicit_revision = true;
            revision_range = true;
        } else if let Some(r) = parse_range(&arg) {
            range = Some(r);
        } else if file.is_none() {
            if ori_core::revision::resolve(&repo, &arg).is_ok() {
                revision_range = arg.contains("..");
                explicit_revision = true;
                revision = arg;
            } else {
                file = Some(arg);
            }
        } else {
            file = Some(arg);
        }
    }
    let file = file.ok_or_else(|| Error::Usage(format!("error: no file specified\n{USAGE}")))?;
    let tip = ori_core::revision::resolve_commit(&repo, &revision)?;
    let tip_tree = ori_core::revision::read_commit(&repo, tip)?.tree;
    let lookup = file.strip_prefix("./").unwrap_or(&file);
    if ori_core::tree_diff::path_entry(&repo, tip_tree, lookup.as_bytes())?.is_none() {
        return Err(Error::fatal(if explicit_revision {
            format!("no such path {file} in {revision}")
        } else {
            format!("no such path '{file}' in HEAD")
        }));
    }
    let config = ori_core::config::Config::read_all(Some(&repo))?;
    let indent_heuristic = config
        .value("diff.indentHeuristic")
        .is_none_or(ori_core::config::is_true);
    let mailmap = Mailmap::load(&repo)?;
    let blame = ori_core::blame::blame(
        &repo,
        tip,
        file.as_bytes(),
        parsed.is_set("ignore-space-change"),
        indent_heuristic,
        parsed.is_set("find-moves"),
        parsed.is_set("find-copies"),
    )?;
    let target_path = blame.path;
    let final_lines = split_lines(&blame.content);
    let mut origins = blame
        .lines
        .iter()
        .map(|line| line.commit)
        .collect::<Vec<_>>();
    let mut origin_lines = blame
        .lines
        .iter()
        .map(|line| line.line + 1)
        .collect::<Vec<_>>();
    if revision_range && reverse_end.is_none() {
        origin_lines = (1..=final_lines.len()).collect();
    }
    let origin_paths = blame
        .lines
        .iter()
        .map(|line| line.path.clone())
        .collect::<Vec<_>>();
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
    let mut rows = Vec::new();
    let mut commits = std::collections::HashMap::<ObjectId, Commit>::new();
    let mut abbreviations = None;
    let mut abbreviation_cache = std::collections::HashMap::<ObjectId, String>::new();
    let mut previous_group: Option<(ObjectId, Vec<u8>, usize)> = None;
    let mut seen_commits = BTreeSet::new();
    for (idx, line) in final_lines.iter().enumerate() {
        let line_no = idx + 1;
        if line_no < first || line_no > last {
            continue;
        }
        let oid = origins.get(idx).copied().unwrap_or(tip);
        if let Entry::Vacant(entry) = commits.entry(oid) {
            entry.insert(ori_core::revision::read_commit(&repo, oid)?);
        }
        let commit = &commits[&oid];
        let (author_name, author_email) = mailmap.map(&commit.author.name, &commit.author.email);
        let (committer_name, committer_email) =
            mailmap.map(&commit.committer.name, &commit.committer.email);
        let source_line = origin_lines.get(idx).copied().unwrap_or(line_no);
        let source_path = origin_paths
            .get(idx)
            .map(Vec::as_slice)
            .unwrap_or(&target_path);
        if parsed.is_set("line-porcelain") || parsed.is_set("porcelain") {
            let line_porcelain = parsed.is_set("line-porcelain");
            let group_start = previous_group.as_ref().is_none_or(
                |(previous_oid, previous_path, previous_line)| {
                    *previous_oid != oid
                        || previous_path.as_slice() != source_path
                        || previous_line + 1 != source_line
                },
            );
            let group_count = (idx..last)
                .take_while(|line_idx| {
                    origins.get(*line_idx) == Some(&oid)
                        && origin_paths
                            .get(*line_idx)
                            .is_some_and(|path| path.as_slice() == source_path)
                        && origin_lines.get(*line_idx) == Some(&(source_line + (*line_idx - idx)))
                })
                .count();
            if group_start {
                output.extend_from_slice(
                    format!("{} {} {} {}\n", oid, source_line, line_no, group_count).as_bytes(),
                );
            } else {
                output
                    .extend_from_slice(format!("{} {} {}\n", oid, source_line, line_no).as_bytes());
            }
            if line_porcelain || seen_commits.insert(oid) {
                output.extend_from_slice(
                    format!("author {}\n", String::from_utf8_lossy(author_name)).as_bytes(),
                );
                output.extend_from_slice(
                    format!("author-mail <{}>\n", String::from_utf8_lossy(author_email)).as_bytes(),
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
                    format!("committer {}\n", String::from_utf8_lossy(committer_name)).as_bytes(),
                );
                output.extend_from_slice(
                    format!(
                        "committer-mail <{}>\n",
                        String::from_utf8_lossy(committer_email)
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
                } else if let Some((parent, parent_path)) =
                    blame.previous.get(&(oid, source_path.to_vec()))
                {
                    output.extend_from_slice(
                        format!(
                            "previous {} {}\n",
                            parent,
                            String::from_utf8_lossy(parent_path)
                        )
                        .as_bytes(),
                    );
                }
                output.extend_from_slice(
                    format!("filename {}\n", String::from_utf8_lossy(source_path)).as_bytes(),
                );
            }
            output.push(b'\t');
            output.extend_from_slice(line);
            output.push(b'\n');
            previous_group = Some((oid, source_path.to_vec(), source_line));
        } else if _annotate {
            let hash = if parsed.is_set("long") {
                oid.to_hex()
            } else {
                oid.to_hex()[..7.min(oid.to_hex().len())].to_owned()
            };
            let date = format_date(commit.author.date, "iso", commit.author.date.timestamp)?;
            output.extend_from_slice(
                format!(
                    "{hash}\t(  {}\t{date}\t{source_line})",
                    String::from_utf8_lossy(author_name)
                )
                .as_bytes(),
            );
            output.extend_from_slice(line);
            output.push(b'\n');
        } else {
            let boundary =
                commit.parents.is_empty() && !parsed.is_set("root") && !parsed.is_set("reverse");
            let who = if parsed.is_set("show-email") {
                format!("<{}>", String::from_utf8_lossy(author_email))
            } else {
                String::from_utf8_lossy(author_name).into_owned()
            };
            let date = if parsed.is_set("show-timestamps") {
                format!(
                    "{} {}",
                    commit.author.date.timestamp,
                    timezone(commit.author.date.offset_minutes)
                )
            } else {
                format_date(commit.author.date, "iso", commit.author.date.timestamp)?
            };
            rows.push(Row {
                oid,
                boundary,
                path: source_path.to_vec(),
                source_line,
                who,
                date,
                line_no,
                content: line.clone(),
            });
        }
    }
    if !rows.is_empty() {
        let abbreviation = if parsed.is_set("long") {
            0
        } else {
            repo.abbreviation_length()?
        };
        write_rows(&mut output, &rows, &parsed, &target_path, |oid, room| {
            abbreviated_oid(
                &repo,
                oid,
                parsed.is_set("long"),
                abbreviation + usize::from(room),
                parsed.is_set("reverse"),
                &mut abbreviations,
                &mut abbreviation_cache,
            )
        })?;
    }
    use std::io::Write;
    std::io::stdout().lock().write_all(&output)?;
    Ok(())
}

/// One line of the default (human-readable) output.
struct Row {
    oid: ObjectId,
    boundary: bool,
    path: Vec<u8>,
    source_line: usize,
    who: String,
    date: String,
    line_no: usize,
    content: Vec<u8>,
}

/// Columns are padded to the widest value among the printed lines. Hashes
/// leave room for the boundary marker only when some line needs it, and the
/// file name column appears when asked for or when some line comes from
/// another path.
fn write_rows(
    output: &mut Vec<u8>,
    rows: &[Row],
    parsed: &ParsedArgs,
    target_path: &[u8],
    mut abbreviate: impl FnMut(ObjectId, bool) -> Result<String>,
) -> Result<()> {
    let room = rows.iter().any(|row| row.boundary);
    let show_name =
        parsed.is_set("show-name") || rows.iter().any(|row| row.path.as_slice() != target_path);
    let digits = |value: usize| value.to_string().len();
    let name_width = rows
        .iter()
        .map(|row| String::from_utf8_lossy(&row.path).chars().count())
        .max()
        .unwrap_or(0);
    let source_width = rows
        .iter()
        .map(|row| digits(row.source_line))
        .max()
        .unwrap_or(1);
    let who_width = rows
        .iter()
        .map(|row| row.who.chars().count())
        .max()
        .unwrap_or(0);
    let line_width = rows
        .iter()
        .map(|row| digits(row.line_no))
        .max()
        .unwrap_or(1);
    for row in rows {
        let mut hash = abbreviate(row.oid, room && !row.boundary)?;
        if row.boundary {
            if parsed.is_set("long") {
                hash.pop();
            }
            hash.insert(0, '^');
        }
        output.extend_from_slice(hash.as_bytes());
        if show_name {
            let path = String::from_utf8_lossy(&row.path);
            output.extend_from_slice(format!(" {path:<name_width$}").as_bytes());
        }
        if parsed.is_set("show-number") {
            output.extend_from_slice(format!(" {:>source_width$}", row.source_line).as_bytes());
        }
        if parsed.is_set("short") {
            output.push(b' ');
        } else {
            let pad = who_width - row.who.chars().count();
            output.extend_from_slice(format!(" ({}{:pad$} {} ", row.who, "", row.date).as_bytes());
        }
        output.extend_from_slice(format!("{:>line_width$}) ", row.line_no).as_bytes());
        output.extend_from_slice(&row.content);
        output.push(b'\n');
    }
    Ok(())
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
fn parse_range(value: &str) -> Option<(usize, usize)> {
    let value = value.strip_prefix("-L").unwrap_or(value);
    if let Some((a, b)) = value.split_once(',') {
        Some((a.parse().ok()?, b.parse().ok()?))
    } else {
        let n = value.parse().ok()?;
        Some((n, n))
    }
}
fn abbreviated_oid(
    repo: &Repository,
    oid: ObjectId,
    long: bool,
    minimum: usize,
    reverse: bool,
    all_hex: &mut Option<Vec<String>>,
    cache: &mut std::collections::HashMap<ObjectId, String>,
) -> Result<String> {
    let hex = oid.to_hex();
    if long {
        return Ok(hex);
    }
    if let Some(abbreviation) = cache.get(&oid) {
        return Ok(abbreviation.clone());
    }
    if reverse {
        return Ok(hex[..7.min(hex.len())].to_owned());
    }
    if all_hex.is_none() {
        let Ok(ids) = repo.all_object_ids() else {
            return Ok(hex);
        };
        let mut object_hex = ids.into_iter().map(|id| id.to_hex()).collect::<Vec<_>>();
        object_hex.sort_unstable();
        *all_hex = Some(object_hex);
    }
    let Some(all_hex) = all_hex.as_ref() else {
        return Ok(hex);
    };
    let Ok(index) = all_hex.binary_search(&hex) else {
        return Ok(hex);
    };
    let shared = |other: &str| {
        hex.bytes()
            .zip(other.bytes())
            .take_while(|(left, right)| left == right)
            .count()
    };
    let common = index
        .checked_sub(1)
        .and_then(|previous| all_hex.get(previous))
        .map_or(0, |previous| shared(previous))
        .max(all_hex.get(index + 1).map_or(0, |next| shared(next)));
    let length = minimum.max(common + 1).min(hex.len());
    let abbreviation = hex[..length].to_owned();
    cache.insert(oid, abbreviation.clone());
    Ok(abbreviation)
}
fn timezone(offset: i32) -> String {
    let sign = if offset < 0 { '-' } else { '+' };
    let n = offset.abs();
    format!("{sign}{:02}{:02}", n / 60, n % 60)
}

#[derive(Default)]
struct Mailmap {
    entries: Vec<MailmapEntry>,
}

struct MailmapEntry {
    old_name: Option<Vec<u8>>,
    old_email: Vec<u8>,
    new_name: Option<Vec<u8>>,
    new_email: Option<Vec<u8>>,
}

impl Mailmap {
    fn load(repo: &Repository) -> Result<Self> {
        let Some(worktree) = repo.worktree.as_ref() else {
            return Ok(Self::default());
        };
        let path = worktree.join(".mailmap");
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            return Ok(Self::default());
        };
        if !metadata.file_type().is_file() {
            return Ok(Self::default());
        }
        Ok(Self::parse(&fs::read(path)?))
    }

    fn parse(contents: &[u8]) -> Self {
        let mut entries = Vec::new();
        for raw_line in contents.split(|byte| *byte == b'\n') {
            let line = trim_mailmap(
                raw_line
                    .split(|byte| *byte == b'#')
                    .next()
                    .unwrap_or_default(),
            );
            let mut addresses = Vec::new();
            let mut at = 0;
            while at < line.len() {
                let Some(relative_open) = line[at..].iter().position(|byte| *byte == b'<') else {
                    break;
                };
                let open = at + relative_open;
                let Some(relative_close) = line[open + 1..].iter().position(|byte| *byte == b'>')
                else {
                    break;
                };
                let close = open + 1 + relative_close;
                addresses.push((open, close, line[open + 1..close].to_vec()));
                at = close + 1;
            }
            let entry = match addresses.as_slice() {
                [(open, close, old_email)] => {
                    let old_name = nonempty(trim_mailmap(&line[close + 1..]).to_vec());
                    let new_name = nonempty(trim_mailmap(&line[..*open]).to_vec());
                    let new_email = old_name
                        .as_ref()
                        .and(new_name.as_ref())
                        .map(|_| old_email.clone());
                    MailmapEntry {
                        old_name,
                        old_email: old_email.clone(),
                        new_name,
                        new_email,
                    }
                }
                [
                    (first_open, first_close, new_email),
                    (second_open, _, old_email),
                ] => MailmapEntry {
                    old_name: nonempty(trim_mailmap(&line[first_close + 1..*second_open]).to_vec()),
                    old_email: old_email.clone(),
                    new_name: nonempty(trim_mailmap(&line[..*first_open]).to_vec()),
                    new_email: nonempty(new_email.clone()),
                },
                _ => continue,
            };
            if !entry.old_email.is_empty() {
                entries.push(entry);
            }
        }
        entries.sort_by_key(|entry| entry.old_name.is_none());
        Self { entries }
    }

    fn map<'a>(&'a self, name: &'a [u8], email: &'a [u8]) -> (&'a [u8], &'a [u8]) {
        let Some(entry) = self.entries.iter().find(|entry| {
            entry.old_email.eq_ignore_ascii_case(email)
                && entry
                    .old_name
                    .as_ref()
                    .is_none_or(|old_name| old_name.eq_ignore_ascii_case(name))
        }) else {
            return (name, email);
        };
        (
            entry.new_name.as_deref().unwrap_or(name),
            entry.new_email.as_deref().unwrap_or(email),
        )
    }
}

fn trim_mailmap(mut bytes: &[u8]) -> &[u8] {
    while bytes.first().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[1..];
    }
    while bytes.last().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

fn nonempty(bytes: Vec<u8>) -> Option<Vec<u8>> {
    (!bytes.is_empty()).then_some(bytes)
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
