use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use ori_core::config::Config;
use ori_core::hash::HashKind;
use ori_core::object::{GitObject, ObjectKind};
use ori_core::repo::{InitOptions, Repository, init_at};
use ori_core::{Error, Result};

use super::options::{OptionSpec, ValueKind, help_error, os_value, parse_options};

const INIT_USAGE: &str = "usage: git init [-q | --quiet] [--bare] [--template=<template-directory>]\n                [--separate-git-dir <git-dir>] [--object-format=<format>]\n                [--ref-format=<format>]\n                [-b <branch-name> | --initial-branch=<branch-name>]\n                [--shared[=<permissions>]] [<directory>]\n\n    --[no-]template <template-directory>\n                          directory from which templates will be used\n    --[no-]bare           create a bare repository\n    --shared[=<permissions>]\n                          specify that the git repository is to be shared amongst several users\n    -q, --[no-]quiet      be quiet\n    --[no-]separate-git-dir <gitdir>\n                          separate git dir from working tree\n    -b, --[no-]initial-branch <name>\n                          override the name of the initial branch\n    --[no-]object-format <hash>\n                          specify the hash algorithm to use\n    --[no-]ref-format <format>\n                          specify the reference format to use\n";

const INIT_OPTIONS: &[OptionSpec] = &[
    OptionSpec {
        short: Some('h'),
        long: "help",
        value: ValueKind::Flag,
        negatable: false,
        help: "show the help",
    },
    OptionSpec {
        short: Some('q'),
        long: "quiet",
        value: ValueKind::Flag,
        negatable: true,
        help: "be quiet",
    },
    OptionSpec {
        short: None,
        long: "bare",
        value: ValueKind::Flag,
        negatable: true,
        help: "create a bare repository",
    },
    OptionSpec {
        short: None,
        long: "template",
        value: ValueKind::Required,
        negatable: true,
        help: "directory from which templates will be used",
    },
    OptionSpec {
        short: None,
        long: "separate-git-dir",
        value: ValueKind::Required,
        negatable: true,
        help: "separate git dir from working tree",
    },
    OptionSpec {
        short: Some('b'),
        long: "initial-branch",
        value: ValueKind::Required,
        negatable: true,
        help: "override the name of the initial branch",
    },
    OptionSpec {
        short: None,
        long: "object-format",
        value: ValueKind::Required,
        negatable: true,
        help: "specify the hash algorithm to use",
    },
    OptionSpec {
        short: None,
        long: "ref-format",
        value: ValueKind::Required,
        negatable: true,
        help: "specify the reference format to use",
    },
    OptionSpec {
        short: None,
        long: "shared",
        value: ValueKind::Optional,
        negatable: false,
        help: "specify that the git repository is to be shared",
    },
];

