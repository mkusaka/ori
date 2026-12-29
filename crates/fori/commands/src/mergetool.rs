//! Custom merge commands run without an index lock. Retain the exact index
//! image used to prepare the three inputs and check it again before staging.
use crate::{
    Context, ExitStatus,
    effects::index::{self, Action, LockedIndex, Updates},
    merge_index::Stages,
    output_error,
    stage::Snapshot,
};
use fori_core::{Error, FileMode, Format, HashKind, ObjectKind, RepoPath, Result, Sha1, Sha256, TempFile};
use std::{
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::Command,
};

// Tool names and variants from Git mergetools/. Recognition is not permission to launch a program.
const TOOLS: &str = "araxis bc bc3 bc4 codecompare deltawalker diffmerge diffuse ecmerge emerge examdiff guiffy gvimdiff gvimdiff1 gvimdiff2 gvimdiff3 kdiff3 kompare meld nvimdiff nvimdiff1 nvimdiff2 nvimdiff3 opendiff p4merge smerge tkdiff tortoisemerge vimdiff vimdiff1 vimdiff2 vimdiff3 vscode winmerge xxdiff";

pub(super) fn help(ctx: &mut Context<'_>, cmd: &str) -> Result<ExitStatus> {
    writeln!(ctx.out, "git {cmd} --tool=<tool>\nRecognized tool names (configure commands explicitly):")
        .map_err(output_error)?;
    for tool in TOOLS.split_ascii_whitespace() {
        writeln!(ctx.out, "\t{tool}").map_err(output_error)?;
    }
    Ok(ExitStatus::Success)
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut name = None;
    let config = &ctx.repo.config;
    let mut gui = None;
    let mut prompt = config.boolean("mergetool.prompt", false)?;
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next_if(|a| a.as_bytes().starts_with(b"-")) {
        match arg.as_bytes() {
            b"--tool-help" => return help(ctx, "mergetool"),
            b"-y" | b"--no-prompt" => prompt = false,
            b"--prompt" => prompt = true,
            b"--gui" | b"-g" => gui = Some(true),
            b"--no-gui" => gui = Some(false),
            b"-t" | b"--tool" => name = Some(args.next().ok_or_else(|| Error::invalid("missing tool"))?.as_bytes()),
            b"--" => break,
            other => {
                name = Some(other.strip_prefix(b"--tool=").ok_or_else(|| Error::refused_option("mergetool", other))?)
            }
        }
    }
    let paths = args
        .map(|arg| {
            crate::add::normalize(&ctx.repo.layout.prefix, arg.as_bytes()).map_err(|err| match err.reason() {
                fori_core::Reason::Unsupported(reason) => Error::refused(format_args!("mergetool: {reason}")),
                _ => err,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let gui = match gui {
        Some(v) => v,
        None if config.get("mergetool.guidefault").is_some_and(|v| v.eq_ignore_ascii_case(b"auto")) => {
            std::env::var_os("DISPLAY").is_some_and(|s| !s.is_empty())
        }
        None => config.boolean("mergetool.guidefault", false)?,
    };
    let tool = name
        .or_else(|| gui.then(|| config.get("merge.guitool")).flatten())
        .or_else(|| config.get("merge.tool"))
        .ok_or_else(|| Error::refused("mergetool: set merge.tool or --tool"))?;
    let tool =
        std::str::from_utf8(tool).map_err(|_| Error::refused("mergetool --tool or merge.tool: non-UTF-8 name"))?;
    let cmd = config
        .get(&format!("mergetool.{tool}.cmd"))
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::refused(format_args!("mergetool.{}.cmd is not configured", tool.escape_debug())))?;
    let hidden =
        config.boolean(&format!("mergetool.{tool}.hideresolved"), config.boolean("mergetool.hideresolved", false)?)?;
    if prompt {
        return Err(Error::refused("mergetool --prompt or mergetool.prompt"));
    }
    if hidden {
        return Err(Error::refused(format_args!(
            "mergetool.{}.hideResolved or mergetool.hideResolved",
            tool.escape_debug()
        )));
    }
    if !config.boolean(&format!("mergetool.{tool}.trustexitcode"), false)? {
        return Err(Error::refused(format_args!("mergetool.{}.trustExitCode must be true", tool.escape_debug())));
    }
    for (key, label) in [
        ("mergetool.writetotemp", "mergetool.writeToTemp"),
        ("mergetool.keeptemporaries", "mergetool.keepTemporaries"),
        ("core.sparsecheckout", "core.sparseCheckout"),
    ] {
        if config.boolean(key, false)? {
            return Err(Error::refused(label));
        }
    }
    if config.raw("diff.orderfile").is_some() {
        return Err(Error::refused("mergetool with diff.orderFile"));
    }
    let plan = Tool {
        name: tool.to_owned(),
        cmd: OsStr::from_bytes(cmd).to_owned(),
        backup: config.boolean("mergetool.keepbackup", true)?,
    };
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, plan, &paths),
        Format::Sha256 => execute::<Sha256>(ctx, plan, &paths),
    }
}

struct Tool {
    name: String,
    cmd: OsString,
    backup: bool,
}

fn role_name(path: &[u8], role: &str) -> OsString {
    let split = path.iter().rposition(|&b| matches!(b, b'.' | b'/')).filter(|&i| path.get(i) == Some(&b'.'));
    let (stem, extension) = path.split_at(split.unwrap_or(path.len()));
    let mut name = OsString::from("./");
    name.push(OsStr::from_bytes(stem));
    name.push(format!("_{role}_{}", std::process::id()));
    name.push(OsStr::from_bytes(extension));
    name
}

// Once the tool can edit MERGED, the recovery copy must survive signals and
// failed publication. Only a successful restore or explicit finish removes it.
struct Recovery(PathBuf);

#[test]
fn preserves_prior_backup() -> Result<()> {
    let temp = crate::effects::claim::Claimed::scratch(None)?;
    let orig = temp.path().join("file.orig");
    let current = temp.path().join("recovery");
    crate::effects::bootstrap::write_new(&orig, b"prior")?;
    Recovery::save(current.clone(), b"current", 0o600)?.finish(Some(&orig))?;
    for (path, bytes) in [(orig, b"prior".as_slice()), (current, b"current")] {
        assert_eq!(std::fs::read(&path).map_err(|e| Error::io("read", &path, e))?, bytes);
    }
    Ok(())
}

impl Recovery {
    fn save(path: PathBuf, data: &[u8], mode: u32) -> Result<Self> {
        let root = path.parent().ok_or_else(|| Error::invalid("missing backup directory"))?;
        let mut file = TempFile::new(root, mode & 0o777)?;
        file.write_all(data).map_err(|e| Error::io("write", file.path(), e))?;
        file.persist_new(&path)?;
        Ok(Self(path))
    }

    fn restore(self, merged: &Path) -> Result<()> {
        std::fs::rename(&self.0, merged).map_err(|e| Error::io("restore", merged, e))
    }

    fn finish(self, orig: Option<&Path>) -> Result<()> {
        if let Some(path) = orig {
            match std::fs::hard_link(&self.0, path) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    eprintln!("Backup already exists; recovery copy retained at {}", self.0.display());
                    return Ok(());
                }
                Err(e) => return Err(Error::io("link", path, e)),
            }
        }
        std::fs::remove_file(&self.0).map_err(|e| Error::io("unlink", &self.0, e))
    }
}

