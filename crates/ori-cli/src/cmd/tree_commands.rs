use std::collections::BTreeSet;
use std::io::{self, Read, Write};

use ori_core::config::Config;
use ori_core::hash::HashKind;
use ori_core::ident::{IdentityRole, build_identity};
use ori_core::object::typed::{Commit, Tag, Tree, TreeEntry};
use ori_core::object::{GitObject, ObjectKind};
use ori_core::repo::Repository;
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs};

pub(super) const MKTREE_USAGE: &str = "usage: git mktree [-z] [--missing] [--batch]";
pub(super) const MKTREE_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::new(
        Some('z'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "input is NUL-terminated",
    ),
    Opt::boolean(None, "missing", false, "allow missing objects"),
    Opt::boolean(None, "batch", false, "input multiple trees"),
];
pub(super) const COMMIT_TREE_USAGE: &str =
    "usage: git commit-tree <tree> [-p <parent>...] [-m <message>] [-F <file>]";
pub(super) const COMMIT_TREE_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::string_list(
        Some('p'),
        "parent",
        "parent",
        false,
        "id of a parent commit object",
    ),
    Opt::string_list(Some('m'), "message", "message", false, "commit message"),
    Opt::string_list(
        Some('F'),
        "file",
        "file",
        false,
        "read commit message from file",
    ),
    Opt::optional(
        Some('S'),
        "gpg-sign",
        "key-id",
        false,
        "GPG sign the commit",
    ),
    Opt::boolean(None, "no-gpg-sign", false, "do not GPG sign the commit"),
];
pub(super) const MKTAG_USAGE: &str = "usage: git mktag [--strict | --no-strict]";
pub(super) const MKTAG_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(None, "strict", true, "enable strict tag validation"),
];
pub(super) const LS_TREE_USAGE: &str = "usage: git ls-tree [<options>] <tree-ish> [<path>...]";
pub(super) const LS_TREE_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::new(
        Some('d'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "only show trees",
    ),
    Opt::new(
        Some('r'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "recurse into subtrees",
    ),
    Opt::new(
        Some('t'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "show trees when recursing",
    ),
    Opt::boolean(Some('l'), "long", false, "show object size"),
    Opt::new(
        Some('z'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "terminate entries with NUL",
    ),
    Opt::boolean(None, "name-only", false, "list only filenames"),
    Opt::boolean(None, "name-status", false, "list only filenames"),
    Opt::boolean(None, "object-only", false, "list only object names"),
    Opt::boolean(None, "full-name", false, "use full path names"),
    Opt::boolean(None, "full-tree", false, "list entire tree"),
    Opt::optional(
        None,
        "abbrev",
        "n",
        false,
        "use <n> digits to display object names",
    ),
    Opt::string(None, "format", "format", false, "format the output"),
];

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!("error: {}", message.into()))
}

pub fn mktree(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{MKTREE_USAGE}\n")));
    }
    let nul = parsed.is_set("z");
    let missing = parsed.is_set("missing");
    let batch = parsed.is_set("batch");
    let repo = Repository::discover()?;
    let mut input = Vec::new();
    io::stdin().read_to_end(&mut input)?;
    let trees = if batch {
        split_batches(&input, nul)
    } else {
        vec![input.as_slice()]
    };
    for tree_bytes in trees {
        let tree = parse_mktree_input(tree_bytes, nul, repo.hash)?;
        if !missing {
            for entry in &tree.entries {
                if entry.mode & 0o170000 == 0o160000 {
                    continue;
                }
                let object = repo.read_object(&entry.oid).map_err(|_| {
                    Error::fatal(format!(
                        "missing object {} for '{}'",
                        entry.oid,
                        String::from_utf8_lossy(&entry.name)
                    ))
                })?;
                let expected = mode_kind(entry.mode);
                if object.kind != expected {
                    return Err(Error::fatal(format!(
                        "entry '{}' is {}, but expected {}",
                        String::from_utf8_lossy(&entry.name),
                        object.kind.as_str(),
                        expected.as_str()
                    )));
                }
            }
        }
        let object = tree.into_object(repo.hash)?;
        println!("{}", repo.write_object(&object)?);
    }
    Ok(())
}

fn split_batches(input: &[u8], nul: bool) -> Vec<&[u8]> {
    let separator: &[u8] = if nul { b"\0\0" } else { b"\n\n" };
    let mut output = Vec::new();
    let mut start = 0;
    while start < input.len() {
        let Some(offset) = input[start..]
            .windows(separator.len())
            .position(|window| window == separator)
        else {
            let tail = &input[start..];
            if !tail.is_empty() {
                output.push(tail);
            }
            break;
        };
        let end = start + offset;
        if end > start {
            output.push(&input[start..end]);
        }
        start = end + separator.len();
    }
    output
}