pub fn init(args: &[OsString]) -> Result<()> {
    let parsed = parse_options(args, INIT_OPTIONS, INIT_USAGE, false)?;
    let mut opt = InitOptions {
        bare: env::var("GIT_IMPLICIT_WORK_TREE").as_deref() == Ok("0"),
        ..InitOptions::default()
    };
    let mut target: Option<PathBuf> = None;
    let explicit_target = !parsed.arguments.is_empty();
    for item in parsed.options {
        match item.name.as_str() {
            "help" => return Err(help_error(INIT_USAGE)),
            "quiet" => opt.quiet = !item.negated,
            "bare" => opt.bare = !item.negated,
            "template" => opt.template = Some(PathBuf::from(item.value.unwrap_or_default())),
            "separate-git-dir" => {
                opt.separate_git_dir =
                    Some(PathBuf::from(item.value.ok_or_else(|| {
                        usage("--separate-git-dir requires a path")
                    })?))
            }
            "initial-branch" => {
                opt.branch = Some(os_value(
                    item.value.as_deref(),
                    "initial-branch",
                    INIT_USAGE,
                )?)
            }
            "object-format" => {
                let value = os_value(item.value.as_deref(), "object-format", INIT_USAGE)?;
                opt.object_format = Some(match value.as_str() {
                    "sha1" => HashKind::Sha1,
                    "sha256" => HashKind::Sha256,
                    _ => return Err(Error::fatal(format!("unknown hash algorithm '{value}'"))),
                });
            }
            "ref-format" => {
                opt.ref_format = Some(os_value(item.value.as_deref(), "ref-format", INIT_USAGE)?)
            }
            "shared" => {
                opt.shared = Some(
                    item.value
                        .map(|v| v.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "group".into()),
                )
            }
            _ => {}
        }
    }
    for arg in parsed.arguments {
        if target.replace(PathBuf::from(arg)).is_some() {
            return Err(usage("init accepts at most one directory"));
        }
    }
    if env::var_os("GIT_WORK_TREE").is_some() && env::var_os("GIT_DIR").is_none() {
        return Err(Error::fatal("GIT_WORK_TREE is set, but GIT_DIR is not"));
    }
    if opt.bare && env::var_os("GIT_WORK_TREE").is_some() {
        return Err(Error::fatal("--bare is incompatible with GIT_WORK_TREE"));
    }
    if !explicit_target && let Some(raw_git_dir) = env::var_os("GIT_DIR") {
        let raw_path = PathBuf::from(raw_git_dir);
        let git_dir = if raw_path.is_absolute() {
            raw_path
        } else {
            env::current_dir()?.join(raw_path)
        };
        opt.bare = env::var("GIT_IMPLICIT_WORK_TREE").as_deref() == Ok("0")
            || (env::var_os("GIT_WORK_TREE").is_none()
                && git_dir.file_name().is_some_and(|n| n != ".git"));
        opt.git_dir = Some(git_dir);
        opt.worktree = env::var_os("GIT_WORK_TREE").map(|v| {
            let path = PathBuf::from(v);
            if path.is_absolute() {
                path
            } else {
                env::current_dir().unwrap_or_default().join(path)
            }
        });
    }
    if opt.bare && opt.separate_git_dir.is_some() && opt.git_dir.is_some() {
        return Err(Error::fatal(
            "--separate-git-dir is incompatible with an implicit bare repository",
        ));
    }
    let target = target.unwrap_or(env::current_dir()?);
    let target = if target.is_absolute() {
        target
    } else {
        env::current_dir()?.join(target)
    };
    let expected_git_dir = opt
        .separate_git_dir
        .as_ref()
        .map(|p| {
            if p.is_absolute() {
                p.clone()
            } else {
                env::current_dir().unwrap_or_default().join(p)
            }
        })
        .or_else(|| opt.git_dir.clone())
        .unwrap_or_else(|| {
            if opt.bare {
                target.clone()
            } else {
                target.join(".git")
            }
        });
    let expected_git_dir = resolve_git_marker(expected_git_dir);
    let existing_marker_git_dir = resolve_git_marker(target.join(".git"));
    let reinit =
        expected_git_dir.join("HEAD").exists() || existing_marker_git_dir.join("HEAD").exists();
    let init_repo = if reinit {
        let repo_git_dir = if expected_git_dir.join("HEAD").exists() {
            expected_git_dir.clone()
        } else {
            existing_marker_git_dir.clone()
        };
        Some(ori_core::repo::Repository::open(
            repo_git_dir,
            Some(target.clone()),
        )?)
    } else {
        None
    };
    let init_config = Config::read_all(init_repo.as_ref())?;
    let explicit_branch = opt.branch.is_some();
    let default_branch_set = init_config
        .value("init.defaultBranch")
        .map(str::to_owned)
        .is_some()
        || env::var("GIT_TEST_DEFAULT_INITIAL_BRANCH_NAME")
            .ok()
            .is_some_and(|s| !s.is_empty());
    if opt.object_format.is_none() {
        if let Ok(value) = env::var("GIT_DEFAULT_HASH")
            && !value.is_empty()
            && !matches!(value.as_str(), "sha1" | "sha256")
        {
            return Err(Error::fatal(format!("unknown hash algorithm '{value}'")));
        }
        if let Some(value) = init_config.value("init.defaultObjectFormat")
            && !matches!(value, "sha1" | "sha256")
        {
            eprintln!("warning: unknown hash algorithm '{value}'");
        }
    }
    if opt.ref_format.as_deref() == Some("") {
        opt.ref_format = Some("files".into());
    }
    if opt.ref_format.is_none() && reinit {
        opt.ref_format = Some("files".into());
    } else if opt.ref_format.is_none() {
        let config = &init_config;
        let configured = config.value("init.defaultRefFormat");
        if let Some(value) = configured
            && !matches!(value, "files" | "reftable")
        {
            eprintln!("warning: unknown ref storage format '{value}'");
        }
        let ref_format = if let Some(value) = env::var_os("GIT_DEFAULT_REF_FORMAT") {
            let value = value.to_string_lossy().into_owned();
            if value.is_empty() {
                "files".into()
            } else {
                value
            }
        } else if let Some(value) = configured {
            if matches!(value, "files" | "reftable") {
                value.to_owned()
            } else {
                "files".into()
            }
        } else if config
            .value("feature.experimental")
            .is_some_and(ori_core::config::is_true)
        {
            "reftable".into()
        } else {
            "files".into()
        };
        opt.ref_format = Some(ref_format);
    }
    if let Some(format) = opt.ref_format.as_deref()
        && !matches!(format, "files" | "reftable")
    {
        return Err(Error::fatal(format!(
            "unknown ref storage format '{format}'"
        )));
    }
    if opt.ref_format.as_deref() == Some("reftable") {
        return Err(Error::fatal("reftable ref backend is not supported by ori"));
    }
    let git_dir = init_at(&target, &opt)?;
    if reinit && let Some(branch) = &opt.branch {
        eprintln!("warning: re-init: ignored --initial-branch={branch}");
    }
    if !opt.quiet {
        let absolute = git_dir.canonicalize().unwrap_or(git_dir);
        let prefix = if reinit {
            "Reinitialized existing"
        } else {
            "Initialized empty"
        };
        println!("{prefix} Git repository in {}/", absolute.display());
        if !reinit
            && !explicit_branch
            && !default_branch_set
            && env::var("GIT_ADVICE").as_deref() != Ok("0")
            && init_config
                .value("advice.defaultBranchName")
                .is_none_or(ori_core::config::is_true)
        {
            let color = init_config
                .value("color.advice")
                .is_some_and(|v| v == "always" || ori_core::config::is_true(v));
            print_default_branch_advice(color);
        }
    }
    Ok(())
}

