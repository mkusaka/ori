use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

use ori_core::config::{Config, is_true, write_lockfile};
use ori_core::date::{format_date, parse_with_tz};
use ori_core::ident::{Identity, IdentityRole, build_identity, parse_identity};
use ori_core::index::Index;
use ori_core::object::typed::{Commit as CommitObject, parse_object};
use ori_core::object::{GitObject, ObjectKind};
use ori_core::repo::Repository;
use ori_core::worktree::{
    apply_stat, os_bytes, read_worktree_file, require_worktree, worktree_path,
};
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git commit [<options>] [--] <pathspec>...";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help"),
    Opt::string_list(
        Some('m'),
        "message",
        "message",
        false,
        "use the given message as the commit message",
    ),
    Opt::string(Some('F'), "file", "file", false, "read message from file"),
    Opt::string(
        Some('C'),
        "reuse-message",
        "commit",
        false,
        "reuse and edit the message from the specified commit",
    ),
    Opt::string(
        Some('c'),
        "reedit-message",
        "commit",
        false,
        "reuse and edit the message from the specified commit",
    ),
    Opt::boolean(None, "amend", false, "amend the tip of the current branch"),
    Opt::boolean(None, "allow-empty", false, "allow an empty commit"),
    Opt::boolean(
        None,
        "allow-empty-message",
        false,
        "allow an empty commit message",
    ),
    Opt::boolean(
        Some('a'),
        "all",
        false,
        "stage all modified and deleted paths",
    ),
    Opt::boolean(Some('o'), "only", false, "commit only the specified paths"),
    Opt::boolean(
        Some('i'),
        "include",
        false,
        "stage specified files before committing",
    ),
    Opt::boolean(
        None,
        "reset-author",
        false,
        "use the current identity for the author",
    ),
    Opt::boolean(Some('s'), "signoff", false, "add a Signed-off-by trailer"),
    Opt::boolean(Some('e'), "edit", true, "edit the commit message"),
    Opt::boolean(Some('q'), "quiet", false, "suppress commit summary message"),
    Opt::boolean(
        Some('v'),
        "verbose",
        true,
        "show diff in commit message template",
    ),
    Opt::boolean(None, "dry-run", false, "show what would be committed"),
    Opt::boolean(
        Some('n'),
        "no-verify",
        false,
        "bypass the pre-commit and commit-msg hooks",
    ),
    Opt::boolean(None, "verify", false, "allow hooks to run"),
    Opt::string(None, "author", "author", true, "override the commit author"),
    Opt::string(None, "date", "date", true, "override the author date"),
    Opt::string(
        None,
        "cleanup",
        "mode",
        true,
        "how to strip whitespace and commentary from the message",
    ),
    Opt::string(
        Some('t'),
        "template",
        "file",
        true,
        "use the specified template file",
    ),
    Opt::string(
        None,
        "fixup",
        "[amend|reword:]commit",
        false,
        "use autosquash formatted message to fixup the specified commit",
    ),
    Opt::string(
        None,
        "squash",
        "commit",
        false,
        "use autosquash formatted message to squash the specified commit",
    ),
    Opt::boolean(None, "short", false, "show status concisely"),
    Opt::boolean(
        None,
        "porcelain",
        false,
        "show status in a machine-readable format",
    ),
    Opt::boolean(None, "long", false, "show status in long format"),
    Opt::boolean(
        None,
        "no-status",
        false,
        "do not include status information in the commit message template",
    ),
    Opt::boolean(
        None,
        "status",
        false,
        "include status information in the commit message template",
    ),
    Opt::boolean(
        None,
        "no-post-rewrite",
        false,
        "bypass the post-rewrite hook",
    ),
    Opt::boolean(None, "no-gpg-sign", false, "do not GPG-sign the commit"),
    Opt::string(
        None,
        "untracked-files",
        "mode",
        false,
        "show untracked files",
    ),
    Opt::boolean(
        None,
        "interactive",
        false,
        "interactively choose hunks of patches",
    ),
    Opt::boolean(
        Some('p'),
        "patch",
        false,
        "interactively choose hunks of patches",
    ),
];

#[derive(Default)]
struct Options {
    messages: Vec<Vec<u8>>,
    file: Option<OsString>,
    reuse: Option<String>,
    reedit: bool,
    amend: bool,
    allow_empty: bool,
    allow_empty_message: bool,
    all: bool,
    only: bool,
    include: bool,
    author: Option<String>,
    date: Option<String>,
    reset_author: bool,
    signoff: bool,
    cleanup: Option<String>,
    template: Option<OsString>,
    edit: Option<bool>,
    fixup: Option<String>,
    squash: Option<String>,
    quiet: bool,
    verbose: Option<usize>,
    dry_run: bool,
    no_verify: bool,
    paths: Vec<OsString>,
}

