use std::ffi::OsString;

use ori_core::refs::{ExpectedValue, RefChange, RefValue, valid_refname};
use ori_core::repo::Repository;
use ori_core::{Error, Result};

const USAGE: &str = "usage: git checkout --orphan <new-branch>";

/// The orphan checkout form creates an unborn branch by changing HEAD without
/// updating the index or work tree. Other checkout modes are not implemented.
pub fn run(args: &[OsString]) -> Result<()> {
    if args.len() != 2 || args[0].to_str() != Some("--orphan") {
        return Err(Error::Usage(format!("{USAGE}\n")));
    }
    let branch = args[1]
        .to_str()
        .ok_or_else(|| Error::fatal("invalid branch name"))?;
    let name = format!("refs/heads/{branch}");
    if !valid_refname(&name, false, false) {
        return Err(Error::fatal(format!(
            "'{branch}' is not a valid branch name"
        )));
    }
    let repo = Repository::discover()?;
    if repo.ref_exists(&name)? {
        return Err(Error::fatal(format!(
            "a branch named '{branch}' already exists"
        )));
    }
    let expected = match repo.read_ref_value("HEAD")? {
        Some(RefValue::Symbolic(target)) => ExpectedValue::Symbolic(target),
        Some(RefValue::Oid(oid)) => ExpectedValue::Oid(oid),
        None => ExpectedValue::Missing,
    };
    repo.apply_ref_transaction(
        &[RefChange {
            name: "HEAD".into(),
            new_value: Some(RefValue::Symbolic(name)),
            expected,
            verify_only: false,
            no_deref: true,
            create_reflog: false,
        }],
        Some("checkout: moving to --orphan"),
    )
}
