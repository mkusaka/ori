use std::collections::BTreeMap;
use std::io::{self, Read};

use ori_core::object::typed::Commit;
use ori_core::repo::Repository;
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str =
    "usage: git shortlog [<options>] [<revision-range>] [[--] <path>...]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(
        Some('n'),
        "numbered",
        false,
        "sort output according to the number of commits",
    ),
    Opt::boolean(
        Some('s'),
        "summary",
        false,
        "suppress commit description and provide a commit count summary only",
    ),
    Opt::boolean(
        Some('e'),
        "email",
        false,
        "show the email address of each author",
    ),
    Opt::boolean(
        Some('c'),
        "committer",
        false,
        "group by committer rather than author",
    ),
    Opt::string_list(None, "group", "type", false, "group commits by <type>"),
    Opt::string(
        None,
        "format",
        "format",
        false,
        "format each commit subject",
    ),
    Opt::string(
        None,
        "date",
        "format",
        false,
        "show dates in the specified format",
    ),
    Opt::integer(
        Some('w'),
        "wrap",
        "width,indent1,indent2",
        false,
        "linewrap the output",
    ),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    let mut groups = BTreeMap::<String, Vec<(String, ObjectId)>>::new();
    let revisions = parsed
        .arguments
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    if revisions.is_empty() {
        if parsed.values("group").len() > 1 {
            return Err(Error::fatal("cannot group stdin input in multiple ways"));
        }
        let mut input = Vec::new();
        io::stdin().read_to_end(&mut input)?;
        if !input.is_empty() {
            parse_stdin(&input, parsed.is_set("committer"), &mut groups);
        } else {
            return Ok(());
        }
    } else {
        let mut starts = Vec::new();
        let mut excluded = std::collections::BTreeSet::new();
        for revision in &revisions {
            if let Some(revision) = revision.strip_prefix('^') {
                let oid = ori_core::revision::resolve_commit(&repo, revision)?;
                excluded.extend(ori_core::revision::reachable_commit_ids(
                    &repo,
                    &[oid],
                    false,
                )?);
            } else if let Some((left, right)) = revision.split_once("...") {
                let left = if left.is_empty() { "HEAD" } else { left };
                let right = if right.is_empty() { "HEAD" } else { right };
                let left_oid = ori_core::revision::resolve_commit(&repo, left)?;
                let right_oid = ori_core::revision::resolve_commit(&repo, right)?;
                starts.extend([left_oid, right_oid]);
                let bases = ori_core::revision::merge_bases(&repo, &[left_oid, right_oid])?;
                for base in bases {
                    excluded.extend(ori_core::revision::reachable_commit_ids(
                        &repo,
                        &[base],
                        false,
                    )?);
                }
            } else if let Some((left, right)) = revision.split_once("..") {
                let left = if left.is_empty() { "HEAD" } else { left };
                let right = if right.is_empty() { "HEAD" } else { right };
                let left_oid = ori_core::revision::resolve_commit(&repo, left)?;
                let right_oid = ori_core::revision::resolve_commit(&repo, right)?;
                excluded.extend(ori_core::revision::reachable_commit_ids(
                    &repo,
                    &[left_oid],
                    false,
                )?);
                starts.push(right_oid);
            } else {
                starts.push(ori_core::revision::resolve_commit(&repo, revision)?);
            }
        }
        if starts.is_empty() {
            return Err(Error::fatal("no commits specified"));
        }
        let mailmap = super::history_commands::load_mailmap(
            &repo,
            &ori_core::config::Config::read_all(Some(&repo))?,
        )?;
        let spec = ori_core::rev_walk::WalkSpec {
            tips: starts,
            uninteresting: excluded.into_iter().collect(),
            ..Default::default()
        };
        for walked in ori_core::rev_walk::walk(&repo, &spec)?.into_iter().rev() {
            add_commit(
                &mut groups,
                walked.oid,
                &walked.commit,
                &mailmap,
                parsed.is_set("committer"),
                parsed.is_set("email"),
            );
        }
    }
    let mut rows = groups.into_iter().collect::<Vec<_>>();
    if parsed.is_set("numbered") {
        rows.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    }
    let mut out = String::new();
    for (name, commits) in rows {
        if parsed.is_set("summary") {
            out.push_str(&format!("{:>6}\t{}\n", commits.len(), name));
        } else {
            out.push_str(&format!("{name} ({}):\n", commits.len()));
            for (subject, _) in commits {
                out.push_str(&format!("      {subject}\n"));
            }
            out.push('\n');
        }
    }
    print!("{out}");
    Ok(())
}

fn add_commit(
    groups: &mut BTreeMap<String, Vec<(String, ObjectId)>>,
    oid: ObjectId,
    c: &Commit,
    mailmap: &[super::history_commands::MailmapRule],
    committer: bool,
    email: bool,
) {
    let ident = if committer { &c.committer } else { &c.author };
    let (mut key, mapped_email) = super::history_commands::map_mailmap(
        mailmap,
        &String::from_utf8_lossy(&ident.name),
        &String::from_utf8_lossy(&ident.email),
    );
    if email {
        key.push_str(&format!(" <{mapped_email}>"));
    }
    let subject =
        String::from_utf8_lossy(c.message.split(|b| *b == b'\n').next().unwrap_or_default())
            .into_owned();
    groups.entry(key).or_default().push((subject, oid));
}
fn parse_stdin(
    input: &[u8],
    committer: bool,
    groups: &mut BTreeMap<String, Vec<(String, ObjectId)>>,
) {
    let mut oid = ObjectId::from_hex(
        ori_core::hash::HashKind::Sha1,
        "0000000000000000000000000000000000000000",
    )
    .unwrap();
    let mut name = String::new();
    let mut subject = String::new();
    let mut in_message = false;
    for line in input.split(|b| *b == b'\n') {
        if let Some(value) = line.strip_prefix(b"commit ") {
            if let Ok(s) = std::str::from_utf8(value)
                && let Ok(id) = ObjectId::from_hex(oid.kind(), s)
            {
                oid = id;
            }
        } else if let Some(value) =
            line.strip_prefix(if committer { b"Commit: " } else { b"Author: " }.as_slice())
        {
            let text = String::from_utf8_lossy(value);
            name = text
                .strip_suffix(">")
                .and_then(|s| s.rsplit_once(" <").map(|(n, e)| format!("{n} <{e}>")))
                .unwrap_or_else(|| text.trim().to_owned());
        } else if line.is_empty() {
            in_message = true;
        } else if in_message && subject.is_empty() {
            subject =
                String::from_utf8_lossy(line.strip_prefix(b"    ").unwrap_or(line)).into_owned();
        }
    }
    if !name.is_empty() {
        groups.entry(name).or_default().push((subject, oid));
    }
}
