//! Repository-facing index and working-tree operations.
//!
//! This module owns filesystem metadata conversion, index locking, work-tree
//! reads/checkouts, and tree-object construction. Paths in the index remain
//! byte strings; OS paths are converted losslessly on Unix.

use std::collections::BTreeMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use crate::attributes::{
    AttributeFileProvider, AttributeOptions, AttributeValue, check_attributes,
};
use crate::config::{Config, is_true};
use crate::fsync::{self, Component as FsyncComponent, Policy as FsyncPolicy};
use crate::hash::HashKind;
use crate::index::{EntryFlags, Index, IndexEntry};
use crate::object::{GitObject, ObjectKind};
use crate::repo::{Repository, absolute_path};
use crate::{Error, ObjectId, Result};

#[cfg(unix)]
use std::os::unix::ffi::{OsStrExt, OsStringExt};

const MODE_REGULAR: u32 = 0o100644;
const MODE_EXECUTABLE: u32 = 0o100755;
const MODE_SYMLINK: u32 = 0o120000;
const MODE_TREE: u32 = 0o040000;

mod encoding;
mod filter;

static WORKTREE_DIAGNOSTICS: OnceLock<Mutex<Vec<u8>>> = OnceLock::new();

fn push_worktree_diagnostic(diagnostic: &[u8]) {
    WORKTREE_DIAGNOSTICS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .extend_from_slice(diagnostic);
}

/// Drain diagnostics accumulated by work-tree conversions for the CLI.
pub fn take_worktree_diagnostics() -> Vec<u8> {
    WORKTREE_DIAGNOSTICS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .drain(..)
        .collect()
}

/// Stop process filters after one top-level command invocation.
pub fn shutdown_filter_processes() {
    filter::shutdown_filter_processes();
}

impl Repository {
    /// The active index path, honoring `GIT_INDEX_FILE`.
    pub fn index_path(&self) -> PathBuf {
        env::var_os("GIT_INDEX_FILE")
            .map(PathBuf::from)
            .map(|path| absolute_path(&env::current_dir().unwrap_or_default(), &path))
            .unwrap_or_else(|| self.git_dir.join("index"))
    }

    /// Read the active index, resolving split-index files. A missing index is
    /// an empty index at the configured format version.
    pub fn read_index(&self) -> Result<Index> {
        let path = self.index_path();
        match Index::read(&path) {
            Ok(index) => Ok(index),
            Err(Error::Fatal(message)) if !path.exists() && message.contains("No such file") => {
                Index::new(configured_index_version(self)?, self.hash)
            }
            Err(error) => Err(error),
        }
    }

    /// Atomically replace the active index through its exclusive lockfile.
    pub fn write_index(&self, index: &Index) -> Result<()> {
        let path = self.index_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let policy = FsyncPolicy::load_validated(Some(self))?;
        let lock = append_suffix(&path, ".lock");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)
            .map_err(|error| {
                Error::fatal(format!("Unable to create '{}': {error}", lock.display()))
            })?;
        let result = (|| -> Result<()> {
            file.write_all(&index.encode_with_skip_hash(skip_hash_enabled(self)?)?)?;
            fsync::sync(&file, FsyncComponent::Index, &policy)?;
            fs::rename(&lock, &path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&lock);
        }
        result
    }

    /// Read tree or commit content and flatten it into stage-zero index entries.
    pub fn read_tree_entries(&self, name: &str) -> Result<Vec<IndexEntry>> {
        let oid = self.resolve_ref(name)?;
        let object = self.read_object(&oid)?;
        let tree = if object.kind == ObjectKind::Commit {
            let tree_line = object
                .data
                .split(|byte| *byte == b'\n')
                .find_map(|line| line.strip_prefix(b"tree "))
                .ok_or_else(|| Error::fatal("commit has no tree"))?;
            let tree_name = std::str::from_utf8(tree_line)
                .map_err(|_| Error::fatal("invalid tree object name"))?;
            ObjectId::from_hex(self.hash, tree_name)?
        } else if object.kind == ObjectKind::Tree {
            oid
        } else {
            return Err(Error::fatal(format!("{name} is not a tree")));
        };
        let mut entries = Vec::new();
        self.flatten_tree(tree, &mut Vec::new(), &mut entries)?;
        Ok(entries)
    }

