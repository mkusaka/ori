//! Prepare the whole file list first: a later unsupported pair must never
//! cause an earlier pair to be sent twice to a user's tool.
use crate::{Context, ExitStatus, diff_tree, difftool_helper::Tool, output_error};
use fori_core::{Error, FileMode, Format, HashKind, Id, ObjectKind, RepoPath, Result, Sha1, Sha256, TempFile};
use fori_odb::ObjectStore;
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    hash::{BuildHasher, RandomState},
    io::Write,
    os::unix::{ffi::OsStrExt, fs::DirBuilderExt},
    path::{Path, PathBuf},
};

mod directory;
mod usage;
pub(crate) use usage::usage;

#[derive(Default)]
pub(super) struct Options<'a> {
    pub(super) diff: Vec<&'a OsStr>,
    pub(super) no_index: bool,
    pub(super) directory: bool,
    pub(super) tool_help: bool,
    no_links: bool,
    name: Option<&'a OsStr>,
    extcmd: Option<&'a OsStr>,
    gui: Option<bool>,
    prompt: Option<bool>,
    trust: bool,
}

impl Options<'_> {
    pub(super) fn new(config: &fori_repo::Config) -> Result<Self> {
        Ok(Self { trust: config.boolean("difftool.trustexitcode", false)?, ..Self::default() })
    }

    pub(super) fn validate(&self) -> Result<()> {
        let mut chosen =
            [("--gui", self.gui == Some(true)), ("--tool", self.name.is_some()), ("--extcmd", self.extcmd.is_some())]
                .into_iter()
                .filter_map(|(key, on)| on.then_some(key));
        if let (Some(a), Some(b)) = (chosen.next(), chosen.next()) {
            let names = match chosen.next() {
                Some(c) => format!("'{a}', '{b}', and '{c}'"),
                None => format!("'{a}' and '{b}'"),
            };
            return Err(Error::invalid(format!("options {names} cannot be used together")));
        }
        if self.name.is_some_and(OsStr::is_empty) {
            return Err(Error::invalid("no <tool> given for --tool=<tool>"));
        }
        if self.extcmd.is_some_and(OsStr::is_empty) {
            return Err(Error::invalid("no <cmd> given for --extcmd=<cmd>"));
        }
        Ok(())
    }

    pub(super) fn prepare(&self, config: &fori_repo::Config) -> Result<Option<Tool>> {
        Tool::prepare(config, self.name, self.extcmd, self.gui, self.prompt, self.trust)
    }
}

enum Start<'a> {
    Rotate(&'a [u8]),
    Skip(&'a [u8]),
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut options = Options::new(&ctx.repo.config)?;
    if let Some(result) = options.parse(ctx.out, args) {
        return result;
    }
    if options.tool_help {
        return crate::mergetool::help(ctx, "difftool");
    }
    options.validate()?;
    if options.no_index {
        return crate::difftool_helper::repository_files(ctx, &options);
    }
    ctx.root()?;
    let mut start = None;
    let mut diff = vec![
        OsString::from("--raw"),
        OsString::from("--no-abbrev"),
        OsString::from("-z"),
        OsString::from("--no-ext-diff"),
    ];
    let mut args = options.diff.iter().copied();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--" | b"--end-of-options" => {
                diff.push(arg.to_owned());
                diff.extend(args.map(OsStr::to_owned));
                break;
            }
            key @ (b"--rotate-to" | b"--skip-to") => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                start = Some(if key == b"--rotate-to" {
                    Start::Rotate(value.as_bytes())
                } else {
                    Start::Skip(value.as_bytes())
                });
            }
            v if v.starts_with(b"--rotate-to=") => start = v.strip_prefix(b"--rotate-to=").map(Start::Rotate),
            v if v.starts_with(b"--skip-to=") => start = v.strip_prefix(b"--skip-to=").map(Start::Skip),
            b"--cached" | b"--staged" | b"--no-renames" | b"-M" | b"-C" | b"-R" | b"--find-renames" => {
                diff.push(arg.to_owned())
            }
            v if v.starts_with(b"-") => return Err(Error::refused_option("difftool", v)),
            _ => diff.push(arg.to_owned()),
        }
    }
    let mut raw = Vec::new();
    let status = diff_tree::capture_tool_diff(ctx, &diff, &mut raw)?;
    if status != ExitStatus::Success || raw.is_empty() {
        return Ok(status);
    }
    let tool = options.prepare(&ctx.repo.config);
    let directory = options.directory.then_some(!options.no_links);
    match ctx.repo.layout.format {
        Format::Sha1 => launch::<Sha1>(ctx, &raw, tool, start, directory),
        Format::Sha256 => launch::<Sha256>(ctx, &raw, tool, start, directory),
    }
}