fn resolve_git_marker(path: PathBuf) -> PathBuf {
    let Ok(text) = std::fs::read_to_string(&path) else {
        return path;
    };
    let Some(target) = text.trim().strip_prefix("gitdir:").map(str::trim) else {
        return path;
    };
    let base = path.parent().unwrap_or(Path::new("."));
    let target = PathBuf::from(target);
    if target.is_absolute() {
        target
    } else {
        base.join(target)
    }
}

fn print_default_branch_advice(color: bool) {
    if color {
        eprintln!("\x1b[33mhint: \x1b[m");
    }
    eprintln!(
        "hint: Using 'master' as the name for the initial branch. This default branch name\nhint: will change to 'main' in Git 3.0. To configure the initial branch name to use\nhint: in all of your new repositories, which will suppress this warning, call:\nhint:\nhint:\nhint: \tgit config --global init.defaultBranch <name>\nhint:\nhint: Names commonly chosen instead of 'master' are 'main', 'trunk' and\nhint: 'development'. The just-created branch can be renamed via this command:\nhint:\nhint:\nhint: \tgit branch -m <name>\nhint:\nhint: Disable this message with \"git config set advice.defaultBranchName false\""
    );
}

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!("error: {}", message.into()))
}

pub fn hash_object(args: &[OsString]) -> Result<()> {
    let mut write = false;
    let mut from_stdin = false;
    let mut file: Option<&OsStr> = None;
    let mut ending = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_os_str();
        if !ending && (arg == OsStr::new("--") || arg == OsStr::new("--end-of-options")) {
            ending = true;
        } else if !ending && (arg == OsStr::new("-w") || arg == OsStr::new("--write")) {
            write = true;
        } else if !ending && arg == OsStr::new("--stdin") {
            from_stdin = true;
        } else if !ending && arg == OsStr::new("-t") {
            i += 1;
            if args.get(i).is_none_or(|v| v != "blob") {
                return Err(usage("hash-object -t supports blob only in this build"));
            }
        } else if !ending && arg.to_string_lossy().starts_with('-') {
            return Err(usage(format!(
                "unsupported hash-object option: {}",
                arg.to_string_lossy()
            )));
        } else if file.replace(arg).is_some() {
            return Err(usage("too many filenames"));
        }
        i += 1;
    }
    if from_stdin && file.is_some() {
        return Err(usage("cannot use --stdin with a filename"));
    }
    if !from_stdin && file.is_none() {
        return Err(usage("hash-object needs a path or --stdin"));
    }
    let mut bytes = Vec::new();
    if from_stdin {
        io::stdin().read_to_end(&mut bytes)?;
    } else {
        bytes = fs::read(Path::new(file.ok_or_else(|| usage("missing path"))?))?;
    }
    let object = GitObject {
        kind: ObjectKind::Blob,
        data: bytes,
    };
    let oid = if write {
        Repository::discover()?.write_object(&object)?
    } else {
        object.oid(
            Repository::discover()
                .map(|r| r.hash)
                .unwrap_or(HashKind::Sha1),
        )
    };
    println!("{oid}");
    Ok(())
}