    fn flatten_tree(
        &self,
        oid: ObjectId,
        prefix: &mut Vec<u8>,
        entries: &mut Vec<IndexEntry>,
    ) -> Result<()> {
        let object = self.read_object(&oid)?;
        if object.kind != ObjectKind::Tree {
            return Err(Error::fatal("object is not a tree"));
        }
        let mut at = 0;
        while at < object.data.len() {
            let mode_end = object.data[at..]
                .iter()
                .position(|byte| *byte == b' ')
                .map(|size| at + size)
                .ok_or_else(|| Error::fatal("corrupt tree object"))?;
            let mode = u32::from_str_radix(
                std::str::from_utf8(&object.data[at..mode_end])
                    .map_err(|_| Error::fatal("corrupt tree object"))?,
                8,
            )
            .map_err(|_| Error::fatal("corrupt tree object"))?;
            let name_start = mode_end + 1;
            let nul = object.data[name_start..]
                .iter()
                .position(|byte| *byte == 0)
                .map(|size| name_start + size)
                .ok_or_else(|| Error::fatal("corrupt tree object"))?;
            let name = &object.data[name_start..nul];
            let id_start = nul + 1;
            let id_end = id_start + self.hash.size();
            let child = ObjectId::from_bytes(
                self.hash,
                object
                    .data
                    .get(id_start..id_end)
                    .ok_or_else(|| Error::fatal("corrupt tree object"))?,
            )?;
            let old_len = prefix.len();
            if !prefix.is_empty() {
                prefix.push(b'/');
            }
            prefix.extend_from_slice(name);
            if mode & 0o170000 == MODE_TREE {
                self.flatten_tree(child, prefix, entries)?;
            } else {
                entries.push(IndexEntry {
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
                    oid: child,
                    flags: EntryFlags::default(),
                    path: prefix.clone(),
                });
            }
            prefix.truncate(old_len);
            at = id_end;
        }
        Ok(())
    }

    /// Expand sparse-directory index entries to the logical file entries they
    /// represent. The returned entries retain skip-worktree state.
    pub fn expand_sparse_index_entries(&self, index: &Index) -> Result<Vec<IndexEntry>> {
        let mut expanded = Vec::new();
        for entry in &index.entries {
            if entry.mode & 0o170000 == MODE_TREE && entry.path.ends_with(b"/") {
                let prefix = &entry.path[..entry.path.len() - 1];
                let mut children = Vec::new();
                self.flatten_tree(entry.oid, &mut Vec::new(), &mut children)?;
                for mut child in children {
                    let mut path = prefix.to_vec();
                    path.push(b'/');
                    path.extend_from_slice(&child.path);
                    child.path = path;
                    child.flags.extended = true;
                    child.flags.skip_worktree = true;
                    expanded.push(child);
                }
            } else {
                expanded.push(entry.clone());
            }
        }
        expanded.sort_by(|left, right| {
            left.path
                .cmp(&right.path)
                .then(left.stage().cmp(&right.stage()))
        });
        Ok(expanded)
    }

    /// Build and write a tree object from a fully merged index.
    pub fn write_tree_from_index(&self, index: &Index, missing_ok: bool) -> Result<ObjectId> {
        let entries = self.expand_sparse_index_entries(index)?;
        if entries.iter().any(|entry| entry.stage() != 0) {
            return Err(Error::fatal("index contains unmerged entries"));
        }
        let mut root = TreeNode::default();
        for entry in &entries {
            let mut node = &mut root;
            let parts: Vec<&[u8]> = entry.path.split(|byte| *byte == b'/').collect();
            if parts.iter().any(|part| part.is_empty()) {
                return Err(Error::fatal("invalid path in index"));
            }
            for part in &parts[..parts.len() - 1] {
                node = node.directories.entry(part.to_vec()).or_default();
            }
            if node.files.contains_key(parts[parts.len() - 1])
                || node.directories.contains_key(parts[parts.len() - 1])
            {
                return Err(Error::fatal("cannot write tree: entry appears twice"));
            }
            if !missing_ok && entry.mode & 0o170000 != 0o160000 {
                let object = self
                    .read_object(&entry.oid)
                    .map_err(|_| Error::fatal(format!("missing blob object '{}'", entry.oid)))?;
                if object.kind != ObjectKind::Blob {
                    return Err(Error::fatal("invalid object type for tree entry"));
                }
            }
            node.files
                .insert(parts[parts.len() - 1].to_vec(), (entry.mode, entry.oid));
        }
        self.write_tree_node(&root, missing_ok)
    }

    fn write_tree_node(&self, node: &TreeNode, _missing_ok: bool) -> Result<ObjectId> {
        let mut children = Vec::<(Vec<u8>, u32, ObjectId)>::new();
        for (name, (mode, oid)) in &node.files {
            children.push((name.clone(), *mode, *oid));
        }
        for (name, child) in &node.directories {
            children.push((
                name.clone(),
                MODE_TREE,
                self.write_tree_node(child, _missing_ok)?,
            ));
        }
        children.sort_by(|left, right| {
            let mut left_name = left.0.clone();
            let mut right_name = right.0.clone();
            if left.1 & 0o170000 == MODE_TREE {
                left_name.push(b'/');
            }
            if right.1 & 0o170000 == MODE_TREE {
                right_name.push(b'/');
            }
            left_name.cmp(&right_name)
        });
        let mut data = Vec::new();
        for (name, mode, oid) in children {
            data.extend_from_slice(format!("{:o}", mode).as_bytes());
            data.push(b' ');
            data.extend_from_slice(&name);
            data.push(0);
            data.extend_from_slice(oid.as_bytes());
        }
        self.write_object(&GitObject {
            kind: ObjectKind::Tree,
            data,
        })
    }
}