pub fn run(parsed: ParsedArgs) -> Result<()> {
    let opt = options_from_parsed(parsed)?;
    let repo = Repository::discover()?;
    let root = require_worktree(&repo)?.to_path_buf();
    let config = Config::read_all(Some(&repo))?;
    if !opt.paths.is_empty() && repo.git_dir.join("MERGE_HEAD").exists() {
        return Err(Error::fatal("cannot do a partial commit during a merge."));
    }
    let mut index = repo.read_index()?;
    if opt.all {
        stage_tracked(&repo, &root, &mut index)?;
    }
    let mut writeback = index.clone();
    if !opt.paths.is_empty() {
        if opt.include {
            stage_paths(&repo, &root, &mut index, &opt.paths)?;
            writeback = index.clone();
        } else {
            if !paths_match_index(&repo, &root, &index, &opt.paths)? {
                let p = String::from_utf8_lossy(os_bytes(opt.paths[0].as_os_str()));
                return Err(Error::Exit(
                    1,
                    format!("error: pathspec '{p}' did not match any file(s) known to git\n"),
                ));
            }
            index = selected_index(&repo, &root, &index, &opt.paths)?;
            stage_paths(&repo, &root, &mut writeback, &opt.paths)?;
        }
    } else if opt.only && opt.amend {
        index.entries = repo.read_tree_entries("HEAD").unwrap_or_default();
    }

    let old_oid = repo.resolve_ref("HEAD").ok();
    let old_commit = old_oid
        .and_then(|oid| repo.read_object(&oid).ok())
        .and_then(|obj| match parse_object(&obj, repo.hash).ok()? {
            ori_core::object::typed::ParsedObject::Commit(commit) => Some(commit),
            _ => None,
        });
    let fixup_mode = opt.fixup.as_deref().map(|value| {
        value
            .strip_prefix("reword:")
            .map(|revision| ("reword", revision))
            .or_else(|| {
                value
                    .strip_prefix("amend:")
                    .map(|revision| ("amend", revision))
            })
            .unwrap_or(("fixup", value))
    });
    let mut parents = if opt.amend {
        old_commit
            .as_ref()
            .ok_or_else(|| Error::fatal("You have nothing to amend."))?
            .parents
            .clone()
    } else {
        old_oid.into_iter().collect()
    };
    if !opt.amend
        && let Ok(heads) = fs::read_to_string(repo.git_dir.join("MERGE_HEAD"))
    {
        for head in heads.lines() {
            parents.push(ObjectId::from_hex(repo.hash, head)?);
        }
    }
    let mut commit_index = index.clone();
    if fixup_mode.is_some_and(|(mode, _)| mode == "reword") {
        commit_index.entries = repo.read_tree_entries("HEAD").unwrap_or_default();
    }
    let tree = repo.write_tree_from_index(&commit_index, false)?;
    if old_commit
        .as_ref()
        .is_some_and(|commit| commit.tree == tree)
        && parents.len() < 2
        && !opt.allow_empty
        && !opt.amend
        && opt.fixup.is_none()
        && opt.squash.is_none()
    {
        let has_unstaged = repo
            .status_snapshot("no", false)?
            .items
            .iter()
            .any(|item| item.worktree_status != ' ');
        let message = if has_unstaged {
            "no changes added to commit (use \"git add\" and/or \"git commit -a\")\n"
        } else {
            "nothing to commit, working tree clean\n"
        };
        print!("{message}");
        return Err(Error::Exit(1, String::new()));
    }
    if old_oid.is_none() && index.entries.is_empty() && !opt.allow_empty {
        return Err(Error::Exit(
            1,
            "nothing to commit (create/copy files and use \"git add\" to track)\n".into(),
        ));
    }
    if opt.dry_run {
        if old_commit
            .as_ref()
            .is_some_and(|commit| commit.tree == tree)
            && !opt.allow_empty
            && opt.fixup.is_none()
            && opt.squash.is_none()
        {
            return Err(Error::Exit(
                1,
                "nothing to commit, working tree clean\n".into(),
            ));
        }
        if !opt.quiet {
            for entry in &index.entries {
                println!("{}", String::from_utf8_lossy(&entry.path));
            }
        }
        return Ok(());
    }

    let reused = if let Some(revision) = opt
        .reuse
        .as_deref()
        .or(fixup_mode.map(|(_, revision)| revision))
        .or(opt.squash.as_deref())
    {
        let oid = ori_core::revision::resolve(&repo, &format!("{revision}^{{commit}}"))?;
        match parse_object(&repo.read_object(&oid)?, repo.hash)? {
            ori_core::object::typed::ParsedObject::Commit(commit) => Some((oid, commit)),
            _ => return Err(Error::fatal("not a commit")),
        }
    } else if opt.amend {
        old_oid.and_then(|oid| old_commit.clone().map(|commit| (oid, commit)))
    } else {
        None
    };
    let env_lookup = |name: &str| std::env::var(name).ok();
    let cfg_lookup = |key: &str| config.value(key).map(str::to_owned);
    let mut author = if let Some((_, commit)) = &reused {
        commit.author.clone()
    } else {
        build_identity(IdentityRole::Author, env_lookup, cfg_lookup, || None)?
    };
    let committer = build_identity(IdentityRole::Committer, env_lookup, cfg_lookup, || None)?;
    if opt.reset_author {
        author = build_identity(IdentityRole::Author, env_lookup, cfg_lookup, || None)?;
    }
    if let Some(value) = &opt.author {
        author = parse_author(value, &author)?;
    }
    if let Some(value) = &opt.date {
        author.date = parse_with_tz(value, &std::env::var("TZ").unwrap_or_else(|_| "UTC".into()))
            .map_err(|_| Error::fatal(format!("invalid date format: {value}")))?;
    }

    let explicit_message = !opt.messages.is_empty() || opt.file.is_some() || opt.reuse.is_some();
    let edit = opt.edit.unwrap_or(
        opt.reedit
            || opt.amend
            || fixup_mode.is_some_and(|(mode, _)| mode != "fixup")
            || (!explicit_message && opt.fixup.is_none()),
    );
    let mut message = if !opt.messages.is_empty() {
        let mut out = Vec::new();
        for (i, part) in opt.messages.iter().enumerate() {
            if i > 0 {
                out.extend_from_slice(b"\n\n");
            }
            out.extend_from_slice(part);
        }
        out
    } else if let Some(path) = &opt.file {
        if path == "-" {
            let mut bytes = Vec::new();
            io::stdin().read_to_end(&mut bytes)?;
            bytes
        } else {
            fs::read(path).map_err(|e| Error::fatal(e.to_string()))?
        }
    } else if let Some((_, commit)) = &reused {
        commit.message.clone()
    } else {
        Vec::new()
    };
    if let Some((mode, _)) = fixup_mode {
        let commit = &reused.as_ref().expect("fixup resolution").1;
        let title = commit
            .message
            .split(|b| *b == b'\n')
            .next()
            .unwrap_or_default();
        let mut prefix = if mode == "fixup" {
            b"fixup! ".to_vec()
        } else {
            b"amend! ".to_vec()
        };
        prefix.extend_from_slice(title);
        if mode == "fixup" {
            if !message.is_empty() {
                prefix.extend_from_slice(&message);
            }
        } else {
            prefix.extend_from_slice(b"\n\n");
            prefix.extend_from_slice(&commit.message);
        }
        message = prefix;
    }
    if let Some(target) = opt.squash.as_deref() {
        let commit = &reused.as_ref().expect("squash resolution").1;
        let title = commit
            .message
            .split(|b| *b == b'\n')
            .next()
            .unwrap_or_default();
        let mut prefix = b"squash! ".to_vec();
        prefix.extend_from_slice(title);
        prefix.extend_from_slice(b"\n\n");
        prefix.extend_from_slice(&commit.message);
        if !opt.messages.is_empty() {
            prefix.extend_from_slice(b"\n");
            prefix.extend_from_slice(&message);
        }
        message = prefix;
        let _ = target;
    }
    if opt.signoff {
        let signoff = format!(
            "Signed-off-by: {} <{}>",
            String::from_utf8_lossy(&committer.name),
            String::from_utf8_lossy(&committer.email)
        );
        if !String::from_utf8_lossy(&message)
            .lines()
            .any(|line| line == signoff)
        {
            if !message.is_empty() && !message.ends_with(b"\n") {
                message.push(b'\n');
            }
            if !message.is_empty() && !message.ends_with(b"\n\n") {
                message.push(b'\n');
            }
            message.extend_from_slice(signoff.as_bytes());
            message.push(b'\n');
        }
    }
    let verbose = opt.verbose.unwrap_or_else(|| {
        config
            .value("commit.verbose")
            .map(|value| {
                value
                    .parse::<usize>()
                    .unwrap_or_else(|_| usize::from(is_true(value)))
            })
            .unwrap_or(0)
    });
    let cleanup = opt
        .cleanup
        .as_deref()
        .or(config.value("commit.cleanup"))
        .unwrap_or(if edit { "strip" } else { "whitespace" });
    let template_was_selected = opt.template.is_some() || config.value("commit.template").is_some();
    let edit_path = repo.git_dir.join("COMMIT_EDITMSG");
    let merge_message = if message.is_empty() && opt.reuse.is_none() {
        fs::read(repo.git_dir.join("MERGE_MSG")).unwrap_or_default()
    } else {
        Vec::new()
    };
    if edit && message.is_empty() {
        let template = opt
            .template
            .clone()
            .map(PathBuf::from)
            .or_else(|| config.value("commit.template").map(PathBuf::from));
        if let Some(template) = template {
            let text = template.to_string_lossy();
            let (path, optional) = if let Some(rest) = text.strip_prefix(":(optional)") {
                (PathBuf::from(rest), true)
            } else {
                (template, false)
            };
            match fs::read(path) {
                Ok(bytes) => message = bytes,
                Err(error) if optional && error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(Error::fatal(error.to_string())),
            }
        } else {
            message = default_commit_template(&repo, &index, &config)?;
        }
    }
    if !merge_message.is_empty() {
        message.splice(0..0, merge_message);
    }
    let template_before_edit = message.clone();
    let verbose_marker = if edit && verbose > 0 && config.value("commit.status").is_none_or(is_true)
    {
        let marker = format!(
            "\n{} ------------------------ >8 ------------------------\n",
            config
                .value("core.commentchar")
                .unwrap_or("#")
                .chars()
                .next()
                .unwrap_or('#')
        );
        message.extend_from_slice(marker.as_bytes());
        message.extend_from_slice(&verbose_diff(
            &repo,
            &index,
            verbose,
            config.value("diff.mnemonicprefix").is_some_and(is_true),
        )?);
        Some(marker.into_bytes())
    } else {
        None
    };
    write_lockfile(&edit_path, &message)?;
    let source = if template_was_selected {
        "template"
    } else if opt.reuse.is_some() {
        "commit"
    } else {
        "message"
    };
    run_hook(
        &repo,
        &config,
        "prepare-commit-msg",
        &[edit_path.to_string_lossy().as_ref(), source],
    )?;
    if edit {
        run_editor(&config, &edit_path)?;
    }
    message = fs::read(&edit_path)?;
    if let Some(marker) = &verbose_marker
        && let Some(position) = message
            .windows(marker.len())
            .position(|window| window == marker)
    {
        message.truncate(position);
    }
    if edit && template_was_selected {
        if message == template_before_edit {
            return Err(Error::Exit(
                1,
                "Aborting commit; you did not edit the message.\n".into(),
            ));
        }
        if let Some(added) = message.strip_prefix(template_before_edit.as_slice()) {
            let added = clean_message(
                added,
                cleanup,
                true,
                config.value("core.commentchar").unwrap_or("#"),
            );
            let only_signoff = String::from_utf8_lossy(&added)
                .lines()
                .filter(|line| !line.is_empty())
                .all(|line| line.starts_with("Signed-off-by:"));
            if (added.iter().all(u8::is_ascii_whitespace) || only_signoff)
                && !opt.allow_empty_message
            {
                return Err(Error::Exit(
                    1,
                    "Aborting commit due to empty commit message.\n".into(),
                ));
            }
        }
    }
    message = clean_message(
        &message,
        cleanup,
        edit,
        config.value("core.commentchar").unwrap_or("#"),
    );
    let only_signoff = String::from_utf8_lossy(&message)
        .lines()
        .filter(|line| !line.is_empty())
        .all(|line| line.starts_with("Signed-off-by:"));
    if (message.iter().all(u8::is_ascii_whitespace) || only_signoff) && !opt.allow_empty_message {
        return Err(Error::Exit(
            1,
            "Aborting commit due to empty commit message.\n".into(),
        ));
    }
    write_lockfile(&edit_path, &message)?;
    if !opt.no_verify {
        run_hook(&repo, &config, "pre-commit", &[])?;
        run_hook(
            &repo,
            &config,
            "commit-msg",
            &[edit_path.to_string_lossy().as_ref()],
        )?;
        message = fs::read(&edit_path)?;
    }
    let mut headers = Vec::new();
    if let Some(encoding) = config.value("i18n.commitencoding") {
        headers.push(format!("encoding {encoding}").into_bytes());
    }
    let reflog = if opt.amend {
        format!("commit (amend): {}", subject(&message))
    } else {
        format!("commit: {}", subject(&message))
    };
    ori_core::rerere::record_resolutions(&repo)?;
    let (oid, _tree) = repo.commit_index(
        &index,
        parents,
        author.clone(),
        committer,
        headers,
        message.clone(),
        &reflog,
    )?;
    repo.write_index(&writeback)?;
    for name in [
        "MERGE_HEAD",
        "MERGE_MSG",
        "MERGE_MODE",
        "AUTO_MERGE",
        "SQUASH_MSG",
    ] {
        match fs::remove_file(repo.git_dir.join(name)) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    run_hook(&repo, &config, "post-commit", &[])?;
    if !opt.quiet {
        print_summary(
            &repo,
            &config,
            old_commit.as_ref(),
            &index,
            oid,
            &author,
            &message,
            opt.amend,
        )?;
    }
    Ok(())
}

fn verbose_diff(
    repo: &Repository,
    index: &Index,
    verbosity: usize,
    mnemonic: bool,
) -> Result<Vec<u8>> {
    let head = repo.read_tree_entries("HEAD").unwrap_or_default();
    let old = head
        .into_iter()
        .map(|entry| (entry.path.clone(), entry))
        .collect::<BTreeMap<_, _>>();
    let staged = index
        .entries
        .iter()
        .filter(|entry| entry.stage() == 0 && !entry.flags.intent_to_add)
        .map(|entry| (entry.path.clone(), entry))
        .collect::<BTreeMap<_, _>>();
    let paths = old
        .keys()
        .chain(staged.keys())
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    let mut output = Vec::new();
    let (old_prefix, new_prefix) = if mnemonic { ("c", "i") } else { ("a", "b") };
    for path in paths {
        let old_entry = old.get(&path);
        let new_entry = staged.get(&path).copied();
        if old_entry
            .zip(new_entry)
            .is_some_and(|(a, b)| a.oid == b.oid && a.mode == b.mode)
        {
            continue;
        }
        let old_data = old_entry
            .map(|entry| repo.read_object(&entry.oid))
            .transpose()?
            .map(|object| object.data)
            .unwrap_or_default();
        let new_data = new_entry
            .map(|entry| repo.read_object(&entry.oid))
            .transpose()?
            .map(|object| object.data)
            .unwrap_or_default();
        append_verbose_file_diff(
            &mut output,
            VerboseFileDiff {
                path: &path,
                old: &old_data,
                new: &new_data,
                old_oid: old_entry.map(|entry| entry.oid),
                new_oid: new_entry.map(|entry| entry.oid),
                old_mode: old_entry.map_or(0, |entry| entry.mode),
                new_mode: new_entry.map_or(0, |entry| entry.mode),
                old_prefix,
                new_prefix,
            },
        );
    }
    if verbosity > 1 {
        let root = require_worktree(repo)?;
        for entry in index.entries.iter().filter(|entry| {
            entry.stage() == 0 && !entry.flags.intent_to_add && entry.mode & 0o170000 != 0o160000
        }) {
            let absolute = worktree_path(root, &entry.path);
            if fs::symlink_metadata(&absolute).is_err() {
                let old_data = repo.read_object(&entry.oid)?.data;
                append_verbose_file_diff(
                    &mut output,
                    VerboseFileDiff {
                        path: &entry.path,
                        old: &old_data,
                        new: &[],
                        old_oid: Some(entry.oid),
                        new_oid: None,
                        old_mode: entry.mode,
                        new_mode: 0,
                        old_prefix: if mnemonic { "i" } else { "a" },
                        new_prefix: if mnemonic { "w" } else { "b" },
                    },
                );
                continue;
            }
            let (data, mode, _) = read_worktree_file(&absolute, true, true)?;
            let worktree_oid = GitObject {
                kind: ObjectKind::Blob,
                data: data.clone(),
            }
            .oid(repo.hash);
            if entry.oid == worktree_oid && entry.mode == mode {
                continue;
            }
            let old_data = repo.read_object(&entry.oid)?.data;
            append_verbose_file_diff(
                &mut output,
                VerboseFileDiff {
                    path: &entry.path,
                    old: &old_data,
                    new: &data,
                    old_oid: Some(entry.oid),
                    new_oid: Some(worktree_oid),
                    old_mode: entry.mode,
                    new_mode: mode,
                    old_prefix: if mnemonic { "i" } else { "a" },
                    new_prefix: if mnemonic { "w" } else { "b" },
                },
            );
        }
    }
    Ok(output)
}

struct VerboseFileDiff<'a> {
    path: &'a [u8],
    old: &'a [u8],
    new: &'a [u8],
    old_oid: Option<ObjectId>,
    new_oid: Option<ObjectId>,
    old_mode: u32,
    new_mode: u32,
    old_prefix: &'a str,
    new_prefix: &'a str,
}