fn parse_mktree_input(input: &[u8], nul: bool, hash: HashKind) -> Result<Tree> {
    let delimiter = if nul { 0 } else { b'\n' };
    let mut entries = Vec::new();
    let mut names = BTreeSet::new();
    for line in input
        .split(|byte| *byte == delimiter)
        .filter(|line| !line.is_empty())
    {
        let tab = line
            .iter()
            .position(|byte| *byte == b'\t')
            .ok_or_else(|| Error::fatal("input format error: missing tab"))?;
        let header = &line[..tab];
        let name = if nul {
            line[tab + 1..].to_vec()
        } else {
            unquote_path(&line[tab + 1..])?
        };
        if name.is_empty() || name.contains(&b'/') {
            return Err(Error::fatal("input format error: invalid pathname"));
        }
        if !names.insert(name.clone()) {
            return Err(Error::fatal("input format error: duplicate pathname"));
        }
        let fields: Vec<&[u8]> = header.split(|byte| *byte == b' ').collect();
        if fields.len() != 3 {
            return Err(Error::fatal(
                "input format error: expected mode, type, object",
            ));
        }
        let mode_text = std::str::from_utf8(fields[0]).map_err(|_| Error::fatal("invalid mode"))?;
        let mode = u32::from_str_radix(mode_text.trim_start_matches('0'), 8)
            .map_err(|_| Error::fatal("invalid mode"))?;
        let kind = ObjectKind::parse(fields[1])?;
        let oid_text =
            std::str::from_utf8(fields[2]).map_err(|_| Error::fatal("invalid object id"))?;
        let oid = ObjectId::from_hex(hash, oid_text)?;
        if kind != mode_kind(mode) {
            return Err(Error::fatal("input format error: mode/type mismatch"));
        }
        entries.push(TreeEntry { mode, name, oid });
    }
    Ok(Tree { entries })
}

fn unquote_path(path: &[u8]) -> Result<Vec<u8>> {
    if path.first() != Some(&b'"') {
        return Ok(path.to_vec());
    }
    if path.last() != Some(&b'"') || path.len() < 2 {
        return Err(Error::fatal("invalid quoted pathname"));
    }
    let mut result = Vec::new();
    let mut index = 1;
    while index + 1 < path.len() {
        if path[index] != b'\\' {
            result.push(path[index]);
            index += 1;
            continue;
        }
        index += 1;
        let escape = *path
            .get(index)
            .ok_or_else(|| Error::fatal("invalid quoted pathname"))?;
        index += 1;
        match escape {
            b'n' => result.push(b'\n'),
            b't' => result.push(b'\t'),
            b'r' => result.push(b'\r'),
            b'b' => result.push(8),
            b'f' => result.push(12),
            b'v' => result.push(11),
            b'a' => result.push(7),
            b'\\' | b'"' => result.push(escape),
            b'0'..=b'7' => {
                let mut value = u16::from(escape - b'0');
                for _ in 0..2 {
                    let digit = *path
                        .get(index)
                        .ok_or_else(|| Error::fatal("invalid octal pathname escape"))?;
                    if !(b'0'..=b'7').contains(&digit) {
                        return Err(Error::fatal("invalid octal pathname escape"));
                    }
                    value = value * 8 + u16::from(digit - b'0');
                    index += 1;
                }
                result.push(value as u8);
            }
            _ => return Err(Error::fatal("invalid quoted pathname")),
        }
    }
    Ok(result)
}

