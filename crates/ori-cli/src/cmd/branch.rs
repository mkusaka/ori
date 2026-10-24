use std::ffi::OsString;
use std::fs;

use ori_core::config::write_lockfile;
use ori_core::repo::Repository;
use ori_core::{Error, Result};

pub fn run(args: &[OsString]) -> Result<()> {
    let values = args
        .iter()
        .map(|a| {
            a.to_str()
                .ok_or_else(|| Error::Usage("error: invalid branch argument".into()))
        })
        .collect::<Result<Vec<_>>>()?;
    let Some(mode) = values.first() else {
        return Err(Error::Usage("error: branch operation is required".into()));
    };
    if *mode != "-m" && *mode != "--move" {
        return Err(Error::fatal("only branch -m is implemented by ori"));
    }
    let names = &values[1..];
    if names.is_empty() || names.len() > 2 {
        return Err(Error::Usage(
            "error: branch -m requires a new branch name".into(),
        ));
    }
    let repo = Repository::discover()?;
    let head = fs::read_to_string(repo.git_dir.join("HEAD"))?;
    let Some(current) = head.trim().strip_prefix("ref: refs/heads/") else {
        return Err(Error::fatal(
            "cannot rename the current branch while not on a branch",
        ));
    };
    let (old, new) = if names.len() == 1 {
        (current, names[0])
    } else {
        (names[0], names[1])
    };
    if current != old {
        return Err(Error::fatal(format!("branch '{old}' not found")));
    }
    if new.is_empty()
        || new.contains([' ', '~', '^', ':', '?', '*', '[', '\\'])
        || new.contains("..")
        || new.ends_with('/')
        || new.ends_with(".lock")
    {
        return Err(Error::fatal(format!("'{new}' is not a valid branch name")));
    }
    let head_path = repo.git_dir.join("HEAD");
    write_lockfile(&head_path, format!("ref: refs/heads/{new}\n").as_bytes())?;
    let old_ref = repo.common_dir.join("refs/heads").join(old);
    let new_ref = repo.common_dir.join("refs/heads").join(new);
    if old_ref.exists() {
        if let Some(parent) = new_ref.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(old_ref, new_ref)?;
    }
    Ok(())
}