#[derive(Default)]
struct TreeNode {
    files: BTreeMap<Vec<u8>, (u32, ObjectId)>,
    directories: BTreeMap<Vec<u8>, TreeNode>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorktreeConversion {
    Clean,
    Smudge,
}

impl Repository {
    /// Resolve a worktree attribute for a repository-relative path.
    pub fn worktree_attribute(&self, path: &[u8], name: &[u8]) -> Result<AttributeValue> {
        let root = self
            .worktree
            .clone()
            .unwrap_or_else(|| env::current_dir().unwrap_or_default());
        let provider = WorktreeAttributes::new(root, self);
        let config = Config::read_all(Some(self))?;
        let global_attributes_file = config.value("core.attributesFile").map(|value| {
            let path = if value == "~" {
                env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
            } else if let Some(rest) = value.strip_prefix("~/") {
                env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_default()
                    .join(rest)
            } else {
                PathBuf::from(value)
            };
            path_bytes(&path)
        });
        let options = AttributeOptions {
            git_dir: path_bytes(&self.git_dir),
            global_attributes_file,
        };
        let attributes = check_attributes(&provider, path, &[name], &options);
        Ok(attributes
            .get(name)
            .cloned()
            .unwrap_or(AttributeValue::Unspecified))
    }

    /// Convert content at the work-tree boundary. Every checkout/check-in path
    /// uses this function so filters and built-in conversions cannot diverge.
    pub fn convert_worktree_content(
        &self,
        path: &[u8],
        content: &[u8],
        direction: WorktreeConversion,
    ) -> Result<Vec<u8>> {
        self.convert_worktree_content_with_warning(path, content, direction, false)
            .map(|(content, _)| content)
    }

    /// Convert content using attributes from a target index/tree rather than
    /// the current worktree. Checkout uses this while replacing attributes.
    pub fn convert_worktree_content_with_index(
        &self,
        path: &[u8],
        content: &[u8],
        direction: WorktreeConversion,
        entries: &[IndexEntry],
    ) -> Result<Vec<u8>> {
        self.convert_worktree_content_with_warning_and_index(
            path,
            content,
            direction,
            false,
            Some(entries),
        )
        .map(|(content, _)| content)
    }

    /// Convert content for a diff and return any safecrlf warning instead of
    /// rejecting the comparison. Git treats safecrlf=true as warn during diff.
    pub fn convert_worktree_content_for_diff(
        &self,
        path: &[u8],
        content: &[u8],
    ) -> Result<(Vec<u8>, Option<String>)> {
        self.convert_worktree_content_with_warning(path, content, WorktreeConversion::Clean, true)
    }

    fn convert_worktree_content_with_warning(
        &self,
        path: &[u8],
        content: &[u8],
        direction: WorktreeConversion,
        safecrlf_warn_only: bool,
    ) -> Result<(Vec<u8>, Option<String>)> {
        self.convert_worktree_content_with_warning_and_index(
            path,
            content,
            direction,
            safecrlf_warn_only,
            None,
        )
    }