pub fn ls_tree(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{LS_TREE_USAGE}\n")));
    }
    let dirs_only = parsed.is_set("d");
    let recursive = parsed.is_set("r");
    let trees = dirs_only || parsed.is_set("t");
    let long = parsed.is_set("long");
    let nul = parsed.is_set("z");
    let name_only = parsed.is_set("name-only") || parsed.is_set("name-status");
    let object_only = parsed.is_set("object-only");
    let full_tree = parsed.is_set("full-tree");
    let full_name = full_tree || parsed.is_set("full-name");
    let abbrev = parsed.boolean("abbrev").map(|_| {
        parsed
            .value("abbrev")
            .and_then(|value| value.to_string_lossy().parse().ok())
            .unwrap_or(7)
    });
    let format = parsed
        .value("format")
        .map(|value| value.to_string_lossy().into_owned());
    let name_status = parsed.is_set("name-status");
    let positional = parsed.arguments;
    if positional.is_empty() {
        return Err(usage("ls-tree requires a tree-ish"));
    }
    if format.is_some() && (long || name_only || object_only || name_status) {
        return Err(usage(
            "--format cannot be combined with other format options",
        ));
    }
    if object_only && name_only {
        return Err(usage("--object-only cannot be combined with --name-only"));
    }
    let treeish = positional[0]
        .to_str()
        .ok_or_else(|| usage("invalid tree-ish"))?;
    let repo = Repository::discover()?;
    let tree_oid = ori_core::revision::resolve(&repo, &format!("{treeish}^{{tree}}"))?;
    let tree = repo.read_object(&tree_oid)?;
    let patterns = positional
        .iter()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let max_depth = ori_core::config::max_tree_depth(&Config::read_all(Some(&repo))?);
    let walk = TreeWalk {
        repo: &repo,
        recursive,
        show_trees: trees,
        dirs_only,
        max_depth,
    };
    let mut collected = Vec::new();
    walk.collect(&tree, b"", &mut collected)?;
    for pattern in patterns.iter().filter(|pattern| pattern.ends_with('/')) {
        let path = pattern.trim_end_matches('/');
        if path.is_empty() {
            continue;
        }
        if let Some(directory) = find_tree_path(&repo, tree_oid, path)? {
            collected.retain(|(_, _, entry_path)| {
                entry_path != path.as_bytes()
                    && !entry_path.starts_with(&[path.as_bytes(), b"/"].concat())
            });
            let object = repo.read_object(&directory)?;
            walk.collect(&object, path.as_bytes(), &mut collected)?;
        }
    }
    let mut output = Vec::new();
    for (mode, oid, path) in collected {
        if !patterns.is_empty()
            && !patterns
                .iter()
                .any(|pattern| matches_path(&path, pattern.as_bytes()))
        {
            continue;
        }
        let kind = mode_kind(mode);
        let object_name = abbreviated_name(&repo, oid, abbrev)?;
        if let Some(format) = &format {
            let line = format_ls_tree(format, mode, kind, oid, &object_name, &path, &repo)?;
            output.extend_from_slice(&line);
        } else if object_only {
            output.extend_from_slice(object_name.as_bytes());
        } else if name_only {
            output.extend_from_slice(&path);
        } else {
            output.extend_from_slice(
                format!("{:06o} {} {}", mode, kind.as_str(), object_name).as_bytes(),
            );
            if long {
                if kind == ObjectKind::Blob {
                    let size = repo.read_object(&oid)?.data.len();
                    output.extend_from_slice(format!(" {:>7}", size).as_bytes());
                } else {
                    output.extend_from_slice(b"       -");
                }
            }
            output.push(b'\t');
            output.extend_from_slice(&quote_path(&path, nul));
        }
        output.push(if nul { 0 } else { b'\n' });
    }
    let _ = (full_name, full_tree);
    io::stdout().write_all(&output)?;
    Ok(())
}

fn find_tree_path(repo: &Repository, root: ObjectId, path: &str) -> Result<Option<ObjectId>> {
    let mut tree_oid = root;
    for component in path.split('/').filter(|component| !component.is_empty()) {
        let object = repo.read_object(&tree_oid)?;
        let tree = Tree::parse(&object.data, repo.hash)?;
        let Some(entry) = tree
            .entries
            .into_iter()
            .find(|entry| entry.name == component.as_bytes())
        else {
            return Ok(None);
        };
        if entry.mode & 0o170000 != 0o040000 {
            return Ok(None);
        }
        tree_oid = entry.oid;
    }
    Ok(Some(tree_oid))
}

struct TreeWalk<'a> {
    repo: &'a Repository,
    recursive: bool,
    show_trees: bool,
    dirs_only: bool,
    max_depth: usize,
}

impl TreeWalk<'_> {
    fn collect(
        &self,
        object: &GitObject,
        prefix: &[u8],
        output: &mut Vec<(u32, ObjectId, Vec<u8>)>,
    ) -> Result<()> {
        let tree = Tree::parse(&object.data, self.repo.hash)?;
        for entry in tree.entries {
            let mut path = prefix.to_vec();
            if !path.is_empty() {
                path.push(b'/');
            }
            path.extend_from_slice(&entry.name);
            let is_tree = entry.mode & 0o170000 == 0o040000;
            if is_tree {
                if !self.recursive || self.show_trees {
                    output.push((entry.mode, entry.oid, path.clone()));
                }
                if self.recursive && !self.dirs_only {
                    if path.iter().filter(|byte| **byte == b'/').count() >= self.max_depth {
                        return Err(Error::Exit(
                            1,
                            "error: exceeded maximum allowed tree depth".into(),
                        ));
                    }
                    let child = self.repo.read_object(&entry.oid)?;
                    self.collect(&child, &path, output)?;
                }
            } else if !self.dirs_only {
                output.push((entry.mode, entry.oid, path));
            }
        }
        Ok(())
    }
}

