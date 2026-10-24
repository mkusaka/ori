use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process;

use ori_core::hash::{HashKind, hex_decode, hex_encode};
use ori_core::object::{GitObject, ObjectKind};
use ori_core::repo::{InitOptions, Repository, init_at};

#[derive(Debug)]
struct Failure {
    code: i32,
    message: String,
}

type CliResult = Result<(), Failure>;

fn fatal(error: impl Into<ori_core::Error>) -> Failure {
    let error = error.into();
    Failure {
        code: error.exit_code(),
        message: error.to_string(),
    }
}
fn usage(message: impl Into<String>) -> Failure {
    Failure {
        code: 129,
        message: format!("error: {}", message.into()),
    }
}
fn unexpected(e: io::Error) -> Failure {
    fatal(e.to_string())
}
fn eq(value: &OsStr, expected: &str) -> bool {
    value == OsStr::new(expected)
}

fn main() {
    let code = match run() {
        Ok(()) => 0,
        Err(err) => {
            if !err.message.is_empty() {
                eprintln!("{}", err.message);
            }
            err.code
        }
    };
    process::exit(code);
}

fn run() -> CliResult {
    let arguments: Vec<OsString> = env::args_os().skip(1).collect();
    let mut index = 0;
    while index < arguments.len() {
        if eq(&arguments[index], "-C") {
            let path = arguments
                .get(index + 1)
                .ok_or_else(|| usage("-C requires a path"))?;
            env::set_current_dir(Path::new(path)).map_err(unexpected)?;
            index += 2;
        } else if let Some(path) = arguments[index].to_str().and_then(|s| s.strip_prefix("-C")) {
            if path.is_empty() {
                return Err(usage("-C requires a path"));
            }
            env::set_current_dir(path).map_err(unexpected)?;
            index += 1;
        } else {
            break;
        }
    }
    let command = arguments
        .get(index)
        .ok_or_else(|| usage("no command specified"))?;
    let args = &arguments[index + 1..];
    match command.to_str() {
        Some("init") => cmd_init(args),
        Some("hash-object") => cmd_hash_object(args),
        Some("cat-file") => cmd_cat_file(args),
        Some("rev-parse") => cmd_rev_parse(args),
        Some("show-ref") => cmd_show_ref(args),
        Some("--version") | Some("version") => {
            println!("ori version {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some(other) => Err(usage(format!(
            "'{}' is not implemented by ori; no fallback to Git",
            other
        ))),
        None => Err(usage("invalid non-UTF-8 command name")),
    }
}

fn cmd_init(args: &[OsString]) -> CliResult {
    let mut opt = InitOptions::default();
    let mut target = None;
    let mut i = 0;
    while i < args.len() {
        let value = args[i].as_os_str();
        let s = value.to_string_lossy();
        if eq(value, "-q") || eq(value, "--quiet") {
            opt.quiet = true;
        } else if eq(value, "--bare") {
            opt.bare = true;
        } else if eq(value, "-b") || eq(value, "--initial-branch") {
            i += 1;
            opt.branch = Some(
                args.get(i)
                    .ok_or_else(|| usage("missing initial branch"))?
                    .to_str()
                    .ok_or_else(|| usage("invalid branch encoding"))?
                    .to_owned(),
            );
        } else if let Some(branch) = s.strip_prefix("--initial-branch=") {
            opt.branch = Some(branch.to_owned());
        } else if let Some(format) = s.strip_prefix("--object-format=") {
            opt.object_format = Some(match format {
                "sha1" => HashKind::Sha1,
                "sha256" => HashKind::Sha256,
                _ => return Err(usage(format!("unsupported hash format: {format}"))),
            });
        } else if s.starts_with('-') {
            return Err(usage(format!("unsupported init option: {s}")));
        } else if target.replace(Path::new(value).to_path_buf()).is_some() {
            return Err(usage("init accepts at most one directory"));
        }
        i += 1;
    }
    let target = target.unwrap_or(env::current_dir().map_err(unexpected)?);
    let path = init_at(&target, &opt).map_err(fatal)?;
    if !opt.quiet {
        let absolute = path.canonicalize().map_err(unexpected)?;
        println!(
            "Initialized empty Git repository in {}/",
            absolute.display()
        );
    }
    Ok(())
}

fn cmd_hash_object(args: &[OsString]) -> CliResult {
    let mut write = false;
    let mut from_stdin = false;
    let mut file: Option<&OsStr> = None;
    let mut ending_options = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_os_str();
        if !ending_options && eq(arg, "--") {
            ending_options = true;
        } else if !ending_options && (eq(arg, "-w") || eq(arg, "--write")) {
            write = true;
        } else if !ending_options && eq(arg, "--stdin") {
            from_stdin = true;
        } else if !ending_options && eq(arg, "-t") {
            i += 1;
            let kind = args.get(i).ok_or_else(|| usage("-t needs a type"))?;
            if !eq(kind, "blob") {
                return Err(usage("hash-object -t supports blob only in this build"));
            }
        } else if !ending_options && arg.to_string_lossy().starts_with('-') {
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
        io::stdin().read_to_end(&mut bytes).map_err(unexpected)?;
    } else {
        bytes =
            fs::read(Path::new(file.ok_or_else(|| usage("missing path"))?)).map_err(unexpected)?;
    }
    let object = GitObject {
        kind: ObjectKind::Blob,
        data: bytes,
    };
    let oid = if write {
        let repo = Repository::discover().map_err(fatal)?;
        repo.write_object(&object).map_err(fatal)?
    } else {
        let hash = match Repository::discover() {
            Ok(repo) => repo.hash,
            Err(_) => HashKind::Sha1,
        };
        object.oid(hash)
    };
    println!("{}", hex_encode(&oid));
    Ok(())
}

