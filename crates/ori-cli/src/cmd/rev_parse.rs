use std::env;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use ori_core::repo::{Repository, absolute_path};
use ori_core::{Error, ObjectId, Result};

use super::options::{OptionSpec, ParsedToken, ValueKind, help_error, parse_options};
use super::plumbing::resolve_object_name;

const USAGE: &str = "usage: git rev-parse [<options>] [<arg>...]";
enum RevParseOutput {
    Line(String),
    Argument {
        value: OsString,
        negated: bool,
        symbolic: bool,
        symbolic_full_name: bool,
        abbrev_ref: bool,
        short: Option<usize>,
    },
}

const SPECS: &[OptionSpec] = &[
    OptionSpec {
        short: Some('h'),
        long: "help",
        value: ValueKind::Flag,
        negatable: false,
        help: "show the help",
    },
    OptionSpec {
        short: None,
        long: "verify",
        value: ValueKind::Flag,
        negatable: false,
        help: "verify a revision",
    },
    OptionSpec {
        short: Some('q'),
        long: "quiet",
        value: ValueKind::Flag,
        negatable: false,
        help: "quiet",
    },
    OptionSpec {
        short: None,
        long: "short",
        value: ValueKind::Optional,
        negatable: false,
        help: "verify and abbreviate an object name",
    },
    OptionSpec {
        short: None,
        long: "symbolic",
        value: ValueKind::Flag,
        negatable: false,
        help: "show symbolic names",
    },
    OptionSpec {
        short: None,
        long: "symbolic-full-name",
        value: ValueKind::Flag,
        negatable: false,
        help: "show full symbolic ref names",
    },
    OptionSpec {
        short: None,
        long: "abbrev-ref",
        value: ValueKind::Optional,
        negatable: false,
        help: "show abbreviated ref names",
    },
    OptionSpec {
        short: None,
        long: "all",
        value: ValueKind::Flag,
        negatable: false,
        help: "show all refs",
    },
    OptionSpec {
        short: None,
        long: "branches",
        value: ValueKind::Optional,
        negatable: false,
        help: "show branches",
    },
    OptionSpec {
        short: None,
        long: "tags",
        value: ValueKind::Optional,
        negatable: false,
        help: "show tags",
    },
    OptionSpec {
        short: None,
        long: "remotes",
        value: ValueKind::Optional,
        negatable: false,
        help: "show remote refs",
    },
    OptionSpec {
        short: None,
        long: "glob",
        value: ValueKind::Required,
        negatable: false,
        help: "show refs matching a pattern",
    },
    OptionSpec {
        short: None,
        long: "default",
        value: ValueKind::Required,
        negatable: false,
        help: "default revision",
    },
    OptionSpec {
        short: None,
        long: "not",
        value: ValueKind::Flag,
        negatable: false,
        help: "toggle revision exclusions",
    },
    OptionSpec {
        short: None,
        long: "revs-only",
        value: ValueKind::Flag,
        negatable: false,
        help: "show revisions only",
    },
    OptionSpec {
        short: None,
        long: "no-revs",
        value: ValueKind::Flag,
        negatable: false,
        help: "show flags only",
    },
    OptionSpec {
        short: None,
        long: "flags",
        value: ValueKind::Flag,
        negatable: false,
        help: "show flags only",
    },
    OptionSpec {
        short: None,
        long: "no-flags",
        value: ValueKind::Flag,
        negatable: false,
        help: "show revisions only",
    },
    OptionSpec {
        short: None,
        long: "disambiguate",
        value: ValueKind::Required,
        negatable: false,
        help: "list objects matching a prefix",
    },
    OptionSpec {
        short: None,
        long: "parseopt",
        value: ValueKind::Flag,
        negatable: false,
        help: "parse options from standard input",
    },
    OptionSpec {
        short: None,
        long: "keep-dashdash",
        value: ValueKind::Flag,
        negatable: false,
        help: "retain the option terminator",
    },
    OptionSpec {
        short: None,
        long: "stop-at-non-option",
        value: ValueKind::Flag,
        negatable: false,
        help: "stop parsing at a positional argument",
    },
    OptionSpec {
        short: None,
        long: "stuck-long",
        value: ValueKind::Flag,
        negatable: false,
        help: "normalize long options",
    },
    OptionSpec {
        short: None,
        long: "max-count",
        value: ValueKind::Required,
        negatable: false,
        help: "limit revision traversal",
    },
    OptionSpec {
        short: None,
        long: "max-age",
        value: ValueKind::Required,
        negatable: false,
        help: "limit revision age",
    },
    OptionSpec {
        short: None,
        long: "min-age",
        value: ValueKind::Required,
        negatable: false,
        help: "limit revision age",
    },
    OptionSpec {
        short: None,
        long: "first-parent",
        value: ValueKind::Flag,
        negatable: false,
        help: "follow first parent only",
    },
    OptionSpec {
        short: None,
        long: "boundary",
        value: ValueKind::Flag,
        negatable: false,
        help: "show boundary commits",
    },
    OptionSpec {
        short: None,
        long: "no-walk",
        value: ValueKind::Optional,
        negatable: false,
        help: "show only the given revisions",
    },
    OptionSpec {
        short: None,
        long: "git-dir",
        value: ValueKind::Flag,
        negatable: false,
        help: "show git directory",
    },
    OptionSpec {
        short: None,
        long: "absolute-git-dir",
        value: ValueKind::Flag,
        negatable: false,
        help: "show absolute git directory",
    },
    OptionSpec {
        short: None,
        long: "git-common-dir",
        value: ValueKind::Flag,
        negatable: false,
        help: "show common directory",
    },
    OptionSpec {
        short: None,
        long: "show-toplevel",
        value: ValueKind::Flag,
        negatable: false,
        help: "show working tree root",
    },
    OptionSpec {
        short: None,
        long: "show-prefix",
        value: ValueKind::Flag,
        negatable: false,
        help: "show working tree prefix",
    },
    OptionSpec {
        short: None,
        long: "show-cdup",
        value: ValueKind::Flag,
        negatable: false,
        help: "show path to working tree root",
    },
    OptionSpec {
        short: None,
        long: "is-inside-git-dir",
        value: ValueKind::Flag,
        negatable: false,
        help: "test if inside git directory",
    },
    OptionSpec {
        short: None,
        long: "is-inside-work-tree",
        value: ValueKind::Flag,
        negatable: false,
        help: "test if inside work tree",
    },
    OptionSpec {
        short: None,
        long: "is-bare-repository",
        value: ValueKind::Flag,
        negatable: false,
        help: "test if bare repository",
    },
    OptionSpec {
        short: None,
        long: "is-shallow-repository",
        value: ValueKind::Flag,
        negatable: false,
        help: "test if shallow",
    },
    OptionSpec {
        short: None,
        long: "show-object-format",
        value: ValueKind::Optional,
        negatable: false,
        help: "show object format",
    },
    OptionSpec {
        short: None,
        long: "show-ref-format",
        value: ValueKind::Flag,
        negatable: false,
        help: "show ref format",
    },
    OptionSpec {
        short: None,
        long: "local-env-vars",
        value: ValueKind::Flag,
        negatable: false,
        help: "show local environment variables",
    },
    OptionSpec {
        short: None,
        long: "path-format",
        value: ValueKind::Required,
        negatable: false,
        help: "path format",
    },
    OptionSpec {
        short: None,
        long: "git-path",
        value: ValueKind::Required,
        negatable: false,
        help: "show path in git directory",
    },
    OptionSpec {
        short: None,
        long: "resolve-git-dir",
        value: ValueKind::Required,
        negatable: false,
        help: "resolve git directory",
    },
    OptionSpec {
        short: None,
        long: "sq-quote",
        value: ValueKind::Flag,
        negatable: false,
        help: "shell quote arguments",
    },
    OptionSpec {
        short: None,
        long: "sq",
        value: ValueKind::Flag,
        negatable: false,
        help: "shell quote output",
    },
];