fn append_verbose_file_diff(output: &mut Vec<u8>, diff: VerboseFileDiff<'_>) {
    let VerboseFileDiff {
        path,
        old,
        new,
        old_oid,
        new_oid,
        old_mode,
        new_mode,
        old_prefix,
        new_prefix,
    } = diff;
    let path = String::from_utf8_lossy(path);
    output.extend_from_slice(
        format!("diff --git {old_prefix}/{path} {new_prefix}/{path}\n").as_bytes(),
    );
    if old_mode == 0 {
        output.extend_from_slice(format!("new file mode {new_mode:06o}\n").as_bytes());
    } else if new_mode == 0 {
        output.extend_from_slice(format!("deleted file mode {old_mode:06o}\n").as_bytes());
    } else if old_mode != new_mode {
        output.extend_from_slice(
            format!("old mode {old_mode:06o}\nnew mode {new_mode:06o}\n").as_bytes(),
        );
    }
    if let (Some(old_oid), Some(new_oid)) = (old_oid, new_oid) {
        output.extend_from_slice(
            format!(
                "index {}..{} {:06o}\n",
                &old_oid.to_hex()[..7],
                &new_oid.to_hex()[..7],
                new_mode
            )
            .as_bytes(),
        );
    }
    output.extend_from_slice(
        format!(
            "--- {}\n+++ {}\n",
            if old_mode == 0 {
                "/dev/null".to_owned()
            } else {
                format!("{old_prefix}/{path}")
            },
            if new_mode == 0 {
                "/dev/null".to_owned()
            } else {
                format!("{new_prefix}/{path}")
            }
        )
        .as_bytes(),
    );
    match ori_core::diff::diff(old, new, &ori_core::diff::DiffOptions::default()) {
        ori_core::diff::DiffResult::Text { patch, .. } => output.extend_from_slice(&patch),
        ori_core::diff::DiffResult::Binary => output.extend_from_slice(
            format!("Binary files {old_prefix}/{path} and {new_prefix}/{path} differ\n").as_bytes(),
        ),
    }
}