pub fn cat_file(args: &[OsString]) -> Result<()> {
    if args.len() != 2 {
        return Err(usage("cat-file requires a mode and object"));
    }
    let mode = args[0].to_str().ok_or_else(|| usage("invalid mode"))?;
    let name = args[1].to_str().ok_or_else(|| usage("invalid revision"))?;
    if !matches!(
        mode,
        "-t" | "-s" | "-p" | "-e" | "blob" | "tree" | "commit" | "tag"
    ) {
        return Err(usage(format!("unsupported cat-file mode: {mode}")));
    }
    let repo = Repository::discover()?;
    let oid = resolve_object_name(&repo, name)?;
    let object = repo.read_object(&oid)?;
    let mut stdout = io::stdout().lock();
    match mode {
        "-t" => writeln!(stdout, "{}", object.kind.as_str())?,
        "-s" => writeln!(stdout, "{}", object.data.len())?,
        "-e" => (),
        "-p" => stdout.write_all(&object.pretty_bytes(repo.hash)?)?,
        named => {
            if named != object.kind.as_str() {
                return Err(Error::fatal(format!(
                    "object {name} is {}, not {named}",
                    object.kind.as_str()
                )));
            }
            stdout.write_all(&object.data)?;
        }
    }
    Ok(())
}

pub fn resolve_object_name(repo: &Repository, name: &str) -> Result<ori_core::ObjectId> {
    if let Some(base) = name.strip_suffix("^{tree}") {
        let oid = repo.resolve_ref(base)?;
        let object = repo.read_object(&oid)?;
        if object.kind == ObjectKind::Tree {
            return Ok(oid);
        }
        if object.kind != ObjectKind::Commit {
            return Err("^{tree} requires a commit or tree".into());
        }
        let tree = object
            .data
            .split(|&b| b == b'\n')
            .find_map(|line| line.strip_prefix(b"tree "))
            .ok_or("commit has no tree")?;
        let hex = std::str::from_utf8(tree).map_err(|_| "bad tree id")?;
        return ori_core::ObjectId::from_hex(repo.hash, hex);
    }
    repo.resolve_ref(name)
}

