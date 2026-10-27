use std::fs;
use std::io::{self, Read};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use flate2::read::ZlibDecoder;
use ori_core::attributes::{
    AttributeFileProvider, AttributeOptions, AttributeValue, check_attributes,
};
use ori_core::config::{Config, is_true, write_lockfile};
use ori_core::index::{EntryFlags, IndexEntry};
use ori_core::merge_file::{self, ConflictStyle, Favor, MergeOptions};
use ori_core::object::{GitObject, ObjectKind};
use ori_core::repo::Repository;
use ori_core::worktree::{WorktreeConversion, os_bytes, require_worktree, worktree_path};
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git apply [<options>] [<patch>...]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(
        None,
        "check",
        false,
        "instead of applying the patch, see if it is applicable",
    ),
    Opt::boolean(
        None,
        "stat",
        false,
        "show diffstat instead of applying the patch",
    ),
    Opt::boolean(
        None,
        "numstat",
        false,
        "show numeric diffstat instead of applying the patch",
    ),
    Opt::boolean(
        None,
        "summary",
        false,
        "show summary instead of applying the patch",
    ),
    Opt::boolean(
        None,
        "cached",
        false,
        "apply a patch without touching the working tree",
    ),
    Opt::boolean(
        None,
        "index",
        false,
        "make sure the patch is applicable to the index",
    ),
    Opt::boolean(Some('R'), "reverse", false, "apply the patch in reverse"),
    Opt::integer(
        Some('p'),
        "strip",
        "n",
        false,
        "remove <n> leading path components",
    ),
    Opt::string(
        None,
        "directory",
        "root",
        false,
        "prepend <root> to all filenames",
    ),
    Opt::string(
        None,
        "whitespace",
        "action",
        false,
        "control whitespace errors",
    ),
    Opt::boolean(
        None,
        "ignore-space-change",
        false,
        "ignore changes in whitespace",
    ),
    Opt::boolean(
        None,
        "ignore-whitespace",
        false,
        "ignore whitespace when matching context",
    ),
    Opt::boolean(None, "reject", false, "leave rejected hunks in .rej files"),
    Opt::boolean(None, "3way", false, "attempt a three-way merge"),
    Opt::boolean(
        None,
        "ours",
        false,
        "resolve conflicts in favor of our version",
    ),
    Opt::boolean(
        None,
        "theirs",
        false,
        "resolve conflicts in favor of their version",
    ),
    Opt::boolean(
        None,
        "union",
        false,
        "resolve conflicts by concatenating both sides",
    ),
    Opt::boolean(None, "binary", false, "accept binary patches"),
    Opt::boolean(
        None,
        "unsafe-paths",
        false,
        "accept paths outside the working area",
    ),
    Opt::boolean(
        None,
        "unidiff-zero",
        false,
        "allow patches with no context lines",
    ),
    Opt::boolean(None, "verbose", false, "be verbose"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let mut patch = Vec::new();
    if parsed.arguments.is_empty() {
        io::stdin().read_to_end(&mut patch)?;
    }
    for arg in &parsed.arguments {
        let path = PathBuf::from(arg);
        let bytes = fs::read(path)?;
        patch.extend_from_slice(&bytes);
    }
    apply_patch(parsed, &patch)
}

