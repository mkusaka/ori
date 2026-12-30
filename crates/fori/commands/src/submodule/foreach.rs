//! Only the command line supplies executable text. Manifest values are
//! passed as environment data, never interpolated into a shell program.
use super::mapping;
use crate::{Context, ExitStatus, output_error, rev_parse, stage::Snapshot};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_repo::Repository;
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
};

struct Walk<'a> {
    quiet: bool,
    recursive: bool,
    super_prefix: &'a [u8],
    command: &'a [OsString],
    overrides: &'a [OsString],
    cwd: &'a Path,
    out: &'a mut dyn Write,
}

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString], mut quiet: bool, helper: bool) -> Result<ExitStatus> {
    const USAGE: &str = "usage: git submodule foreach [--quiet] [--recursive] [--] <command>

    -q, --[no-]quiet      suppress output of entering each submodule command
    --[no-]recursive      recurse into nested submodules\n\n";
    let mut recursive = false;
    let mut super_prefix = b"".as_slice();
    let mut command = Vec::new();
    let mut iter = args.iter();
    // The wrapper inserts -- before the command. Direct helper callers must supply it themselves.
    while let Some(arg) = iter.next() {
        match arg.as_bytes() {
            b"--" if helper => break,
            b"--recursive" => recursive = true,
            b"--no-recursive" if helper => recursive = false,
            b"-q" | b"--quiet" => quiet = true,
            b"--no-quiet" if helper => quiet = false,
            b"--no-super-prefix" if helper => super_prefix = b"",
            b"--super-prefix" if helper => {
                let Some(value) = iter.next() else {
                    eprintln!("error: option `super-prefix' requires a value");
                    return Ok(ExitStatus::Usage);
                };
                super_prefix = value.as_bytes();
            }
            v if helper && let Some(value) = v.strip_prefix(b"--super-prefix=") => super_prefix = value,
            v if !helper && v.starts_with(b"-") => return super::options::usage(),
            v if v.starts_with(b"-") && v != b"-" => {
                return super::options::helper_usage(ctx, v, USAGE, &[b"quiet", b"recursive"]);
            }
            _ => {
                command.push(arg.clone());
                if !helper {
                    break;
                }
            }
        }
    }
    command.extend(iter.cloned());
    if !super_prefix.is_empty() && !ctx.repo.layout.prefix.is_empty() {
        return Err(Error::unsupported("submodule foreach with both prefix and super-prefix"));
    }
    if ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"].iter().any(|name| std::env::var_os(name).is_some()) {
        let actual = Repository::discover_child(ctx.root()?, &ctx.overrides)?.layout;
        if actual.git_dir != ctx.repo.layout.git_dir || actual.common_dir != ctx.repo.layout.common_dir {
            return Err(Error::unsupported("redirected submodule foreach layout"));
        }
    }
    let mut walk = Walk {
        quiet,
        recursive,
        super_prefix,
        command: &command,
        overrides: &ctx.overrides,
        cwd: &ctx.cwd,
        out: ctx.out,
    };
    match ctx.repo.layout.format {
        Format::Sha1 => walk.visit::<Sha1>(&ctx.repo, 0)?,
        Format::Sha256 => walk.visit::<Sha256>(&ctx.repo, 0)?,
    }
    Ok(ExitStatus::Success)
}

pub(super) fn populated(repo: &Repository, root: &Path, path: &[u8], name: &[u8]) -> Result<Option<PathBuf>> {
    let dir = mapping::directory(root, path)?;
    let dot = dir.join(".git");
    match dot.symlink_metadata() {
        Ok(m) if m.is_file() => {
            let modules = mapping::directory(&repo.layout.git_dir, b"modules")?;
            let expected = mapping::directory(&modules, name)?;
            // Resolve the pointer without loading configuration from an
            // untrusted location outside this superproject.
            let actual =
                Repository::resolve_child_git_dir(&dir)?.ok_or_else(|| Error::invalid("invalid submodule gitfile"))?;
            if actual != expected {
                // Renaming the manifest section doesn't move an existing
                // path-named gitdir. Still require a checked modules child
                // and verify the old repository points back to this tree.
                if name == path || actual != mapping::directory(&modules, path)? {
                    return Err(Error::invalid("unexpected submodule gitdir"));
                }
                let old = Repository::discover_child(&dir, &[])?;
                if old.layout.git_dir != actual || old.layout.worktree.as_deref() != Some(&dir) {
                    return Err(Error::invalid("mismatched submodule worktree"));
                }
            }
        }
        Ok(m) if m.is_dir() => {
            if Repository::resolve_child_git_dir(&dir)?.is_none() {
                return Ok(None);
            }
        }
        Ok(_) => return Err(Error::invalid("invalid submodule gitdir")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io("inspect", dot, e)),
    }
    Ok(Some(dir))
}

