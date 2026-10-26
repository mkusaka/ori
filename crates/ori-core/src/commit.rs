//! Commit creation from the repository index and atomic ref/reflog updates.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::fsync::{self, Component as FsyncComponent, Policy as FsyncPolicy};
use crate::ident::Identity;
use crate::object::typed::Commit;
use crate::repo::Repository;
use crate::{Error, ObjectId, Result};

impl Repository {
    /// Create a commit whose tree is built from the index, then atomically move
    /// HEAD (or its symbolic target) and append the corresponding reflogs.
    #[allow(clippy::too_many_arguments)] // Mirrors the independently meaningful commit fields.
    pub fn commit_index(
        &self,
        index: &crate::index::Index,
        parents: Vec<ObjectId>,
        author: Identity,
        committer: Identity,
        extra_headers: Vec<Vec<u8>>,
        message: Vec<u8>,
        reflog_message: &str,
    ) -> Result<(ObjectId, ObjectId)> {
        let tree = self.write_tree_from_index(index, false)?;
        let commit = Commit {
            tree,
            parents,
            author,
            committer: committer.clone(),
            extra_headers,
            message,
        };
        let oid = self.write_object(&commit.into_object(self.hash)?)?;
        self.update_head(oid, &committer, reflog_message)?;
        Ok((oid, tree))
    }

    pub fn create_branch_ref(&self, name: &str, oid: ObjectId, force: bool) -> Result<()> {
        let path = self.common_dir.join("refs/heads").join(name);
        if path.exists() && !force {
            return Err(Error::fatal(format!(
                "a branch named '{name}' already exists"
            )));
        }
        let policy = FsyncPolicy::load_validated(Some(self))?;
        write_ref_lock(&path, format!("{oid}\n").as_bytes(), &policy)
    }

    pub fn set_symbolic_head(&self, target: &str) -> Result<()> {
        let policy = FsyncPolicy::load_validated(Some(self))?;
        write_ref_lock(
            &self.git_dir.join("HEAD"),
            format!("ref: {target}\n").as_bytes(),
            &policy,
        )
    }

    pub fn set_detached_head(&self, oid: ObjectId) -> Result<()> {
        let policy = FsyncPolicy::load_validated(Some(self))?;
        write_ref_lock(
            &self.git_dir.join("HEAD"),
            format!("{oid}\n").as_bytes(),
            &policy,
        )
    }

    pub fn log_head_rebase(
        &self,
        old: ObjectId,
        new: ObjectId,
        committer: &Identity,
        message: &str,
    ) -> Result<()> {
        let policy = FsyncPolicy::load_validated(Some(self))?;
        append_reflog(
            &self.git_dir.join("logs/HEAD"),
            &reflog_line(old, new, committer, message),
            &policy,
        )
    }

    pub fn log_head_checkout(
        &self,
        old: Option<ObjectId>,
        new: ObjectId,
        committer: &Identity,
        from: &str,
        to: &str,
    ) -> Result<()> {
        let policy = FsyncPolicy::load_validated(Some(self))?;
        let old = old.unwrap_or_else(|| ObjectId::null(self.hash));
        let message = format!("checkout: moving from {from} to {to}");
        append_reflog(
            &self.git_dir.join("logs/HEAD"),
            &reflog_line(old, new, committer, &message),
            &policy,
        )
    }

    /// Update the ref named by HEAD. The write side is intentionally kept in
    /// this one method so refs backend changes remain localized.
    pub fn update_head(&self, new: ObjectId, committer: &Identity, message: &str) -> Result<()> {
        let policy = FsyncPolicy::load_validated(Some(self))?;
        let head_path = self.git_dir.join("HEAD");
        let head = fs::read_to_string(&head_path).map_err(|e| e.to_string())?;
        let symbolic = head.trim().strip_prefix("ref: ");
        let (ref_name, ref_path, old) = if let Some(name) = symbolic {
            let path = self.common_dir.join(name);
            let old = read_oid(self, &path).or_else(|| self.resolve_ref(name).ok());
            (name.to_owned(), path, old)
        } else {
            (
                "HEAD".to_owned(),
                head_path.clone(),
                ObjectId::from_hex(self.hash, head.trim()).ok(),
            )
        };
        write_ref_lock(&ref_path, format!("{new}\n").as_bytes(), &policy)?;

        let old = old.unwrap_or_else(|| ObjectId::null(self.hash));
        let line = reflog_line(old, new, committer, message);
        let mut logs = vec![self.git_dir.join("logs/HEAD")];
        if ref_name != "HEAD" {
            logs.push(self.common_dir.join("logs").join(&ref_name));
        }
        for log in logs {
            append_reflog(&log, &line, &policy)?;
        }
        Ok(())
    }
}

fn read_oid(repo: &Repository, path: &Path) -> Option<ObjectId> {
    let value = fs::read_to_string(path).ok()?;
    ObjectId::from_hex(repo.hash, value.trim()).ok()
}

fn reflog_line(old: ObjectId, new: ObjectId, identity: &Identity, message: &str) -> Vec<u8> {
    let mut line = Vec::new();
    line.extend_from_slice(old.to_hex().as_bytes());
    line.push(b' ');
    line.extend_from_slice(new.to_hex().as_bytes());
    line.push(b' ');
    line.extend_from_slice(&identity.to_bytes());
    line.push(b'\t');
    line.extend_from_slice(message.as_bytes());
    line.push(b'\n');
    line
}

fn append_reflog(path: &Path, line: &[u8], policy: &FsyncPolicy) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock = suffixed(path, ".lock");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .map_err(|e| Error::fatal(format!("Unable to create '{}': {e}", lock.display())))?;
    let result = (|| -> Result<()> {
        if path.exists() {
            file.write_all(&fs::read(path)?)?;
        }
        file.write_all(line)?;
        fsync::sync(&file, FsyncComponent::Reference, policy)?;
        fs::rename(&lock, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(lock);
    }
    result
}

fn write_ref_lock(path: &Path, contents: &[u8], policy: &FsyncPolicy) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock = suffixed(path, ".lock");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .map_err(|e| Error::fatal(format!("Unable to create '{}': {e}", lock.display())))?;
    let result = (|| -> Result<()> {
        file.write_all(contents)?;
        fsync::sync(&file, FsyncComponent::Reference, policy)?;
        fs::rename(&lock, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(lock);
    }
    result
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Resolve the repository's current symbolic HEAD target, if any.
pub fn head_branch(repo: &Repository) -> Option<String> {
    let head = fs::read_to_string(repo.git_dir.join("HEAD")).ok()?;
    head.trim()
        .strip_prefix("ref: refs/heads/")
        .map(str::to_owned)
}

/// Config helper kept here for call sites that need effective local settings.
pub fn config(repo: &Repository) -> Result<Config> {
    Config::read_all(Some(repo))
}