pub(super) fn patch_already_applied(patch: &[u8]) -> Result<bool> {
    let repo = Repository::discover()?;
    let root = require_worktree(&repo)?.to_path_buf();
    let files = parse_patch(patch, true, 1, Path::new(""))?;
    if files.is_empty() {
        return Ok(false);
    }
    for file in files {
        let current = fs::read(worktree_path(&root, &file.path)).unwrap_or_default();
        if apply_hunks(&current, &file.hunks, false).is_err() {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn apply_patch(parsed: ParsedArgs, patch: &[u8]) -> Result<()> {
    if patch.is_empty() {
        return Err(Error::Exit(
            128,
            "error: No valid patches in input (allow with \"--allow-empty\")\n".into(),
        ));
    }
    let reverse = parsed.is_set("reverse");
    let strip = parsed
        .integer("strip")
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(1);
    let directory = parsed
        .value("directory")
        .map(PathBuf::from)
        .unwrap_or_default();
    let files = parse_patch(patch, reverse, strip, &directory)?;
    if files.is_empty() {
        return Err(Error::Exit(
            128,
            "error: No valid patches in input\n".into(),
        ));
    }
    let stat_mode = parsed.is_set("stat") || parsed.is_set("numstat") || parsed.is_set("summary");
    if stat_mode {
        print_stats(&files, parsed.is_set("numstat"), parsed.is_set("summary"));
        return Ok(());
    }
    let repo = Repository::discover()?;
    let root = require_worktree(&repo)?.to_path_buf();
    let mut index = repo.read_index()?;
    let cached = parsed.is_set("cached");
    let autocrlf_enabled = Config::read_all(Some(&repo))?
        .value("core.autocrlf")
        .is_some_and(|value| value.eq_ignore_ascii_case("input") || is_true(value));
    let mut threeway_conflict = false;
    let update_index = cached || parsed.is_set("index");
    for file in files {
        let path = file.path.clone();
        if path.contains(&0) || (path.starts_with(b"../") && !parsed.is_set("unsafe-paths")) {
            return Err(Error::fatal("invalid path in patch"));
        }
        let full = worktree_path(&root, &path);
        let exists = if update_index {
            index.find(&path, 0).is_some()
        } else {
            full.exists()
        };
        let has_threeway_base = parsed.is_set("3way") && file.base_oid.is_some();
        if ((file.new_file && exists) || (file.deleted_file && !exists)) && !has_threeway_base {
            return Err(Error::Exit(
                1,
                format!("error: patch failed: {}\n", String::from_utf8_lossy(&path)),
            ));
        }
        let worktree_current = if cached {
            None
        } else {
            Some(fs::read(&full).unwrap_or_default())
        };
        let cleaned_worktree = worktree_current
            .as_deref()
            .map(|data| {
                if autocrlf_enabled {
                    repo.convert_worktree_content(&path, data, WorktreeConversion::Clean)
                } else {
                    Ok(data.to_vec())
                }
            })
            .transpose()?;
        let current = if update_index {
            if let Some(entry) = index.find(&path, 0) {
                repo.read_object(&entry.oid)?.data
            } else {
                Vec::new()
            }
        } else {
            cleaned_worktree.clone().unwrap_or_default()
        };
        if parsed.is_set("index")
            && !cached
            && exists
            && cleaned_worktree.as_deref() != Some(current.as_slice())
        {
            return Err(Error::Exit(
                1,
                format!(
                    "error: {}: does not match index\n",
                    String::from_utf8_lossy(&path)
                ),
            ));
        }
        if parsed.is_set("3way")
            && file.base_oid.is_some()
            && ((file.new_file && exists) || (file.deleted_file && !exists))
        {
            eprintln!("Performing three-way merge...");
            threeway_conflict |= apply_threeway(
                &repo,
                &mut index,
                &file,
                &current,
                &full,
                ThreeWayApplySettings {
                    cached,
                    update_index,
                    favor: apply_favor(&repo, &root, &file.path, &parsed)?,
                },
            )?;
            continue;
        }
        if !parsed.is_set("unidiff-zero")
            && !parsed.is_set("3way")
            && file
                .hunks
                .iter()
                .any(|h| !h.lines.iter().any(|(kind, _)| *kind == b' '))
        {
            return Err(Error::Exit(
                1,
                format!("error: patch failed: {}\n", String::from_utf8_lossy(&path)),
            ));
        }
        let result = if let Some((is_delta, binary)) = &file.binary {
            if *is_delta {
                ori_core::packfile::apply_delta(&current, binary).map_err(|_| {
                    Error::Exit(
                        1,
                        format!("error: patch failed: {}\n", String::from_utf8_lossy(&path)),
                    )
                })?
            } else {
                binary.clone()
            }
        } else {
            match apply_hunks(
                &current,
                &file.hunks,
                parsed.is_set("ignore-whitespace") || parsed.is_set("ignore-space-change"),
            ) {
                Ok(result) => result,
                Err(_) if parsed.is_set("3way") && file.base_oid.is_some() => {
                    threeway_conflict |= apply_threeway(
                        &repo,
                        &mut index,
                        &file,
                        &current,
                        &full,
                        ThreeWayApplySettings {
                            cached,
                            update_index,
                            favor: apply_favor(&repo, &root, &file.path, &parsed)?,
                        },
                    )?;
                    continue;
                }
                Err(_) => {
                    return Err(Error::Exit(
                        1,
                        format!("error: patch failed: {}\n", String::from_utf8_lossy(&path)),
                    ));
                }
            }
        };
        if parsed.is_set("check") {
            continue;
        }
        if file.deleted_file {
            if update_index {
                index.remove(&path, 0);
            }
            if !cached {
                fs::remove_file(&full)?;
            }
        } else {
            if !cached {
                if let Some(parent) = full.parent() {
                    fs::create_dir_all(parent)?;
                }
                let worktree_result = if autocrlf_enabled {
                    repo.convert_worktree_content(&path, &result, WorktreeConversion::Smudge)?
                } else {
                    result.clone()
                };
                write_lockfile(&full, &worktree_result)?;
                if let Some(mode) = file.new_mode {
                    fs::set_permissions(
                        &full,
                        fs::Permissions::from_mode(if mode & 0o111 != 0 { 0o755 } else { 0o644 }),
                    )?;
                }
            }
            if update_index {
                let oid = repo.write_object(&GitObject {
                    kind: ObjectKind::Blob,
                    data: result.clone(),
                })?;
                if let Some(entry) = index.find(&path, 0).cloned() {
                    let mut updated = entry;
                    updated.oid = oid;
                    updated.size = result.len() as u32;
                    if let Some(mode) = file.new_mode {
                        updated.mode = mode;
                    }
                    index.remove(&path, 0);
                    index.insert(updated)?;
                } else {
                    index.insert(IndexEntry {
                        ctime_seconds: 0,
                        ctime_nanoseconds: 0,
                        mtime_seconds: 0,
                        mtime_nanoseconds: 0,
                        dev: 0,
                        ino: 0,
                        mode: file.new_mode.unwrap_or(0o100644),
                        uid: 0,
                        gid: 0,
                        size: result.len() as u32,
                        oid,
                        flags: EntryFlags::default(),
                        path: path.clone(),
                    })?;
                }
            }
        }
    }
    if update_index && !parsed.is_set("check") {
        repo.write_index(&index)?;
    }
    if threeway_conflict {
        if !cached {
            ori_core::rerere::handle_conflicts(&repo, false)?;
        }
        return Err(Error::Exit(1, String::new()));
    }
    Ok(())
}

fn apply_favor(repo: &Repository, root: &Path, path: &[u8], parsed: &ParsedArgs) -> Result<Favor> {
    if parsed.is_set("ours") {
        return Ok(Favor::Ours);
    }
    if parsed.is_set("theirs") {
        return Ok(Favor::Theirs);
    }
    if parsed.is_set("union") {
        return Ok(Favor::Union);
    }
    let files = ApplyAttributeFiles {
        root,
        git_dir: &repo.git_dir,
    };
    let attributes = check_attributes(&files, path, &[b"merge"], &AttributeOptions::default());
    Ok(match attributes.get(b"merge".as_slice()) {
        Some(AttributeValue::Value(value)) if value == b"union" => Favor::Union,
        _ => Favor::Normal,
    })
}

struct ApplyAttributeFiles<'a> {
    root: &'a Path,
    git_dir: &'a Path,
}

impl AttributeFileProvider for ApplyAttributeFiles<'_> {
    fn read_attribute_file(&self, path: &[u8]) -> Option<Vec<u8>> {
        let path = if path == b".git" {
            self.git_dir.to_path_buf()
        } else if let Some(path) = path.strip_prefix(b".git/") {
            self.git_dir.join(os_string_from_bytes(path))
        } else {
            self.root.join(os_string_from_bytes(path))
        };
        fs::read(path).ok()
    }
}

fn os_string_from_bytes(bytes: &[u8]) -> std::ffi::OsString {
    std::ffi::OsString::from_vec(bytes.to_vec())
}

struct ThreeWayApplySettings {
    cached: bool,
    update_index: bool,
    favor: Favor,
}

fn apply_threeway(
    repo: &Repository,
    index: &mut ori_core::index::Index,
    file: &FilePatch,
    current: &[u8],
    full: &Path,
    settings: ThreeWayApplySettings,
) -> Result<bool> {
    let base_name = file
        .base_oid
        .as_deref()
        .ok_or_else(|| Error::fatal("missing blob id in three-way patch"))?;
    let base_oid = if base_name.bytes().all(|byte| byte == b'0') {
        None
    } else {
        Some(repo.resolve_object_prefix(base_name)?)
    };
    let base_data = if let Some(base_oid) = base_oid {
        let base_object = repo.read_object(&base_oid)?;
        if base_object.kind != ObjectKind::Blob {
            return Err(Error::fatal("three-way patch base is not a blob"));
        }
        base_object.data
    } else {
        repo.write_object(&GitObject {
            kind: ObjectKind::Blob,
            data: Vec::new(),
        })?;
        Vec::new()
    };
    let patched = apply_hunks(&base_data, &file.hunks, false).map_err(|_| {
        Error::Exit(
            1,
            format!(
                "error: patch failed: {}\n",
                String::from_utf8_lossy(&file.path)
            ),
        )
    })?;
    let merged = merge_file::merge_file(
        current,
        &base_data,
        &patched,
        &MergeOptions {
            style: ConflictStyle::Merge,
            favor: settings.favor,
            marker_size: 7,
            labels: [b"ours".to_vec(), b"base".to_vec(), b"theirs".to_vec()],
            diff: ori_core::diff::DiffOptions::default(),
        },
    )?;
    let mode = index
        .find(&file.path, 0)
        .map(|entry| entry.mode)
        .or(file.new_mode)
        .unwrap_or(0o100644);
    let current_oid = repo.write_object(&GitObject {
        kind: ObjectKind::Blob,
        data: current.to_vec(),
    })?;
    let patched_oid = repo.write_object(&GitObject {
        kind: ObjectKind::Blob,
        data: patched,
    })?;
    let merged_oid = if merged.conflicts == 0 {
        Some(repo.write_object(&GitObject {
            kind: ObjectKind::Blob,
            data: merged.content.clone(),
        })?)
    } else {
        None
    };
    if settings.update_index {
        index.remove(&file.path, 0);
        if merged.conflicts > 0 {
            let mut stages = Vec::new();
            if let Some(base_oid) = base_oid {
                stages.push((1, base_oid));
            }
            stages.extend([(2, current_oid), (3, patched_oid)]);
            for (stage, oid) in stages {
                let entry = IndexEntry {
                    ctime_seconds: 0,
                    ctime_nanoseconds: 0,
                    mtime_seconds: 0,
                    mtime_nanoseconds: 0,
                    dev: 0,
                    ino: 0,
                    mode,
                    uid: 0,
                    gid: 0,
                    size: 0,
                    oid,
                    flags: EntryFlags {
                        stage,
                        ..EntryFlags::default()
                    },
                    path: file.path.clone(),
                };
                index.insert(entry)?;
            }
        } else {
            index.insert(IndexEntry {
                ctime_seconds: 0,
                ctime_nanoseconds: 0,
                mtime_seconds: 0,
                mtime_nanoseconds: 0,
                dev: 0,
                ino: 0,
                mode,
                uid: 0,
                gid: 0,
                size: merged.content.len().min(u32::MAX as usize) as u32,
                oid: merged_oid.expect("clean three-way result has an object id"),
                flags: EntryFlags::default(),
                path: file.path.clone(),
            })?;
        }
    }
    if merged.conflicts > 0 {
        eprintln!(
            "Applied patch to '{}' with conflicts.",
            String::from_utf8_lossy(&file.path)
        );
        eprintln!("U {}", String::from_utf8_lossy(&file.path));
    }
    if !settings.cached {
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        write_lockfile(full, &merged.content)?;
    }
    Ok(merged.conflicts > 0)
}

#[derive(Clone, Debug)]
struct FilePatch {
    path: Vec<u8>,
    hunks: Vec<Hunk>,
    binary: Option<(bool, Vec<u8>)>,
    base_oid: Option<String>,
    new_mode: Option<u32>,
    new_file: bool,
    deleted_file: bool,
    added: usize,
    deleted: usize,
}
#[derive(Clone, Debug)]
struct Hunk {
    old_start: usize,
    old_count: usize,
    lines: Vec<(u8, Vec<u8>)>,
}
fn parse_patch(
    input: &[u8],
    reverse: bool,
    strip: usize,
    directory: &Path,
) -> Result<Vec<FilePatch>> {
    let lines = input.split_inclusive(|b| *b == b'\n').collect::<Vec<_>>();
    let mut files = Vec::<FilePatch>::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].starts_with(b"diff --git ") {
            let p = lines[i][11..]
                .strip_suffix(b"\n")
                .unwrap_or(&lines[i][11..])
                .split(|b| *b == b' ')
                .collect::<Vec<_>>();
            if p.len() >= 2 {
                let old = strip_name(p[0], strip);
                let new = strip_name(p[1], strip);
                let selected = if reverse { old } else { new };
                let mut full = if directory.as_os_str().is_empty() {
                    selected.clone()
                } else {
                    let mut v = os_bytes(directory.as_os_str()).to_vec();
                    if !v.is_empty() {
                        v.push(b'/');
                    }
                    v.extend_from_slice(&selected);
                    v
                };
                if full.starts_with(b"b/") {
                    full.drain(..2);
                }
                files.push(FilePatch {
                    path: full,
                    hunks: Vec::new(),
                    binary: None,
                    base_oid: None,
                    new_mode: None,
                    new_file: false,
                    deleted_file: false,
                    added: 0,
                    deleted: 0,
                });
            }
        }
        if lines[i].starts_with(b"index ")
            && let Some(file) = files.last_mut()
        {
            let ids = lines[i][6..]
                .split(|byte| *byte == b' ')
                .next()
                .unwrap_or_default();
            if let Some(at) = ids.windows(2).position(|pair| pair == b"..") {
                let old = &ids[..at];
                let new = &ids[at + 2..];
                let selected = if reverse { new } else { old };
                file.base_oid = std::str::from_utf8(selected).ok().map(str::to_owned);
            }
        }
        if lines[i].starts_with(b"new file mode ")
            && let Some(file) = files.last_mut()
        {
            file.new_file = true;
            file.new_mode = parse_mode(&lines[i][14..]);
        }
        if lines[i].starts_with(b"new mode ")
            && let Some(file) = files.last_mut()
        {
            file.new_mode = parse_mode(&lines[i][9..]);
        }
        if lines[i].starts_with(b"deleted file mode ")
            && let Some(file) = files.last_mut()
        {
            file.deleted_file = true;
        }
        if lines[i].starts_with(b"GIT binary patch") {
            i += 1;
            let mut blocks = Vec::new();
            while i < lines.len() {
                let line = lines[i].strip_suffix(b"\n").unwrap_or(lines[i]);
                let is_delta = line.starts_with(b"delta ");
                if !is_delta && !line.starts_with(b"literal ") {
                    break;
                }
                i += 1;
                let mut encoded = Vec::new();
                while i < lines.len() {
                    let row = lines[i].strip_suffix(b"\n").unwrap_or(lines[i]);
                    if row.is_empty() {
                        i += 1;
                        break;
                    }
                    encoded.extend_from_slice(&decode_base85_row(row)?);
                    i += 1;
                }
                let mut decoded = Vec::new();
                ZlibDecoder::new(encoded.as_slice()).read_to_end(&mut decoded)?;
                blocks.push((is_delta, decoded));
            }
            if let Some(file) = files.last_mut() {
                file.binary = blocks
                    .get(usize::from(reverse))
                    .cloned()
                    .or_else(|| blocks.first().cloned());
            }
            continue;
        }
        if lines[i].starts_with(b"@@ ") {
            let header = lines[i];
            let (old_start, old_count, new_start, new_count) = parse_hunk_header(header)?;
            let mut h = Hunk {
                old_start: if reverse { new_start } else { old_start },
                old_count: if reverse { new_count } else { old_count },
                lines: Vec::new(),
            };
            i += 1;
            while i < lines.len()
                && !lines[i].starts_with(b"@@ ")
                && !lines[i].starts_with(b"diff --git ")
            {
                let line = lines[i];
                if line.starts_with(b"\\ No newline") {
                    if let Some((_, data)) = h.lines.last_mut()
                        && data.ends_with(b"\n")
                    {
                        data.pop();
                    }
                } else if line.starts_with(b"-- ") {
                    break;
                } else if let Some(kind) = line
                    .first()
                    .copied()
                    .filter(|b| matches!(b, b' ' | b'+' | b'-'))
                {
                    let mut data = line[1..].to_vec();
                    if reverse && kind == b'+' {
                        h.lines.push((b'-', data));
                    } else if reverse && kind == b'-' {
                        h.lines.push((b'+', data));
                    } else {
                        h.lines.push((kind, std::mem::take(&mut data)));
                    }
                } else {
                    break;
                }
                i += 1;
            }
            if reverse {
                if let Some(file) = files.last_mut() {
                    file.hunks.push(h);
                }
            } else if let Some(file) = files.last_mut() {
                for (kind, _) in &h.lines {
                    if *kind == b'+' {
                        file.added += 1;
                    }
                    if *kind == b'-' {
                        file.deleted += 1;
                    }
                }
                file.hunks.push(h);
            }
            continue;
        }
        i += 1;
    }
    if reverse {
        for file in &mut files {
            for h in &file.hunks {
                for (kind, _) in &h.lines {
                    if *kind == b'+' {
                        file.added += 1;
                    }
                    if *kind == b'-' {
                        file.deleted += 1;
                    }
                }
            }
        }
    }
    Ok(files)
}
fn decode_base85_row(row: &[u8]) -> Result<Vec<u8>> {
    let count = match row.first().copied() {
        Some(b'A'..=b'Z') => usize::from(row[0] - b'A' + 1),
        Some(b'a'..=b'z') => usize::from(row[0] - b'a' + 27),
        _ => return Err(Error::fatal("invalid binary patch")),
    };
    let alphabet =
        b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz!#$%&()*+-;<=>?@^_`{|}~";
    let mut out = Vec::new();
    for group in row[1..].chunks(5) {
        let mut value = 0u32;
        for byte in group {
            let digit = alphabet
                .iter()
                .position(|b| b == byte)
                .ok_or_else(|| Error::fatal("invalid binary patch"))?;
            value = value
                .checked_mul(85)
                .and_then(|v| v.checked_add(digit as u32))
                .ok_or_else(|| Error::fatal("invalid binary patch"))?;
        }
        let bytes = value.to_be_bytes();
        out.extend_from_slice(&bytes[..group.len() * 4 / 5]);
    }
    out.truncate(count);
    Ok(out)
}
fn parse_mode(bytes: &[u8]) -> Option<u32> {
    u32::from_str_radix(std::str::from_utf8(bytes).ok()?.trim(), 8).ok()
}
fn strip_name(name: &[u8], strip: usize) -> Vec<u8> {
    let mut p = name.to_vec();
    for _ in 0..strip {
        if let Some(i) = p.iter().position(|b| *b == b'/') {
            p.drain(..=i);
        } else {
            p.clear();
            break;
        }
    }
    p
}
fn parse_hunk_header(line: &[u8]) -> Result<(usize, usize, usize, usize)> {
    let text = std::str::from_utf8(line).map_err(|_| Error::fatal("malformed patch"))?;
    let mut fields = text.split_whitespace().skip(1);
    let old = fields
        .next()
        .ok_or_else(|| Error::fatal("malformed patch"))?
        .strip_prefix('-')
        .ok_or_else(|| Error::fatal("malformed patch"))?;
    let new = fields
        .next()
        .ok_or_else(|| Error::fatal("malformed patch"))?
        .strip_prefix('+')
        .ok_or_else(|| Error::fatal("malformed patch"))?;
    let (os, oc) = old.split_once(',').unwrap_or((old, "1"));
    let (ns, nc) = new.split_once(',').unwrap_or((new, "1"));
    Ok((
        os.parse().map_err(|_| Error::fatal("malformed patch"))?,
        oc.parse().map_err(|_| Error::fatal("malformed patch"))?,
        ns.parse().map_err(|_| Error::fatal("malformed patch"))?,
        nc.parse().map_err(|_| Error::fatal("malformed patch"))?,
    ))
}
fn apply_hunks(
    original: &[u8],
    hunks: &[Hunk],
    ignore_space: bool,
) -> std::result::Result<Vec<u8>, ()> {
    let source = original
        .split_inclusive(|b| *b == b'\n')
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    let mut out = Vec::new();
    let mut cursor = 0;
    for h in hunks {
        let at = h.old_start.saturating_sub(1);
        if at < cursor || at > source.len() {
            return Err(());
        }
        out.extend(source[cursor..at].iter().flatten());
        cursor = at;
        let mut consumed = 0;
        for (kind, line) in &h.lines {
            match kind {
                b' ' => {
                    let got = source.get(cursor).ok_or(())?;
                    if !lines_equal(got, line, ignore_space) {
                        return Err(());
                    }
                    out.extend_from_slice(got);
                    cursor += 1;
                    consumed += 1;
                }
                b'-' => {
                    let got = source.get(cursor).ok_or(())?;
                    if !lines_equal(got, line, ignore_space) {
                        return Err(());
                    }
                    cursor += 1;
                    consumed += 1;
                }
                b'+' => out.extend_from_slice(line),
                _ => {}
            }
        }
        if consumed != h.old_count {
            return Err(());
        }
    }
    out.extend(source[cursor..].iter().flatten());
    Ok(out)
}
fn lines_equal(a: &[u8], b: &[u8], ignore: bool) -> bool {
    if !ignore {
        a == b
    } else {
        a.iter()
            .copied()
            .filter(|b| !b.is_ascii_whitespace())
            .eq(b.iter().copied().filter(|b| !b.is_ascii_whitespace()))
    }
}
/// `apply --stat` rounds each side's bar against the largest change, unlike
/// the diff machinery's diffstat.
fn print_stats(files: &[FilePatch], numstat: bool, summary: bool) {
    if numstat {
        for f in files {
            println!(
                "{}\t{}\t{}",
                f.added,
                f.deleted,
                String::from_utf8_lossy(&f.path)
            );
        }
        return;
    }
    if summary {
        return;
    }
    let name_width = files.iter().map(|f| f.path.len()).max().unwrap_or(0);
    let width = 70_usize.saturating_sub(name_width);
    let max = files.iter().map(|f| f.added + f.deleted).max().unwrap_or(0);
    let scale = |x: usize| {
        if max > width {
            (x * width + max / 2) / max
        } else {
            x
        }
    };
    for f in files {
        println!(
            " {:name_width$} |{:>5} {}{}",
            String::from_utf8_lossy(&f.path),
            f.added + f.deleted,
            "+".repeat(scale(f.added)),
            "-".repeat(scale(f.deleted)),
        );
    }
    print!(
        "{}",
        super::diff::diffstat_summary(
            files.len(),
            files.iter().map(|f| f.added).sum(),
            files.iter().map(|f| f.deleted).sum(),
        )
    );
}
