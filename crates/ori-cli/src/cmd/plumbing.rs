use std::env;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use ori_core::config::Config;
use ori_core::hash::HashKind;
use ori_core::object::ObjectKind;
use ori_core::repo::{InitOptions, Repository, init_at};
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, OptionKind, os_value};

pub(super) const INIT_USAGE: &str = "usage: git init [-q | --quiet] [--bare] [--template=<template-directory>]\n                [--separate-git-dir <git-dir>] [--object-format=<format>]\n                [--ref-format=<format>]\n                [-b <branch-name> | --initial-branch=<branch-name>]\n                [--shared[=<permissions>]] [<directory>]\n\n    --[no-]template <template-directory>\n                          directory from which templates will be used\n    --[no-]bare           create a bare repository\n    --shared[=<permissions>]\n                          specify that the git repository is to be shared amongst several users\n    -q, --[no-]quiet      be quiet\n    --[no-]separate-git-dir <gitdir>\n                          separate git dir from working tree\n    -b, --[no-]initial-branch <name>\n                          override the name of the initial branch\n    --[no-]object-format <hash>\n                          specify the hash algorithm to use\n    --[no-]ref-format <format>\n                          specify the reference format to use\n";

pub(super) const INIT_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help"),
    Opt::string(
        None,
        "template",
        "template-directory",
        true,
        "directory from which templates will be used",
    ),
    Opt::boolean(None, "bare", true, "create a bare repository"),
    Opt::new(
        None,
        Some("shared"),
        OptionKind::OptionalString,
        false,
        Some("permissions"),
        "specify that the git repository is to be shared",
    ),
    Opt::boolean(Some('q'), "quiet", true, "be quiet"),
    Opt::string(
        None,
        "separate-git-dir",
        "git-dir",
        true,
        "separate git dir from working tree",
    ),
    Opt::string(
        Some('b'),
        "initial-branch",
        "branch-name",
        true,
        "override the name of the initial branch",
    ),
    Opt::string(
        None,
        "object-format",
        "format",
        true,
        "specify the hash algorithm to use",
    ),
    Opt::string(
        None,
        "ref-format",
        "format",
        true,
        "specify the reference format to use",
    ),
];

pub fn init(parsed: super::options::ParsedArgs) -> Result<()> {
    let mut opt = InitOptions {
        bare: env::var("GIT_IMPLICIT_WORK_TREE").as_deref() == Ok("0"),
        ..InitOptions::default()
    };
    let mut target: Option<PathBuf> = None;
    let explicit_target = !parsed.arguments.is_empty();
    for item in parsed.options {
        match item.name.as_str() {
            "help" => return Err(Error::UsageHelp(format!("{INIT_USAGE}\n"))),
            "quiet" => opt.quiet = !item.negated,
            "bare" => opt.bare = !item.negated,
            "template" => {
                opt.template = (!item.negated)
                    .then(|| item.value.map(PathBuf::from))
                    .flatten();
            }
            "separate-git-dir" => {
                opt.separate_git_dir = if item.negated {
                    None
                } else {
                    Some(PathBuf::from(item.value.ok_or_else(|| {
                        usage("--separate-git-dir requires a path")
                    })?))
                }
            }
            "initial-branch" => {
                opt.branch = if item.negated {
                    None
                } else {
                    Some(os_value(
                        item.value.as_deref(),
                        "initial-branch",
                        INIT_USAGE,
                    )?)
                }
            }
            "object-format" => {
                if !item.negated {
                    let value = os_value(item.value.as_deref(), "object-format", INIT_USAGE)?;
                    opt.object_format = Some(match value.as_str() {
                        "sha1" => HashKind::Sha1,
                        "sha256" => HashKind::Sha256,
                        _ => return Err(Error::fatal(format!("unknown hash algorithm '{value}'"))),
                    });
                }
            }
            "ref-format" => {
                opt.ref_format = if item.negated {
                    None
                } else {
                    Some(os_value(item.value.as_deref(), "ref-format", INIT_USAGE)?)
                }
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

pub fn hash_object(parsed: super::options::ParsedArgs) -> Result<()> {
    super::object_commands::hash_object(parsed)
}

pub fn cat_file(parsed: super::options::ParsedArgs) -> Result<()> {
    super::object_commands::cat_file(parsed)
}

#[allow(dead_code)]
fn legacy_cat_file(args: &[OsString]) -> Result<()> {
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
    ori_core::revision::resolve(repo, name)
}

#[allow(dead_code)]
fn legacy_resolve_object_name(repo: &Repository, name: &str) -> Result<ori_core::ObjectId> {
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

pub(super) const SHOW_REF_USAGE: &str = "usage: git show-ref [--head] [-d | --dereference]\n                     [-s | --hash[=<n>]] [--abbrev[=<n>]] [--tags] [--heads] [--] [<pattern>...]\n       git show-ref --verify [-q | --quiet] [--] <ref>...\n       git show-ref --exclude-existing[=<pattern>]";
pub(super) const SHOW_REF_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(None, "head", false, "show the HEAD reference"),
    Opt::boolean(
        Some('d'),
        "dereference",
        false,
        "dereference tags into object IDs",
    ),
    Opt::optional(Some('s'), "hash", "n", false, "only show the SHA1 hash"),
    Opt::optional(None, "abbrev", "n", false, "abbreviate the object name"),
    Opt::boolean(None, "tags", false, "only show tags"),
    Opt::boolean(None, "heads", false, "only show heads"),
    Opt::boolean(None, "branches", false, "only show branches"),
    Opt::boolean(Some('q'), "quiet", false, "do not print missing references"),
    Opt::boolean(None, "verify", false, "enable stricter reference checking"),
    Opt::boolean(None, "exists", false, "check whether a reference exists"),
    Opt::optional(
        None,
        "exclude-existing",
        "pattern",
        false,
        "show refs not in stdin",
    ),
];

pub fn show_ref(parsed: super::options::ParsedArgs) -> Result<()> {
    use ori_core::refs::valid_refname;
    let include_head = parsed.is_set("head");
    let heads = parsed.is_set("heads") || parsed.is_set("branches");
    let tags = parsed.is_set("tags");
    let quiet = parsed.is_set("quiet");
    let verify = parsed.is_set("verify");
    let exists = parsed.is_set("exists");
    let exclude_existing = parsed.boolean("exclude-existing").unwrap_or(false);
    let dereference = parsed.is_set("dereference");
    let hash_only = parsed.boolean("hash").unwrap_or(false);
    let abbrev = if parsed.boolean("abbrev").unwrap_or(false) {
        Some(
            parsed
                .value("abbrev")
                .and_then(|value| value.to_string_lossy().parse().ok())
                .unwrap_or(7),
        )
    } else if hash_only {
        parsed
            .value("hash")
            .and_then(|value| value.to_string_lossy().parse().ok())
    } else {
        None
    };
    let exclude_pattern = parsed
        .value("exclude-existing")
        .map(|value| value.to_string_lossy().into_owned());
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{SHOW_REF_USAGE}\n")));
    }
    let patterns = parsed
        .arguments
        .iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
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
