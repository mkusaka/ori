//! Centralized fsync policy for repository writes.

use std::collections::HashSet;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::config::{Config, canonical_bool, is_true};
use crate::repo::Repository;
use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Component {
    LooseObject,
    Pack,
    PackMetadata,
    CommitGraph,
    Index,
    Reference,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    Fsync,
    WriteoutOnly,
    Batch,
}

/// A resolved policy should be loaded once for a multi-file operation.
#[derive(Clone, Debug)]
pub struct Policy {
    enabled: HashSet<Component>,
    method: Method,
    dummy_dir: Option<PathBuf>,
}

impl Policy {
    pub(crate) fn from_config(config: &Config, repo: Option<&Repository>) -> Self {
        let mut enabled = default_components();
        if let Some(value) = config.value("core.fsync") {
            enabled = parse_components(value, enabled);
        }
        if config.value("core.fsyncObjectFiles").is_some_and(is_true) {
            enabled.insert(Component::LooseObject);
        }

        let method = match config
            .value("core.fsyncMethod")
            .unwrap_or(default_method_name())
            .to_ascii_lowercase()
            .as_str()
        {
            "fsync" => Method::Fsync,
            "writeout-only" => Method::WriteoutOnly,
            "batch" => Method::Batch,
            value => {
                // Config parsing is infallible; preserve an invalid value for a
                // later, explicit validation error in load_validated instead.
                let _ = value;
                Method::Fsync
            }
        };
        Self {
            enabled,
            method,
            dummy_dir: repo.map(|repo| repo.git_dir.clone()),
        }
    }

    pub fn load_validated(repo: Option<&Repository>) -> Result<Self> {
        let config = Config::read_all(repo)?;
        Self::validate_config(&config)?;
        Ok(Self::from_config(&config, repo))
    }

    pub fn validate_config(config: &Config) -> Result<()> {
        if let Some(value) = config.value("core.fsync") {
            for item in value
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
            {
                let name = item.strip_prefix('-').unwrap_or(item);
                if name != "none" && components_for(name).is_empty() {
                    return Err(Error::fatal(format!(
                        "invalid value for 'core.fsync': '{name}'"
                    )));
                }
            }
        }
        if let Some(value) = config.value("core.fsyncObjectFiles") {
            canonical_bool(value)?;
        }
        if let Some(value) = config.value("core.fsyncMethod")
            && !matches!(
                value.to_ascii_lowercase().as_str(),
                "fsync" | "writeout-only" | "batch"
            )
        {
            return Err(Error::fatal(format!(
                "invalid value for 'core.fsyncMethod': '{value}'"
            )));
        }
        Ok(())
    }

    pub fn disabled() -> Self {
        Self {
            enabled: HashSet::new(),
            method: Method::Fsync,
            dummy_dir: None,
        }
    }

    fn should_sync(&self, component: Component) -> bool {
        self.enabled.contains(&component)
            && env::var_os("GIT_TEST_FSYNC").as_deref() != Some(std::ffi::OsStr::new("0"))
    }
}

/// Sync a file according to the repository's resolved `core.fsync` policy.
/// The only direct calls to File sync methods in the workspace belong here.
#[allow(clippy::disallowed_methods)]
pub fn sync(file: &File, component: Component, policy: &Policy) -> Result<()> {
    if !policy.should_sync(component) {
        return Ok(());
    }

    match (policy.method, component) {
        (Method::WriteoutOnly, _) => file.sync_data().map_err(Into::into),
        (Method::Batch, Component::LooseObject) => {
            file.sync_data()?;
            flush_batch(policy)
        }
        // Git's batch method is scoped to loose objects; every other enabled
        // component has the durability of the regular fsync method.
        _ => {
            #[cfg(unix)]
            {
                use std::os::fd::AsRawFd;
                // Deliberately use fsync(2), not macOS F_FULLFSYNC.
                let result = unsafe { libc::fsync(file.as_raw_fd()) };
                if result == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error().into())
                }
            }
            #[cfg(windows)]
            {
                file.sync_all().map_err(Into::into)
            }
            #[cfg(not(any(unix, windows)))]
            {
                file.sync_all().map_err(Into::into)
            }
        }
    }
}