    fn convert_worktree_content_with_warning_and_index(
        &self,
        path: &[u8],
        content: &[u8],
        direction: WorktreeConversion,
        safecrlf_warn_only: bool,
        index_entries: Option<&[IndexEntry]>,
    ) -> Result<(Vec<u8>, Option<String>)> {
        let root = self
            .worktree
            .clone()
            .unwrap_or_else(|| env::current_dir().unwrap_or_default());
        let provider = match index_entries {
            Some(entries) => WorktreeAttributes::with_entries(root.clone(), self, entries),
            None => WorktreeAttributes::new(root.clone(), self),
        };
        let config = Config::read_all(Some(self))?;
        let global_attributes_file = config.value("core.attributesFile").map(|value| {
            let path = if value == "~" {
                env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
            } else if let Some(rest) = value.strip_prefix("~/") {
                env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_default()
                    .join(rest)
            } else {
                PathBuf::from(value)
            };
            path_bytes(&path)
        });
        let options = AttributeOptions {
            git_dir: path_bytes(&self.git_dir),
            global_attributes_file,
        };
        let attributes = check_attributes(
            &provider,
            path,
            &[
                b"filter",
                b"text",
                b"eol",
                b"crlf",
                b"ident",
                b"working-tree-encoding",
            ],
            &options,
        );
        let operation = match direction {
            WorktreeConversion::Clean => "clean",
            WorktreeConversion::Smudge => "smudge",
        };
        let mut converted = content.to_vec();
        let driver = match attributes.get(b"filter".as_slice()) {
            Some(AttributeValue::Value(driver)) if !driver.is_empty() => {
                Some(std::str::from_utf8(driver).map_err(|_| {
                    Error::fatal(format!(
                        "invalid filter driver name for {}",
                        String::from_utf8_lossy(path)
                    ))
                })?)
            }
            _ => None,
        };
        let encoding = attributes.get(b"working-tree-encoding".as_slice());
        if direction == WorktreeConversion::Clean
            && let Some(AttributeValue::Value(encoding_name)) = encoding
            && !encoding_name.is_empty()
        {
            converted = encoding::clean(&converted, encoding_name, path, &config)?;
        } else if direction == WorktreeConversion::Clean
            && matches!(encoding, Some(AttributeValue::Set))
        {
            return Err(Error::fatal(format!(
                "true/false are no valid working-tree-encodings for '{}'",
                String::from_utf8_lossy(path)
            )));
        }
        if direction == WorktreeConversion::Clean
            && let Some(driver) = driver
            && let Some(filtered) =
                filter::run_filter(&config, &root, driver, operation, path, &converted)?
        {
            converted = filtered;
        }
        let ident = matches!(
            attributes.get(b"ident".as_slice()),
            Some(AttributeValue::Set)
        );
        if direction == WorktreeConversion::Clean && ident {
            converted = collapse_ident(&converted);
        } else if direction == WorktreeConversion::Smudge && ident {
            converted = expand_ident(&converted, self.hash);
        }
        let (eol_content, warning) = convert_autocrlf(
            &converted,
            path,
            direction,
            &config,
            EolAttributes {
                text: attributes.get(b"text".as_slice()),
                eol: attributes.get(b"eol".as_slice()),
                crlf: attributes.get(b"crlf".as_slice()),
            },
            safecrlf_warn_only,
        )?;
        converted = eol_content;
        let returned_warning = if safecrlf_warn_only {
            warning
        } else {
            if let Some(warning) = warning {
                push_worktree_diagnostic(warning.as_bytes());
            }
            None
        };
        if direction == WorktreeConversion::Smudge
            && let Some(driver) = driver
            && let Some(filtered) =
                filter::run_filter(&config, &root, driver, operation, path, &converted)?
        {
            converted = filtered;
        }
        if direction == WorktreeConversion::Smudge
            && let Some(AttributeValue::Value(encoding_name)) = encoding
            && !encoding_name.is_empty()
        {
            converted = encoding::smudge(&converted, encoding_name, path)?;
        } else if direction == WorktreeConversion::Smudge
            && matches!(encoding, Some(AttributeValue::Set))
        {
            return Err(Error::fatal(format!(
                "true/false are no valid working-tree-encodings for '{}'",
                String::from_utf8_lossy(path)
            )));
        }
        Ok((converted, returned_warning))
    }
}

struct EolAttributes<'a> {
    text: Option<&'a AttributeValue>,
    eol: Option<&'a AttributeValue>,
    crlf: Option<&'a AttributeValue>,
}

fn convert_autocrlf(
    content: &[u8],
    path: &[u8],
    direction: WorktreeConversion,
    config: &Config,
    attributes: EolAttributes<'_>,
    safecrlf_warn_only: bool,
) -> Result<(Vec<u8>, Option<String>)> {
    let EolAttributes { text, eol, crlf } = attributes;
    let autocrlf = config.value("core.autocrlf").unwrap_or("false");
    let input = autocrlf.eq_ignore_ascii_case("input");
    let autocrlf_enabled = input || is_true(autocrlf);
    let text_disabled =
        matches!(text, Some(AttributeValue::Unset)) || matches!(crlf, Some(AttributeValue::Unset));
    let text_auto = matches!(text, Some(AttributeValue::Value(value)) if value == b"auto");
    let eol_value = match eol {
        Some(AttributeValue::Value(value)) if value == b"lf" || value == b"crlf" => {
            Some(value.as_slice())
        }
        _ => None,
    };
    let legacy_crlf_input = matches!(crlf, Some(AttributeValue::Value(value)) if value == b"input");
    let forced_text = matches!(text, Some(AttributeValue::Set))
        || matches!(text, Some(AttributeValue::Value(value)) if value == b"set")
        || matches!(crlf, Some(AttributeValue::Set))
        || legacy_crlf_input
        || eol_value.is_some();
    let binary = content.contains(&0);
    let enabled = !text_disabled && (forced_text || (!binary && (text_auto || autocrlf_enabled)));
    if !enabled {
        return Ok((content.to_vec(), None));
    }

    let smudge_crlf = match eol_value {
        Some(b"crlf") => true,
        Some(b"lf") => false,
        _ if legacy_crlf_input || input => false,
        _ if autocrlf_enabled => true,
        _ => match config
            .value("core.eol")
            .unwrap_or("native")
            .to_ascii_lowercase()
            .as_str()
        {
            "crlf" => true,
            "lf" => false,
            "native" => cfg!(windows),
            _ => cfg!(windows),
        },
    };

    match direction {
        WorktreeConversion::Clean => {
            let cleaned = normalize_crlf(content);
            let roundtrip = if smudge_crlf {
                add_crlf(&cleaned)
            } else {
                cleaned.clone()
            };
            let safe_mode = config
                .value("core.safecrlf")
                .unwrap_or("false")
                .to_ascii_lowercase();
            let safe_enabled = safe_mode == "warn" || is_true(&safe_mode);
            let always_warn_for_eol = eol_value == Some(b"crlf".as_slice());
            let warning = if (safe_enabled || always_warn_for_eol) && content != roundtrip {
                let has_crlf = content.windows(2).any(|pair| pair == b"\r\n");
                let has_lf = content.iter().enumerate().any(|(index, byte)| {
                    *byte == b'\n' && (index == 0 || content[index - 1] != b'\r')
                });
                let (from, to) = if smudge_crlf && has_lf {
                    ("LF", "CRLF")
                } else if has_crlf {
                    ("CRLF", "LF")
                } else {
                    ("LF", "CRLF")
                };
                if !safecrlf_warn_only && is_true(&safe_mode) {
                    return Err(Error::fatal(format!(
                        "{from} would be replaced by {to} in {}",
                        String::from_utf8_lossy(path)
                    )));
                }
                Some(format!(
                    "warning: in the working copy of '{}', {from} will be replaced by {to} the next time Git touches it\n",
                    String::from_utf8_lossy(path)
                ))
            } else {
                None
            };
            Ok((cleaned, warning))
        }
        WorktreeConversion::Smudge if smudge_crlf => {
            let text_unspecified =
                text.is_none() || matches!(text, Some(AttributeValue::Unspecified));
            let crlf_unspecified =
                crlf.is_none() || matches!(crlf, Some(AttributeValue::Unspecified));
            let auto_text = text_auto || (autocrlf_enabled && text_unspecified && crlf_unspecified);
            let has_crlf = content.windows(2).any(|pair| pair == b"\r\n");
            if auto_text && eol_value.is_none() && has_crlf {
                Ok((content.to_vec(), None))
            } else {
                Ok((add_crlf(content), None))
            }
        }
        WorktreeConversion::Smudge => Ok((content.to_vec(), None)),
    }
}