fn default_commit_template(repo: &Repository, index: &Index, config: &Config) -> Result<Vec<u8>> {
    if config
        .value("commit.status")
        .is_some_and(|value| !is_true(value))
    {
        return Ok(Vec::new());
    }
    let comment = config.value("core.commentchar").unwrap_or("#");
    let snapshot = repo.status_snapshot(
        config
            .value("status.showuntrackedfiles")
            .unwrap_or("normal"),
        false,
    )?;
    let mut text = format!(
        "\n{comment} Please enter the commit message for your changes. Lines starting\n{comment} with '{comment}' will be ignored, and an empty message aborts the commit.\n{comment}\n"
    );
    let author = build_identity(
        IdentityRole::Author,
        |name| std::env::var(name).ok(),
        |key| config.value(key).map(str::to_owned),
        || None,
    )?;
    text.push_str(&format!(
        "{comment} Author:    {} <{}>\n{comment}\n{comment} On branch {}\n",
        String::from_utf8_lossy(&author.name),
        String::from_utf8_lossy(&author.email),
        snapshot.branch.as_deref().unwrap_or("HEAD detached")
    ));
    if snapshot.head_oid.is_none() {
        text.push_str(&format!("{comment} No commits yet\n"));
    }
    let changed = index
        .entries
        .iter()
        .filter(|entry| entry.stage() == 0)
        .collect::<Vec<_>>();
    if !changed.is_empty() {
        text.push_str(&format!("{comment} Changes to be committed:\n{comment}\n"));
        for entry in changed {
            text.push_str(&format!(
                "{comment}\tnew file:   {}\n",
                String::from_utf8_lossy(&entry.path)
            ));
        }
    }
    text.push_str(&format!(
        "{comment}\n{comment} Untracked files not listed\n"
    ));
    Ok(text.into_bytes())
}