fn flush_batch(policy: &Policy) -> Result<()> {
    static NEXT_DUMMY: AtomicU64 = AtomicU64::new(0);
    let directory = policy
        .dummy_dir
        .as_deref()
        .unwrap_or_else(|| std::path::Path::new("."));
    let dummy = directory.join(format!(
        "ori-fsync-batch-{}-{}",
        std::process::id(),
        NEXT_DUMMY.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dummy)?;
        file.write_all(b"\0")?;
        let flush_policy = Policy {
            enabled: HashSet::from([Component::Pack]),
            method: Method::Fsync,
            dummy_dir: None,
        };
        sync(&file, Component::Pack, &flush_policy)
    })();
    let _ = fs::remove_file(dummy);
    result
}

fn default_method_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "writeout-only"
    } else {
        "fsync"
    }
}

fn default_components() -> HashSet<Component> {
    // The documented default is committed,-loose-object. `committed` expands
    // to objects, leaving only pack files after loose objects are removed.
    HashSet::from([Component::Pack])
}

fn parse_components(value: &str, mut enabled: HashSet<Component>) -> HashSet<Component> {
    if value.is_empty() {
        return default_components();
    }
    for item in value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        if item == "none" {
            enabled.clear();
            continue;
        }
        let (remove, name) = item
            .strip_prefix('-')
            .map_or((false, item), |name| (true, name));
        let components = components_for(name);
        if remove {
            for component in components {
                enabled.remove(component);
            }
        } else {
            enabled.extend(components);
        }
    }
    enabled
}

fn components_for(name: &str) -> &'static [Component] {
    use Component::{CommitGraph, Index, LooseObject, Pack, PackMetadata, Reference};
    match name {
        "loose-object" => &[LooseObject],
        "pack" => &[Pack],
        "pack-metadata" => &[PackMetadata],
        "commit-graph" => &[CommitGraph],
        "index" => &[Index],
        "reference" => &[Reference],
        "objects" | "committed" => &[LooseObject, Pack],
        "derived-metadata" => &[PackMetadata, CommitGraph],
        "added" => &[LooseObject, Pack, Index],
        "all" => &[
            LooseObject,
            Pack,
            PackMetadata,
            CommitGraph,
            Index,
            Reference,
        ],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_policy(value: Option<&str>, legacy: Option<&str>) -> Policy {
        let mut config = Config::default();
        if let Some(value) = value {
            config
                .push_pair("core.fsync", Some(value.to_owned()), "test", "local")
                .unwrap();
        }
        if let Some(value) = legacy {
            config
                .push_pair(
                    "core.fsyncObjectFiles",
                    Some(value.to_owned()),
                    "test",
                    "local",
                )
                .unwrap();
        }
        Policy::from_config(&config, None)
    }

    #[test]
    fn default_policy_matches_committed_without_loose_objects() {
        let policy = make_policy(None, None);
        assert!(policy.enabled.contains(&Component::Pack));
        assert!(!policy.enabled.contains(&Component::LooseObject));
        assert!(!policy.enabled.contains(&Component::Reference));
    }

    #[test]
    fn fsync_components_apply_aggregates_resets_and_removals() {
        let policy = make_policy(Some("none,added,-loose-object,reference"), None);
        assert!(!policy.enabled.contains(&Component::LooseObject));
        assert!(policy.enabled.contains(&Component::Pack));
        assert!(policy.enabled.contains(&Component::Index));
        assert!(policy.enabled.contains(&Component::Reference));

        let reset = make_policy(Some("all,none"), None);
        assert!(reset.enabled.is_empty());
        let empty = make_policy(Some(""), None);
        assert_eq!(empty.enabled, default_components());
    }

    #[test]
    fn deprecated_object_setting_enables_loose_object_hardening() {
        let policy = make_policy(None, Some("true"));
        assert!(policy.enabled.contains(&Component::LooseObject));
    }

    #[test]
    fn method_defaults_and_values_are_recognized() {
        let default = make_policy(None, None);
        assert_eq!(
            default.method,
            if cfg!(target_os = "macos") {
                Method::WriteoutOnly
            } else {
                Method::Fsync
            }
        );
        for value in ["fsync", "writeout-only", "batch"] {
            let config =
                Config::parse(&format!("[core]\nfsyncMethod = {value}\n"), "test", "local")
                    .unwrap();
            let want = match value {
                "fsync" => Method::Fsync,
                "writeout-only" => Method::WriteoutOnly,
                "batch" => Method::Batch,
                _ => unreachable!(),
            };
            assert_eq!(Policy::from_config(&config, None).method, want);
        }
    }
}