fn temporary(root: &Path, path: &[u8], role: &str, data: &[u8]) -> Result<(OsString, TempFile)> {
    let name = role_name(path, role);
    let mut file = TempFile::create(root.join(&name), FileMode::Normal)?;
    file.write_all(data).map_err(|e| Error::io("write", file.path(), e))?;
    Ok((name, file))
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, tool: Tool, paths: &[Vec<u8>]) -> Result<ExitStatus> {
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if base.index.extension(b"sdir").is_some() {
        return Err(Error::refused("mergetool: sparse index (sdir)"));
    }
    if paths.iter().any(|p| p.iter().any(|b| b":*?[\\".contains(b))) {
        return Err(Error::refused("mergetool: non-literal pathspec"));
    }
    let mut selected = Vec::new();
    for slot in base.index.slots() {
        let e = base.index.entry(slot)?;
        if e.stage == 0 || !paths.is_empty() && !paths.iter().any(|p| crate::add::matches(p, e.path)) {
            continue;
        }
        if selected.last() != Some(&e.path) {
            selected.push(e.path);
        }
    }
    if selected.is_empty() {
        ctx.line(b"No files need merging")?;
        return Ok(ExitStatus::Success);
    }
    if paths.is_empty() && ctx.repo.layout.git_dir.join("MERGE_RR").exists() {
        return Err(Error::refused("mergetool: pending rerere (MERGE_RR)"));
    }
    index::check_write_config(ctx)?;
    let store = ctx.objects::<H>()?;
    let mut cleaner =
        fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, |id, data| store.read(id, data).map(|_| ()))?;
    index::preflight_racy(&base, &mut cleaner)?;
    let mut jobs = Vec::new();
    for path in selected {
        RepoPath::checked(path, true, true)?;
        let stages = Stages::lookup(&base, path)?.ok_or_else(|| Error::invalid("missing conflict"))?;
        let stat = cleaner.stat(path)?;
        let module = stages.0.iter().flatten().any(|v| v.mode == 0o160000);
        if stat.is_some_and(|s| match s.mode & 0o170000 {
            0o100000 => s.nlink != 1,
            0o120000 => stages.0.iter().flatten().all(|v| v.mode != 0o120000),
            0o040000 => !module,
            _ => true,
        }) {
            return Err(Error::refused("mergetool: unsafe merge destination"));
        }
        if !module {
            let attrs = cleaner.checkout_attributes(path)?;
            if matches!(attrs.get(b"filter"), fori_repo::Attribute::Value(_)) {
                return Err(Error::refused("mergetool: external conversion"));
            }
            fori_work::checkout::Smudge::select(&attrs, &ctx.repo.policies()?.conversion)?;
        }
        jobs.push((path.to_vec(), stages, stat));
    }
    drop(cleaner);
    ctx.line(b"Merging:")?;
    for (path, _, _) in &jobs {
        ctx.line(path)?;
    }
    for (path, stages, expected) in jobs {
        let current = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        if Stages::lookup(&current, &path)? != Some(stages)
            || fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)?.stat(RepoPath::new(&path)?)?
                != expected
        {
            return Err(Error::invalid("merge input changed"));
        }
        let status = resolve(ctx, &tool, current, path, stages)?;
        if status != ExitStatus::Success {
            return Ok(status);
        }
    }
    Ok(ExitStatus::Success)
}