fn mode_kind(mode: u32) -> ObjectKind {
    match mode & 0o170000 {
        0o040000 => ObjectKind::Tree,
        0o160000 => ObjectKind::Commit,
        _ => ObjectKind::Blob,
    }
}

fn matches_path(path: &[u8], pattern: &[u8]) -> bool {
    let mut normalized = Vec::new();
    for component in pattern.split(|byte| *byte == b'/') {
        if component.is_empty() || component == b"." {
            continue;
        }
        if !normalized.is_empty() {
            normalized.push(b'/');
        }
        normalized.extend_from_slice(component);
    }
    path == normalized
        || path.starts_with(&[normalized.as_slice(), b"/"].concat())
        || normalized.starts_with(&[path, b"/"].concat())
}

fn abbreviated_name(repo: &Repository, oid: ObjectId, min: Option<usize>) -> Result<String> {
    let full = oid.to_hex();
    let Some(minimum) = min else {
        return Ok(full);
    };
    let ids = repo.all_object_ids()?;
    for len in minimum.max(4)..=full.len() {
        let prefix = &full[..len];
        if ids
            .iter()
            .filter(|candidate| candidate.to_hex().starts_with(prefix))
            .count()
            == 1
        {
            return Ok(prefix.to_owned());
        }
    }
    Ok(full)
}

fn format_ls_tree(
    format: &str,
    mode: u32,
    kind: ObjectKind,
    oid: ObjectId,
    abbreviated: &str,
    path: &[u8],
    repo: &Repository,
) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut cursor = 0;
    while cursor < format.len() {
        let rest = &format[cursor..];
        if rest.starts_with("%%") {
            output.push(b'%');
            cursor += 2;
        } else if rest.starts_with("%x") && rest.len() >= 4 {
            let value = u8::from_str_radix(&rest[2..4], 16)
                .map_err(|_| usage("invalid %x escape in format"))?;
            output.push(value);
            cursor += 4;
        } else if rest.starts_with("%(") {
            let end = rest
                .find(')')
                .ok_or_else(|| usage("unterminated format atom"))?;
            let atom = &rest[2..end];
            match atom {
                "objectmode" => output.extend_from_slice(format!("{:06o}", mode).as_bytes()),
                "objecttype" => output.extend_from_slice(kind.as_str().as_bytes()),
                "objectname" => output.extend_from_slice(abbreviated.as_bytes()),
                "path" => output.extend_from_slice(path),
                "objectsize" | "objectsize:padded" => {
                    if kind != ObjectKind::Blob {
                        if atom.ends_with(":padded") {
                            output.extend_from_slice(format!("{:>7}", "-").as_bytes());
                        } else {
                            output.push(b'-');
                        }
                    } else {
                        let size = repo.read_object(&oid)?.data.len();
                        if atom.ends_with(":padded") {
                            output.extend_from_slice(format!("{size:>7}").as_bytes());
                        } else {
                            output.extend_from_slice(size.to_string().as_bytes());
                        }
                    }
                }
                _ => return Err(usage(format!("unknown format field: {atom}"))),
            }
            cursor += end + 1;
        } else {
            let byte = format.as_bytes()[cursor];
            output.push(byte);
            cursor += 1;
        }
    }
    Ok(output)
}

fn quote_path(path: &[u8], nul: bool) -> Vec<u8> {
    if nul
        || path
            .iter()
            .all(|byte| (0x20..0x7f).contains(byte) && *byte != b'"' && *byte != b'\\')
    {
        return path.to_vec();
    }
    let mut output = vec![b'"'];
    for byte in path {
        match byte {
            b'"' => output.extend_from_slice(b"\\\""),
            b'\\' => output.extend_from_slice(b"\\\\"),
            b'\n' => output.extend_from_slice(b"\\n"),
            b'\t' => output.extend_from_slice(b"\\t"),
            b if !(0x20..0x7f).contains(b) => {
                output.extend_from_slice(format!("\\{:03o}", b).as_bytes())
            }
            b => output.push(*b),
        }
    }
    output.push(b'"');
    output
}

