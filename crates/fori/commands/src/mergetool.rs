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
    let (stem, extension) = path.split_at(path.iter().rposition(|&b| b == b'.').unwrap_or(path.len()));
    let mut name = OsString::from("./");
    name.push(OsStr::from_bytes(stem));
    name.push(format!("_{role}_{}", std::process::id()));
    name.push(OsStr::from_bytes(extension));
    name
}

// Once the tool can edit MERGED, the recovery copy must survive signals and
// failed publication. Only a successful restore or explicit finish removes it.
struct Recovery(PathBuf);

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
            std::fs::hard_link(&self.0, path).map_err(|e| Error::io("link", path, e))?;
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
    if paths.is_empty() && ctx.repo.layout.git_dir.join("MERGE_RR").exists() {
        return Err(Error::refused("mergetool: pending rerere (MERGE_RR)"));
    }
    let mut selected = None;
    for slot in base.index.slots() {
        let e = base.index.entry(slot)?;
        if e.stage == 0 || !paths.is_empty() && !paths.iter().any(|p| crate::add::matches(p, e.path)) {
            continue;
        }
        if selected.replace(e.path).is_some_and(|s| s != e.path) {
            return Err(Error::refused("mergetool: multiple paths"));
        }
    }
    let Some(path) = selected else {
        ctx.line(b"No files need merging")?;
        return Ok(ExitStatus::Success);
    };
    RepoPath::checked(path, true, true)?;
    let Some(Stages([ancestor, Some(local), Some(remote)])) = Stages::lookup(&base, path)? else {
        return Err(Error::refused("mergetool: deleted input"));
    };
    if path.contains(&b'/')
        || !ctx.repo.layout.prefix.is_empty()
        || [ancestor, Some(local), Some(remote)].into_iter().flatten().any(|v| v.mode != 0o100644)
    {
        return Err(Error::refused("mergetool: nonregular or nested path"));
    }
    let path = path.to_vec();
    let root = ctx.root()?.to_owned();
    let merged = OsStr::from_bytes(&path);
    let orig = root.join(OsString::from_vec([path.as_slice(), b".orig"].concat()));
    if tool.backup && orig.symlink_metadata().is_ok() {
        return Err(Error::refused("mergetool.keepBackup: .orig already exists"));
    }
    let store = ctx.objects::<H>()?;
    let read = |id: &fori_core::Id<H>, data: &mut Vec<u8>| match store.read(id, data)? {
        ObjectKind::Blob => Ok(()),
        _ => Err(Error::corrupt("invalid mergetool blob")),
    };
    index::check_write_config(ctx)?;
    let policy = index::policy(ctx)?;
    let mut cleaner = fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, read)?;
    if cleaner.would_convert(&path)? {
        return Err(Error::refused("mergetool: worktree conversion in .gitattributes"));
    }
    index::preflight_racy(&base, &mut cleaner)?;
    let mut before = Vec::new();
    let stat = cleaner.read_raw_stat(&path, &mut before)?.ok_or_else(|| Error::invalid("missing merge destination"))?;
    if stat.mode & 0o170000 != 0o100000 || stat.nlink != 1 {
        return Err(Error::refused("mergetool: nonregular or hard-linked destination"));
    }
    let mut left = Vec::new();
    let mut right = Vec::new();
    let mut common = Vec::new();
    read(&local.id, &mut left)?;
    read(&remote.id, &mut right)?;
    if let Some(old) = ancestor {
        read(&old.id, &mut common)?;
    }
    let back_name = role_name(&path, "BACKUP");
    let (base_name, _base) = temporary(&root, &path, "BASE", &common)?;
    let (local_name, _local) = temporary(&root, &path, "LOCAL", &left)?;
    let (remote_name, _remote) = temporary(&root, &path, "REMOTE", &right)?;
    let label = merged.to_string_lossy();
    let change = if ancestor.is_some() { "modified" } else { "created" };
    writeln!(ctx.out,"Merging:\n{label}\n\nNormal merge conflict for '{label}':\n  {{local}}: {change} file\n  {{remote}}: {change} file").map_err(output_error)?;
    ctx.out.flush().map_err(output_error)?;
    // The names are shell variables, not exports. Only the configured script is code.
    let mut script = OsString::from("MERGED=$1; BASE=$2; LOCAL=$3; REMOTE=$4; BACKUP=$5; shift 5; ");
    script.push(tool.cmd);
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
            .arg(tool.name),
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
    let mode = index::mode(&stat, Some(local.mode), policy)?;
    drop(cleaner);
    let mut updates = Updates::for_image(&base);
    let locked = LockedIndex::after_preflight(ctx, base)?;
    let id = store.write(ObjectKind::Blob, &data)?;
    updates.push(&path, Action::Stage(0, id, mode, stat.stat, Default::default()));
    locked.check(ctx, updates)?.publish(ctx)?;
    Ok(ExitStatus::Success)
}
