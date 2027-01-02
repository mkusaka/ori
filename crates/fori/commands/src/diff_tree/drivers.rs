//! Run configured diff programs only. Paths and blob names are arguments,
//! never shell source. Blob files live until the child has been reaped.
mod function;
use super::{options::Options, render::File};
use crate::{Context, difftool::BlobDir, output_error};
use fori_core::{Error, FileMode, HashKind, Result, TempFile, child};
use fori_repo::{Attribute, Attributes, config_boolean};
use function::Function;
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Default)]
struct Driver {
    function: Option<Function>,
    algorithm: Option<(fori_diff::text::Algorithm<'static>, bool)>,
    command: Option<OsString>,
    trusted: bool,
    convert: Option<OsString>,
    binary: Option<bool>,
    cache: bool,
    table: Option<Box<dyn crate::notes::cache::Cache>>,
}

enum Rule {
    Set,
    Unset,
    Named(Vec<u8>),
    Unspecified,
}

pub(crate) struct Drivers {
    attrs: RefCell<Attributes>,
    paths: Option<RefCell<BTreeMap<Vec<u8>, Rule>>>,
    root: PathBuf,
    prefix: OsString,
    global: Driver,
    named: BTreeMap<Vec<u8>, Driver>,
    has_textconv: bool,
    has_external: bool,
    autocrlf: bool,
    pub(super) total: Cell<usize>,
    counter: Cell<usize>,
}

pub(super) struct Choice<'a> {
    drivers: &'a Drivers,
    ext: &'a Driver,
    function: Option<&'a Function>,
    builtin: Option<&'static str>,
    convert: Option<&'a OsStr>,
    table: Option<&'a dyn crate::notes::cache::Cache>,
    pub(super) binary: Option<bool>,
    pub(super) algorithm: Option<(fori_diff::text::Algorithm<'static>, bool)>,
}

impl<'a> Choice<'a> {
    pub(super) fn hunk_driver(&self, text: &mut fori_diff::text::Workspace) -> Result<Option<&'a str>> {
        match self.function {
            Some(function) => function.select(text).map(Some),
            None => Ok(self.builtin),
        }
    }
}

pub(crate) fn function_patterns(key: &[u8], value: Option<&[u8]>) -> Result<Vec<String>> {
    Function::new(key, value)?.patterns()
}