fn cmd_cat_file(args: &[OsString]) -> CliResult {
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
    let repo = Repository::discover().map_err(fatal)?;
    let oid = resolve_object_name(&repo, name).map_err(fatal)?;
    let object = repo.read_object(&oid).map_err(fatal)?;
    let mut stdout = io::stdout().lock();
    match mode {
        "-t" => writeln!(stdout, "{}", object.kind.as_str()).map_err(unexpected)?,
        "-s" => writeln!(stdout, "{}", object.data.len()).map_err(unexpected)?,
        "-e" => (),
        "-p" => stdout
            .write_all(&object.pretty_bytes(repo.hash).map_err(fatal)?)
            .map_err(unexpected)?,
        named => {
            if named != object.kind.as_str() {
                return Err(fatal(format!(
                    "object {} is {}, not {}",
                    name,
                    object.kind.as_str(),
                    named
                )));
            }
            stdout.write_all(&object.data).map_err(unexpected)?;
        }
    }
    Ok(())
}

fn resolve_object_name(repo: &Repository, name: &str) -> ori_core::Result<Vec<u8>> {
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
        let oid = hex_decode(std::str::from_utf8(tree).map_err(|_| "bad tree id")?)?;
        if oid.len() != repo.hash.size() {
            return Err("bad tree ID length".into());
        }
        return Ok(oid);
    }
    repo.resolve_ref(name)
}

fn cmd_rev_parse(args: &[OsString]) -> CliResult {
    let repo = Repository::discover().map_err(fatal)?;
    if args.is_empty() {
        return Err(usage("rev-parse requires arguments in this build"));
    }
    let mut verify = false;
    for arg in args {
        let option = arg
            .to_str()
            .ok_or_else(|| usage("non-UTF-8 revision argument"))?;
        match option {
            "--verify" => verify = true,
            "--git-dir" => {
                let cwd = env::current_dir().map_err(unexpected)?;
                let git = if repo.git_dir == cwd.join(".git") {
                    ".git".to_string()
                } else {
                    repo.git_dir.to_string_lossy().to_string()
                };
                println!("{git}");
            }
            "--show-toplevel" => {
                let path = repo
                    .worktree
                    .as_ref()
                    .ok_or_else(|| fatal("must be run in a work tree"))?;
                println!("{}", path.canonicalize().map_err(unexpected)?.display());
            }
            "--is-inside-work-tree" => println!("{}", repo.worktree.is_some()),
            "--show-object-format" => println!(
                "{}",
                if repo.hash == HashKind::Sha1 {
                    "sha1"
                } else {
                    "sha256"
                }
            ),
            s if !s.starts_with('-') => {
                println!(
                    "{}",
                    hex_encode(&resolve_object_name(&repo, s).map_err(fatal)?)
                );
            }
            other => return Err(usage(format!("unsupported rev-parse option: {other}"))),
        }
    }
    if verify { /* For supported names, resolution above has already verified syntax. */ }
    Ok(())
}

fn cmd_show_ref(args: &[OsString]) -> CliResult {
    let mut include_head = false;
    let mut heads = false;
    let mut tags = false;
    let mut quiet = false;
    let mut verify = false;
    let mut patterns = Vec::new();
    for arg in args {
        let value = arg
            .to_str()
            .ok_or_else(|| usage("non-UTF-8 show-ref argument"))?;
        match value {
            "--head" => include_head = true,
            "--heads" => heads = true,
            "--tags" => tags = true,
            "--quiet" | "-q" => quiet = true,
            "--verify" => verify = true,
            s if !s.starts_with('-') => patterns.push(s),
            other => return Err(usage(format!("unsupported show-ref option: {other}"))),
        }
    }
    let repo = Repository::discover().map_err(fatal)?;
    let mut count = 0;
    if include_head && let Ok(oid) = repo.resolve_ref("HEAD") {
        count += 1;
        if !quiet {
            println!("{} HEAD", hex_encode(&oid));
        }
    }
    for (name, oid) in repo.enumerate_refs().map_err(fatal)? {
        if (heads || tags)
            && !((heads && name.starts_with("refs/heads/"))
                || (tags && name.starts_with("refs/tags/")))
        {
            continue;
        }
        if verify && !patterns.contains(&name.as_str()) {
            continue;
        }
        if !patterns.is_empty()
            && !patterns
                .iter()
                .any(|p| name == *p || name.ends_with(&format!("/{p}")))
        {
            continue;
        }
        count += 1;
        if !quiet {
            println!("{} {}", hex_encode(&oid), name);
        }
    }
    if count == 0 {
        Err(Failure {
            code: 1,
            message: String::new(),
        })
    } else {
        Ok(())
    }
}