pub fn show_ref(args: &[OsString]) -> Result<()> {
    use ori_core::refs::valid_refname;
    let mut include_head = false;
    let mut heads = false;
    let mut tags = false;
    let mut quiet = false;
    let mut verify = false;
    let mut exists = false;
    let mut exclude_existing = false;
    let mut dereference = false;
    let mut hash_only = false;
    let mut abbrev = None;
    let mut exclude_pattern = None;
    let mut patterns = Vec::new();
    let mut ended = false;
    let mut i = 0;
    while i < args.len() {
        let value = args[i]
            .to_str()
            .ok_or_else(|| usage("non-UTF-8 show-ref argument"))?;
        if !ended && value == "--" {
            ended = true;
            i += 1;
            continue;
        }
        if !ended {
            match value {
                "--head" => include_head = true,
                "--heads" | "--branches" => heads = true,
                "--tags" => tags = true,
                "--quiet" | "-q" => quiet = true,
                "--verify" => verify = true,
                "--exists" => exists = true,
                "--exclude-existing" => exclude_existing = true,
                "--dereference" | "-d" => dereference = true,
                "--hash" | "-s" => hash_only = true,
                "--abbrev" => abbrev = Some(7usize),
                _ if value.starts_with("--hash=") => {
                    hash_only = true;
                    abbrev = value[7..].parse().ok();
                }
                _ if value.starts_with("--abbrev=") => abbrev = value[9..].parse().ok(),
                _ if value.starts_with("--exclude-existing=") => {
                    exclude_existing = true;
                    exclude_pattern = Some(value[19..].to_owned());
                }
                _ if value.starts_with('-') => {
                    return Err(usage(format!("unsupported show-ref option: {value}")));
                }
                _ => patterns.push(value.to_owned()),
            }
        } else {
            patterns.push(value.to_owned());
        }
        i += 1;
    }
    let repo = Repository::discover()?;
    if exists {
        if patterns.len() != 1 {
            return Err(usage("--exists requires exactly one reference"));
        }
        return match repo.ref_exists(&patterns[0])? {
            true => Ok(()),
            false => Err(Error::Exit(2, "error: reference does not exist".into())),
        };
    }
    if exclude_existing {
        if !patterns.is_empty() {
            return Err(usage("--exclude-existing does not take refname arguments"));
        }
        let mut input = String::new();
        io::stdin().read_to_string(&mut input)?;
        for line in input.lines() {
            let value = line.trim();
            let refname = value
                .split_whitespace()
                .last()
                .unwrap_or("")
                .trim_end_matches("^{}");
            if refname.is_empty() {
                continue;
            }
            if exclude_pattern
                .as_ref()
                .is_some_and(|p| !refname.starts_with(p))
            {
                continue;
            }
            if !valid_refname(refname, false, false) {
                eprintln!("warning: {} is not a valid ref", refname);
                continue;
            }
            if !repo.ref_exists(refname)? {
                println!("{value}");
            }
        }
        return Ok(());
    }
    if verify {
        if patterns.len() != 1 {
            return Err(usage("--verify requires exactly one reference"));
        }
        let name = &patterns[0];
        if !valid_refname(name, true, false) && name != "HEAD" {
            if !quiet {
                eprintln!("fatal: '{name}' - not a valid ref");
            }
            return Err(Error::Exit(1, String::new()));
        }
        match repo.read_ref_value(name)? {
            None => {
                if !quiet {
                    eprintln!("fatal: '{name}' - not a valid ref");
                }
                return Err(Error::Exit(1, String::new()));
            }
            Some(value) => {
                let oid = match value {
                    ori_core::refs::RefValue::Oid(oid) => oid,
                    ori_core::refs::RefValue::Symbolic(target) => repo.resolve_ref(&target)?,
                };
                if !quiet {
                    print_show_ref(&oid.to_string(), name, hash_only);
                }
                return Ok(());
            }
        }
    }
    let mut rows = Vec::new();
    if include_head && let Ok(oid) = repo.resolve_ref("HEAD") {
        rows.push(("HEAD".to_owned(), oid));
    }
    for (name, oid) in repo.enumerate_refs()? {
        if (heads || tags)
            && !((heads && name.starts_with("refs/heads/"))
                || (tags && name.starts_with("refs/tags/")))
        {
            continue;
        }
        if !patterns.is_empty() && !patterns.iter().any(|p| pattern_matches_ref(&name, p)) {
            continue;
        }
        rows.push((name, oid));
    }
    if rows.is_empty() {
        return Err(Error::Exit(1, String::new()));
    }
    for (name, oid) in rows {
        let mut object_id = oid.to_string();
        if let Some(width) = abbrev {
            object_id.truncate(width.max(1).min(object_id.len()));
        }
        if !quiet {
            print_show_ref(&object_id, &name, hash_only);
        }
        if dereference && name.starts_with("refs/tags/") {
            let tag_oid = oid;
            if let Ok(object) = repo.read_object(&tag_oid)
                && object.kind == ObjectKind::Tag
                && let Some(target) = object
                    .data
                    .split(|b| *b == b'\n')
                    .find_map(|line| line.strip_prefix(b"object "))
                && let Ok(text) = std::str::from_utf8(target)
                && !quiet
            {
                print_show_ref(text, &format!("{name}^{{}}"), hash_only);
            }
        }
    }
    Ok(())
}

fn print_show_ref(oid: &str, name: &str, hash_only: bool) {
    if hash_only {
        println!("{oid}");
    } else {
        println!("{oid} {name}");
    }
}

fn pattern_matches_ref(name: &str, pattern: &str) -> bool {
    name == pattern
        || name
            .strip_suffix(pattern)
            .is_some_and(|prefix| prefix.ends_with('/'))
}