impl Drivers {
    pub(super) fn configured_textconv(config: &fori_repo::Config) -> bool {
        config
            .entries()
            .any(|(_, key, value)| key.starts_with(b"diff.") && key.ends_with(b".textconv") && value.is_some())
    }
    pub(super) fn configured_external(config: &fori_repo::Config) -> bool {
        std::env::var_os("GIT_EXTERNAL_DIFF").is_some()
            || config.get("diff.external").is_some()
            || config
                .entries()
                .any(|(_, key, value)| key.starts_with(b"diff.") && key.ends_with(b".command") && value.is_some())
    }
    pub(super) fn has_external(&self) -> bool {
        self.has_external
    }
    pub(super) fn has_program(&self) -> bool {
        self.has_external() || self.has_textconv
    }
    pub(crate) fn build(
        ctx: Option<&Context<'_>>,
        cfg: &fori_repo::Config,
        root: &Path,
        external: bool,
        textconv: bool,
    ) -> Result<Option<Box<Self>>> {
        Self::build_with_attributes(ctx, cfg, root, external, textconv, (true, false), None)
    }
    pub(super) fn build_with_attributes(
        ctx: Option<&Context<'_>>,
        cfg: &fori_repo::Config,
        root: &Path,
        external: bool,
        textconv: bool,
        (porcelain, tree_diff): (bool, bool),
        source: Option<Attributes>,
    ) -> Result<Option<Box<Self>>> {
        let indexed = tree_diff && source.is_none() && ctx.is_some_and(|ctx| ctx.repo.layout.worktree.is_some());
        let mut global = Driver::default();
        if external {
            if let Some(command) = std::env::var_os("GIT_EXTERNAL_DIFF") {
                global.command = Some(command);
                if let Some(v) = std::env::var_os("GIT_EXTERNAL_DIFF_TRUST_EXIT_CODE") {
                    global.trusted = config_boolean(Some(v.as_bytes()))?;
                }
            } else if porcelain && let Some(command) = cfg.get("diff.external") {
                global.command = Some(OsStr::from_bytes(command).to_owned());
                global.trusted = cfg.boolean("diff.trustexitcode", false)?;
            }
        }
        let mut named = BTreeMap::<Vec<u8>, Driver>::new();
        for (_, key, value) in cfg.entries() {
            let Some(tail) = key.strip_prefix(b"diff.") else { continue };
            let Some(dot) = tail.iter().rposition(|&b| b == b'.') else { continue };
            let (name, field) = tail.split_at(dot);
            let program = || value.map(|s| OsStr::from_bytes(s).to_owned());
            match field {
                b".algorithm" => {
                    named.entry(name.to_vec()).or_default().algorithm =
                        Some(super::options::algorithm(value.unwrap_or_default())?);
                }
                b".funcname" | b".xfuncname" => {
                    named.entry(name.to_vec()).or_default().function = Some(Function::new(key, value)?);
                }
                b".command" if external => named.entry(name.to_vec()).or_default().command = program(),
                b".trustexitcode" if external => {
                    named.entry(name.to_vec()).or_default().trusted = config_boolean(value)?
                }
                b".textconv" if textconv => named.entry(name.to_vec()).or_default().convert = program(),
                b".cachetextconv" if textconv => named.entry(name.to_vec()).or_default().cache = config_boolean(value)?,
                b".binary" => named.entry(name.to_vec()).or_default().binary = Some(config_boolean(value)?),
                _ => (),
            }
        }
        // A later file may select an unsupported regexp. Do not discover
        // that after an earlier external program has already run.
        let has_external = global.command.is_some() || named.values().any(|d| d.command.is_some());
        let has_textconv = named.values().any(|d| d.convert.is_some());
        if has_external || has_textconv {
            let mut text = fori_diff::text::Workspace::default();
            for function in named.values().filter_map(|d| d.function.as_ref()) {
                function.select(&mut text)?;
            }
        }
        for (name, d) in &mut named {
            if d.cache
                && let Some(ctx) = ctx
                && let Some(program) = &d.convert
            {
                d.table = Some(crate::notes::cache::open(ctx, name, program.as_bytes())?);
            }
        }
        if !indexed
            && source.is_none()
            && named.is_empty()
            && global.command.is_none()
            && !root.join(".gitattributes").exists()
            && ctx.is_none_or(|ctx| !ctx.repo.layout.common_dir.join("info/attributes").exists())
            && cfg.get("core.attributesfile").is_none()
        {
            return Ok(None);
        }
        let attrs = if let Some(attrs) = source {
            attrs
        } else if let Some(ctx) = ctx {
            super::words::attributes(ctx)?
        } else {
            let mut attrs = Attributes::new(cfg.boolean("core.ignorecase", false)?);
            if let Some(name) = cfg.get("core.attributesfile") {
                let path = root.join(OsStr::from_bytes(name));
                if let Ok(metadata) = path.metadata()
                    && metadata.is_file()
                {
                    if metadata.len() > 16 * 1024 * 1024 {
                        return Err(Error::unsupported("large attributes file"));
                    }
                    attrs.push(b"", &std::fs::read(&path).map_err(|e| Error::io("read attributes", &path, e))?);
                }
            }
            attrs
        };
        Ok(Some(Box::new(Self {
            attrs: RefCell::new(attrs),
            paths: indexed.then(RefCell::default),
            root: root.to_owned(),
            prefix: ctx.map_or_else(OsString::new, |ctx| OsString::from_vec(ctx.repo.layout.prefix.clone())),
            global,
            has_external,
            has_textconv,
            named,
            autocrlf: cfg.get("core.autocrlf") == Some(b"true"),
            total: Cell::new(1),
            counter: Cell::new(0),
        })))
    }
    pub(crate) fn convert_for_display(
        &self,
        name: &[u8],
        data: &mut Vec<u8>,
        mode: u32,
        key: Option<&[u8]>,
    ) -> Result<bool> {
        let mut attrs = self.attrs.borrow_mut();
        let attr = attrs.query(name, false);
        self.convert_with_attribute(name, data, mode, key, attr.get(b"diff"))
    }