pub fn run(args: &[OsString]) -> Result<()> {
    if args.first().is_some_and(|arg| arg == "--parseopt") {
        return run_parseopt(&args[1..]);
    }
    // --sq-quote is intentionally available outside a repository.
    if args.first().is_some_and(|a| a == "--sq-quote") {
        for arg in &args[1..] {
            print!(" {}", shell_quote(arg.to_string_lossy().as_ref()));
        }
        println!();
        return Ok(());
    }
    let parsed = parse_options(args, SPECS, USAGE, false)?;
    if parsed.options.iter().any(|o| o.name == "help") {
        return Err(help_error(USAGE));
    }
    if parsed.options.iter().any(|o| o.name == "sq") {
        for token in &parsed.ordered {
            match token {
                ParsedToken::Argument(arg) => print!(" {}", shell_quote(&arg.to_string_lossy())),
                ParsedToken::Option(o) if o.name == "sq" => {}
                ParsedToken::Option(o) => print!(" {}", shell_quote(&format!("--{}", o.name))),
            }
        }
        println!();
        return Ok(());
    }
    let repo = Repository::discover()?;
    let cwd = env::current_dir()?;
    let mut absolute_paths = false;
    let mut path_format_explicit = false;
    let mut verify = false;
    let mut quiet = false;
    let mut short = None::<usize>;
    let mut symbolic = false;
    let mut symbolic_full_name = false;
    let mut abbrev_ref = false;
    let mut default_revision = None::<OsString>;
    let mut negate = false;
    let mut revisions = Vec::<(OsString, bool)>::new();
    let mut outputs = Vec::<RevParseOutput>::new();
    for token in parsed.ordered {
        match token {
            ParsedToken::Argument(arg) => {
                revisions.push((arg.clone(), negate));
                outputs.push(RevParseOutput::Argument {
                    value: arg,
                    negated: negate,
                    symbolic,
                    symbolic_full_name,
                    abbrev_ref,
                    short,
                });
            }
            ParsedToken::Option(o) => match o.name.as_str() {
                "verify" => verify = true,
                "quiet" => quiet = true,
                "short" => {
                    short = Some(
                        o.value
                            .as_deref()
                            .and_then(OsStr::to_str)
                            .map(str::parse)
                            .transpose()
                            .map_err(|_| usage("invalid --short length"))?
                            .unwrap_or(7),
                    );
                    verify = true;
                }
                "symbolic" => symbolic = true,
                "symbolic-full-name" => {
                    symbolic = true;
                    symbolic_full_name = true;
                }
                "abbrev-ref" => {
                    symbolic = true;
                    abbrev_ref = true;
                }
                "not" => negate = !negate,
                "default" => default_revision = o.value.clone(),
                "revs-only" | "no-flags" | "no-revs" | "flags" => {}
                "max-count" | "max-age" | "min-age" | "no-walk" => {
                    let value = o
                        .value
                        .as_deref()
                        .and_then(OsStr::to_str)
                        .map(|value| format!("--{}={value}", o.name))
                        .unwrap_or_else(|| format!("--{}", o.name));
                    outputs.push(RevParseOutput::Line(value));
                }
                "first-parent" | "boundary" => {
                    outputs.push(RevParseOutput::Line(format!("--{}", o.name)));
                }
                "disambiguate" => {
                    let prefix = o
                        .value
                        .as_deref()
                        .and_then(OsStr::to_str)
                        .ok_or_else(|| usage("--disambiguate requires a prefix"))?;
                    for oid in repo
                        .all_object_ids()?
                        .into_iter()
                        .filter(|oid| oid.to_hex().starts_with(prefix))
                    {
                        outputs.push(RevParseOutput::Line(oid.to_string()));
                    }
                }
                "all" | "branches" | "tags" | "remotes" | "glob" => {
                    let category = match o.name.as_str() {
                        "branches" => Some("refs/heads/"),
                        "tags" => Some("refs/tags/"),
                        "remotes" => Some("refs/remotes/"),
                        _ => None,
                    };
                    let pattern = o
                        .value
                        .as_deref()
                        .and_then(OsStr::to_str)
                        .map(str::to_owned);
                    for (name, oid) in repo.enumerate_refs()? {
                        if category.is_some_and(|prefix| !name.starts_with(prefix)) {
                            continue;
                        }
                        if let Some(pattern) = &pattern {
                            let pattern = if let Some(prefix) = category {
                                format!("{prefix}{pattern}")
                            } else if o.name == "glob" && !pattern.starts_with("refs/") {
                                format!("refs/{pattern}")
                            } else {
                                pattern.clone()
                            };
                            let pattern = if pattern.chars().any(|ch| matches!(ch, '*' | '?' | '['))
                            {
                                pattern
                            } else {
                                format!("{pattern}/*")
                            };
                            if !ori_core::wildmatch::wildmatch_str(&pattern, &name, 0) {
                                continue;
                            }
                        }
                        let value = ref_output(
                            &repo,
                            &name,
                            &oid,
                            symbolic,
                            symbolic_full_name,
                            abbrev_ref,
                        )?;
                        if let Some(value) = value {
                            outputs.push(RevParseOutput::Line(format!(
                                "{}{}",
                                if negate { "^" } else { "" },
                                value
                            )));
                        }
                    }
                }
                "path-format" => {
                    let path_format = o
                        .value
                        .as_deref()
                        .and_then(OsStr::to_str)
                        .ok_or_else(|| usage("--path-format requires absolute or relative"))?;
                    if !matches!(path_format, "relative" | "absolute") {
                        return Err(usage(format!("unknown path format: {path_format}")));
                    }
                    absolute_paths = path_format == "absolute";
                    path_format_explicit = true;
                }
                "git-dir" => {
                    let absolute = if path_format_explicit {
                        absolute_paths
                    } else {
                        (cwd.starts_with(&repo.git_dir) && cwd != repo.git_dir)
                            || repo.worktree.as_ref().is_some_and(|root| cwd != *root)
                    };
                    outputs.push(RevParseOutput::Line(format_path(
                        &repo.git_dir,
                        &cwd,
                        absolute,
                        false,
                    )));
                }
                "absolute-git-dir" => outputs.push(RevParseOutput::Line(
                    absolute(&repo.git_dir).display().to_string(),
                )),
                "git-common-dir" => outputs.push(RevParseOutput::Line(format_path(
                    &repo.common_dir,
                    &cwd,
                    absolute_paths,
                    false,
                ))),
                "show-toplevel" => {
                    let worktree = repo
                        .worktree
                        .as_ref()
                        .filter(|p| cwd.starts_with(p) && !cwd.starts_with(&repo.git_dir))
                        .ok_or_else(|| Error::fatal("this operation must be run in a work tree"))?;
                    outputs.push(RevParseOutput::Line(format_path(
                        worktree,
                        &cwd,
                        !path_format_explicit || absolute_paths,
                        false,
                    )));
                }
                "show-prefix" => {
                    outputs.push(RevParseOutput::Line(if cwd.starts_with(&repo.git_dir) {
                        String::new()
                    } else {
                        worktree_prefix(repo.worktree.as_deref(), &cwd)
                    }))
                }
                "show-cdup" => {
                    outputs.push(RevParseOutput::Line(if cwd.starts_with(&repo.git_dir) {
                        String::new()
                    } else {
                        worktree_cdup(repo.worktree.as_deref(), &cwd)
                    }))
                }
                "is-inside-git-dir" => outputs.push(RevParseOutput::Line(
                    cwd.starts_with(&repo.git_dir).to_string(),
                )),
                "is-inside-work-tree" => outputs.push(RevParseOutput::Line(
                    (!repo.is_bare()
                        && !cwd.starts_with(&repo.git_dir)
                        && repo.worktree.as_ref().is_some_and(|p| cwd.starts_with(p)))
                    .to_string(),
                )),
                "is-bare-repository" => {
                    outputs.push(RevParseOutput::Line(repo.is_bare().to_string()));
                }
                "is-shallow-repository" => outputs.push(RevParseOutput::Line(
                    repo.common_dir.join("shallow").is_file().to_string(),
                )),
                "show-object-format" => {
                    let mode = o
                        .value
                        .as_deref()
                        .and_then(OsStr::to_str)
                        .unwrap_or("storage");
                    match mode {
                        "storage" | "input" | "output" => {
                            outputs.push(RevParseOutput::Line(hash_name(repo.hash).to_owned()));
                        }
                        "compat" => outputs.push(RevParseOutput::Line(String::new())),
                        _ => {
                            return Err(Error::fatal(format!(
                                "unknown mode for --show-object-format: {mode}"
                            )));
                        }
                    }
                }
                "show-ref-format" => outputs.push(RevParseOutput::Line("files".to_owned())),
                "local-env-vars" => {
                    for name in [
                        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                        "GIT_CONFIG",
                        "GIT_CONFIG_PARAMETERS",
                        "GIT_CONFIG_COUNT",
                        "GIT_OBJECT_DIRECTORY",
                        "GIT_DIR",
                        "GIT_WORK_TREE",
                        "GIT_IMPLICIT_WORK_TREE",
                        "GIT_GRAFT_FILE",
                        "GIT_INDEX_FILE",
                        "GIT_NO_REPLACE_OBJECTS",
                        "GIT_REPLACE_REF_BASE",
                        "GIT_PREFIX",
                        "GIT_SHALLOW_FILE",
                        "GIT_COMMON_DIR",
                    ] {
                        outputs.push(RevParseOutput::Line(name.to_owned()));
                    }
                }
                "git-path" => {
                    let raw = o
                        .value
                        .as_deref()
                        .and_then(OsStr::to_str)
                        .ok_or_else(|| usage("--git-path requires a path"))?;
                    let base = match raw {
                        "objects" => env::var_os("GIT_OBJECT_DIRECTORY")
                            .map(PathBuf::from)
                            .unwrap_or_else(|| repo.common_dir.join("objects")),
                        "index" => env::var_os("GIT_INDEX_FILE")
                            .map(PathBuf::from)
                            .unwrap_or_else(|| repo.git_dir.join("index")),
                        _ => repo.git_dir.join(raw),
                    };
                    let resolved = if base.is_absolute() {
                        base
                    } else {
                        cwd.join(base)
                    };
                    outputs.push(RevParseOutput::Line(format_path(
                        &resolved,
                        &cwd,
                        absolute_paths,
                        false,
                    )));
                }
                "resolve-git-dir" => {
                    let raw = o
                        .value
                        .as_deref()
                        .and_then(OsStr::to_str)
                        .ok_or_else(|| usage("--resolve-git-dir requires a path"))?;
                    let path = absolute_path(&cwd, Path::new(raw));
                    let resolved = if path.is_dir() {
                        path.clone()
                    } else {
                        let text = std::fs::read_to_string(&path).map_err(|_| {
                            Error::fatal(format!("not a git repository: {}", path.display()))
                        })?;
                        let target = text
                            .trim()
                            .strip_prefix("gitdir:")
                            .ok_or_else(|| {
                                Error::fatal(format!("not a git repository: {}", path.display()))
                            })?
                            .trim();
                        absolute_path(path.parent().unwrap_or(&cwd), Path::new(target))
                    };
                    if !resolved.join("HEAD").is_file() {
                        return Err(Error::fatal(format!(
                            "not a git repository: {}",
                            path.display()
                        )));
                    }
                    outputs.push(RevParseOutput::Line(format_path(
                        &resolved,
                        &cwd,
                        absolute_paths,
                        false,
                    )));
                }
                _ => {}
            },
        }
    }
    if revisions.is_empty()
        && let Some(default) = default_revision
    {
        revisions.push((default.clone(), negate));
        outputs.push(RevParseOutput::Argument {
            value: default,
            negated: negate,
            symbolic,
            symbolic_full_name,
            abbrev_ref,
            short,
        });
    }
    if verify {
        if revisions.len() != 1 {
            return Err(if quiet {
                Error::Exit(1, String::new())
            } else {
                Error::fatal("Needed a single revision")
            });
        }
        for output in outputs {
            match output {
                RevParseOutput::Line(line) => println!("{line}"),
                RevParseOutput::Argument {
                    value: revision,
                    negated,
                    ..
                } => {
                    let name = revision
                        .to_str()
                        .ok_or_else(|| Error::fatal("invalid revision"))?;
                    let oid = match resolve_object_name(&repo, name) {
                        Ok(oid) => oid,
                        Err(_) if quiet => return Err(Error::Exit(1, String::new())),
                        Err(e) => return Err(e),
                    };
                    let value = if symbolic || abbrev_ref {
                        symbolic_output(&repo, name, symbolic_full_name, abbrev_ref)
                            .unwrap_or_else(|| oid.to_string())
                    } else if let Some(length) = short {
                        abbreviate(&repo, oid, length)?
                    } else {
                        oid.to_string()
                    };
                    println!("{}{}", if negated { "^" } else { "" }, value);
                }
            }
        }
    } else {
        for output in outputs {
            match output {
                RevParseOutput::Line(line) => println!("{line}"),
                RevParseOutput::Argument {
                    value: revision,
                    negated,
                    symbolic,
                    symbolic_full_name,
                    abbrev_ref,
                    short,
                } => {
                    let name = revision
                        .to_str()
                        .ok_or_else(|| Error::fatal("invalid revision"))?;
                    if name.starts_with('-') {
                        return Err(usage(format!("unknown option: {name}")));
                    }
                    let oid = resolve_object_name(&repo, name)?;
                    let value = if symbolic || abbrev_ref {
                        match symbolic_output(&repo, name, symbolic_full_name, abbrev_ref) {
                            Some(value) => value,
                            None if symbolic_full_name => continue,
                            None => oid.to_string(),
                        }
                    } else if let Some(length) = short {
                        abbreviate(&repo, oid, length)?
                    } else {
                        oid.to_string()
                    };
                    println!("{}{}", if negated { "^" } else { "" }, value);
                }
            }
        }
    }
    Ok(())
}