fn normalize_crlf(content: &[u8]) -> Vec<u8> {
    let mut cleaned = Vec::with_capacity(content.len());
    let mut index = 0;
    while index < content.len() {
        if content[index] == b'\r' && content.get(index + 1) == Some(&b'\n') {
            index += 1;
        }
        cleaned.push(content[index]);
        index += 1;
    }
    cleaned
}

fn add_crlf(content: &[u8]) -> Vec<u8> {
    let mut smudged = Vec::with_capacity(content.len());
    for (index, byte) in content.iter().copied().enumerate() {
        if byte == b'\n' && (index == 0 || content[index - 1] != b'\r') {
            smudged.push(b'\r');
        }
        smudged.push(byte);
    }
    smudged
}

fn collapse_ident(content: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(content.len());
    let mut offset = 0;
    while let Some(start) = content[offset..]
        .windows(4)
        .position(|part| part == b"$Id:")
    {
        let start = offset + start;
        output.extend_from_slice(&content[offset..start]);
        if let Some(end) = content[start + 4..].iter().position(|byte| *byte == b'$') {
            output.extend_from_slice(b"$Id$");
            offset = start + 4 + end + 1;
        } else {
            output.extend_from_slice(&content[start..]);
            return output;
        }
    }
    output.extend_from_slice(&content[offset..]);
    output
}

fn expand_ident(content: &[u8], hash: HashKind) -> Vec<u8> {
    let oid = GitObject {
        kind: ObjectKind::Blob,
        data: content.to_vec(),
    }
    .oid(hash)
    .to_hex();
    let mut replacement = b"$Id: ".to_vec();
    replacement.extend_from_slice(oid.as_bytes());
    replacement.extend_from_slice(b" $");
    let mut output = Vec::with_capacity(content.len() + replacement.len());
    let mut offset = 0;
    while let Some(start) = content[offset..]
        .windows(4)
        .position(|part| part == b"$Id$")
    {
        let start = offset + start;
        output.extend_from_slice(&content[offset..start]);
        output.extend_from_slice(&replacement);
        offset = start + 4;
    }
    output.extend_from_slice(&content[offset..]);
    output
}

struct WorktreeAttributes<'a> {
    root: PathBuf,
    repo: &'a Repository,
    entries: Option<Vec<IndexEntry>>,
    prefer_entries: bool,
}

impl<'a> WorktreeAttributes<'a> {
    fn new(root: PathBuf, repo: &'a Repository) -> Self {
        Self {
            root,
            repo,
            entries: repo.read_index().ok().map(|index| index.entries),
            prefer_entries: false,
        }
    }

    fn with_entries(root: PathBuf, repo: &'a Repository, entries: &[IndexEntry]) -> Self {
        Self {
            root,
            repo,
            entries: Some(entries.to_vec()),
            prefer_entries: true,
        }
    }

    fn read_index_attribute(&self, path: &[u8]) -> Option<Vec<u8>> {
        let entry = self
            .entries
            .as_ref()?
            .iter()
            .find(|entry| entry.path == path)?;
        self.repo
            .read_object(&entry.oid)
            .ok()
            .filter(|object| object.kind == ObjectKind::Blob)
            .map(|object| object.data)
    }
}

