use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

use ori_core::repo::{Repository, absolute_path};
use ori_core::{Error, ObjectId, Result};

use super::options::{OptionSpec, ParsedToken, ValueKind, help_error, parse_options};
use super::plumbing::resolve_object_name;

const USAGE: &str = "usage: git rev-parse [<options>] [<arg>...]";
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
    let mut pass_flags = Vec::<String>::new();
    let mut negate = false;
    let mut revisions = Vec::<(OsString, bool)>::new();
    for token in parsed.ordered {
        match token {
            ParsedToken::Argument(arg) => revisions.push((arg, negate)),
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
                    pass_flags.push(value);
                }
                "first-parent" | "boundary" => pass_flags.push(format!("--{}", o.name)),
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
                        println!("{oid}");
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
                            println!("{}{}", if negate { "^" } else { "" }, value);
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
                        repo.worktree
                            .as_ref()
                            .is_some_and(|root| cwd != *root && cwd != repo.git_dir)
                    };
                    println!("{}", format_path(&repo.git_dir, &cwd, absolute, false));
                }
                "absolute-git-dir" => println!("{}", absolute(&repo.git_dir).display()),
                "git-common-dir" => println!(
                    "{}",
                    format_path(&repo.common_dir, &cwd, absolute_paths, false)
                ),
                "show-toplevel" => {
                    let worktree = repo
                        .worktree
                        .as_ref()
                        .filter(|p| cwd.starts_with(p) && !cwd.starts_with(&repo.git_dir))
                        .ok_or_else(|| Error::fatal("this operation must be run in a work tree"))?;
                    println!(
                        "{}",
                        format_path(
                            worktree,
                            &cwd,
                            !path_format_explicit || absolute_paths,
                            false
                        )
                    );
                }
                "show-prefix" => println!(
                    "{}",
                    if cwd.starts_with(&repo.git_dir) {
                        String::new()
                    } else {
                        worktree_prefix(repo.worktree.as_deref(), &cwd)
                    }
                ),
                "show-cdup" => println!(
                    "{}",
                    if cwd.starts_with(&repo.git_dir) {
                        String::new()
                    } else {
                        worktree_cdup(repo.worktree.as_deref(), &cwd)
                    }
                ),
                "is-inside-git-dir" => println!("{}", cwd.starts_with(&repo.git_dir)),
                "is-inside-work-tree" => println!(
                    "{}",
                    !repo.is_bare()
                        && !cwd.starts_with(&repo.git_dir)
                        && repo.worktree.as_ref().is_some_and(|p| cwd.starts_with(p))
                ),
                "is-bare-repository" => println!("{}", repo.is_bare()),
                "is-shallow-repository" => {
                    println!("{}", repo.common_dir.join("shallow").is_file())
                }
                "show-object-format" => {
                    let mode = o
                        .value
                        .as_deref()
                        .and_then(OsStr::to_str)
                        .unwrap_or("storage");
                    match mode {
                        "storage" | "input" | "output" => println!("{}", hash_name(repo.hash)),
                        "compat" => println!(),
                        _ => {
                            return Err(Error::fatal(format!(
                                "unknown mode for --show-object-format: {mode}"
                            )));
                        }
                    }
                }
                "show-ref-format" => println!("files"),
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
                        println!("{name}");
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
                    println!("{}", format_path(&resolved, &cwd, absolute_paths, false));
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
                    println!("{}", format_path(&resolved, &cwd, absolute_paths, false));
                }
                _ => {}
            },
        }
    }
    for flag in pass_flags {
        println!("{flag}");
    }
    if revisions.is_empty()
        && let Some(default) = default_revision
    {
        revisions.push((default, negate));
    }
    if verify {
        if revisions.len() != 1 {
            return Err(if quiet {
                Error::Exit(1, String::new())
            } else {
                Error::fatal("Needed a single revision")
            });
        }
        let (revision, negated) = &revisions[0];
        let name = revision
            .to_str()
            .ok_or_else(|| Error::fatal("invalid revision"))?;
        match resolve_object_name(&repo, name) {
            Ok(oid) => {
                let value = if symbolic || abbrev_ref {
                    symbolic_output(&repo, name, symbolic_full_name, abbrev_ref)
                        .unwrap_or_else(|| oid.to_string())
                } else if let Some(length) = short {
                    abbreviate(&repo, oid, length)?
                } else {
                    oid.to_string()
                };
                println!("{}{}", if *negated { "^" } else { "" }, value);
            }
            Err(_) if quiet => return Err(Error::Exit(1, String::new())),
            Err(e) => return Err(e),
        }
    } else {
        for (revision, negated) in revisions {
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
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
trait Pipe: Sized {
    fn pipe<T>(self, f: impl FnOnce(Self) -> T) -> T {
        f(self)
    }
}
impl<T> Pipe for T {}
