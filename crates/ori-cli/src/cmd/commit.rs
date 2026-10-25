use std::collections::BTreeMap;
use std::ffi::OsString;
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

const USAGE: &str = "usage: git commit [<options>] [--] <pathspec>...";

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
    verbose: bool,
    dry_run: bool,
    no_verify: bool,
    paths: Vec<OsString>,
}

pub fn run(args: &[OsString]) -> Result<()> {
    let opt = parse_args(args)?;
    let repo = Repository::discover()?;
    let root = require_worktree(&repo)?.to_path_buf();
    let config = Config::read_all(Some(&repo))?;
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
    let parents = if opt.amend {
        old_commit
            .as_ref()
            .ok_or_else(|| Error::fatal("You have nothing to amend."))?
            .parents
            .clone()
    } else {
        old_oid.into_iter().collect()
    };
    let mut commit_index = index.clone();
    if fixup_mode.is_some_and(|(mode, _)| mode == "reword") {
        commit_index.entries = repo.read_tree_entries("HEAD").unwrap_or_default();
    }
    let tree = repo.write_tree_from_index(&commit_index, false)?;
    if old_commit
        .as_ref()
        .is_some_and(|commit| commit.tree == tree)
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
    let cleanup = opt
        .cleanup
        .as_deref()
        .or(config.value("commit.cleanup"))
        .unwrap_or(if edit { "strip" } else { "whitespace" });
    let template_was_selected = opt.template.is_some() || config.value("commit.template").is_some();
    let edit_path = repo.git_dir.join("COMMIT_EDITMSG");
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
    let template_before_edit = message.clone();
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

// ponytail: expands bundled short flags for this hand-written parser only;
// replaced when commands move to the shared declarative option parser.
fn expand_short_bundles(args: &[OsString]) -> Vec<OsString> {
    const TAKES_VALUE: &str = "mFCct";
    let mut out = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let text = arg.to_string_lossy();
        if text == "--" {
            out.push(arg.clone());
            out.extend(rest.cloned());
            break;
        }
        if text.len() <= 2 || text.starts_with("--") || !text.starts_with('-') {
            out.push(arg.clone());
            continue;
        }
        for (pos, flag) in text[1..].char_indices() {
            out.push(OsString::from(format!("-{flag}")));
            if TAKES_VALUE.contains(flag) {
                let value = &text[1 + pos + flag.len_utf8()..];
                if !value.is_empty() {
                    out.push(OsString::from(value));
                }
                break;
            }
        }
    }
    out
}

