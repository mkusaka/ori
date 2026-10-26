use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::PathBuf;

use ori_core::config::{Config, is_true, write_lockfile};
use ori_core::date::format_date;
use ori_core::object::typed::Commit;
use ori_core::repo::Repository;
use ori_core::revision;
use ori_core::{Error, ObjectId, Result};

use super::diff::{self, RenderOptions};
use super::options::{DeclarativeOption as Opt, ParsedArgs, ParsedOption};

pub(super) const USAGE: &str = "usage: git format-patch [-o <dir> | --stdout] [<common-diff-options>] [-<n>] [<since> | <revision-range>]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(
        None,
        "stdout",
        false,
        "print all patches to standard output",
    ),
    Opt::string(
        Some('o'),
        "output-directory",
        "dir",
        false,
        "output directory",
    ),
    Opt::string(None, "output", "dir", false, "output directory"),
    Opt::number(ignore_number, "number of commits to output"),
    Opt::boolean(Some('n'), "numbered", false, "number the output"),
    Opt::boolean(Some('N'), "no-numbered", false, "do not number the output"),
    Opt::boolean(None, "cover-letter", false, "generate a cover letter"),
    Opt::string(
        None,
        "cover-from-description",
        "mode",
        false,
        "populate cover letter from branch description",
    ),
    Opt::string(
        None,
        "subject-prefix",
        "prefix",
        false,
        "use <prefix> in the subject line",
    ),
    Opt::boolean(None, "signoff", false, "add a Signed-off-by trailer"),
    Opt::string_list(
        None,
        "base",
        "commit",
        false,
        "record the base tree information",
    ),
    Opt::boolean(None, "no-base", false, "omit base tree information"),
    Opt::string_list(None, "add-header", "header", false, "add an email header"),
    Opt::string_list(None, "to", "email", false, "add a To: header"),
    Opt::string_list(None, "cc", "email", false, "add a Cc: header"),
    Opt::boolean(
        None,
        "ignore-if-in-upstream",
        false,
        "do not output commits that are already in the upstream",
    ),
    Opt::string(
        None,
        "range-diff",
        "range",
        false,
        "show a range-diff (unsupported)",
    ),
    Opt::boolean(None, "no-stat", false, "do not include diffstat"),
    Opt::boolean(None, "stat", false, "include diffstat"),
    Opt::string(
        None,
        "attach",
        "boundary",
        true,
        "create multipart/mixed attachments",
    ),
    Opt::boolean(None, "no-attach", false, "disable MIME attachments"),
    Opt::boolean(
        Some('q'),
        "quiet",
        false,
        "do not print names of generated files",
    ),
    Opt::string(None, "pretty", "format", false, "select the output format"),
];
pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    if parsed.is_set("range-diff") {
        return Err(Error::fatal("--range-diff is not supported"));
    }
    if parsed.is_set("stdout") && parsed.value("output").is_some() {
        return Err(Error::fatal(
            "options '--stdout' and '--output' cannot be used together",
        ));
    }
    if parsed.is_set("stdout") && parsed.value("output-directory").is_some() {
        return Err(Error::fatal(
            "options '--stdout' and '--output-directory' cannot be used together",
        ));
    }
    if parsed.value("output-directory").is_some() && parsed.value("output").is_some() {
        return Err(Error::fatal(
            "options '--output' and '--output-directory' cannot be used together",
        ));
    }
    let output_directory = parsed
        .value("output-directory")
        .or_else(|| parsed.value("output"));
    let repo = Repository::discover()?;
    let config = Config::read_all(Some(&repo))?;
    let cover_mode = parsed
        .value("cover-from-description")
        .map(|s| s.to_string_lossy().into_owned())
        .or_else(|| {
            config
                .value("format.coverfromdescription")
                .map(str::to_owned)
        });
    if cover_mode
        .as_deref()
        .is_some_and(|mode| !matches!(mode, "default" | "none" | "subject" | "message" | "auto"))
    {
        return Err(Error::fatal("invalid --cover-from-description value"));
    }
    let (range, count_arg) = parse_revisions(&parsed.arguments, parsed.value("number"))?;
    let mut commits = select_commits(&repo, range.as_deref(), count_arg)?;
    if parsed.is_set("ignore-if-in-upstream")
        && let Some(base) = range
            .as_deref()
            .and_then(|r| r.split_once("..").map(|(a, _)| a))
            .filter(|s| !s.is_empty())
    {
        let base = revision::resolve(&repo, base)?;
        let upstream = revision::reachable_commits(&repo, &[base], false)?;
        let mut ids = std::collections::BTreeSet::new();
        for (oid, commit) in upstream {
            ids.insert(patch_id(&repo, oid, &commit)?);
        }
        let mut filtered = Vec::new();
        for (oid, commit) in commits {
            if !ids.contains(&patch_id(&repo, oid, &commit)?) {
                filtered.push((oid, commit));
            }
        }
        commits = filtered;
    }
    if commits.is_empty() {
        return Ok(());
    }
    let prefix = parsed
        .value("subject-prefix")
        .map(|s| s.to_string_lossy().into_owned())
        .or_else(|| config.value("format.subjectPrefix").map(str::to_owned))
        .unwrap_or_else(|| "PATCH".into());
    let headers = collect_headers(&config, &parsed);
    let attachment = if parsed.is_set("no-attach") {
        None
    } else if parsed.is_set("attach") {
        Some(
            parsed
                .value("attach")
                .map(|value| value.to_string_lossy().into_owned())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "git".to_owned()),
        )
    } else {
        config
            .value("format.attach")
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let mboxrd = parsed
        .value("pretty")
        .is_some_and(|value| value == std::ffi::OsStr::new("mboxrd"))
        || config.value("format.mboxrd").is_some_and(is_true);
    let numbered = if parsed.is_set("no-numbered") {
        false
    } else {
        parsed.is_set("numbered") || commits.len() > 1
    };
    let mut messages = Vec::new();
    for (i, (oid, commit)) in commits.iter().enumerate() {
        messages.push(render_patch(
            &repo,
            *oid,
            commit,
            i + 1,
            commits.len(),
            &prefix,
            numbered,
            parsed.is_set("signoff"),
            parsed.is_set("no-stat"),
            config.value("format.signature"),
            &headers,
            mboxrd,
            attachment.as_deref(),
        )?);
    }
    if parsed.is_set("cover-letter") {
        messages.insert(
            0,
            render_cover(
                &commits,
                &prefix,
                numbered,
                config.value("format.signature"),
            )?,
        );
    }
    if parsed.is_set("stdout") || output_directory.is_none() {
        let mut out = io::stdout().lock();
        for (i, m) in messages.iter().enumerate() {
            if i > 0 && !(parsed.is_set("cover-letter") && i == 1) {
                out.write_all(b"\n")?;
            }
            out.write_all(m)?;
        }
        return Ok(());
    }
    let dir = PathBuf::from(output_directory.unwrap());
    std::fs::create_dir_all(&dir)?;
    for (i, message) in messages.iter().enumerate() {
        let number = if parsed.is_set("cover-letter") {
            i
        } else {
            i + 1
        };
        let subject = if parsed.is_set("cover-letter") && i == 0 {
            "cover-letter".to_owned()
        } else {
            let commit_index = if parsed.is_set("cover-letter") {
                i - 1
            } else {
                i
            };
            String::from_utf8_lossy(&commits[commit_index].1.message)
                .lines()
                .next()
                .unwrap_or("")
                .to_owned()
        };
        let filename = format!("{number:04}-{}.patch", subject_slug(&subject));
        let path = dir.join(&filename);
        write_lockfile(&path, message)?;
        if !parsed.is_set("quiet") {
            println!("{}", path.display());
        }
    }
    Ok(())
}
fn ignore_number(_: &mut ParsedArgs, _: &ParsedOption) -> Result<()> {
    Ok(())
}
fn parse_revisions(
    args: &[std::ffi::OsString],
    number: Option<&std::ffi::OsStr>,
) -> Result<(Option<String>, Option<usize>)> {
    let range = args
        .iter()
        .rfind(|a| a.to_string_lossy() != "--")
        .map(|a| a.to_string_lossy().into_owned());
    let count = number.and_then(|n| n.to_string_lossy().trim_start_matches('-').parse().ok());
    Ok((range, count))
}
fn collect_headers(config: &Config, parsed: &ParsedArgs) -> Vec<(String, Vec<String>)> {
    let mut entries = config
        .get_all("format.headers")
        .into_iter()
        .map(|entry| {
            entry
                .value_or_true()
                .trim_end_matches(['\r', '\n'])
                .to_owned()
        })
        .collect::<Vec<_>>();
    entries.extend(
        parsed
            .values("add-header")
            .into_iter()
            .map(|value| value.to_string_lossy().into_owned()),
    );
    entries.extend(
        config
            .get_all("format.to")
            .into_iter()
            .map(|entry| format!("To: {}", entry.value_or_true())),
    );
    entries.extend(
        parsed
            .values("to")
            .into_iter()
            .map(|value| format!("To: {}", value.to_string_lossy())),
    );
    entries.extend(
        config
            .get_all("format.cc")
            .into_iter()
            .map(|entry| format!("Cc: {}", entry.value_or_true())),
    );
    entries.extend(
        parsed
            .values("cc")
            .into_iter()
            .map(|value| format!("Cc: {}", value.to_string_lossy())),
    );
    let mut headers = Vec::<(String, Vec<String>)>::new();
    for entry in entries {
        if let Some((name, value)) = entry.split_once(':') {
            let name = name.trim().to_owned();
            let value = value.trim().to_owned();
            if let Some((_, values)) = headers
                .iter_mut()
                .find(|(header, _)| header.eq_ignore_ascii_case(&name))
            {
                values.push(value);
            } else {
                headers.push((name, vec![value]));
            }
        }
    }
    headers
}