pub fn commit_tree(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{COMMIT_TREE_USAGE}\n")));
    }
    if parsed.boolean("gpg-sign").unwrap_or(false) {
        return Err(Error::fatal("gpg signing is not supported by ori"));
    }
    let mut parents = Vec::new();
    let mut messages = Vec::<Vec<u8>>::new();
    for option in &parsed.options {
        match option.name.as_str() {
            "parent" => parents.push(
                option
                    .value
                    .as_deref()
                    .and_then(|value| value.to_str())
                    .ok_or_else(|| usage("-p requires a parent"))?
                    .to_owned(),
            ),
            "message" => messages.push(
                option
                    .value
                    .as_deref()
                    .ok_or_else(|| usage("-m requires a message"))?
                    .to_string_lossy()
                    .as_bytes()
                    .to_vec(),
            ),
            "file" => {
                let path = option
                    .value
                    .as_deref()
                    .ok_or_else(|| usage("-F requires a file"))?;
                if path == "-" {
                    let mut content = Vec::new();
                    io::stdin().read_to_end(&mut content)?;
                    messages.push(content);
                } else {
                    messages.push(
                        std::fs::read(std::path::Path::new(path))
                            .map_err(|error| Error::fatal(error.to_string()))?,
                    );
                }
            }
            _ => (),
        }
    }
    if parsed.arguments.len() != 1 {
        return Err(usage(if parsed.arguments.is_empty() {
            "commit-tree requires a tree"
        } else {
            "commit-tree accepts one tree"
        }));
    }
    let tree = parsed.arguments[0].to_str().map(str::to_owned);
    let tree = tree.ok_or_else(|| usage("commit-tree requires a tree"))?;
    let repo = Repository::discover()?;
    let tree = ori_core::revision::resolve(&repo, &format!("{tree}^{{tree}}"))?;
    for parent in &parents {
        let oid = ori_core::revision::resolve(&repo, &format!("{parent}^{{commit}}"))?;
        if repo.read_object(&oid)?.kind != ObjectKind::Commit {
            return Err(Error::fatal("parent is not a commit"));
        }
    }
    let config = ori_core::config::Config::read_all(Some(&repo))?;
    let environment = |name: &str| std::env::var(name).ok();
    let configuration = |key: &str| config.value(key).map(str::to_owned);
    let author = build_identity(IdentityRole::Author, environment, configuration, || None)?;
    let committer = build_identity(IdentityRole::Committer, environment, configuration, || None)?;
    let parents = parents
        .iter()
        .map(|parent| ori_core::revision::resolve(&repo, &format!("{parent}^{{commit}}")))
        .collect::<Result<Vec<_>>>()?;
    let mut message = Vec::new();
    if messages.is_empty() {
        io::stdin().read_to_end(&mut message)?;
    } else {
        for (position, part) in messages.iter().enumerate() {
            if position != 0 {
                message.extend_from_slice(b"\n\n");
            }
            message.extend_from_slice(part);
        }
        while message.last() == Some(&b'\n') {
            message.pop();
        }
        message.push(b'\n');
    }
    let commit = Commit {
        tree,
        parents,
        author,
        committer,
        extra_headers: Vec::new(),
        message,
    };
    let object = commit.into_object(repo.hash)?;
    println!("{}", repo.write_object(&object)?);
    Ok(())
}

pub fn mktag(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{MKTAG_USAGE}\n")));
    }
    if !parsed.arguments.is_empty() {
        return Err(usage(format!(
            "unexpected argument: {}",
            parsed.arguments[0].to_string_lossy()
        )));
    }
    let no_strict = parsed.boolean("strict") == Some(false);
    let repo = Repository::discover()?;
    let mut data = Vec::new();
    io::stdin().read_to_end(&mut data)?;
    let tag = Tag::parse(&data, repo.hash)
        .map_err(|error| Error::fatal(format!("invalid tag: {error}")))?;
    if !no_strict {
        let target = repo
            .read_object(&tag.object)
            .map_err(|_| Error::fatal("could not read tagged object"))?;
        if target.kind != tag.target_type {
            return Err(Error::fatal(format!(
                "object {} is a {}, not a {}",
                tag.object,
                target.kind.as_str(),
                tag.target_type.as_str()
            )));
        }
    }
    let oid = repo.write_object(&GitObject {
        kind: ObjectKind::Tag,
        data,
    })?;
    println!("{oid}");
    Ok(())
}