fn resolve<H: HashKind>(
    ctx: &mut Context<'_>,
    tool: &Tool,
    base: Snapshot<H>,
    path: Vec<u8>,
    stages: Stages<H>,
) -> Result<ExitStatus> {
    let root = ctx.root()?.to_owned();
    let merged = OsStr::from_bytes(&path);
    let orig = root.join(OsString::from_vec([path.as_slice(), b".orig"].concat()));
    let [ancestor, left_stage, right_stage] = stages.0;
    let store = ctx.objects::<H>()?;
    let read = |id: &fori_core::Id<H>, data: &mut Vec<u8>| match store.read(id, data)? {
        ObjectKind::Blob => Ok(()),
        _ => Err(Error::corrupt("invalid mergetool blob")),
    };
    index::check_write_config(ctx)?;
    let policy = index::policy(ctx)?;
    let mut cleaner = fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, read)?;
    index::preflight_racy(&base, &mut cleaner)?;
    let label = merged.to_string_lossy();
    let module = stages.0.iter().flatten().any(|s| s.mode == 0o160000);
    let deleted = !module && (left_stage.is_none() || right_stage.is_none());
    let link = stages.0.iter().flatten().any(|s| s.mode == 0o120000);
    if module || deleted || link {
        let kind = if module {
            "Submodule"
        } else if deleted {
            "Deleted"
        } else {
            "Symbolic link"
        };
        writeln!(ctx.out, "\n{kind} merge conflict for '{label}':").map_err(output_error)?;
        for (side, item) in [("local", left_stage), ("remote", right_stage)] {
            write!(ctx.out, "  {{{side}}}: ").map_err(output_error)?;
            match item {
                None => writeln!(ctx.out, "deleted").map_err(output_error)?,
                Some(item) if item.mode == 0o120000 => {
                    let mut target = Vec::new();
                    read(&item.id, &mut target)?;
                    while target.last() == Some(&b'\n') {
                        target.pop();
                    }
                    ctx.out
                        .write_all(&[b"a symbolic link -> '".as_slice(), &target, b"'\n"].concat())
                        .map_err(output_error)?;
                }
                Some(item) if item.mode == 0o160000 => {
                    writeln!(ctx.out, "submodule commit {}", item.id).map_err(output_error)?;
                }
                Some(_) if ancestor.is_some() => writeln!(ctx.out, "modified file").map_err(output_error)?,
                Some(_) => writeln!(ctx.out, "created file").map_err(output_error)?,
            }
        }
        let answer = loop {
            let prompt = if !deleted {
                "Use (l)ocal or (r)emote, or (a)bort? "
            } else if ancestor.is_some() {
                "Use (m)odified or (d)eleted file, or (a)bort? "
            } else {
                "Use (c)reated or (d)eleted file, or (a)bort? "
            };
            ctx.out.write_all(prompt.as_bytes()).map_err(output_error)?;
            ctx.out.flush().map_err(output_error)?;
            let mut input = String::new();
            if std::io::stdin().read_line(&mut input).map_err(|e| Error::io("read choice", "stdin", e))? == 0 {
                return Ok(ExitStatus::Failure);
            }
            match input.as_bytes().first().map(u8::to_ascii_lowercase) {
                Some(b'a') => return Ok(ExitStatus::Failure),
                Some(b'l') if !deleted => break left_stage,
                Some(b'r') if !deleted => break right_stage,
                Some(b'd') if deleted => break None,
                Some(b'm' | b'c') if deleted => break left_stage.or(right_stage),
                _ => (),
            }
        };
        let tree = fori_work::checkout::Worktree::open(&root, &ctx.repo.config)?;
        let name = RepoPath::new(&path)?;
        let before = tree.stat(name)?;
        let mut updates = Updates::for_image(&base);
        if deleted
            && answer.is_some()
            && let Some(stat) = before
        {
            let mut data = Vec::new();
            let actual = cleaner.read(&path, &stat, &mut data)?.stat;
            let mode = index::mode(&actual, answer.map(|i| i.mode), policy)?;
            let id = store.write(ObjectKind::Blob, &data)?;
            updates.push(&path, Action::Stage(0, id, mode, actual.stat, Default::default()));
            if tool.backup && actual.mode & 0o170000 == 0o100000 {
                let mut raw = Vec::new();
                if cleaner.read_raw_stat(&path, &mut raw)? != Some(actual) {
                    return Err(Error::invalid("merge destination changed"));
                }
                Recovery::save(root.join(role_name(&path, "BACKUP")), &raw, actual.mode)?.finish(Some(&orig))?;
            }
            drop(cleaner);
            LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?.publish(ctx)?;
            return Ok(ExitStatus::Success);
        }
        drop(cleaner);
        let mut body = Vec::new();
        if let Some(item) = answer {
            if item.mode != 0o160000 {
                read(&item.id, &mut body)?;
            }
            updates.push(&path, Action::Stage(0, item.id, item.mode, Default::default(), Default::default()));
        } else {
            updates.push(&path, Action::Remove);
        }
        let checked = LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
        if module && answer.is_none() {
            checked.publish_paths(ctx, || {
                let dest = root.join(merged);
                if tree.stat(name)? != before {
                    return Err(Error::invalid("merge destination changed"));
                }
                if before.is_some() {
                    match std::fs::remove_dir(&dest) {
                        Ok(()) => (),
                        Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty && dest.join(".git").exists() => {
                            use rustix::fs::{CWD, RenameFlags, renameat_with};
                            renameat_with(CWD, &dest, CWD, &orig, RenameFlags::NOREPLACE)
                                .map_err(|e| Error::io("back up submodule", &orig, e.into()))?;
                        }
                        Err(e) => return Err(Error::io("remove empty submodule", &dest, e)),
                    }
                }
                Ok(Vec::new())
            })?;
        } else if module && answer.is_some_and(|s| s.mode == 0o160000) {
            checked.publish_paths(ctx, || {
                if tree.stat(name)? != before {
                    return Err(Error::invalid("merge destination changed"));
                }
                crate::effects::bootstrap::directory(&root.join(merged))?;
                Ok(Vec::new())
            })?;
        } else {
            use fori_work::checkout::{Decision, Disk, Mode, PathState, Trees, plan};
            if before.is_some_and(|s| s.mode & 0o170000 == 0o040000) {
                return Err(Error::invalid("cannot replace populated submodule"));
            }
            let state = PathState {
                path: name,
                trees: Trees::One,
                index: left_stage.or(right_stage).or(ancestor),
                target: answer,
                disk: if before.is_some() { Disk::Modified } else { Disk::Missing },
            };
            let Decision::Ready(plan) = plan([state], Mode::Discard)? else {
                return Err(Error::invalid("cannot resolve merge path"));
            };
            checked.publish_paths(ctx, || {
                if tree.stat(name)? != before {
                    return Err(Error::invalid("merge destination changed"));
                }
                if link && !deleted && root.join(merged).is_file() {
                    std::fs::hard_link(root.join(merged), &orig).map_err(|e| Error::io("back up symlink", &orig, e))?;
                }
                let stats = tree.execute(&plan, |_| Ok(vec![std::mem::take(&mut body)]))?;
                Ok(stats.into_iter().map(|s| (path.clone(), s)).collect())
            })?;
        }
        return Ok(ExitStatus::Success);
    }
    let (Some(local), Some(remote)) = (left_stage, right_stage) else {
        return Err(Error::invalid("missing merge sides"));
    };
    let mut before = Vec::new();
    let stat = cleaner.read_raw_stat(&path, &mut before)?.ok_or_else(|| Error::invalid("missing merge destination"))?;
    if stat.mode & 0o170000 != 0o100000 || stat.nlink != 1 {
        return Err(Error::invalid("mergetool: nonregular or hard-linked destination"));
    }
    let mut left = Vec::new();
    let mut right = Vec::new();
    let mut common = Vec::new();
    read(&local.id, &mut left)?;
    read(&remote.id, &mut right)?;
    if let Some(old) = ancestor {
        read(&old.id, &mut common)?;
    }
    if let Some((recipe, eol)) =
        fori_work::checkout::Smudge::select(&cleaner.checkout_attributes(&path)?, &ctx.repo.policies()?.conversion)?
    {
        let mut scratch = Vec::new();
        for (item, bytes) in [(Some(local), &mut left), (Some(remote), &mut right), (ancestor, &mut common)] {
            if let Some(item) = item {
                let crlf = eol.convert(bytes);
                recipe.apply(item.id, bytes, &mut scratch, crlf)?;
            }
        }
    }
    let back_name = role_name(&path, "BACKUP");
    let (base_name, _base) = temporary(&root, &path, "BASE", &common)?;
    let (local_name, _local) = temporary(&root, &path, "LOCAL", &left)?;
    let (remote_name, _remote) = temporary(&root, &path, "REMOTE", &right)?;
    let change = if ancestor.is_some() { "modified" } else { "created" };
    writeln!(
        ctx.out,
        "\nNormal merge conflict for '{label}':\n  {{local}}: {change} file\n  {{remote}}: {change} file"
    )
    .map_err(output_error)?;
    ctx.out.flush().map_err(output_error)?;
    // The names are shell variables, not exports. Only the configured script is code.
    let mut script = OsString::from("MERGED=$1; BASE=$2; LOCAL=$3; REMOTE=$4; BACKUP=$5; shift 5; ");
    script.push(&tool.cmd);
    let backup = Recovery::save(root.join(&back_name), &before, stat.mode)?;
    let result = fori_core::child::status(
        Command::new("/bin/sh")
            .current_dir(&root)
            .env("GIT_PREFIX", ".")
            .arg("-c")
            .arg(script)
            .arg("git-mergetool")
            .arg(merged)
            .arg(base_name)
            .arg(local_name)
            .arg(remote_name)
            .arg(back_name)
            .arg(&tool.name),
        "mergetool",
    );
    if !result.is_ok_and(|status| status.success()) {
        backup.restore(&root.join(merged))?;
        eprintln!("merge of {label} failed");
        return Ok(ExitStatus::Failure);
    }
    backup.finish(tool.backup.then_some(orig.as_path()))?;
    let mut data = Vec::new();
    let stat =
        cleaner.read_raw_stat(&path, &mut data)?.ok_or_else(|| Error::invalid("merge tool removed destination"))?;
    if stat.mode & 0o170000 != 0o100000 {
        return Err(Error::invalid("merge tool changed destination type"));
    }
    let stat = cleaner.read(&path, &stat, &mut data)?.stat;
    let mode = index::mode(&stat, Some(local.mode), policy)?;
    drop(cleaner);
    let mut updates = Updates::for_image(&base);
    let locked = LockedIndex::after_preflight(ctx, base)?;
    let id = store.write(ObjectKind::Blob, &data)?;
    updates.push(&path, Action::Stage(0, id, mode, stat.stat, Default::default()));
    locked.check(ctx, updates)?.publish(ctx)?;
    Ok(ExitStatus::Success)
}