pub(crate) struct BlobDir(pub(crate) PathBuf);

impl BlobDir {
    pub(crate) fn create() -> Result<Self> {
        let parent = env::var_os("TMPDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"));
        let random = RandomState::new();
        for attempt in 0..128 {
            let suffix = random.hash_one(attempt) & 0xffffff;
            let path = parent.join(format!("git-blob-{suffix:06x}"));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(Error::io("create", path, e)),
            }
        }
        Err(Error::invalid("cannot reserve diff temporary directory"))
    }
}

impl Drop for BlobDir {
    fn drop(&mut self) {
        // Never recursively remove anything a tool left in the directory.
        let _ = fs::remove_dir(&self.0);
    }
}

enum Side<'a, H: HashKind> {
    Missing,
    Work(&'a OsStr),
    Blob(&'a OsStr, Id<H>, Option<bool>),
}

impl<H: HashKind> Side<'_, H> {
    fn materialize<'a>(
        &'a self,
        objects: &ObjectStore<H>,
        buf: &mut Vec<u8>,
        files: &'a mut Option<(fori_core::ClosedTemp, BlobDir)>,
    ) -> Result<&'a OsStr> {
        match self {
            Self::Missing => Ok(OsStr::new("/dev/null")),
            Self::Work(path) => Ok(path),
            Self::Blob(base, id, gitlink) => {
                if let Some(dirty) = gitlink {
                    buf.clear();
                    writeln!(buf, "Subproject commit {id}{}", if *dirty { "-dirty" } else { "" })
                        .map_err(output_error)?;
                } else if objects.read(id, buf)? != ObjectKind::Blob {
                    return Err(Error::corrupt("difftool non-blob"));
                }
                let dir = BlobDir::create()?;
                let mut tmp = TempFile::create(dir.0.join(base), FileMode::Private)?;
                tmp.write_all(buf).map_err(|e| Error::io("write", tmp.path(), e))?;
                Ok(files.insert((tmp.close()?, dir)).0.path().as_os_str())
            }
        }
    }
}

fn side<'a, H: HashKind>(root: &Path, name: &'a [u8], mode: &[u8], id: Id<H>, dirty: bool) -> Result<Side<'a, H>> {
    RepoPath::checked(name, true, true)?;
    match mode {
        b"000000" => return Ok(Side::Missing),
        b"100644" | b"100755" | b"160000" => (),
        _ => return Err(Error::refused("difftool: nonregular file")),
    }
    if id == Id::null() && mode != b"160000" {
        let path = root.join(OsStr::from_bytes(name));
        for parent in path.ancestors().take_while(|p| *p != root) {
            let meta = fs::symlink_metadata(parent).map_err(|e| Error::io("stat", parent, e))?;
            if meta.is_symlink() || (parent == path && !meta.is_file()) {
                return Err(Error::refused("difftool: symlink or special file"));
            }
        }
        return Ok(Side::Work(OsStr::from_bytes(name)));
    }
    let base = Path::new(OsStr::from_bytes(name)).file_name().ok_or_else(|| Error::invalid("missing basename"))?;
    Ok(Side::Blob(base, id, (mode == b"160000").then_some(dirty)))
}