impl AttributeFileProvider for WorktreeAttributes<'_> {
    fn read_attribute_file(&self, path: &[u8]) -> Option<Vec<u8>> {
        if !(path == b".gitattributes" || path.ends_with(b"/.gitattributes")) {
            return None;
        }
        if self.prefer_entries {
            return self.read_index_attribute(path);
        }
        let os_path = PathBuf::from(os_string(path));
        let full_path = if os_path.is_absolute() {
            os_path
        } else {
            self.root.join(&os_path)
        };
        fs::read(full_path)
            .ok()
            .or_else(|| self.read_index_attribute(path))
    }
}

/// Read a work-tree path as a Git blob, retaining symlink targets as blob data.
pub fn read_worktree_file(
    path: &Path,
    file_mode: bool,
    symlinks: bool,
) -> Result<(Vec<u8>, u32, fs::Metadata)> {
    let metadata = fs::symlink_metadata(path)?;
    let (data, mode) = if metadata.file_type().is_symlink() && symlinks {
        (path_bytes(&fs::read_link(path)?), MODE_SYMLINK)
    } else if metadata.is_file() || metadata.file_type().is_symlink() {
        let data = fs::read(path)?;
        let mode = if metadata.file_type().is_symlink() {
            MODE_REGULAR
        } else if file_mode && is_executable(&metadata) {
            MODE_EXECUTABLE
        } else {
            MODE_REGULAR
        };
        (data, mode)
    } else {
        return Err(Error::fatal("not a regular file"));
    };
    Ok((data, mode, metadata))
}

/// Fill index stat fields from metadata after a successful content read.
pub fn apply_stat(entry: &mut IndexEntry, metadata: &fs::Metadata) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        entry.ctime_seconds = metadata.ctime().max(0) as u32;
        entry.ctime_nanoseconds = metadata.ctime_nsec().max(0) as u32;
        entry.mtime_seconds = metadata.mtime().max(0) as u32;
        entry.mtime_nanoseconds = metadata.mtime_nsec().max(0) as u32;
        entry.dev = metadata.dev() as u32;
        entry.ino = metadata.ino() as u32;
        entry.uid = metadata.uid();
        entry.gid = metadata.gid();
        entry.size = metadata.len().min(u64::from(u32::MAX)) as u32;
    }
    #[cfg(not(unix))]
    {
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
        if let Some(modified) = modified {
            entry.mtime_seconds = modified.as_secs().min(u64::from(u32::MAX)) as u32;
            entry.mtime_nanoseconds = modified.subsec_nanos();
        }
        entry.size = metadata.len().min(u64::from(u32::MAX)) as u32;
    }
}

/// Compare cached stat data to the work tree, checking content whenever stat
/// data matches so same-timestamp/size updates cannot evade the racy check.
pub fn entry_matches_worktree(
    entry: &IndexEntry,
    path: &Path,
    file_mode: bool,
    symlinks: bool,
) -> Result<bool> {
    let Ok((data, mode, metadata)) = read_worktree_file(path, file_mode, symlinks) else {
        return Ok(false);
    };
    let mut current = entry.clone();
    apply_stat(&mut current, &metadata);
    current.mode = mode;
    if !file_mode && entry.mode & 0o170000 == 0o100000 {
        current.mode = entry.mode;
    }
    if current.mode != entry.mode {
        return Ok(false);
    }
    // Hash even on an exact stat match: this is conservative and handles racy
    // timestamps without relying on timestamp granularity.
    Ok(entry.oid
        == GitObject {
            kind: ObjectKind::Blob,
            data,
        }
        .oid(entry.oid.kind()))
}

/// Compare a worktree path after applying the repository's clean conversion
/// when its raw bytes do not already match the indexed blob.
pub fn entry_matches_worktree_with_conversion(
    repo: &Repository,
    entry: &IndexEntry,
    path: &Path,
    repo_path: &[u8],
    file_mode: bool,
    symlinks: bool,
) -> Result<bool> {
    entry_matches_worktree_with_conversion_and_index_mtime(
        repo, entry, path, repo_path, file_mode, symlinks, None,
    )
}

/// Compare a worktree path using the index's modification time to avoid
/// reading unchanged files whose cached stat data is safely older than the
/// index.
pub fn entry_matches_worktree_with_conversion_and_index_mtime(
    repo: &Repository,
    entry: &IndexEntry,
    path: &Path,
    repo_path: &[u8],
    file_mode: bool,
    symlinks: bool,
    index_mtime: Option<SystemTime>,
) -> Result<bool> {
    if index_mtime.is_some_and(|mtime| cached_stat_matches(entry, path, file_mode, symlinks, mtime))
    {
        return Ok(true);
    }
    let Ok((data, mode, metadata)) = read_worktree_file(path, file_mode, symlinks) else {
        return Ok(false);
    };
    let mut current = entry.clone();
    apply_stat(&mut current, &metadata);
    current.mode = mode;
    if !file_mode && entry.mode & 0o170000 == 0o100000 {
        current.mode = entry.mode;
    }
    if current.mode != entry.mode {
        return Ok(false);
    }
    let hash = |data| {
        GitObject {
            kind: ObjectKind::Blob,
            data,
        }
        .oid(entry.oid.kind())
    };
    if hash(data.clone()) == entry.oid {
        return Ok(true);
    }
    if mode == MODE_SYMLINK {
        return Ok(false);
    }
    let cleaned = repo.convert_worktree_content(repo_path, &data, WorktreeConversion::Clean)?;
    Ok(hash(cleaned) == entry.oid)
}