    pub(crate) fn convert_with_attribute(
        &self,
        name: &[u8],
        data: &mut Vec<u8>,
        mode: u32,
        key: Option<&[u8]>,
        attr: Attribute<'_>,
    ) -> Result<bool> {
        if let Cow::Owned(converted) =
            self.for_attribute(attr, mode).convert_blob(name, data, mode, key.is_none(), key)?
        {
            *data = converted;
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn publish(&self, ctx: &Context<'_>) {
        for driver in self.named.values() {
            if let Some(table) = &driver.table {
                // Git treats cache updates as optional on read-only repositories.
                let _ = table.publish(ctx);
            }
        }
    }
    pub(super) fn prepare_tree_paths<'a, H: HashKind>(
        &self,
        repo: &fori_repo::Repository,
        paths: impl Iterator<Item = Result<&'a [u8]>>,
    ) -> Result<()> {
        let Some(paths_cache) = &self.paths else { return Ok(()) };
        // A two-tree diff has not read the index for driver selection.
        let index = fori_index::Index::<H>::empty();
        let mut cleaner = fori_work::Cleaner::new(repo, &index)?;
        let mut cache = paths_cache.borrow_mut();
        cache.clear();
        for path in paths {
            let path = path?;
            let rule = match cleaner.checkout_attributes(path)?.get(b"diff") {
                Attribute::Set => Rule::Set,
                Attribute::Unset => Rule::Unset,
                Attribute::Value(name) => Rule::Named(name.to_vec()),
                Attribute::Unspecified => Rule::Unspecified,
            };
            cache.insert(path.to_vec(), rule);
        }
        Ok(())
    }
    pub(super) fn choose(&self, path: &[u8], mode: u32) -> Choice<'_> {
        if let Some(paths) = &self.paths
            && let Some(rule) = paths.borrow().get(path)
        {
            let attr = match rule {
                Rule::Set => Attribute::Set,
                Rule::Unset => Attribute::Unset,
                Rule::Named(name) => Attribute::Value(name),
                Rule::Unspecified => Attribute::Unspecified,
            };
            return self.for_attribute(attr, mode);
        }
        self.for_attribute(self.attrs.borrow_mut().query(path, false).get(b"diff"), mode)
    }
    fn for_attribute(&self, attr: Attribute<'_>, mode: u32) -> Choice<'_> {
        let mut choice = Choice {
            drivers: self,
            ext: &self.global,
            convert: None,
            table: None,
            binary: None,
            algorithm: None,
            function: None,
            builtin: None,
        };
        if mode == 0o120000 {
            return choice;
        }
        match attr {
            Attribute::Set => choice.binary = Some(false),
            Attribute::Unset => choice.binary = Some(true),
            Attribute::Value(name) => {
                choice.builtin = fori_diff::text::Drivers::builtin(name);
                if let Some(driver) = self.named.get(name) {
                    choice.function = driver.function.as_ref();
                    choice.algorithm = driver.algorithm;
                    if driver.command.is_some() {
                        choice.ext = driver;
                    }
                    choice.convert = driver.convert.as_deref();
                    choice.table = driver.table.as_deref();
                    choice.binary = driver.binary;
                }
            }
            Attribute::Unspecified => (),
        }
        choice
    }
    fn command(&self, program: &OsStr) -> Command {
        let mut cmd = Command::new("/bin/sh");
        let mut script = program.to_owned();
        script.push(" \"$@\"");
        cmd.current_dir(&self.root).env("GIT_PREFIX", &self.prefix).arg("-c").arg(script).arg(program);
        child::prepare_path(&mut cmd);
        cmd
    }
}

struct Input {
    path: OsString,
    // File must be removed before its containing directory.
    _temp: Option<(fori_core::ClosedTemp, BlobDir)>,
}
impl Input {
    fn new(name: &[u8], data: &[u8], mode: u32, work: bool, crlf: bool) -> Result<Self> {
        if mode == 0 {
            return Ok(Self { path: "/dev/null".into(), _temp: None });
        }
        let path = Path::new(OsStr::from_bytes(name));
        if work && mode & 0o170000 == 0o100000 {
            return Ok(Self { path: path.into(), _temp: None });
        }
        let base = path.file_name().unwrap_or_else(|| OsStr::new("blob"));
        let dir = BlobDir::create()?;
        let mut tmp = TempFile::create(dir.0.join(base), FileMode::Private)?;
        if crlf && mode & 0o170000 == 0o100000 && !fori_diff::text::is_binary(data) && !data.contains(&b'\r') {
            for line in data.split_inclusive(|&c| c == b'\n') {
                if let Some(text) = line.strip_suffix(b"\n") {
                    tmp.write_all(text).and_then(|()| tmp.write_all(b"\r\n")).map_err(output_error)?;
                } else {
                    tmp.write_all(line).map_err(output_error)?;
                }
            }
        } else {
            tmp.write_all(data).map_err(output_error)?;
        }
        Ok(Self { path: tmp.path().into(), _temp: Some((tmp.close()?, dir)) })
    }
}

impl Choice<'_> {
    pub(super) fn external_command(&self) -> bool {
        self.ext.command.is_some()
    }
    pub(super) fn converter(&self, mode: u32) -> Option<&OsStr> {
        self.convert.filter(|_| mode & 0o170000 == 0o100000)
    }
    pub(super) fn convert<'a>(&self, name: &[u8], data: &'a [u8], mode: u32, work: bool) -> Result<Cow<'a, [u8]>> {
        self.convert_blob(name, data, mode, work, None)
    }
    pub(super) fn convert_blob<'a>(
        &self,
        name: &[u8],
        data: &'a [u8],
        mode: u32,
        work: bool,
        key: Option<&[u8]>,
    ) -> Result<Cow<'a, [u8]>> {
        let Some(program) = self.converter(mode) else {
            return Ok(Cow::Borrowed(data));
        };
        let cache = self.table.zip(key).filter(|_| !work);
        if let Some((table, key)) = cache
            && let Some(bytes) = table.get(key)?
        {
            return Ok(Cow::Owned(bytes));
        }
        let input = Input::new(name, data, mode, work, self.drivers.autocrlf)?;
        let mut cmd = self.drivers.command(program);
        cmd.arg(&input.path);
        let result = child::capture(cmd, b"")?;
        std::io::stderr().write_all(&result.stderr).map_err(output_error)?;
        if !result.status.success() {
            return Err(Error::invalid(format!("unable to read files to diff: {}", String::from_utf8_lossy(name))));
        }
        if let Some((table, key)) = cache {
            table.insert(key, &result.stdout);
        }
        Ok(Cow::Owned(result.stdout))
    }
    pub(super) fn external<H: HashKind>(
        &self,
        opts: &Options,
        file: &File<'_, H>,
        out: Option<&mut Vec<u8>>,
    ) -> Result<Option<bool>> {
        let Some(program) = &self.ext.command else { return Ok(None) };
        if out.is_none() && !self.ext.trusted {
            return Ok(Some(true));
        }
        let mut cmd = self.drivers.command(program);
        let pair = file.pair;
        let old = file.from.unwrap_or(file.path);
        let count = self.drivers.counter.get().saturating_add(1);
        self.drivers.counter.set(count);
        cmd.env("GIT_DIFF_PATH_COUNTER", count.to_string())
            .env("GIT_DIFF_PATH_TOTAL", self.drivers.total.get().to_string())
            .arg(OsStr::from_bytes(opts.display_path(old)));
        let mut inputs = Vec::new();
        if pair.status != b'U' {
            for (item, name, bytes, work) in [
                (pair.old, old, file.old, pair.unknown && opts.reverse),
                (pair.new, file.path, file.new, pair.unknown && !opts.reverse),
            ] {
                let input = Input::new(name, bytes, item.mode, work || opts.filesystem, self.drivers.autocrlf)?;
                cmd.arg(&input.path);
                if item.mode == 0 {
                    cmd.args([".", "."]);
                } else {
                    let id = if work || opts.filesystem { fori_core::Id::<H>::null() } else { item.id };
                    cmd.arg(OsString::from_vec(id.hex().as_bytes().to_vec())).arg(format!("{:06o}", item.mode));
                }
                inputs.push(input);
            }
            if old != file.path {
                cmd.arg(OsStr::from_bytes(opts.display_path(file.path)));
                let mut message = Vec::new();
                file.move_header(&mut message, opts.display_path(old), opts.display_path(file.path))?;
                if pair.old.id != pair.new.id {
                    let binary = opts.binary_level.is_some()
                        && (self.binary.unwrap_or_else(|| fori_diff::text::is_binary(file.old))
                            || self
                                .drivers
                                .choose(file.path, pair.new.mode)
                                .binary
                                .unwrap_or_else(|| fori_diff::text::is_binary(file.new)));
                    file.index_line(&mut message, opts.full_index || binary)?;
                }
                if !message.is_empty() {
                    let mut prefixed = Vec::new();
                    opts.write_output(&mut prefixed, &message)?;
                    cmd.arg(OsString::from_vec(prefixed));
                }
            }
        }
        let result = child::capture(cmd, b"")?;
        std::io::stderr().write_all(&result.stderr).map_err(output_error)?;
        if let Some(out) = out {
            out.extend(result.stdout);
        }
        match result.status.code() {
            Some(0) => Ok(Some(!self.ext.trusted)),
            Some(1) if self.ext.trusted => Ok(Some(true)),
            _ => Err(Error::invalid(format!(
                "external diff died, stopping at {}",
                String::from_utf8_lossy(opts.display_path(old))
            ))),
        }
    }
}
