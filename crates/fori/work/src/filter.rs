use fori_core::{Error, Result, child};
use fori_repo::{Attribute, Repository};
use std::{ffi::OsStr, io::Write, os::unix::ffi::OsStrExt};
fn command(cmd: &[u8], path: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = cmd;
    while let Some(i) = memchr::memchr(b'%', rest) {
        let (before, after) = rest.split_at(i);
        out.extend_from_slice(before);
        match after {
            [b'%', b'f', tail @ ..] => {
                out.push(b'\'');
                for &b in path {
                    if matches!(b, b'\'' | b'!') {
                        out.extend_from_slice(&[b'\'', b'\\', b, b'\''])
                    } else {
                        out.push(b)
                    }
                }
                out.push(b'\'');
                rest = tail
            }
            [b'%', b'%', tail @ ..] => {
                out.push(b'%');
                rest = tail
            }
            [_, tail @ ..] => {
                out.push(b'%');
                rest = tail
            }
            _ => break,
        }
    }
    out.extend_from_slice(rest);
    out
}
use crate::process::{Direction, FilterMeta, Filters};
#[derive(Default)]
pub struct SmudgeFilters(pub(crate) Filters);
impl SmudgeFilters {
    /// Synchronous checkout does not grant can-delay to a process driver.
    pub fn apply(
        &mut self,
        repo: &Repository,
        driver: &[u8],
        name: &[u8],
        meta: FilterMeta<'_>,
        data: &mut Vec<u8>,
    ) -> Result<bool> {
        apply(&mut self.0, repo, driver, name, Direction::Smudge(meta), data)
    }
}
pub(crate) fn clean(
    filters: &mut crate::process::Filters,
    repo: &Repository,
    attribute: Attribute<'_>,
    name: &[u8],
    data: &mut Vec<u8>,
) -> Result<bool> {
    let Attribute::Value(driver) = attribute else { return Ok(false) };
    apply(filters, repo, driver, name, Direction::Clean, data)
}
fn apply(
    filters: &mut Filters,
    repo: &Repository,
    driver: &[u8],
    name: &[u8],
    direction: Direction<'_>,
    data: &mut Vec<u8>,
) -> Result<bool> {
    let failure = || {
        let path = String::from_utf8_lossy(name);
        let label = String::from_utf8_lossy(driver);
        Error::invalid(match direction {
            Direction::Clean => format!("{path}: clean filter '{label}' failed"),
            Direction::Smudge(_) => format!("{path}: smudge filter {label} failed"),
        })
    };
    let Some(driver) = repo.policies()?.conversion.driver(driver) else { return Ok(false) };
    let required = driver.required;
    if let Some(cmd) = driver.process.as_deref().filter(|p| !p.is_empty()) {
        return filters
            .apply(direction, repo, cmd, name, data, required)
            .map_err(|e| if required { failure() } else { e });
    }
    let command_line = match direction {
        Direction::Clean => &driver.clean,
        Direction::Smudge(_) => &driver.smudge,
    };
    let Some(cmd) = command_line.as_deref().filter(|s| !s.is_empty()) else {
        if required {
            return Err(failure());
        }
        return Ok(false);
    };
    let expanded = command(cmd, name);
    let program = OsStr::from_bytes(&expanded);
    let mut process = child::shell(program, false);
    repo.child_env(&mut process);
    process.current_dir(repo.layout.worktree.as_ref().ok_or_else(|| Error::invalid("missing worktree"))?);
    let output = child::capture(process, data)?;
    std::io::stderr().write_all(&output.stderr).map_err(|e| Error::io("filter stderr", "stderr", e))?;
    if output.status.success() {
        *data = output.stdout
    } else {
        let cmd = String::from_utf8_lossy(cmd);
        let mut stderr = std::io::stderr().lock();
        child::report_signal(program, output.status);
        let code = child::exit_code(output.status);
        let _ = writeln!(stderr, "error: external filter '{cmd}' failed {code}");
        let _ = writeln!(stderr, "error: external filter '{cmd}' failed");
        if required {
            return Err(failure());
        }
    }
    Ok(true)
}