fn cached_stat_matches(
    entry: &IndexEntry,
    path: &Path,
    file_mode: bool,
    symlinks: bool,
    index_mtime: SystemTime,
) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    let Ok(modified) = metadata.modified() else {
        return false;
    };
    if modified >= index_mtime || (!metadata.is_file() && !metadata.file_type().is_symlink()) {
        return false;
    }
    let mode = if metadata.file_type().is_symlink() && symlinks {
        MODE_SYMLINK
    } else if file_mode && is_executable(&metadata) {
        MODE_EXECUTABLE
    } else {
        MODE_REGULAR
    };
    let mut current = entry.clone();
    apply_stat(&mut current, &metadata);
    current.mode = mode;
    if !file_mode && entry.mode & 0o170000 == 0o100000 {
        current.mode = entry.mode;
    }
    current.ctime_seconds == entry.ctime_seconds
        && current.ctime_nanoseconds == entry.ctime_nanoseconds
        && current.mtime_seconds == entry.mtime_seconds
        && current.mtime_nanoseconds == entry.mtime_nanoseconds
        && current.dev == entry.dev
        && current.ino == entry.ino
        && current.uid == entry.uid
        && current.gid == entry.gid
        && current.size == entry.size
        && current.mode == entry.mode
}

/// Remove non-directory ancestors that would redirect a checkout through a
/// file or symlink instead of creating the requested repository path.
pub fn prepare_worktree_path(root: &Path, path: &Path) -> Result<()> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| Error::fatal("worktree path is outside repository"))?;
    let mut parent = root.to_path_buf();
    for component in relative.parent().into_iter().flat_map(Path::components) {
        parent.push(component);
        match fs::symlink_metadata(&parent) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
            Ok(_) => remove_worktree_file(root, &parent)?,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Create a working-tree file or symlink from a blob object.
pub fn remove_worktree_file(root: &Path, path: &Path) -> Result<()> {
    let Ok(relative) = path.strip_prefix(root) else {
        return Err(Error::fatal("worktree path is outside repository"));
    };
    let mut parent = root.to_path_buf();
    for component in relative.parent().into_iter().flat_map(Path::components) {
        parent.push(component);
        match fs::symlink_metadata(&parent) {
            Ok(metadata) if metadata.file_type().is_symlink() => return Ok(()),
            Ok(metadata) if !metadata.is_dir() => return Ok(()),
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        }
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_dir() => fs::remove_file(path)?,
        Ok(_) => return Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) => {}
        Err(error) => return Err(error.into()),
    }
    let mut parent = path.parent();
    while let Some(directory) = parent {
        if directory == root {
            break;
        }
        match fs::remove_dir(directory) {
            Ok(()) => parent = directory.parent(),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound
                        | std::io::ErrorKind::NotADirectory
                        | std::io::ErrorKind::DirectoryNotEmpty
                ) =>
            {
                break;
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

pub fn checkout_blob(
    path: &Path,
    entry: &IndexEntry,
    data: &[u8],
    symlinks: bool,
    force: bool,
) -> Result<()> {
    if entry.mode & 0o170000 == 0o160000 {
        return Err(Error::fatal("cannot checkout submodule"));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if path.exists() || fs::symlink_metadata(path).is_ok() {
        if !force {
            return Err(Error::fatal(format!(
                "{} already exists, no checkout",
                path.display()
            )));
        }
        if fs::symlink_metadata(path)?.is_dir() {
            fs::remove_dir_all(path)?;
        } else {
            fs::remove_file(path)?;
        }
    }
    if entry.mode & 0o170000 == MODE_SYMLINK && symlinks {
        #[cfg(unix)]
        std::os::unix::fs::symlink(os_string(data), path)?;
        #[cfg(not(unix))]
        fs::write(path, data)?;
    } else {
        fs::write(path, data)?;
        #[cfg(unix)]
        if entry.mode & 0o111 != 0 {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}

pub fn worktree_path(root: &Path, index_path: &[u8]) -> PathBuf {
    root.join(os_string(index_path))
}

fn configured_index_version(repo: &Repository) -> Result<u32> {
    if let Some(value) = env::var_os("GIT_INDEX_VERSION") {
        let text = value.to_string_lossy();
        return text
            .parse()
            .map_err(|_| Error::fatal("invalid GIT_INDEX_VERSION"));
    }
    let config = Config::read_all(Some(repo))?;
    config
        .value("index.version")
        .map(|value| {
            value
                .parse()
                .map_err(|_| Error::fatal("invalid index.version"))
        })
        .unwrap_or(Ok(2))
}

fn skip_hash_enabled(repo: &Repository) -> Result<bool> {
    Ok(Config::read_all(Some(repo))?
        .value("index.skipHash")
        .is_some_and(crate::config::is_true))
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.as_os_str().as_bytes().to_vec()
}
#[cfg(not(unix))]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().as_bytes().to_vec()
}

#[cfg(unix)]
fn os_string(bytes: &[u8]) -> std::ffi::OsString {
    std::ffi::OsString::from_vec(bytes.to_vec())
}
#[cfg(not(unix))]
fn os_string(bytes: &[u8]) -> std::ffi::OsString {
    std::ffi::OsString::from(String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(unix)]
fn is_executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}
#[cfg(not(unix))]
fn is_executable(_metadata: &fs::Metadata) -> bool {
    false
}

/// Return the canonical index mode for a regular work-tree file.
pub fn regular_mode(executable: bool) -> u32 {
    if executable {
        MODE_EXECUTABLE
    } else {
        MODE_REGULAR
    }
}

#[allow(dead_code)]
pub fn hash_kind(repo: &Repository) -> HashKind {
    repo.hash
}

/// Unix path bytes for CLI pathspecs.
#[cfg(unix)]
pub fn os_bytes(path: &std::ffi::OsStr) -> &[u8] {
    path.as_bytes()
}
#[cfg(not(unix))]
pub fn os_bytes(path: &std::ffi::OsStr) -> &[u8] {
    path.to_str().unwrap_or("").as_bytes()
}

/// Current worktree path, or a fatal error for bare repositories.
pub fn require_worktree(repo: &Repository) -> Result<&Path> {
    repo.worktree
        .as_deref()
        .ok_or_else(|| Error::fatal("this operation must be run in a work tree"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(label: &str) -> PathBuf {
        env::temp_dir().join(format!("ori-worktree-{label}-{}", std::process::id()))
    }

    #[test]
    fn content_check_catches_same_size_worktree_edits() {
        let path = temp_path("racy");
        let _ = fs::remove_file(&path);
        fs::write(&path, b"old\n").unwrap();
        let metadata = fs::symlink_metadata(&path).unwrap();
        let mut entry = IndexEntry {
            ctime_seconds: 0,
            ctime_nanoseconds: 0,
            mtime_seconds: 0,
            mtime_nanoseconds: 0,
            dev: 0,
            ino: 0,
            mode: MODE_REGULAR,
            uid: 0,
            gid: 0,
            size: 4,
            oid: GitObject {
                kind: ObjectKind::Blob,
                data: b"old\n".to_vec(),
            }
            .oid(HashKind::Sha1),
            flags: EntryFlags::default(),
            path: b"file".to_vec(),
        };
        apply_stat(&mut entry, &metadata);
        fs::write(&path, b"new\n").unwrap();
        assert!(!entry_matches_worktree(&entry, &path, true, true).unwrap());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn cached_stat_fast_path_requires_matching_metadata_before_index_time() {
        use std::time::Duration;

        let path = temp_path("cached-stat");
        let _ = fs::remove_file(&path);
        fs::write(&path, b"same\n").unwrap();
        let metadata = fs::symlink_metadata(&path).unwrap();
        let mut entry = IndexEntry {
            ctime_seconds: 0,
            ctime_nanoseconds: 0,
            mtime_seconds: 0,
            mtime_nanoseconds: 0,
            dev: 0,
            ino: 0,
            mode: MODE_REGULAR,
            uid: 0,
            gid: 0,
            size: 5,
            oid: GitObject {
                kind: ObjectKind::Blob,
                data: b"same\n".to_vec(),
            }
            .oid(HashKind::Sha1),
            flags: EntryFlags::default(),
            path: b"file".to_vec(),
        };
        apply_stat(&mut entry, &metadata);
        let modified = metadata.modified().unwrap();
        let safely_later = modified + Duration::from_secs(2);
        assert!(cached_stat_matches(&entry, &path, true, true, safely_later));
        assert!(!cached_stat_matches(&entry, &path, true, true, modified));

        fs::write(&path, b"evil\n").unwrap();
        let changed_mtime = fs::metadata(&path).unwrap().modified().unwrap();
        assert!(!cached_stat_matches(
            &entry,
            &path,
            true,
            true,
            changed_mtime + Duration::from_secs(2),
        ));
        let _ = fs::remove_file(path);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_worktree_content_is_the_link_target() {
        use std::os::unix::fs::symlink;
        let path = temp_path("symlink");
        let _ = fs::remove_file(&path);
        symlink("target", &path).unwrap();
        let (data, mode, _) = read_worktree_file(&path, true, true).unwrap();
        assert_eq!(data, b"target");
        assert_eq!(mode, MODE_SYMLINK);
        let _ = fs::remove_file(path);
    }
}