fn patch_id(repo: &Repository, _oid: ObjectId, commit: &Commit) -> Result<Vec<u8>> {
    let mut options = RenderOptions::default();
    options.disable_color();
    let diff = diff::render_commit_diff(repo, commit, &options, &[])?;
    let mut id = Vec::new();
    for line in diff.split(|b| *b == b'\n') {
        if line.starts_with(b"diff --git ") {
            id.extend_from_slice(line);
            id.push(b'\n');
        } else if (line.starts_with(b"+") && !line.starts_with(b"+++"))
            || (line.starts_with(b"-") && !line.starts_with(b"---"))
        {
            id.extend(line.iter().copied().filter(|b| !b.is_ascii_whitespace()));
            id.push(b'\n');
        }
    }
    Ok(id)
}
fn select_commits(
    repo: &Repository,
    range: Option<&str>,
    count: Option<usize>,
) -> Result<Vec<(ObjectId, Commit)>> {
    let (exclude, tip) = if let Some((a, b)) = range.and_then(|s| s.split_once("..")) {
        (
            if a.is_empty() {
                None
            } else {
                Some(revision::resolve(repo, a)?)
            },
            revision::resolve_commit(repo, b)?,
        )
    } else {
        (
            None,
            revision::resolve_commit(repo, range.unwrap_or("HEAD"))?,
        )
    };
    let excluded = exclude
        .map(|o| revision::reachable_commits(repo, &[o], false))
        .transpose()?
        .unwrap_or_default();
    let mut commits = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    fn walk(
        repo: &Repository,
        oid: ObjectId,
        excluded: &std::collections::BTreeMap<ObjectId, Commit>,
        seen: &mut std::collections::BTreeSet<ObjectId>,
        commits: &mut Vec<(ObjectId, Commit)>,
    ) -> Result<()> {
        if excluded.contains_key(&oid) || !seen.insert(oid) {
            return Ok(());
        }
        let commit = revision::read_commit(repo, oid)?;
        for parent in &commit.parents {
            walk(repo, *parent, excluded, seen, commits)?;
        }
        if commit.parents.len() <= 1 {
            commits.push((oid, commit));
        }
        Ok(())
    }
    walk(repo, tip, &excluded, &mut seen, &mut commits)?;
    if let Some(n) = count {
        let keep_from = commits.len().saturating_sub(n);
        commits.drain(..keep_from);
    }
    Ok(commits)
}
#[allow(clippy::too_many_arguments)]
fn render_patch(
    repo: &Repository,
    oid: ObjectId,
    commit: &Commit,
    index: usize,
    total: usize,
    prefix: &str,
    numbered: bool,
    signoff: bool,
    no_stat: bool,
    signature: Option<&str>,
    headers: &[(String, Vec<String>)],
    mboxrd: bool,
    attachment: Option<&str>,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.extend_from_slice(format!("From {oid} Mon Sep 17 00:00:00 2001\n").as_bytes());
    out.extend_from_slice(b"From: ");
    out.extend_from_slice(&commit.author.name);
    out.extend_from_slice(b" <");
    out.extend_from_slice(&commit.author.email);
    out.extend_from_slice(b">\n");
    out.extend_from_slice(
        format!(
            "Date: {}\n",
            format_date(commit.author.date, "rfc", commit.author.date.timestamp)?
        )
        .as_bytes(),
    );
    let mut lines = commit.message.split(|b| *b == b'\n');
    let subject = lines.next().unwrap_or_default();
    let body = lines.collect::<Vec<_>>().join(&b'\n');
    let subject = String::from_utf8_lossy(subject).trim().to_owned();
    let tag = if numbered {
        format!("[{prefix} {index}/{total}]")
    } else {
        format!("[{prefix}]")
    };
    out.extend_from_slice(format!("Subject: {tag} {subject}\n").as_bytes());
    for (name, values) in headers {
        if let Some((first, rest)) = values.split_first() {
            let comma = if rest.is_empty() { "" } else { "," };
            out.extend_from_slice(format!("{name}: {first}{comma}\n").as_bytes());
            for value in rest {
                out.extend_from_slice(format!("    {value}\n").as_bytes());
            }
        }
    }
    out.push(b'\n');
    let mut body = body;
    while body.first() == Some(&b'\n') {
        body.remove(0);
    }
    if mboxrd {
        body = quote_mboxrd(&body);
    }
    if !body.is_empty() {
        out.extend_from_slice(&body);
        if !body.ends_with(b"\n") {
            out.push(b'\n');
        }
    }
    if signoff {
        if !out.ends_with(b"\n\n") {
            out.push(b'\n');
        }
        out.extend_from_slice(b"Signed-off-by: ");
        out.extend_from_slice(&commit.author.name);
        out.extend_from_slice(b" <");
        out.extend_from_slice(&commit.author.email);
        out.extend_from_slice(b">\n");
    }
    let mut diff_options = RenderOptions::default();
    diff_options.disable_color();
    let mut diff = diff::render_commit_diff(repo, commit, &diff_options, &[])?;
    if diff
        .split(|b| *b == b'\n')
        .any(|l| l.starts_with(b"new file mode "))
    {
        diff = diff
            .split_inclusive(|b| *b == b'\n')
            .flat_map(|line| {
                if line.starts_with(b"index ") {
                    line.strip_suffix(b" 100644\n")
                        .map(|s| [s, b"\n"].concat())
                        .unwrap_or_else(|| line.to_vec())
                } else {
                    line.to_vec()
                }
            })
            .collect();
    }
    if !no_stat {
        let (stat, summary) = diffstat(&diff);
        if !stat.is_empty() {
            out.extend_from_slice(b"---\n");
            out.extend_from_slice(&stat);
            out.extend_from_slice(&summary);
            let mut current_path = Vec::new();
            let mut old_mode = None;
            for line in diff.split(|b| *b == b'\n') {
                if line.starts_with(b"diff --git ") {
                    let rest = &line[11..];
                    if let Some(space) = rest.iter().position(|b| *b == b' ') {
                        current_path = rest[space + 1..]
                            .strip_prefix(b"b/")
                            .unwrap_or(&rest[space + 1..])
                            .to_vec();
                        old_mode = None;
                    }
                } else if line.starts_with(b"old mode ") {
                    old_mode = Some(&line[9..]);
                } else if line.starts_with(b"new mode ") {
                    if let Some(old) = old_mode {
                        out.extend_from_slice(b" mode change ");
                        out.extend_from_slice(old);
                        out.extend_from_slice(b" => ");
                        out.extend_from_slice(&line[9..]);
                        out.push(b' ');
                        out.extend_from_slice(&current_path);
                        out.push(b'\n');
                    }
                } else if line.starts_with(b"new file mode ") {
                    out.extend_from_slice(b" create mode ");
                    out.extend_from_slice(&line[14..]);
                    out.push(b' ');
                    out.extend_from_slice(&current_path);
                    out.push(b'\n');
                } else if line.starts_with(b"deleted file mode ") {
                    out.extend_from_slice(b" delete mode ");
                    out.extend_from_slice(&line[18..]);
                    out.push(b' ');
                    out.extend_from_slice(&current_path);
                    out.push(b'\n');
                }
            }
            out.push(b'\n');
        }
    }
    out.extend_from_slice(&diff);
    let sig = signature.unwrap_or("2.56.0");
    out.extend_from_slice(b"-- \n");
    out.extend_from_slice(sig.as_bytes());
    out.extend_from_slice(b"\n\n");
    if let Some(boundary) = attachment {
        out = wrap_attachment(&out, boundary);
    }
    Ok(out)
}
fn quote_mboxrd(body: &[u8]) -> Vec<u8> {
    let mut quoted = Vec::with_capacity(body.len());
    for line in body.split_inclusive(|byte| *byte == b'\n') {
        let content = line.strip_suffix(b"\n").unwrap_or(line);
        if content
            .iter()
            .position(|byte| *byte != b'>')
            .is_some_and(|offset| content[offset..].starts_with(b"From "))
        {
            quoted.push(b'>');
        }
        quoted.extend_from_slice(line);
    }
    quoted
}
fn wrap_attachment(message: &[u8], boundary: &str) -> Vec<u8> {
    let Some(header_end) = message.windows(2).position(|window| window == b"\n\n") else {
        return message.to_vec();
    };
    let headers = &message[..header_end];
    let body = &message[header_end + 2..];
    let patch_at = body
        .windows(11)
        .position(|window| window == b"diff --git ")
        .unwrap_or(body.len());
    let text = &body[..patch_at];
    let patch = &body[patch_at..];
    let mut out = Vec::with_capacity(message.len() + boundary.len() * 3 + 180);
    out.extend_from_slice(headers);
    out.extend_from_slice(
        format!("\nMIME-Version: 1.0\nContent-Type: multipart/mixed; boundary=\"{boundary}\"\n\n")
            .as_bytes(),
    );
    out.extend_from_slice(b"This is a multipart message in MIME format.\n");
    out.extend_from_slice(format!("--{boundary}\n").as_bytes());
    out.extend_from_slice(
        b"Content-Type: text/plain; charset=UTF-8\nContent-Transfer-Encoding: 8bit\n\n",
    );
    out.extend_from_slice(text);
    if !text.is_empty() && !text.ends_with(b"\n") {
        out.push(b'\n');
    }
    out.extend_from_slice(format!("--{boundary}\n").as_bytes());
    out.extend_from_slice(
        b"Content-Type: text/x-patch; charset=UTF-8\nContent-Transfer-Encoding: 8bit\n\n",
    );
    out.extend_from_slice(patch);
    if !patch.ends_with(b"\n") {
        out.push(b'\n');
    }
    out.extend_from_slice(format!("--{boundary}--\n").as_bytes());
    out
}
fn diffstat(diff: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut files = BTreeMap::<Vec<u8>, (usize, usize)>::new();
    let mut name = None::<Vec<u8>>;
    for line in diff.split(|b| *b == b'\n') {
        if line.starts_with(b"diff --git ") {
            let rest = &line[11..];
            if let Some(space) = rest.iter().position(|b| *b == b' ') {
                let n = rest[space + 1..]
                    .strip_prefix(b"b/")
                    .unwrap_or(&rest[space + 1..]);
                name = Some(n.to_vec());
                files.entry(n.to_vec()).or_default();
            }
        } else if let Some(n) = &name {
            if line.first() == Some(&b'+') && !line.starts_with(b"+++") {
                files.entry(n.clone()).or_default().0 += 1;
            } else if line.first() == Some(&b'-') && !line.starts_with(b"---") {
                files.entry(n.clone()).or_default().1 += 1;
            }
        }
    }
    let width = files.keys().map(|n| n.len()).max().unwrap_or(0);
    let count_width = files
        .values()
        .map(|(a, d)| (a + d).to_string().len())
        .max()
        .unwrap_or(1);
    let mut stat = Vec::new();
    let mut adds = 0;
    let mut dels = 0;
    for (n, (a, d)) in &files {
        adds += a;
        dels += d;
        let total = a + d;
        let bar = format!("{}{}", "+".repeat((*a).min(40)), "-".repeat((*d).min(40)));
        let line = if bar.is_empty() {
            format!(
                " {:width$} | {:count_width$}\n",
                String::from_utf8_lossy(n),
                total,
                width = width,
                count_width = count_width
            )
        } else {
            format!(
                " {:width$} | {:count_width$} {}\n",
                String::from_utf8_lossy(n),
                total,
                bar,
                width = width,
                count_width = count_width
            )
        };
        stat.extend_from_slice(line.as_bytes());
    }
    let count = files.len();
    let mut summary = format!(" {count} file{} changed", if count == 1 { "" } else { "s" });
    if adds > 0 {
        summary.push_str(&format!(
            ", {adds} insertion{}(+)",
            if adds == 1 { "" } else { "s" }
        ));
    } else if dels == 0 && !files.is_empty() {
        summary.push_str(", 0 insertions(+)");
    }
    if dels > 0 {
        summary.push_str(&format!(
            ", {dels} deletion{}(-)",
            if dels == 1 { "" } else { "s" }
        ));
    }
    if adds == 0 && dels == 0 && !files.is_empty() {
        summary.push_str(", 0 deletions(-)");
    }
    summary.push('\n');
    (stat, summary.into_bytes())
}
fn render_cover(
    commits: &[(ObjectId, Commit)],
    prefix: &str,
    numbered: bool,
    signature: Option<&str>,
) -> Result<Vec<u8>> {
    let first = &commits[0].1.committer;
    let n = commits.len();
    let mut out = Vec::new();
    out.extend_from_slice(
        format!(
            "From {} Mon Sep 17 00:00:00 2001\nFrom: ",
            commits.last().unwrap().0
        )
        .as_bytes(),
    );
    out.extend_from_slice(&first.name);
    out.extend_from_slice(b" <");
    out.extend_from_slice(&first.email);
    out.extend_from_slice(b">\n");
    out.extend_from_slice(
        format!(
            "Date: {}\n",
            format_date(first.date, "rfc", first.date.timestamp)?
        )
        .as_bytes(),
    );
    let tag = if numbered {
        format!("[{prefix} 0/{n}]")
    } else {
        format!("[{prefix}]")
    };
    out.extend_from_slice(
        format!("Subject: {tag} *** SUBJECT HERE ***\n\n*** BLURB HERE ***\n\n").as_bytes(),
    );
    let author = String::from_utf8_lossy(&commits[0].1.author.name);
    out.extend_from_slice(format!("{author} ({n}):\n").as_bytes());
    for (_, commit) in commits {
        let subject = String::from_utf8_lossy(&commit.message)
            .lines()
            .next()
            .unwrap_or("")
            .to_owned();
        out.extend_from_slice(format!("  {subject}\n").as_bytes());
    }
    out.extend_from_slice(b"\n-- \n");
    out.extend_from_slice(signature.unwrap_or("2.56.0").as_bytes());
    out.extend_from_slice(b"\n\n");
    Ok(out)
}
fn subject_slug(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_owned()
}
