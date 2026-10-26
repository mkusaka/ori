use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

use ori_core::hash::HashKind;
use ori_core::object::typed::Tree;
use ori_core::object::{GitObject, ObjectKind};
use ori_core::repo::Repository;
use ori_core::worktree::{WorktreeConversion, os_bytes};
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs};
use super::plumbing::resolve_object_name;

pub(super) const HASH_OBJECT_USAGE: &str = "usage: git hash-object [-t <type>] [-w] [--path=<file>] [--no-filters] [--stdin [--] <file>...]";
pub(super) const HASH_OBJECT_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::string(
        Some('t'),
        "type",
        "type",
        false,
        "specify the type of object to create",
    ),
    Opt::boolean(
        Some('w'),
        "write",
        false,
        "write the object into the object database",
    ),
    Opt::boolean(None, "stdin", false, "read the object from standard input"),
    Opt::boolean(None, "stdin-paths", false, "read file names from stdin"),
    Opt::boolean(
        None,
        "literally",
        false,
        "treat the input as the object payload",
    ),
    Opt::boolean(
        None,
        "no-filters",
        false,
        "store the contents without filters",
    ),
    Opt::string(
        None,
        "path",
        "file",
        false,
        "process file as if it were at this path",
    ),
];
pub(super) const CAT_FILE_USAGE: &str = "usage: git cat-file <type> <object>\n   or: git cat-file (-e | -p | -t | -s) <object>\n   or: git cat-file (--batch | --batch-check | --batch-command)";
pub(super) const CAT_FILE_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::new(
        Some('t'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "show object type",
    ),
    Opt::new(
        Some('s'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "show object size",
    ),
    Opt::new(
        Some('p'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "pretty-print object's content",
    ),
    Opt::new(
        Some('e'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "check if object exists",
    ),
    Opt::optional(
        None,
        "batch",
        "format",
        false,
        "show info and contents for all objects",
    ),
    Opt::optional(
        None,
        "batch-check",
        "format",
        false,
        "show info for all objects",
    ),
    Opt::optional(
        None,
        "batch-command",
        "format",
        false,
        "read commands from stdin",
    ),
    Opt::boolean(
        None,
        "batch-all-objects",
        false,
        "show all objects in the object database",
    ),
    Opt::new(
        Some('Z'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "input and output is NUL-delimited",
    ),
    Opt::new(
        Some('z'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "input is NUL-delimited",
    ),
    Opt::boolean(None, "buffer", false, "buffer output"),
    Opt::boolean(None, "no-buffer", false, "disable buffering"),
    Opt::boolean(None, "unordered", false, "do not sort objects"),
    Opt::boolean(
        None,
        "follow-symlinks",
        false,
        "follow symlinks in the working tree",
    ),
    Opt::boolean(None, "textconv", false, "apply textconv filters"),
    Opt::boolean(None, "filters", false, "apply filters"),
    Opt::string(None, "path", "path", false, "use path-specific filters"),
    Opt::optional(
        None,
        "filter",
        "filter-spec",
        false,
        "filter object contents",
    ),
    Opt::boolean(None, "no-filter", false, "disable filters"),
];

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!("error: {}", message.into()))
}

pub fn hash_object(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{HASH_OBJECT_USAGE}\n")));
    }
    if parsed.count("stdin") > 1 {
        return Err(usage("multiple --stdin options are not allowed"));
    }
    let mut kind = ObjectKind::Blob;
    if let Some(value) = parsed.value("type") {
        let value = value.to_str().ok_or_else(|| usage("invalid object type"))?;
        kind = ObjectKind::parse(value.as_bytes())
            .map_err(|_| usage(format!("invalid object type: {value}")))?;
    }
    let write = parsed.is_set("write");
    let stdin = parsed.is_set("stdin");
    let stdin_paths = parsed.is_set("stdin-paths");
    let literally = parsed.is_set("literally");
    let no_filters = parsed.is_set("no-filters");
    let path = parsed.value("path").map(OsString::from);
    let files = parsed.arguments;
    if stdin_paths && stdin {
        return Err(usage("cannot use --stdin and --stdin-paths together"));
    }
    if stdin_paths && !files.is_empty() {
        return Err(usage("cannot use --stdin-paths with filenames"));
    }
    if stdin_paths && path.is_some() {
        return Err(usage("cannot use --path with --stdin-paths"));
    }
    if no_filters && path.is_some() {
        return Err(usage("cannot use --no-filters with --path"));
    }
    if !stdin_paths && files.is_empty() && !stdin {
        return Err(usage("hash-object needs a path or --stdin"));
    }

    let repo = Repository::discover().ok();
    let hash = repo.as_ref().map_or(HashKind::Sha1, |repo| repo.hash);
    let mut jobs = Vec::<(Option<OsString>, Vec<u8>)>::new();
    if stdin_paths {
        let mut names = Vec::new();
        io::stdin().read_to_end(&mut names)?;
        for name in names
            .split(|byte| *byte == b'\n')
            .filter(|name| !name.is_empty())
        {
            let name = OsString::from(String::from_utf8_lossy(name).into_owned());
            let bytes =
                fs::read(Path::new(&name)).map_err(|error| Error::fatal(error.to_string()))?;
            jobs.push((Some(name), bytes));
        }
    } else {
        if stdin {
            let mut bytes = Vec::new();
            io::stdin().read_to_end(&mut bytes)?;
            jobs.push((path.clone(), bytes));
        }
        for file in files {
            let bytes =
                fs::read(Path::new(&file)).map_err(|error| Error::fatal(error.to_string()))?;
            jobs.push((Some(path.clone().unwrap_or(file)), bytes));
        }
    }
    for (path, data) in jobs {
        let data = if kind == ObjectKind::Blob && !no_filters {
            match (repo.as_ref(), path.as_ref()) {
                (Some(repo), Some(path)) => repo.convert_worktree_content(
                    &relative_worktree_path(repo, path),
                    &data,
                    WorktreeConversion::Clean,
                )?,
                _ => data,
            }
        } else {
            data
        };
        let object = GitObject { kind, data };
        if !literally {
            validate_object(&object, hash)?;
        }
        let oid = if write {
            repo.as_ref()
                .ok_or_else(|| {
                    Error::fatal("not a git repository (or any of the parent directories): .git")
                })?
                .write_object(&object)?
        } else {
            object.oid(hash)
        };
        println!("{oid}");
    }
    Ok(())
}

fn relative_worktree_path(repo: &Repository, path: &std::ffi::OsStr) -> Vec<u8> {
    let path = Path::new(path);
    let Some(root) = repo.worktree.as_deref() else {
        return os_bytes(path.as_os_str()).to_vec();
    };
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let relative = absolute.strip_prefix(root).unwrap_or(path);
    os_bytes(relative.as_os_str()).to_vec()
}

fn validate_object(object: &GitObject, hash: HashKind) -> Result<()> {
    match object.kind {
        ObjectKind::Blob => Ok(()),
        ObjectKind::Tree => {
            if object.data.len() < 2 {
                return Err(Error::fatal("too-short tree object"));
            }
            let mut position = 0;
            let mut names = std::collections::BTreeSet::new();
            while position < object.data.len() {
                let mode_end = object.data[position..]
                    .iter()
                    .position(|byte| *byte == b' ')
                    .map(|offset| position + offset)
                    .ok_or_else(|| Error::fatal("malformed mode in tree entry"))?;
                let mode = &object.data[position..mode_end];
                if mode.is_empty() || !mode.iter().all(u8::is_ascii_digit) {
                    return Err(Error::fatal("malformed mode in tree entry"));
                }
                let name_start = mode_end + 1;
                let name_end = object.data[name_start..]
                    .iter()
                    .position(|byte| *byte == 0)
                    .map(|offset| name_start + offset)
                    .ok_or_else(|| Error::fatal("malformed tree object"))?;
                if name_end == name_start {
                    return Err(Error::fatal("empty filename in tree entry"));
                }
                let name = &object.data[name_start..name_end];
                if !names.insert(name.to_vec()) {
                    return Err(Error::fatal(
                        "duplicateEntries: contains duplicate file entries",
                    ));
                }
                let oid_end = name_end + 1 + hash.size();
                if oid_end > object.data.len() {
                    return Err(Error::fatal("malformed tree object"));
                }
                position = oid_end;
            }
            Ok(())
        }
        ObjectKind::Commit => {
            let newline = object
                .data
                .iter()
                .position(|byte| *byte == b'\n')
                .ok_or_else(|| Error::fatal("corrupt commit"))?;
            let headers = &object.data[..newline];
            if !headers.starts_with(b"tree ") {
                return Err(Error::fatal("corrupt commit"));
            }
            if !object
                .data
                .windows(b"\nauthor ".len())
                .any(|part| part == b"\nauthor ")
                || !object
                    .data
                    .windows(b"\ncommitter ".len())
                    .any(|part| part == b"\ncommitter ")
            {
                return Err(Error::fatal("corrupt commit"));
            }
            Ok(())
        }
        ObjectKind::Tag => {
            let required = [b"object ".as_slice(), b"type ", b"tag "];
            if !required.iter().all(|prefix| {
                object
                    .data
                    .windows(prefix.len())
                    .any(|part| part == *prefix)
            }) {
                return Err(Error::fatal("corrupt tag"));
            }
            if !object.data.windows(2).any(|part| part == b"\n\n") {
                return Err(Error::fatal("corrupt tag"));
            }
            Ok(())
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CatMode {
    Type,
    Size,
    Pretty,
    Exists,
    Raw,
    Batch,
    BatchCheck,
    BatchCommand,
}

#[derive(Clone, Copy)]
struct BatchOutputOptions {
    nul_output: bool,
    follow_symlinks: bool,
}

pub fn cat_file(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{CAT_FILE_USAGE}\n")));
    }
    let mut mode = None;
    let mut custom_format = None::<String>;
    let batch_all = parsed.is_set("batch-all-objects");
    let textconv = parsed.is_set("textconv");
    let filters = parsed.is_set("filters");
    let path_option = parsed.boolean("path").unwrap_or(false);
    let buffer = parsed.is_set("buffer") || parsed.is_set("no-buffer");
    let follow_symlinks = parsed.is_set("follow-symlinks");
    let nul_input = parsed.is_set("z") || parsed.is_set("Z");
    let nul_output = parsed.is_set("Z");
    let mut requested_type = None::<String>;
    for option in &parsed.options {
        match option.name.as_str() {
            "t" => set_mode(&mut mode, CatMode::Type)?,
            "s" => set_mode(&mut mode, CatMode::Size)?,
            "p" => set_mode(&mut mode, CatMode::Pretty)?,
            "e" => set_mode(&mut mode, CatMode::Exists)?,
            "batch" => {
                set_mode(&mut mode, CatMode::Batch)?;
                custom_format = option
                    .value
                    .as_deref()
                    .map(|value| value.to_string_lossy().into_owned());
            }
            "batch-check" => {
                set_mode(&mut mode, CatMode::BatchCheck)?;
                custom_format = option
                    .value
                    .as_deref()
                    .map(|value| value.to_string_lossy().into_owned());
            }
            "batch-command" => {
                set_mode(&mut mode, CatMode::BatchCommand)?;
                custom_format = option
                    .value
                    .as_deref()
                    .map(|value| value.to_string_lossy().into_owned());
            }
            _ => (),
        }
    }
    let mut args_after_options = parsed.arguments;
    if mode.is_none()
        && args_after_options
            .first()
            .and_then(|value| value.to_str())
            .is_some_and(|value| matches!(value, "blob" | "tree" | "commit" | "tag"))
    {
        let kind = args_after_options.remove(0).to_string_lossy().into_owned();
        set_mode(&mut mode, CatMode::Raw)?;
        requested_type = Some(kind);
    }

    if textconv && filters {
        return Err(usage("--textconv and --filters cannot be used together"));
    }
    if path_option
        && matches!(
            mode,
            Some(CatMode::Batch | CatMode::BatchCheck | CatMode::BatchCommand)
        )
    {
        return Err(usage("--path is incompatible with --batch"));
    }
    if path_option
        && matches!(
            mode,
            Some(CatMode::Exists | CatMode::Pretty | CatMode::Type | CatMode::Size | CatMode::Raw)
        )
    {
        return Err(usage("--path is incompatible with this cat-file mode"));
    }
    if (textconv || filters)
        && mode.is_some()
        && !matches!(
            mode,
            Some(CatMode::Batch | CatMode::BatchCheck | CatMode::BatchCommand)
        )
    {
        return Err(usage("--textconv is incompatible with this mode"));
    }
    if batch_all
        && matches!(
            mode,
            Some(CatMode::Exists | CatMode::Pretty | CatMode::Type | CatMode::Size | CatMode::Raw)
        )
    {
        return Err(usage("--batch-all-objects is incompatible with this mode"));
    }
    if mode.is_none() {
        if args_after_options.len() > 1 {
            return Err(Error::Usage("fatal: too many arguments\n".into()));
        }
        if textconv || filters {
            return Err(Error::Usage(
                "fatal: --textconv and --filters requires --batch or --batch-check\n".into(),
            ));
        }
        if batch_all || buffer || follow_symlinks || nul_input {
            return Err(usage("option requires --batch or --batch-check"));
        }
        return Err(Error::Usage(
            "fatal: must specify one of -e, -p, -t, -s, --batch or --batch-check\n".into(),
        ));
    }
    let mode = mode.unwrap();
    if (buffer || follow_symlinks || nul_input)
        && !matches!(
            mode,
            CatMode::Batch | CatMode::BatchCheck | CatMode::BatchCommand
        )
    {
        return Err(usage("option is incompatible with this cat-file mode"));
    }
    if matches!(
        mode,
        CatMode::Batch | CatMode::BatchCheck | CatMode::BatchCommand
    ) {
        if !args_after_options.is_empty() {
            return Err(usage("batch mode cannot be combined with object arguments"));
        }
    } else if args_after_options.len() != 1 {
        return Err(if args_after_options.len() > 1 {
            Error::Usage("fatal: too many arguments\n".into())
        } else {
            Error::Usage("fatal: <object> required\n".into())
        });
    }
    let repo = Repository::discover()?;
    if batch_all {
        if !matches!(mode, CatMode::Batch | CatMode::BatchCheck) {
            return Err(usage(
                "--batch-all-objects requires --batch or --batch-check",
            ));
        }
        let mut output = io::stdout().lock();
        for oid in repo.all_object_ids()? {
            emit_batch(
                &repo,
                &mut output,
                mode,
                custom_format.as_deref(),
                &oid.to_hex(),
                "",
                BatchOutputOptions {
                    nul_output: false,
                    follow_symlinks: false,
                },
            )?
        }
        return Ok(());
    }
    if matches!(
        mode,
        CatMode::Batch | CatMode::BatchCheck | CatMode::BatchCommand
    ) {
        return run_batch(
            &repo,
            mode,
            custom_format.as_deref(),
            nul_input,
            nul_output,
            follow_symlinks,
        );
    }

    let name = args_after_options[0]
        .to_str()
        .ok_or_else(|| usage("invalid object name"))?;
    let oid = resolve_object_name(&repo, name)?;
    if requested_type.is_none() && matches!(mode, CatMode::Type | CatMode::Size) {
        let info = match repo.object_info(&oid) {
            Ok(info) => info,
            Err(error)
                if mode == CatMode::Type
                    && error.to_string().contains("unsupported Git object type")
                    && oid.to_hex().len() == repo.hash.size() * 2 =>
            {
                return Err(Error::Exit(
                    128,
                    format!(
                        "error: header for {oid} too long, exceeds 32 bytes\nfatal: git cat-file: could not get object info"
                    ),
                ));
            }
            Err(error) => return Err(error),
        };
        let mut stdout = io::stdout().lock();
        if mode == CatMode::Type {
            writeln!(stdout, "{}", info.kind.as_str())?;
        } else {
            writeln!(stdout, "{}", info.size)?;
        }
        return Ok(());
    }
    let object = match repo.read_object(&oid) {
        Ok(object) => object,
        Err(error)
            if mode == CatMode::Type
                && error.to_string().contains("unsupported Git object type")
                && oid.to_hex().len() == repo.hash.size() * 2 =>
        {
            return Err(Error::Exit(
                128,
                format!(
                    "error: header for {oid} too long, exceeds 32 bytes\nfatal: git cat-file: could not get object info"
                ),
            ));
        }
        Err(error) => return Err(error),
    };
    let mut stdout = io::stdout().lock();
    let object = if let Some(requested) = requested_type.as_deref() {
        resolve_typed_object(&repo, oid, requested)?
    } else {
        object
    };
    match mode {
        CatMode::Type => writeln!(stdout, "{}", object.kind.as_str())?,
        CatMode::Size => writeln!(stdout, "{}", object.data.len())?,
        CatMode::Exists => (),
        CatMode::Pretty => stdout.write_all(&object.pretty_bytes(repo.hash)?)?,
        CatMode::Raw => stdout.write_all(&object.data)?,
        _ => unreachable!(),
    }
    Ok(())
}

fn set_mode(current: &mut Option<CatMode>, next: CatMode) -> Result<()> {
    if current.replace(next).is_some() {
        return Err(usage(
            "options -e, -p, -t, -s, --batch and --batch-check cannot be used together (incompatible with the selected mode)",
        ));
    }
    Ok(())
}

fn run_batch(
    repo: &Repository,
    mode: CatMode,
    custom: Option<&str>,
    nul_input: bool,
    nul_output: bool,
    follow_symlinks: bool,
) -> Result<()> {
    let mut input = Vec::new();
    io::stdin().read_to_end(&mut input)?;
    let separator = if nul_input { 0 } else { b'\n' };
    let mut stdout = io::stdout().lock();
    let output_options = BatchOutputOptions {
        nul_output,
        follow_symlinks,
    };
    let mut lines = if input.is_empty() {
        Vec::new()
    } else {
        input.split(|byte| *byte == separator).collect::<Vec<_>>()
    };
    if input.last() == Some(&separator) {
        lines.pop();
    }
    for line in lines {
        let line = String::from_utf8_lossy(line);
        if mode == CatMode::BatchCommand {
            let (command, rest) = line.split_once(char::is_whitespace).unwrap_or((&line, ""));
            if command == "flush" {
                continue;
            }
            if command != "info" && command != "contents" {
                return Err(Error::fatal(format!("unknown command: {command}")));
            }
            let command_mode = if command == "contents" {
                CatMode::Batch
            } else {
                CatMode::BatchCheck
            };
            let name = rest.trim_start();
            emit_batch(
                repo,
                &mut stdout,
                command_mode,
                custom,
                name,
                "",
                output_options,
            )?;
        } else {
            let (name, rest) = if custom.is_some_and(|format| format.contains("%(rest)")) {
                split_name_rest(&line)
            } else {
                (line.as_ref(), "")
            };
            emit_batch(repo, &mut stdout, mode, custom, name, rest, output_options)?;
        }
    }
    Ok(())
}

fn split_name_rest(line: &str) -> (&str, &str) {
    let end = line.find(char::is_whitespace).unwrap_or(line.len());
    let mut rest = end;
    while rest < line.len() && line.as_bytes()[rest].is_ascii_whitespace() {
        rest += 1;
    }
    (&line[..end], &line[rest..])
}

fn resolve_batch_object_name(
    repo: &Repository,
    name: &str,
    follow_symlinks: bool,
) -> Result<ori_core::ObjectId> {
    if follow_symlinks
        && !name.starts_with(':')
        && let Some((revision, path)) = name.split_once(':')
    {
        let revision = if revision.is_empty() {
            "HEAD"
        } else {
            revision
        };
        let root = ori_core::revision::resolve(repo, &format!("{revision}^{{tree}}"))?;
        return resolve_tree_path_following_symlinks(repo, root, path);
    }
    resolve_object_name(repo, name)
}

fn resolve_tree_path_following_symlinks(
    repo: &Repository,
    root: ori_core::ObjectId,
    path: &str,
) -> Result<ori_core::ObjectId> {
    let mut pending = path
        .as_bytes()
        .split(|byte| *byte == b'/')
        .filter(|part| !part.is_empty())
        .map(<[u8]>::to_vec)
        .collect::<VecDeque<_>>();
    let mut directories = Vec::<Vec<u8>>::new();
    let mut tree = root;
    let mut traversals = 0;
    while let Some(component) = pending.pop_front() {
        if component == b"." {
            continue;
        }
        if component == b".." {
            if directories.pop().is_none() {
                return Err(Error::fatal("path escapes repository"));
            }
            tree = tree_at_path(repo, root, &directories)?;
            continue;
        }
        let object = repo.read_object(&tree)?;
        let parsed = Tree::parse(&object.data, repo.hash)?;
        let entry = parsed
            .entries
            .into_iter()
            .find(|entry| entry.name == component)
            .ok_or_else(|| Error::fatal(format!("path '{}' does not exist in revision", path)))?;
        if entry.mode & 0o170000 == 0o120000 {
            traversals += 1;
            if traversals > 40 {
                return Err(Error::fatal("symbolic link loop"));
            }
            let link = repo.read_object(&entry.oid)?;
            if link.data.first() == Some(&b'/') {
                return Err(Error::fatal("symbolic link points outside repository"));
            }
            let mut target = link
                .data
                .split(|byte| *byte == b'/')
                .filter(|part| !part.is_empty())
                .map(<[u8]>::to_vec)
                .collect::<VecDeque<_>>();
            target.append(&mut pending);
            pending = target;
            continue;
        }
        if pending.is_empty() {
            return Ok(entry.oid);
        }
        if entry.mode & 0o170000 != 0o040000 {
            return Err(Error::fatal("not a directory"));
        }
        directories.push(component);
        tree = entry.oid;
    }
    Err(Error::fatal("path is empty"))
}

fn tree_at_path(
    repo: &Repository,
    root: ori_core::ObjectId,
    directories: &[Vec<u8>],
) -> Result<ori_core::ObjectId> {
    let mut tree = root;
    for directory in directories {
        let object = repo.read_object(&tree)?;
        let parsed = Tree::parse(&object.data, repo.hash)?;
        let entry = parsed
            .entries
            .into_iter()
            .find(|entry| entry.name == *directory)
            .ok_or_else(|| Error::fatal("path does not exist in revision"))?;
        if entry.mode & 0o170000 != 0o040000 {
            return Err(Error::fatal("not a directory"));
        }
        tree = entry.oid;
    }
    Ok(tree)
}

fn emit_batch(
    repo: &Repository,
    output: &mut impl Write,
    mode: CatMode,
    custom: Option<&str>,
    name: &str,
    rest: &str,
    output_options: BatchOutputOptions,
) -> Result<()> {
    let line_end: &[u8] = if output_options.nul_output {
        b"\0"
    } else {
        b"\n"
    };
    let oid = match if name.is_empty() {
        Err(Error::fatal("empty object name"))
    } else {
        resolve_batch_object_name(repo, name, output_options.follow_symlinks)
    } {
        Ok(oid) => oid,
        Err(error) => {
            let status = if error.to_string().contains("ambiguous") {
                "ambiguous"
            } else {
                "missing"
            };
            output.write_all(format!("{name} {status}").as_bytes())?;
            output.write_all(line_end)?;
            return Ok(());
        }
    };
    let format = custom.unwrap_or("%(objectname) %(objecttype) %(objectsize)");
    if mode == CatMode::BatchCheck {
        let object_info = match repo.object_info(&oid) {
            Ok(info) => info,
            Err(_) => {
                output.write_all(format!("{name} missing").as_bytes())?;
                output.write_all(line_end)?;
                return Ok(());
            }
        };
        let info = expand_format(
            format,
            &oid.to_hex(),
            object_info.kind.as_str(),
            object_info.size,
            rest,
        );
        output.write_all(info.as_bytes())?;
        output.write_all(line_end)?;
        return Ok(());
    }
    let object = match repo.read_object(&oid) {
        Ok(object) => object,
        Err(_) => {
            output.write_all(format!("{name} missing").as_bytes())?;
            output.write_all(line_end)?;
            return Ok(());
        }
    };
    let info = expand_format(
        format,
        &oid.to_hex(),
        object.kind.as_str(),
        object.data.len(),
        rest,
    );
    output.write_all(info.as_bytes())?;
    output.write_all(line_end)?;
    output.write_all(&object.data)?;
    output.write_all(line_end)?;
    Ok(())
}

fn resolve_typed_object(
    repo: &Repository,
    mut oid: ori_core::ObjectId,
    requested: &str,
) -> Result<GitObject> {
    let wanted = ObjectKind::parse(requested.as_bytes())
        .map_err(|_| usage(format!("invalid object type: {requested}")))?;
    for _ in 0..64 {
        let object = repo.read_object(&oid)?;
        if object.kind == wanted {
            return Ok(object);
        }
        if object.kind == ObjectKind::Tag {
            oid = ori_core::revision::resolve(repo, &format!("{}^{{{requested}}}", oid.to_hex()))?;
            continue;
        }
        if object.kind == ObjectKind::Commit && wanted == ObjectKind::Tree {
            let tree = ori_core::revision::resolve(repo, &format!("{}^{{tree}}", oid.to_hex()))?;
            return repo.read_object(&tree);
        }
        return Err(Error::fatal(format!(
            "object {} is {}, not {requested}",
            oid,
            object.kind.as_str()
        )));
    }
    Err(Error::fatal("tag chain too deep"))
}

fn expand_format(format: &str, oid: &str, kind: &str, size: usize, rest: &str) -> String {
    let mut output = String::new();
    let mut cursor = format;
    while let Some(start) = cursor.find("%(") {
        output.push_str(&cursor[..start]);
        let tail = &cursor[start + 2..];
        let Some(end) = tail.find(')') else {
            output.push_str(&cursor[start..]);
            return output;
        };
        let atom = &tail[..end];
        let value = match atom {
            "objectname" => oid.to_owned(),
            "objecttype" => kind.to_owned(),
            "objectsize" => size.to_string(),
            "objectmode" | "objectsize:disk" | "deltabase" => String::new(),
            "rest" => rest.to_owned(),
            _ => String::new(),
        };
        output.push_str(&value);
        cursor = &tail[end + 1..];
    }
    output.push_str(cursor);
    output
}