fn ref_output(
    repo: &Repository,
    name: &str,
    oid: &ObjectId,
    symbolic: bool,
    symbolic_full_name: bool,
    abbrev_ref: bool,
) -> Result<Option<String>> {
    if !symbolic {
        return Ok(Some(oid.to_string()));
    }
    if abbrev_ref || symbolic_full_name {
        let Some(full) = full_ref_name(repo, name) else {
            return Ok(None);
        };
        let value = if abbrev_ref {
            abbreviate_ref(&full)
        } else {
            full
        };
        Ok(Some(value))
    } else {
        Ok(Some(name.to_owned()))
    }
}

fn symbolic_output(repo: &Repository, name: &str, full: bool, abbrev: bool) -> Option<String> {
    if name == "HEAD"
        && abbrev
        && matches!(
            repo.read_ref_value("HEAD"),
            Ok(Some(ori_core::refs::RefValue::Oid(_)))
        )
    {
        return Some("HEAD".to_owned());
    }
    if !full && !abbrev {
        return Some(name.to_owned());
    }
    let full_name = full_ref_name(repo, name)?;
    Some(if abbrev {
        abbreviate_ref(&full_name)
    } else {
        full_name
    })
}

fn full_ref_name(repo: &Repository, name: &str) -> Option<String> {
    let refs = repo.enumerate_refs().ok()?;
    if name == "HEAD" {
        let head = std::fs::read_to_string(repo.git_dir.join("HEAD")).ok()?;
        return head
            .trim()
            .strip_prefix("ref: ")
            .filter(|target| refs.contains_key(*target))
            .map(str::to_owned);
    }
    let candidates = if name.starts_with("refs/") {
        vec![name.to_owned()]
    } else {
        vec![
            format!("refs/heads/{name}"),
            format!("refs/tags/{name}"),
            format!("refs/remotes/{name}"),
            format!("refs/{name}"),
        ]
    };
    candidates
        .into_iter()
        .find(|candidate| refs.contains_key(candidate))
}

