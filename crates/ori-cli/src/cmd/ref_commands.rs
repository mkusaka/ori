use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use ori_core::config::write_lockfile;
use ori_core::repo::Repository;
use ori_core::{Error, ObjectId, Result};

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!("error: {}", message.into()))
}

pub fn update_ref(args: &[OsString]) -> Result<()> {
    let mut delete = false;
    let mut no_deref = false;
    let mut values = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].to_string_lossy();
        match arg.as_ref() {
            "-d" | "--delete" => delete = true,
            "--no-deref" => no_deref = true,
            "-m" | "--message" => index += 1,
            "--create-reflog" | "--no-create-reflog" | "--stdin" | "--end-of-options" => {
                return Err(usage(format!("option {arg} is not supported")));
            }
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown option: {value}")));
            }
            value => values.push(value.to_owned()),
        }
        index += 1;
    }
    let expected = if delete { 1..=2 } else { 2..=3 };
    if !expected.contains(&values.len()) {
        return Err(usage(if delete {
            "update-ref -d requires a refname"
        } else {
            "update-ref requires a refname and new value"
        }));
    }
    let repo = Repository::discover()?;
    let name = &values[0];
    if !valid_refname(name) {
        return Err(Error::fatal(format!("'{name}' is not a valid ref")));
    }
    let target = ref_path(&repo.common_dir, name);
    if delete {
        if let Some(expected) = values.get(1) {
            let current = repo.resolve_ref(name)?;
            if current.to_hex() != *expected {
                return Err(Error::fatal("cannot lock ref: is at unexpected value"));
            }
        }
        match fs::remove_file(&target) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::fatal(format!(
                    "unable to delete '{name}': reference does not exist"
                )));
            }
            Err(error) => return Err(Error::fatal(error.to_string())),
        }
    }
    let new = repo
        .resolve_ref(&values[1])
        .or_else(|_| ObjectId::from_hex(repo.hash, &values[1]))?;
    if !new.is_null() {
        repo.read_object(&new).map_err(|_| {
            Error::fatal(format!(
                "trying to write ref '{name}' with nonexistent object {new}"
            ))
        })?;
    }
    if let Some(expected) = values.get(2) {
        let current = repo
            .resolve_ref(name)
            .unwrap_or_else(|_| ObjectId::null(repo.hash));
        let expected = ObjectId::from_hex(repo.hash, expected)?;
        if current != expected {
            return Err(Error::fatal(format!(
                "cannot lock ref '{name}': is at {current} but expected {expected}"
            )));
        }
    }
    if new.is_null() {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let _ = fs::remove_file(&target);
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let contents = format!("{new}\n");
    let _ = no_deref;
    write_lockfile(&target, contents.as_bytes())
}

fn ref_path(root: &Path, name: &str) -> PathBuf {
    root.join(name)
}

fn valid_refname(name: &str) -> bool {
    name.starts_with("refs/")
        && !name.contains("..")
        && !name.contains("@{")
        && !name.chars().any(|ch| "\\:*?[^~ ".contains(ch))
        && !name.split('/').any(|component| {
            component.is_empty() || component == "." || component.ends_with(".lock")
        })
}