impl Walk<'_> {
    fn visit<H: HashKind>(&mut self, repo: &Repository, depth: u8) -> Result<()> {
        if depth >= 32 {
            return Err(Error::invalid("submodule recursion too deep"));
        }
        let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing submodule worktree"))?;
        let snapshot = Snapshot::<H>::read(&repo.layout.index_file)?;
        let manifest = mapping::read(root)?.unwrap_or_default();
        let modules = mapping::by_path(&manifest)?;
        let mut links = Vec::new();
        for slot in snapshot.index.slots() {
            let entry = snapshot.index.entry(slot)?;
            if entry.mode == 0o040000 {
                return Err(Error::unsupported("sparse foreach index"));
            }
            if entry.mode != 0o160000 {
                continue;
            }
            if entry.stage != 0 {
                return Err(Error::invalid("unmerged gitlink"));
            }
            let module = modules.get(entry.path).ok_or_else(|| Error::invalid("missing submodule mapping"))?;
            if populated(repo, root, entry.path, module.name)?.is_some() {
                links.push((entry, module.name));
            }
        }
        for (entry, name) in links {
            // A previous command can replace a later sibling. Check again
            // before changing directory and before recursive discovery.
            let Some(dir) = populated(repo, root, entry.path, name)? else { continue };
            let mut display = self.super_prefix.to_vec();
            display.extend_from_slice(&rev_parse::relative(self.cwd, &dir));
            if !self.quiet {
                self.out.write_all(b"Entering '").map_err(output_error)?;
                self.out.write_all(&display).map_err(output_error)?;
                self.out.write_all(b"'\n").map_err(output_error)?;
                self.out.flush().map_err(output_error)?;
            }
            if let Some(mut command) = self.prepare(root, name, entry.path, entry.id, &display) {
                repo.child_env(&mut command);
                for var in rev_parse::LOCAL_ENV.split(|&b| b == b'\n') {
                    if !matches!(var, b"" | b"GIT_CONFIG_PARAMETERS" | b"GIT_CONFIG_COUNT") {
                        command.env_remove(OsStr::from_bytes(var));
                    }
                }
                let status = fori_core::child::status(command.current_dir(&dir).env("GIT_DIR", ".git"), "submodule");
                if let Err(err) = &status {
                    let message = err.to_string();
                    let reason = message.split_once(" (os error ").map_or(message.as_str(), |(text, _)| text);
                    eprintln!("error: cannot run {}: {reason}", command.get_program().to_string_lossy());
                }
                if !status.is_ok_and(|s| s.success()) {
                    return Err(Error::invalid(format!(
                        "run_command returned non-zero status for {}\n.",
                        String::from_utf8_lossy(&display)
                    )));
                }
            }
            if self.recursive && populated(repo, root, entry.path, name)?.is_some() {
                let child = Repository::discover_child(&dir, self.overrides)
                    .map_err(|e| Error::invalid(format!("recursive foreach: {e}")))?;
                if child.layout.worktree.as_deref() != Some(&dir) || child.layout.format != H::FORMAT {
                    return Err(Error::invalid("unexpected submodule repository"));
                }
                self.visit::<H>(&child, depth.saturating_add(1)).map_err(|e| {
                    Error::invalid(format!(
                        "{e}\nfatal: run_command returned non-zero status while recursing in the nested submodules of {}\n.",
                        String::from_utf8_lossy(&display)
                    ))
                })?;
            }
        }
        Ok(())
    }

    fn prepare<H: HashKind>(
        &self,
        root: &Path,
        name: &[u8],
        path: &[u8],
        id: Id<H>,
        display: &[u8],
    ) -> Option<Command> {
        let (program, args) = self.command.split_first()?;
        if !args.is_empty() {
            let mut cmd = fori_core::child::shell(program, true);
            cmd.args(args);
            return Some(cmd);
        }
        let mut script = OsString::from("path=$sm_path; ");
        script.push(program);
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(script)
            .env("name", OsStr::from_bytes(name))
            .env("sm_path", OsStr::from_bytes(path))
            .env("displaypath", OsStr::from_bytes(display))
            .env("sha1", id.to_string())
            .env("toplevel", root);
        Some(cmd)
    }
}
