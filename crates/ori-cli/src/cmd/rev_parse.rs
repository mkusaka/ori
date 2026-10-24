use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

use ori_core::repo::{Repository, absolute_path};
use ori_core::{Error, Result};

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
    let mut revisions = Vec::new();
    for token in parsed.ordered {
        match token {
            ParsedToken::Argument(arg) => revisions.push(arg),
            ParsedToken::Option(o) => match o.name.as_str() {
                "verify" => verify = true,
                "quiet" => quiet = true,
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
    if verify {
        if revisions.len() != 1 {
            return Err(if quiet {
                Error::Exit(1, String::new())
            } else {
                Error::fatal("Needed a single revision")
            });
        }
        let name = revisions[0]
            .to_str()
            .ok_or_else(|| Error::fatal("invalid revision"))?;
        match resolve_object_name(&repo, name) {
            Ok(oid) => println!("{oid}"),
            Err(_) if quiet => return Err(Error::Exit(1, String::new())),
            Err(e) => return Err(e),
        }
    } else {
        for rev in revisions {
            let name = rev
                .to_str()
                .ok_or_else(|| Error::fatal("invalid revision"))?;
            if name.starts_with('-') {
                return Err(usage(format!("unknown option: {name}")));
            }
            println!("{}", resolve_object_name(&repo, name)?);
        }
    }
    Ok(())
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