fn launch<H: HashKind>(
    ctx: &mut Context<'_>,
    raw: &[u8],
    tool: Result<Option<Tool>>,
    start: Option<Start<'_>>,
    directory: Option<bool>,
) -> Result<ExitStatus> {
    let root = ctx.root()?;
    let objects = ctx.objects::<H>()?;
    let mut fields = raw.split(|&b| b == 0);
    let mut pairs = Vec::new();
    let mut data = Vec::new();
    let invalid = || Error::corrupt("difftool raw record");
    while let Some(meta) = fields.next() {
        if meta.is_empty() {
            break;
        }
        let mut f = meta.strip_prefix(b":").ok_or_else(invalid)?.split(|&b| b == b' ');
        let old = f.next().ok_or_else(invalid)?;
        let new = f.next().ok_or_else(invalid)?;
        let a = Id::<H>::parse(f.next().ok_or_else(invalid)?)?;
        let b = Id::<H>::parse(f.next().ok_or_else(invalid)?)?;
        let flag = f.next().ok_or_else(invalid)?;
        let (dirty_left, dirty_right, flag) = match flag {
            b"dirty-left" => (true, false, f.next().ok_or_else(invalid)?),
            b"dirty-right" => (false, true, f.next().ok_or_else(invalid)?),
            _ => (false, false, flag),
        };
        let &status = flag.first().ok_or_else(invalid)?;
        let first = fields.next().ok_or_else(invalid)?;
        let second = match status {
            b'T' if directory.is_some() => first,
            b'U' | b'A' | b'M' | b'D' => first,
            b'R' | b'C' => fields.next().ok_or_else(invalid)?,
            _ => return Err(Error::refused("difftool: file type change")),
        };
        pairs.push((OsStr::from_bytes(first), (old, a, status), (second, new, b), (dirty_left, dirty_right)));
    }
    if let Some(start) = start {
        let value = match start {
            Start::Rotate(v) | Start::Skip(v) => v,
        };
        let name = crate::add::normalize(&ctx.repo.layout.prefix, value)?;
        let at = pairs
            .iter()
            .position(|(p, ..)| p.as_bytes() == name)
            .ok_or_else(|| Error::invalid(format!("No such path '{}', in the diff", String::from_utf8_lossy(value))))?;
        match start {
            Start::Rotate(_) => pairs.rotate_left(at),
            Start::Skip(_) => {
                pairs.drain(..at);
            }
        }
    }
    // A one-path unmerged record never invokes the external diff helper.
    pairs.retain(|(_, (_, _, status), ..)| *status != b'U');
    if pairs.is_empty() && directory.is_none() {
        if matches!(tool, Ok(None)) {
            eprintln!(
                "'diff.tool' is not configured. See 'git difftool --tool-help' or 'git help config' for more details."
            );
        }
        return Ok(ExitStatus::Success);
    }
    let tool = tool?.ok_or_else(Tool::unconfigured)?;
    if let Some(links) = directory {
        let mut image = directory::Images::new()?;
        for (first, (old, a, status), (second, new, b), (left_dirty, right_dirty)) in pairs {
            let gitlink = old == b"160000" || new == b"160000";
            if status != b'C' {
                image.add(&objects, root, first.as_bytes(), (old, a), None, gitlink.then_some(left_dirty))?;
            }
            image.add(&objects, root, second, (new, b), Some(links), gitlink.then_some(right_dirty))?;
        }
        return image.run(ctx, &tool);
    }
    let pairs = pairs
        .into_iter()
        .map(|(first, (old, a, _), (second, new, b), (left_dirty, right_dirty))| {
            Ok((first, side(root, first.as_bytes(), old, a, left_dirty)?, side(root, second, new, b, right_dirty)?))
        })
        .collect::<Result<Vec<_>>>()?;
    let count = OsString::from(pairs.len().to_string());
    for (number, (path, old, new)) in (1usize..).zip(pairs) {
        let mut left = None;
        let mut right = None;
        let local = old.materialize(&objects, &mut data, &mut left)?;
        let remote = new.materialize(&objects, &mut data, &mut right)?;
        let code = tool.launch(ctx, Some(path), local, remote, OsStr::new(&number.to_string()), &count)?;
        if tool.failed(code, path) {
            return Ok(ExitStatus::Fatal);
        }
    }
    Ok(ExitStatus::Success)
}