fn abbreviate_ref(name: &str) -> String {
    name.strip_prefix("refs/heads/")
        .or_else(|| name.strip_prefix("refs/tags/"))
        .or_else(|| name.strip_prefix("refs/remotes/"))
        .unwrap_or(name)
        .to_owned()
}

fn abbreviate(repo: &Repository, oid: ObjectId, minimum: usize) -> Result<String> {
    let hex = oid.to_hex();
    let objects = repo.all_object_ids()?;
    for length in minimum.max(4)..=hex.len() {
        let prefix = &hex[..length];
        if objects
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

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!("error: {}\n{USAGE}", message.into()))
}
fn hash_name(hash: ori_core::hash::HashKind) -> &'static str {
    if hash == ori_core::hash::HashKind::Sha1 {
        "sha1"
    } else {
        "sha256"
    }
}
fn absolute(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
fn format_path(path: &Path, cwd: &Path, absolute_format: bool, trailing_slash: bool) -> String {
    let absolute = absolute(path);
    let mut result = if absolute_format {
        absolute.to_string_lossy().into_owned()
    } else {
        relative_path(cwd, &absolute)
    };
    if trailing_slash && result == "." {
        result.push('/');
    }
    result
}
fn relative_path(from: &Path, to: &Path) -> String {
    let a = absolute(from);
    let b = absolute(to);
    let ac = a.components().collect::<Vec<_>>();
    let bc = b.components().collect::<Vec<_>>();
    let common = ac.iter().zip(&bc).take_while(|(x, y)| x == y).count();
    let mut parts = vec!["..".to_owned(); ac.len() - common];
    parts.extend(
        bc[common..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}
fn worktree_prefix(worktree: Option<&Path>, cwd: &Path) -> String {
    let Some(root) = worktree.filter(|root| cwd.starts_with(root)) else {
        return String::new();
    };
    cwd.strip_prefix(root)
        .unwrap_or(Path::new(""))
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
        .pipe(|s| if s.is_empty() { s } else { format!("{s}/") })
}
fn worktree_cdup(worktree: Option<&Path>, cwd: &Path) -> String {
    let Some(root) = worktree.filter(|root| cwd.starts_with(root)) else {
        return String::new();
    };
    let depth = cwd
        .strip_prefix(root)
        .unwrap_or(Path::new(""))
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    "../".repeat(depth)
}
#[derive(Clone)]
struct ParseOptSpec {
    short: Option<char>,
    long: Option<String>,
    required: bool,
    optional: bool,
    no_negation: bool,
}

fn run_parseopt(args: &[OsString]) -> Result<()> {
    let mut keep_dashdash = false;
    let mut stop_at_non_option = false;
    let mut stuck_long = false;
    let mut actual = Vec::new();
    let mut after_separator = false;
    for arg in args {
        if after_separator {
            actual.push(arg.clone());
            continue;
        }
        match arg.to_str() {
            Some("--") => after_separator = true,
            Some("--keep-dashdash") => keep_dashdash = true,
            Some("--stop-at-non-option") => stop_at_non_option = true,
            Some("--stuck-long") => stuck_long = true,
            Some(value) => return Err(usage(format!("unknown parseopt option: {value}"))),
            None => return Err(usage("non-UTF-8 parseopt option")),
        }
    }
    let mut specification = String::new();
    std::io::stdin().read_to_string(&mut specification)?;
    let mut sections = specification.splitn(2, "\n--\n");
    let usage_text = sections.next().unwrap_or_default().trim_end();
    let option_text = sections
        .next()
        .ok_or_else(|| usage("parseopt input is missing the -- separator"))?;
    let specs = option_text
        .lines()
        .filter_map(parseopt_spec)
        .collect::<Vec<_>>();
    let mut normalized = Vec::<String>::new();
    let mut index = 0;
    let mut ended = false;
    let mut output_ended = false;
    while index < actual.len() {
        let raw = actual[index].to_string_lossy().into_owned();
        if ended {
            if !output_ended {
                normalized.push("--".into());
                output_ended = true;
            }
            normalized.push(raw);
            index += 1;
            continue;
        }
        if raw == "--" {
            if keep_dashdash {
                normalized.push(raw);
                output_ended = true;
            }
            ended = true;
            index += 1;
            continue;
        }
        if raw == "-" || !raw.starts_with('-') {
            if !output_ended {
                normalized.push("--".into());
                output_ended = true;
            }
            normalized.push(raw);
            index += 1;
            if stop_at_non_option {
                ended = true;
            }
            continue;
        }
        if raw == "--help" || raw == "-h" {
            return Err(Error::UsageHelp(format!("{usage_text}\n")));
        }
        if let Some(long) = raw.strip_prefix("--") {
            let (name, attached) = long
                .split_once('=')
                .map_or((long, None), |(name, value)| (name, Some(value.to_owned())));
            let (spec, negated) = resolve_parseopt_long(name, &specs)
                .ok_or_else(|| usage(format!("unknown option: --{name}")))?;
            if negated && spec.no_negation {
                return Err(usage(format!("option --no-{name} is not allowed")));
            }
            let value = if negated {
                None
            } else if let Some(value) = attached {
                Some(value)
            } else if spec.required {
                index += 1;
                Some(
                    actual
                        .get(index)
                        .ok_or_else(|| usage(format!("option --{name} requires a value")))?
                        .to_string_lossy()
                        .into_owned(),
                )
            } else {
                None
            };
            normalized.extend(format_parseopt_option(
                spec,
                negated,
                value.as_deref(),
                stuck_long,
            ));
        } else {
            let bundle = raw.trim_start_matches('-');
            let chars: Vec<char> = bundle.chars().collect();
            let mut offset = 0;
            while offset < chars.len() {
                let ch = chars[offset];
                let spec = specs
                    .iter()
                    .find(|spec| spec.short == Some(ch))
                    .ok_or_else(|| usage(format!("unknown switch: -{ch}")))?;
                let attached = if spec.required || spec.optional {
                    chars
                        .get(offset + 1..)
                        .filter(|tail| !tail.is_empty())
                        .map(|tail| tail.iter().collect::<String>())
                } else {
                    None
                };
                let value = if spec.required {
                    if let Some(value) = attached {
                        Some(value)
                    } else {
                        index += 1;
                        Some(
                            actual
                                .get(index)
                                .ok_or_else(|| usage(format!("option -{ch} requires a value")))?
                                .to_string_lossy()
                                .into_owned(),
                        )
                    }
                } else {
                    attached
                };
                normalized.extend(format_parseopt_option(
                    spec,
                    false,
                    value.as_deref(),
                    stuck_long,
                ));
                if spec.required || spec.optional {
                    break;
                }
                offset += 1;
            }
        }
        index += 1;
    }
    println!(
        "set --{}",
        normalized
            .iter()
            .map(|arg| {
                if arg.starts_with('-') {
                    format!(" {arg}")
                } else {
                    format!(" {}", shell_quote(arg))
                }
            })
            .collect::<String>()
    );
    Ok(())
}

fn parseopt_spec(line: &str) -> Option<ParseOptSpec> {
    let line = line.trim_start();
    if line.is_empty() {
        return None;
    }
    let token = line.split_whitespace().next()?;
    let flag_at = token.find(['=', '?', '*', '!']).unwrap_or(token.len());
    let (name, flags) = token.split_at(flag_at);
    let short;
    let long;
    if let Some((short_name, long_name)) = name.split_once(',') {
        short = short_name.chars().next();
        long = (!long_name.is_empty()).then(|| long_name.to_owned());
    } else if name.len() == 1 {
        short = name.chars().next();
        long = None;
    } else {
        short = None;
        long = Some(name.to_owned());
    }
    Some(ParseOptSpec {
        short,
        long,
        required: flags.starts_with('='),
        optional: flags.starts_with('?'),
        no_negation: flags.contains('!'),
    })
}

fn resolve_parseopt_long<'a>(
    name: &str,
    specs: &'a [ParseOptSpec],
) -> Option<(&'a ParseOptSpec, bool)> {
    let (name, negated) = name
        .strip_prefix("no-")
        .map_or((name, false), |name| (name, true));
    if let Some(spec) = specs.iter().find(|spec| spec.long.as_deref() == Some(name)) {
        return Some((spec, negated));
    }
    let mut candidates = specs
        .iter()
        .filter(|spec| {
            spec.long
                .as_deref()
                .is_some_and(|long| long.starts_with(name))
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|spec| spec.long.as_deref());
    candidates.dedup_by(|left, right| left.long == right.long);
    (candidates.len() == 1).then(|| (candidates[0], negated))
}

fn format_parseopt_option(
    spec: &ParseOptSpec,
    negated: bool,
    value: Option<&str>,
    stuck_long: bool,
) -> Vec<String> {
    if let Some(long) = &spec.long
        && (stuck_long || spec.short.is_none() || negated)
    {
        let mut option = format!("--{}{}", if negated { "no-" } else { "" }, long);
        if let Some(value) = value {
            if stuck_long || spec.optional {
                option.push('=');
                option.push_str(value);
                return vec![option];
            }
            return vec![option, value.to_owned()];
        }
        vec![option]
    } else if let Some(short) = spec.short {
        let option = format!("-{short}");
        if let Some(value) = value {
            if spec.optional {
                vec![format!("{option}{value}")]
            } else {
                vec![option, value.to_owned()]
            }
        } else {
            vec![option]
        }
    } else {
        vec![format!("--{}", spec.long.as_deref().unwrap_or_default())]
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
trait Pipe: Sized {
    fn pipe<T>(self, f: impl FnOnce(Self) -> T) -> T {
        f(self)
    }
}
impl<T> Pipe for T {}