fn parse_args(args: &[OsString]) -> Result<Options> {
    let args = &expand_short_bundles(args)[..];
    let mut o = Options::default();
    let mut i = 0;
    let mut end = false;
    while i < args.len() {
        let a = args[i].to_string_lossy();
        if end || a == "-" || !a.starts_with('-') {
            o.paths.push(args[i].clone());
            i += 1;
            continue;
        }
        if a == "--" {
            end = true;
            i += 1;
            continue;
        }
        let mut take = |name: &str| -> Result<OsString> {
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| usage(format!("option `{name}' requires a value")))
        };
        match a.as_ref() {
            "-m" | "--message" => o
                .messages
                .push(take("message")?.to_string_lossy().as_bytes().to_vec()),
            "-F" | "--file" => o.file = Some(take("file")?),
            "-C" | "--reuse-message" => {
                o.reuse = Some(take("reuse-message")?.to_string_lossy().into_owned())
            }
            "-c" | "--reedit-message" => {
                o.reuse = Some(take("reedit-message")?.to_string_lossy().into_owned());
                o.reedit = true;
            }
            "--amend" => o.amend = true,
            "--allow-empty" => o.allow_empty = true,
            "--allow-empty-message" => o.allow_empty_message = true,
            "-a" | "--all" => o.all = true,
            "-o" | "--only" => o.only = true,
            "-i" | "--include" => o.include = true,
            "--reset-author" => o.reset_author = true,
            "-s" | "--signoff" => o.signoff = true,
            "-e" | "--edit" => o.edit = Some(true),
            "--no-edit" => o.edit = Some(false),
            "-q" | "--quiet" => o.quiet = true,
            "-v" | "--verbose" => o.verbose = true,
            "--dry-run" => o.dry_run = true,
            "-n" | "--no-verify" => o.no_verify = true,
            "--author" => o.author = Some(take("author")?.to_string_lossy().into_owned()),
            "--date" => o.date = Some(take("date")?.to_string_lossy().into_owned()),
            "--cleanup" => o.cleanup = Some(take("cleanup")?.to_string_lossy().into_owned()),
            "-t" | "--template" => o.template = Some(take("template")?),
            "--fixup" => o.fixup = Some(take("fixup")?.to_string_lossy().into_owned()),
            "--squash" => o.squash = Some(take("squash")?.to_string_lossy().into_owned()),
            "--short" | "--porcelain" | "--long" => o.dry_run = true,
            "--no-status"
            | "--status"
            | "--no-post-rewrite"
            | "--no-gpg-sign"
            | "--verify"
            | "--untracked-files=no"
            | "--untracked-files=all"
            | "--untracked-files=normal"
            | "--interactive"
            | "--patch"
            | "-p" => {}
            "--untracked-files" => {
                let _ = take("untracked-files")?;
            }
            "-h" | "--help" => return Err(Error::UsageHelp(format!("{USAGE}\n"))),
            _ if a.starts_with("--message=") => o.messages.push(a[10..].as_bytes().to_vec()),
            _ if a.starts_with("--file=") => o.file = Some(OsString::from(&a[7..])),
            _ if a.starts_with("--reuse-message=") => o.reuse = Some(a[16..].to_owned()),
            _ if a.starts_with("--reedit-message=") => {
                o.reuse = Some(a[17..].to_owned());
                o.reedit = true;
            }
            _ if a.starts_with("--author=") => o.author = Some(a[9..].to_owned()),
            _ if a.starts_with("--date=") => o.date = Some(a[7..].to_owned()),
            _ if a.starts_with("--cleanup=") => o.cleanup = Some(a[10..].to_owned()),
            _ if a.starts_with("--template=") => o.template = Some(OsString::from(&a[11..])),
            _ if a.starts_with("--fixup=") => o.fixup = Some(a[8..].to_owned()),
            _ if a.starts_with("--squash=") => o.squash = Some(a[9..].to_owned()),
            _ if a.starts_with("-m") && a.len() > 2 => o.messages.push(a[2..].as_bytes().to_vec()),
            _ => return Err(usage(format!("unknown option `{a}'"))),
        }
        i += 1;
    }
    if !o.messages.is_empty() && (o.file.is_some() || o.reuse.is_some()) {
        return Err(usage("options -m, -F, -c and -C are mutually exclusive"));
    }
    if o.file.is_some() && o.reuse.is_some() {
        return Err(usage("options -F and -C are mutually exclusive"));
    }
    if o.include && o.only {
        return Err(Error::fatal(
            "options '-i/--include' and '-o/--only' cannot be used together",
        ));
    }
    if o.all && !o.paths.is_empty() {
        return Err(Error::fatal("paths and -a are incompatible"));
    }
    if o.fixup.is_some() && o.squash.is_some() {
        return Err(usage("--fixup and --squash are mutually exclusive"));
    }
    if o.fixup.is_some() && (o.file.is_some() || o.reuse.is_some()) {
        return Err(usage("--fixup is incompatible with -C, -c and -F"));
    }
    if let Some(value) = o.fixup.as_deref() {
        if value.starts_with("reword:") && !o.messages.is_empty() {
            return Err(Error::fatal(
                "options '-m' and '--fixup:reword' cannot be used together",
            ));
        }
        if value.starts_with("amend:") && !o.messages.is_empty() {
            return Err(Error::fatal(
                "options '-m' and '--fixup:amend' cannot be used together",
            ));
        }
        if value.starts_with("reword:") && (o.all || o.include || o.only || !o.paths.is_empty()) {
            return Err(Error::fatal(
                "reword option of '--fixup' and '--patch/--interactive/--all/--include/--only' cannot be used together",
            ));
        }
    }
    Ok(o)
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
        let (data, mode, meta) = read_worktree_file(&absolute, filemode, symlinks)?;
        let oid = repo.write_object(&GitObject {
            kind: ObjectKind::Blob,
            data,
        })?;
        let mut entry = index.find(&path, 0).cloned().unwrap();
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
        .filter(|e| e.stage() == 0)
        .map(|e| e.path.clone())
        .collect::<Vec<_>>();
    let mut remove = Vec::new();
    for path in paths {
        let absolute = worktree_path(root, &path);
        if fs::symlink_metadata(&absolute).is_err() {
            remove.push(path);
            continue;
        }
        let mut entry = index.find(&path, 0).unwrap().clone();
        if entry.mode & 0o170000 == 0o160000 {
            let submodule = Repository::open_worktree(&absolute)?;
            entry.oid = submodule.resolve_ref("HEAD")?;
            index.remove(&path, 0);
            index.insert(entry)?;
            continue;
        }
        let (data, mode, meta) = read_worktree_file(&absolute, true, true)?;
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
    for path in remove {
        index.remove(&path, 0);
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
fn clean_message(message: &[u8], mode: &str, edited: bool, comment: &str) -> Vec<u8> {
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
fn run_editor(config: &Config, path: &Path) -> Result<()> {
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
            adds += line_count(&repo.read_object(&e.oid)?.data);
        }
    }
    for (path, e) in &before {
        if index.find(path, 0).is_none() {
            files += 1;
            removes.push(e);
            dels += line_count(&repo.read_object(&e.oid)?.data);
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