fn options_from_parsed(parsed: ParsedArgs) -> Result<Options> {
    let mut options = Options::default();
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    options.messages = parsed
        .values("message")
        .into_iter()
        .map(|message| os_bytes(message).to_vec())
        .collect();
    options.file = parsed.value("file").map(OsStr::to_os_string);
    options.reuse = parsed
        .value("reedit-message")
        .or_else(|| parsed.value("reuse-message"))
        .map(|value| value.to_string_lossy().into_owned());
    options.reedit = parsed.is_set("reedit-message");
    options.amend = parsed.is_set("amend");
    options.allow_empty = parsed.is_set("allow-empty");
    options.allow_empty_message = parsed.is_set("allow-empty-message");
    options.all = parsed.is_set("all");
    options.only = parsed.is_set("only");
    options.include = parsed.is_set("include");
    options.reset_author = parsed.is_set("reset-author");
    options.signoff = parsed.is_set("signoff");
    options.cleanup = parsed
        .value("cleanup")
        .map(|value| value.to_string_lossy().into_owned());
    options.template = parsed.value("template").map(OsStr::to_os_string);
    options.edit = parsed.boolean("edit");
    options.fixup = parsed
        .value("fixup")
        .map(|value| value.to_string_lossy().into_owned());
    options.squash = parsed
        .value("squash")
        .map(|value| value.to_string_lossy().into_owned());
    options.quiet = parsed.is_set("quiet");
    options.verbose = parsed
        .options
        .iter()
        .rfind(|option| option.name == "verbose")
        .map(|option| {
            if option.negated {
                0
            } else {
                parsed.count("verbose")
            }
        });
    options.dry_run = ["dry-run", "short", "porcelain", "long"]
        .into_iter()
        .any(|name| parsed.is_set(name));
    options.no_verify = parsed.is_set("no-verify");
    options.author = parsed
        .value("author")
        .map(|value| value.to_string_lossy().into_owned());
    options.date = parsed
        .value("date")
        .map(|value| value.to_string_lossy().into_owned());
    options.paths = parsed.arguments;

    if !options.messages.is_empty() && (options.file.is_some() || options.reuse.is_some()) {
        return Err(usage("options -m, -F, -c and -C are mutually exclusive"));
    }
    if options.file.is_some() && options.reuse.is_some() {
        return Err(usage("options -F and -C are mutually exclusive"));
    }
    if options.include && options.only {
        return Err(Error::fatal(
            "options '-i/--include' and '-o/--only' cannot be used together",
        ));
    }
    if options.all && !options.paths.is_empty() {
        return Err(Error::fatal("paths and -a are incompatible"));
    }
    if options.fixup.is_some() && options.squash.is_some() {
        return Err(usage("--fixup and --squash are mutually exclusive"));
    }
    if options.fixup.is_some() && (options.file.is_some() || options.reuse.is_some()) {
        return Err(usage("--fixup is incompatible with -C, -c and -F"));
    }
    if let Some(value) = options.fixup.as_deref() {
        if value.starts_with("reword:") && !options.messages.is_empty() {
            return Err(Error::fatal(
                "options '-m' and '--fixup:reword' cannot be used together",
            ));
        }
        if value.starts_with("amend:") && !options.messages.is_empty() {
            return Err(Error::fatal(
                "options '-m' and '--fixup:amend' cannot be used together",
            ));
        }
        if value.starts_with("reword:")
            && (options.all || options.include || options.only || !options.paths.is_empty())
        {
            return Err(Error::fatal(
                "reword option of '--fixup' and '--patch/--interactive/--all/--include/--only' cannot be used together",
            ));
        }
    }
    Ok(options)
}
fn usage(s: impl Into<String>) -> Error {
    Error::Usage(format!("error: {}\n{USAGE}", s.into()))
}

fn pathspec(
    _repo: &Repository,
    root: &Path,
    paths: &[OsString],
) -> Result<ori_core::pathspec::Pathspec> {
    let raw = paths
        .iter()
        .map(|p| os_bytes(p.as_os_str()).to_vec())
        .collect::<Vec<_>>();
    let cwd = std::env::current_dir()?;
    let prefix = cwd.strip_prefix(root).unwrap_or(Path::new("")).as_os_str();
    ori_core::pathspec::Pathspec::parse(
        &raw,
        os_bytes(prefix),
        os_bytes(root.as_os_str()),
        ori_core::pathspec::GlobalPathspecFlags::from_environment(),
    )
}
fn paths_match_index(
    repo: &Repository,
    root: &Path,
    index: &Index,
    paths: &[OsString],
) -> Result<bool> {
    let spec = pathspec(repo, root, paths)?;
    Ok(index
        .entries
        .iter()
        .any(|e| e.stage() == 0 && spec.match_path(&e.path, None).is_some()))
}
fn selected_index(
    repo: &Repository,
    root: &Path,
    index: &Index,
    paths: &[OsString],
) -> Result<Index> {
    let mut out = Index::new(index.version, repo.hash)?;
    out.entries = repo.read_tree_entries("HEAD").unwrap_or_default();
    let spec = pathspec(repo, root, paths)?;
    let targets = index
        .entries
        .iter()
        .filter(|e| e.stage() == 0 && spec.match_path(&e.path, None).is_some())
        .map(|e| e.path.clone())
        .collect::<Vec<_>>();
    for path in targets {
        out.remove(&path, 0);
        if let Some(entry) = index.find(&path, 0) {
            out.insert(entry.clone())?;
        }
    }
    stage_paths(repo, root, &mut out, paths)?;
    Ok(out)
}
fn stage_paths(
    repo: &Repository,
    root: &Path,
    index: &mut Index,
    paths: &[OsString],
) -> Result<()> {
    let spec = pathspec(repo, root, paths)?;
    let targets = index
        .entries
        .iter()
        .filter(|e| e.stage() == 0 && spec.match_path(&e.path, None).is_some())
        .map(|e| e.path.clone())
        .collect::<Vec<_>>();
    let filemode = Config::read_all(Some(repo))?
        .value("core.filemode")
        .map(is_true)
        .unwrap_or(true);
    let symlinks = Config::read_all(Some(repo))?
        .value("core.symlinks")
        .map(is_true)
        .unwrap_or(true);
    for path in targets {
        let absolute = worktree_path(root, &path);
        if fs::symlink_metadata(&absolute).is_err() {
            index.remove(&path, 0);
            continue;
        }
        let mut entry = index.find(&path, 0).cloned().unwrap();
        if let Ok(submodule) = Repository::open_worktree(&absolute) {
            entry.mode = 0o160000;
            entry.oid = submodule.resolve_ref("HEAD")?;
            index.remove(&path, 0);
            index.insert(entry)?;
            continue;
        }
        if entry.mode & 0o170000 == 0o160000 {
            return Err(Error::fatal(format!(
                "submodule '{}' is not initialized",
                String::from_utf8_lossy(&path)
            )));
        }
        let (data, mode, meta) = read_worktree_file(&absolute, filemode, symlinks)?;
        let oid = repo.write_object(&GitObject {
            kind: ObjectKind::Blob,
            data,
        })?;
        entry.oid = oid;
        entry.mode = mode;
        apply_stat(&mut entry, &meta);
        index.remove(&path, 0);
        index.insert(entry)?;
    }
    Ok(())
}
fn stage_tracked(repo: &Repository, root: &Path, index: &mut Index) -> Result<()> {
    let paths = index
        .entries
        .iter()
        .map(|e| e.path.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut remove = Vec::new();
    for path in paths {
        let absolute = worktree_path(root, &path);
        if fs::symlink_metadata(&absolute).is_err() {
            remove.push(path);
            continue;
        }
        let mut entry = index
            .find(&path, 0)
            .cloned()
            .or_else(|| {
                index
                    .entries
                    .iter()
                    .find(|e| e.path == path && e.stage() == 2)
                    .or_else(|| {
                        index
                            .entries
                            .iter()
                            .find(|e| e.path == path && e.stage() == 3)
                    })
                    .or_else(|| index.entries.iter().find(|e| e.path == path))
                    .cloned()
            })
            .ok_or_else(|| Error::fatal("unable to stage tracked path"))?;
        if let Ok(submodule) = Repository::open_worktree(&absolute) {
            entry.mode = 0o160000;
            entry.oid = submodule.resolve_ref("HEAD")?;
            entry.flags.stage = 0;
            index.entries.retain(|candidate| candidate.path != path);
            index.insert(entry)?;
            continue;
        }
        if entry.mode & 0o170000 == 0o160000 {
            return Err(Error::fatal(format!(
                "submodule '{}' is not initialized",
                String::from_utf8_lossy(&path)
            )));
        }
        let (data, mode, meta) = read_worktree_file(&absolute, true, true)?;
        let oid = repo.write_object(&GitObject {
            kind: ObjectKind::Blob,
            data,
        })?;
        entry.oid = oid;
        entry.mode = mode;
        entry.flags.stage = 0;
        apply_stat(&mut entry, &meta);
        index.entries.retain(|candidate| candidate.path != path);
        index.insert(entry)?;
    }
    for path in remove {
        index.entries.retain(|entry| entry.path != path);
    }
    Ok(())
}
fn parse_author(value: &str, fallback: &Identity) -> Result<Identity> {
    if !value.contains('>') {
        return Err(Error::fatal(format!(
            "--author '{}' is not in the format 'Name <email>'",
            value
        )));
    }
    let zone = format_date(fallback.date, "raw", fallback.date.timestamp)?
        .split_whitespace()
        .nth(1)
        .unwrap_or("+0000")
        .to_owned();
    parse_identity(format!("{value} {} {zone}", fallback.date.timestamp).as_bytes())
}
pub(super) fn clean_message(message: &[u8], mode: &str, edited: bool, comment: &str) -> Vec<u8> {
    let mode = if mode == "default" {
        if edited { "strip" } else { "whitespace" }
    } else {
        mode
    };
    if mode == "verbatim" {
        return message.to_vec();
    }
    let marker = comment.as_bytes().first().copied().unwrap_or(b'#');
    let mut lines = Vec::<Vec<u8>>::new();
    for raw in message.split(|b| *b == b'\n') {
        let mut line = raw;
        while line.last().is_some_and(u8::is_ascii_whitespace) {
            line = &line[..line.len() - 1];
        }
        if mode == "strip" && line.first() == Some(&marker) {
            continue;
        }
        if mode == "scissors" && line.starts_with(b"# ------------------------ >8") {
            break;
        }
        if line.is_empty() && lines.last().is_some_and(Vec::is_empty) {
            continue;
        }
        lines.push(line.to_vec());
    }
    while lines.first().is_some_and(Vec::is_empty) {
        lines.remove(0);
    }
    while lines.last().is_some_and(Vec::is_empty) {
        lines.pop();
    }
    let mut out = Vec::new();
    for (i, line) in lines.into_iter().enumerate() {
        if i > 0 {
            out.push(b'\n');
        }
        out.extend_from_slice(&line);
    }
    if !out.is_empty() {
        out.push(b'\n');
    }
    out
}
fn hook_path(repo: &Repository, config: &Config, name: &str) -> PathBuf {
    config
        .value("core.hookspath")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo.common_dir.join("hooks"))
        .join(name)
}
fn run_hook(repo: &Repository, config: &Config, name: &str, args: &[&str]) -> Result<()> {
    let path = hook_path(repo, config, name);
    if !path.is_file() {
        return Ok(());
    }
    let status = Command::new(path)
        .args(args)
        .current_dir(repo.worktree.as_deref().unwrap_or(Path::new(".")))
        .status()?;
    if !status.success() {
        let code = status.code().unwrap_or(1);
        let msg = match name {
            "pre-commit" => "pre-commit hook failed",
            "prepare-commit-msg" => "prepare-commit-msg hook failed",
            "commit-msg" => "commit-msg hook failed",
            _ => "hook failed",
        };
        return Err(Error::Exit(1, format!("{msg} (exit code {code})\n")));
    }
    Ok(())
}
pub(super) fn run_editor(config: &Config, path: &Path) -> Result<()> {
    let editor = std::env::var("GIT_EDITOR")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| config.value("core.editor").map(str::to_owned))
        .or_else(|| std::env::var("VISUAL").ok())
        .or_else(|| std::env::var("EDITOR").ok())
        .unwrap_or_else(|| "vi".into());
    let status = Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$@\""))
        .arg("sh")
        .arg(path)
        .status()?;
    if !status.success() {
        return Err(Error::Exit(1,"There was a problem with the editor '\nPlease supply the message using either -m or -F option.\n".into()));
    }
    Ok(())
}
fn subject(message: &[u8]) -> String {
    String::from_utf8_lossy(message)
        .lines()
        .next()
        .unwrap_or("")
        .to_owned()
}
#[allow(clippy::too_many_arguments)] // Output depends on the commit and its reporting context.
fn print_summary(
    repo: &Repository,
    config: &Config,
    old: Option<&CommitObject>,
    index: &Index,
    oid: ObjectId,
    author: &Identity,
    message: &[u8],
    amend: bool,
) -> Result<()> {
    let branch = ori_core::commit::head_branch(repo).unwrap_or_else(|| "HEAD".into());
    let abbrev = abbreviate(repo, oid)?;
    println!(
        "[{}{} {}] {}",
        branch,
        if old.is_none() && !amend {
            " (root-commit)"
        } else {
            ""
        },
        abbrev,
        subject(message)
    );
    let committer = build_identity(
        IdentityRole::Committer,
        |n| std::env::var(n).ok(),
        |k| config.value(k).map(str::to_owned),
        || None,
    )?;
    if author.name != committer.name || author.email != committer.email {
        println!(
            " Author: {} <{}>",
            String::from_utf8_lossy(&author.name),
            String::from_utf8_lossy(&author.email)
        );
    }
    if amend {
        println!(
            " Date: {}",
            format_date(author.date, "default", author.date.timestamp)?
        );
    }
    let base = if amend {
        old.and_then(|c| c.parents.first())
            .and_then(|p| repo.read_object(p).ok())
            .and_then(|o| match parse_object(&o, repo.hash).ok()? {
                ori_core::object::typed::ParsedObject::Commit(c) => Some(c.tree),
                _ => None,
            })
    } else {
        old.map(|c| c.tree)
    };
    let old_entries = base
        .map(|t| repo.read_tree_entries(&t.to_hex()).unwrap_or_default())
        .unwrap_or_default();
    let before = old_entries
        .into_iter()
        .map(|e| (e.path.clone(), e))
        .collect::<BTreeMap<_, _>>();
    let mut files = 0;
    let mut adds = 0;
    let mut dels = 0;
    let mut creates = Vec::new();
    let mut removes = Vec::new();
    for e in index.entries.iter().filter(|e| e.stage() == 0) {
        if let Some(previous) = before.get(&e.path) {
            if previous.oid != e.oid {
                files += 1;
                if previous.mode & 0o170000 == 0o160000 || e.mode & 0o170000 == 0o160000 {
                    adds += 1;
                    dels += 1;
                    continue;
                }
                if let ori_core::diff::DiffResult::Text {
                    insertions,
                    deletions,
                    ..
                } = ori_core::diff::diff(
                    &repo.read_object(&previous.oid)?.data,
                    &repo.read_object(&e.oid)?.data,
                    &ori_core::diff::DiffOptions::default(),
                ) {
                    adds += insertions;
                    dels += deletions;
                }
            }
        } else {
            files += 1;
            creates.push(e);
            if e.mode & 0o170000 == 0o160000 {
                adds += 1;
            } else {
                adds += line_count(&repo.read_object(&e.oid)?.data);
            }
        }
    }
    for (path, e) in &before {
        if index.find(path, 0).is_none() {
            files += 1;
            removes.push(e);
            if e.mode & 0o170000 == 0o160000 {
                dels += 1;
            } else {
                dels += line_count(&repo.read_object(&e.oid)?.data);
            }
        }
    }
    if files > 0 {
        let mut s = format!(" {files} file{} changed", if files == 1 { "" } else { "s" });
        if adds > 0 {
            s.push_str(&format!(
                ", {adds} insertion{}(+)",
                if adds == 1 { "" } else { "s" }
            ));
        }
        if dels > 0 {
            s.push_str(&format!(
                ", {dels} deletion{}(-)",
                if dels == 1 { "" } else { "s" }
            ));
        }
        println!("{s}");
    }
    for e in creates {
        println!(
            " create mode {:06o} {}",
            e.mode,
            String::from_utf8_lossy(&e.path)
        );
    }
    for e in removes {
        println!(
            " delete mode {:06o} {}",
            e.mode,
            String::from_utf8_lossy(&e.path)
        );
    }
    Ok(())
}
fn line_count(data: &[u8]) -> usize {
    if data.is_empty() {
        0
    } else {
        data.iter().filter(|b| **b == b'\n').count() + usize::from(!data.ends_with(b"\n"))
    }
}
fn abbreviate(repo: &Repository, oid: ObjectId) -> Result<String> {
    let hex = oid.to_hex();
    for n in 7..hex.len() {
        if repo
            .all_object_ids()?
            .iter()
            .filter(|o| o.to_hex().starts_with(&hex[..n]))
            .count()
            == 1
        {
            return Ok(hex[..n].to_owned());
        }
    }
    Ok(hex)
}
