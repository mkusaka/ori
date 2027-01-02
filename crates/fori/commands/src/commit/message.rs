use crate::Context;
use fori_core::{Error, Result};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Autosquash {
    Squash,
    Fixup,
    Amend,
    Reword,
}

#[derive(Default, Clone, Copy, PartialEq)]
pub(crate) enum Cleanup {
    Verbatim,
    #[default]
    Whitespace,
    Strip,
    Scissors,
}

impl Cleanup {
    pub(crate) fn parse(value: &[u8], edit: bool) -> Result<Self> {
        match value {
            b"default" if edit => Ok(Self::Strip),
            b"scissors" if edit => Ok(Self::Scissors),
            b"default" | b"whitespace" | b"scissors" => Ok(Self::Whitespace),
            b"verbatim" => Ok(Self::Verbatim),
            b"strip" => Ok(Self::Strip),
            _ => Err(Error::invalid(format!("Invalid cleanup mode {}", String::from_utf8_lossy(value)))),
        }
    }
}

#[derive(Default)]
pub(super) struct Options {
    pub(super) all: bool,
    pub(super) interactive: bool,
    pub(super) patch: bool,
    pub(super) patch_settings: crate::add::patch::Settings,
    pub(super) edit: bool,
    pub(super) include_status: bool,
    pub(super) verbose: u8,
    pub(super) cleanup: Cleanup,
    pub(super) template: Option<PathBuf>,
    pub(super) supplied: bool,
    pub(super) paths: Vec<OsString>,
    pub(super) include: bool,
    pub(super) amend_only: bool,
    pub(super) dry: bool,
    pub(super) status: Vec<OsString>,
    pub(super) amend: bool,
    pub(super) skip_rewrite_hook: bool,
    pub(super) allow_empty: bool,
    pub(super) allow_empty_message: bool,
    pub(super) signing: Signing,
    pub(super) verify: bool,
    pub(super) quiet: bool,
    pub(super) reuse: Option<OsString>,
    pub(super) reset_author: bool,
    pub(super) picked: bool,
    pub(super) autosquash: Option<(Autosquash, OsString)>,
    pub(super) trailers: Vec<Vec<u8>>,
    signoff: bool,
    author: Option<OsString>,
    date: Option<OsString>,
    message: Option<Vec<u8>>,
    file: Option<PathBuf>,
}

#[derive(Default)]
pub(super) enum Signing {
    #[default]
    Config,
    Disabled,
    Key(Vec<u8>),
}

impl Options {
    fn filename(&mut self, ctx: &Context<'_>, template: bool, raw: &[u8]) -> Result<()> {
        let optional = raw.strip_prefix(b":(optional)");
        let name = OsStr::from_bytes(optional.unwrap_or(raw));
        if name.is_empty() {
            if optional.is_some() {
                return Err(Error::invalid("empty optional commit filename"));
            }
            if template {
                // Explicitly cleared, not a request to use commit.template.
                self.template = Some(PathBuf::new());
            } else {
                self.file = None;
            }
            return Ok(());
        }
        let path = if name == "-" { ctx.root()? } else { &ctx.cwd }.join(name);
        if optional.is_some() && !path.try_exists().map_err(|e| Error::io("stat", &path, e))? {
            return Ok(());
        }
        if template {
            self.template = Some(path);
        } else {
            self.file = Some(if name == "-" { "-".into() } else { path });
        }
        Ok(())
    }

    pub(super) fn parse(ctx: &Context<'_>, args: &[OsString]) -> Result<Option<Self>> {
        let mut path_file = crate::add::PathFile::default();
        let mut opts =
            Self { verify: true, include_status: ctx.repo.config.boolean("commit.status", true)?, ..Self::default() };
        let mut cleanup = None;
        let mut iter = args.iter();
        let mut editing = None;
        let mut verbose: Option<u8> = None;
        let mut reedit = false;
        let mut only = false;
        let mut format = None;
        let mut nul = false;
        const LONG: &[&[u8]] = &[
            b"--ahead-behind",
            b"--all",
            b"--allow-empty",
            b"--allow-empty-message",
            b"--amend",
            b"--author",
            b"--branch",
            b"--cleanup",
            b"--date",
            b"--dry-run",
            b"--edit",
            b"--file",
            b"--fixup",
            b"--gpg-sign",
            b"--include",
            b"--interactive",
            b"--inter-hunk-context",
            b"--long",
            b"--message",
            b"--null",
            b"--only",
            b"--patch",
            b"--pathspec-from-file",
            b"--pathspec-file-nul",
            b"--porcelain",
            b"--quiet",
            b"--reedit-message",
            b"--reset-author",
            b"--reuse-message",
            b"--short",
            b"--signoff",
            b"--squash",
            b"--status",
            b"--template",
            b"--trailer",
            b"--untracked-files",
            b"--unified",
            b"--verbose",
            b"--verify",
            b"--post-rewrite",
        ];
        while let Some(arg) = iter.next() {
            let (name, attached) = crate::options::long_spelling(arg.as_bytes(), LONG)?;
            let mut flag = if attached.is_none() { name } else { arg.as_bytes() };
            match flag {
                b"--all" | b"--no-all" => opts.all = flag == b"--all",
                b"--interactive" | b"--no-interactive" => opts.interactive = flag == b"--interactive",
                b"--patch" | b"--no-patch" => opts.patch = flag == b"--patch",
                option if opts.patch_settings.option(option, &mut iter)? => (),
                b"--pathspec-file-nul" | b"--no-pathspec-file-nul" => path_file.nul = flag == b"--pathspec-file-nul",
                // Negating OPTION_FILENAME keeps a previous source; an empty value clears it.
                b"--no-pathspec-from-file" | b"--no-file" | b"--no-template" => (),
                b"--no-message" => opts.message = None,
                b"--pathspec-from-file" => {
                    let Some(value) = iter.next() else {
                        eprintln!("error: option `pathspec-from-file' requires a value");
                        return Ok(None);
                    };
                    path_file.source(ctx, value.as_bytes())?;
                }
                value if let Some(file) = value.strip_prefix(b"--pathspec-from-file=") => {
                    path_file.source(ctx, file)?
                }
                value
                    if let Some(name) = value.strip_prefix(b"--")
                        && let Some(end) = name.iter().position(|&b| b == b'=')
                        && matches!(
                            &name[..end],
                            b"pathspec-file-nul"
                                | b"no-pathspec-file-nul"
                                | b"no-pathspec-from-file"
                                | b"no-file"
                                | b"no-template"
                                | b"no-message"
                                | b"no-cleanup"
                        ) =>
                {
                    crate::options::no_value(&name[..end], true)?;
                    return Ok(None);
                }
                b"--only" | b"--no-only" => only = flag == b"--only",
                b"--include" | b"--no-include" => opts.include = flag == b"--include",
                b"--dry-run" | b"--no-dry-run" => opts.dry = flag == b"--dry-run",
                b"--status" | b"--no-status" => opts.include_status = flag == b"--status",
                b"--no-cleanup" => cleanup = None,
                b"--cleanup" => {
                    let Some(value) = iter.next() else {
                        eprintln!("error: option `cleanup' requires a value");
                        return Ok(None);
                    };
                    cleanup = Some(value.as_bytes());
                }
                _ if name == b"--cleanup" => cleanup = attached,
                b"--short" | b"--porcelain" | b"--long" => format = Some(OsStr::from_bytes(flag).to_owned()),
                b"--no-short" | b"--no-porcelain" | b"--no-long" => format = None,
                b"-z" | b"--null" | b"--no-null" => nul = flag != b"--no-null",
                b"--branch" | b"--no-branch" | b"-b" | b"--ahead-behind" | b"--no-ahead-behind" => {
                    opts.status.push(OsStr::from_bytes(flag).to_owned());
                }
                b"--no-untracked-files" => opts.status.retain(|word| {
                    !word.as_bytes().starts_with(b"-u") && !word.as_bytes().starts_with(b"--untracked-files")
                }),
                _ if name == b"--untracked-files" => opts.status.push(attached.map_or_else(
                    || "--untracked-files".into(),
                    |value| OsStr::from_bytes(&[b"--untracked-files=".as_slice(), value].concat()).to_owned(),
                )),
                value if value.starts_with(b"-u") => opts.status.push(arg.clone()),
                b"--no-edit" | b"--edit" => editing = Some(flag == b"--edit"),
                b"--reset-author" | b"--no-reset-author" => opts.reset_author = flag == b"--reset-author",
                b"--no-author" => opts.author = None,
                b"--no-date" => opts.date = None,
                b"--no-reuse-message" | b"--no-reedit-message" => {
                    opts.reuse = None;
                    reedit = false;
                }
                b"--no-trailer" => opts.trailers.clear(),
                b"--signoff" => opts.signoff = true,
                b"--no-signoff" => opts.signoff = false,
                _ if matches!(
                    name,
                    b"--author"
                        | b"--date"
                        | b"--reuse-message"
                        | b"--reedit-message"
                        | b"--file"
                        | b"--template"
                        | b"--message"
                        | b"--fixup"
                        | b"--squash"
                        | b"--trailer"
                ) =>
                {
                    let key = name;
                    let value = match attached {
                        Some(value) => OsStr::from_bytes(value).to_owned(),
                        None => {
                            let Some(value) = iter.next() else {
                                eprintln!("error: option `{}' requires a value", String::from_utf8_lossy(&key[2..]));
                                return Ok(None);
                            };
                            value.clone()
                        }
                    };
                    match key {
                        b"--message" => opts.append(value.as_bytes()),
                        b"--file" | b"--template" => opts.filename(ctx, key == b"--template", value.as_bytes())?,
                        b"--author" => opts.author = Some(value),
                        b"--date" => opts.date = Some(value),
                        b"--fixup" | b"--squash" => {
                            if opts.autosquash.is_some() {
                                return Err(Error::invalid("multiple autosquash targets"));
                            }
                            let (kind, target) = if key == b"--squash" {
                                (Autosquash::Squash, value)
                            } else if let Some(target) = value.as_bytes().strip_prefix(b"amend:") {
                                (Autosquash::Amend, OsStr::from_bytes(target).to_owned())
                            } else if let Some(target) = value.as_bytes().strip_prefix(b"reword:") {
                                (Autosquash::Reword, OsStr::from_bytes(target).to_owned())
                            } else {
                                (Autosquash::Fixup, value)
                            };
                            opts.autosquash = Some((kind, target));
                        }
                        b"--trailer" => {
                            let mut parts = value.as_bytes().splitn(2, |&b| matches!(b, b':' | b'='));
                            let token = parts.next().unwrap_or_default().trim_ascii();
                            if token.is_empty() || value.as_bytes().contains(&b'\n') {
                                return Err(Error::unsupported("complex trailer"));
                            }
                            opts.trailers.push(value.as_bytes().to_vec());
                        }
                        _ => {
                            reedit = key == b"--reedit-message";
                            opts.reuse = Some(value);
                        }
                    }
                }
                b"--allow-empty" | b"--no-allow-empty" => opts.allow_empty = flag == b"--allow-empty",
                b"--allow-empty-message" | b"--no-allow-empty-message" => {
                    opts.allow_empty_message = flag == b"--allow-empty-message"
                }
                b"--no-gpg-sign" => opts.signing = Signing::Disabled,
                b"--gpg-sign" => opts.signing = Signing::Key(Vec::new()),
                _ if name == b"--gpg-sign" => opts.signing = Signing::Key(attached.unwrap_or_default().to_vec()),
                b"--amend" | b"--no-amend" => opts.amend = flag == b"--amend",
                b"--no-post-rewrite" => opts.skip_rewrite_hook = true,
                b"--post-rewrite" => opts.skip_rewrite_hook = false,
                b"--verify" | b"--no-verify" => opts.verify = flag == b"--verify",
                b"--quiet" | b"--no-quiet" => opts.quiet = flag == b"--quiet",
                b"--verbose" => verbose = Some(verbose.unwrap_or(0).saturating_add(1)),
                b"--no-verbose" => verbose = Some(0),
                b"--" | b"--end-of-options" => {
                    opts.paths.extend(iter.cloned());
                    break;
                }
                _ if flag == b"-" || flag.starts_with(b"--") => {
                    return Err(Error::unsupported("commit option or pathspec"));
                }
                _ if flag.starts_with(b"-") => {
                    flag = flag.strip_prefix(b"-").unwrap_or_default();
                    while let Some((&opt, tail)) = flag.split_first() {
                        match opt {
                            b'a' => opts.all = true,
                            b'p' => opts.patch = true,
                            b'i' => opts.include = true,
                            b'o' => only = true,
                            b'q' => opts.quiet = true,
                            b'v' => verbose = Some(verbose.unwrap_or(0).saturating_add(1)),
                            b'n' => opts.verify = false,
                            b's' => opts.signoff = true,
                            b'S' => {
                                opts.signing = Signing::Key(tail.to_vec());
                                break;
                            }
                            b'e' => editing = Some(true),
                            b'm' | b'F' | b'C' | b'c' | b't' => {
                                let value = if tail.is_empty() {
                                    let Some(value) = iter.next() else {
                                        eprintln!("error: switch `{}' requires a value", char::from(opt));
                                        return Ok(None);
                                    };
                                    value.as_bytes()
                                } else {
                                    tail
                                };
                                match opt {
                                    b'm' => opts.append(value),
                                    b'C' | b'c' => {
                                        reedit = opt == b'c';
                                        opts.reuse = Some(OsStr::from_bytes(value).to_owned());
                                    }
                                    _ => opts.filename(ctx, opt == b't', value)?,
                                }
                                break;
                            }
                            _ => return Err(Error::unsupported("commit option")),
                        }
                        flag = tail;
                    }
                }
                _ => opts.paths.push(arg.clone()),
            }
        }
        opts.dry |= format.is_some() || nul;
        opts.status.extend(format);
        if nul {
            opts.status.push("-z".into());
        }
        opts.patch_settings.check(opts.patch)?;
        let conflict =
            if opts.interactive || opts.patch { Some("--interactive/--patch") } else { opts.all.then_some("-a") };
        if let Some(paths) = path_file.read(ctx, &opts.paths, conflict)? {
            opts.paths = paths;
        }
        if (opts.interactive || opts.patch) && (only || opts.include || opts.all || opts.dry) {
            return Err(Error::unsupported("combined interactive commit"));
        }
        if let Some((kind @ (Autosquash::Reword | Autosquash::Amend), _)) = &opts.autosquash {
            let reword = *kind == Autosquash::Reword;
            if opts.message.is_some() {
                let action = if reword { "reword" } else { "amend" };
                return Err(Error::invalid(format!("options '-m' and '--fixup:{action}' cannot be used together")));
            }
            if reword {
                if opts.patch || opts.interactive || opts.all || opts.include || only {
                    return Err(Error::invalid(
                        "reword option of '--fixup' and '--patch/--interactive/--all/--include/--only' cannot be used together",
                    ));
                }
                if let Some(path) = opts.paths.first() {
                    return Err(Error::invalid(format!(
                        "reword option of '--fixup' and path '{}' cannot be used together",
                        path.to_string_lossy()
                    )));
                }
                only = true;
            }
            if only && opts.paths.is_empty() {
                opts.allow_empty = true;
            }
        }
        if opts.include && only {
            return Err(Error::invalid("options '-i/--include' and '-o/--only' cannot be used together"));
        }
        if opts.all && (only || opts.include || !opts.paths.is_empty()) {
            return Err(Error::invalid("incompatible partial commit options"));
        }
        opts.amend_only = only && (opts.amend || opts.allow_empty) && opts.paths.is_empty();
        if (opts.include || only) && opts.paths.is_empty() && !opts.amend_only {
            return Err(Error::invalid("No paths with --include/--only does not make sense."));
        }
        opts.verbose = match verbose {
            Some(n) => n,
            None if ctx.repo.config.raw("commit.verbose").is_some() => {
                match ctx.repo.config.integer("commit.verbose", 0) {
                    Ok(n) => n.clamp(0, 2) as u8,
                    Err(_) => u8::from(ctx.repo.config.boolean("commit.verbose", false)?),
                }
            }
            None => 0,
        };
        if let Some(pattern) = &opts.author
            && !pattern.as_bytes().contains(&b'>')
        {
            opts.author = Some(match ctx.repo.layout.format {
                fori_core::Format::Sha1 => find_author::<fori_core::Sha1>(ctx, pattern)?,
                fori_core::Format::Sha256 => find_author::<fori_core::Sha256>(ctx, pattern)?,
            });
        }
        if opts.dry {
            if opts.verbose > 0 {
                opts.status.push(if opts.verbose > 1 { "-vv" } else { "-v" }.into());
            }
            if opts.amend && !opts.paths.is_empty() {
                return Err(Error::unsupported("partial dry run with amend"));
            }
            return Ok(Some(opts));
        }
        if opts.message.is_some() && opts.file.is_some() {
            return Err(Error::invalid("options '-m' and '-F' cannot be used together"));
        }
        if opts.reset_author && opts.author.is_some() {
            return Err(Error::invalid("options '--reset-author' and '--author' cannot be used together"));
        }
        if let Some((kind, _)) = &opts.autosquash
            && *kind != Autosquash::Squash
            && (opts.reuse.is_some() || opts.file.is_some())
        {
            let option = if opts.file.is_some() { "-F" } else { "-C" };
            return Err(Error::invalid(format!("options '{option}' and '--fixup' cannot be used together")));
        }
        let explicit = opts.message.is_some() || opts.file.is_some();
        if explicit && opts.reuse.is_some() {
            return Err(Error::invalid("options '-m' or '-F' and '-C' cannot be used together"));
        }
        opts.supplied = explicit || opts.autosquash.is_some();
        opts.edit = editing.unwrap_or(
            reedit || (!explicit && opts.reuse.is_none() && !matches!(opts.autosquash, Some((Autosquash::Fixup, _)))),
        );
        let cleanup = cleanup.or_else(|| ctx.repo.config.get("commit.cleanup")).unwrap_or(b"default");
        opts.cleanup = Cleanup::parse(cleanup, opts.edit)?;
        if opts.amend && !opts.supplied && opts.reuse.is_none() {
            opts.reuse = Some("HEAD".into());
        }
        Ok(Some(opts))
    }

    pub(super) fn show_date(&self) -> bool {
        self.date.is_some() || (!self.reset_author && (self.reuse.is_some() || self.amend || self.picked))
    }

    pub(super) fn summary_identity(&self, author: &[u8], committer: &[u8]) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        if !self.quiet {
            let end = author
                .iter()
                .rposition(|&b| b == b'>')
                .ok_or_else(|| Error::invalid("invalid author"))?
                .saturating_add(1);
            let identity = author.get(..end).ok_or_else(|| Error::invalid("invalid author"))?;
            if !committer.starts_with(identity) {
                out.extend_from_slice(b"\n Author: ");
                out.extend_from_slice(identity);
            }
            if self.show_date() {
                out.extend_from_slice(b"\n Date: ");
                crate::for_each_ref::object::date_value(
                    author.get(end..).unwrap_or_default().trim_ascii(),
                    b"default",
                    &mut out,
                )?;
            }
        }
        Ok(out)
    }

    pub(super) fn override_author(&self, author: &mut Vec<u8>) -> Result<()> {
        if self.author.is_none() && self.date.is_none() {
            return Ok(());
        }
        let (identity, stamp) =
            author.split_at(author.iter().rposition(|&b| b == b'>').ok_or_else(|| Error::corrupt("author"))? + 1);
        let identity = if let Some(value) = &self.author {
            let value = value.as_bytes().trim_ascii();
            let mut parts = value.splitn(2, |&b| b == b'<');
            let name = parts.next().unwrap_or_default();
            let mail = parts.next().ok_or_else(|| Error::invalid("invalid author"))?;
            let mail = mail.strip_suffix(b">").ok_or_else(|| Error::invalid("invalid author"))?;
            let name = ident_field(name);
            if name.is_empty() || value.contains(&b'\n') || mail.iter().any(|b| matches!(b, b'<' | b'>')) {
                return Err(Error::invalid("invalid author"));
            }
            [name.as_slice(), b" <", &ident_field(mail), b">"].concat()
        } else {
            identity.to_vec()
        };
        let date = if let Some(value) = &self.date {
            author_date(value.to_str().ok_or_else(|| Error::invalid("invalid date"))?)?.into_bytes()
        } else {
            stamp.trim_ascii().to_vec()
        };
        *author = [identity.as_slice(), b" ", &date].concat();
        Ok(())
    }

    pub(super) fn finish(&self, message: &mut Vec<u8>, committer: &[u8], ctx: &Context<'_>) -> Result<()> {
        let config = &ctx.repo.config;
        if self.signoff
            && let Some(end) = committer.iter().rposition(|&b| b == b'>')
            && let Some(who) = committer.get(..=end)
        {
            let tail = message.split_off(message_end(message, crate::config::editor::comment(ctx)?));
            if self.edit && message.is_empty() {
                // Leave room for the subject and separator in a new draft.
                message.push(b'\n');
            }
            trailer(message, &[b"Signed-off-by: ".as_slice(), who, b"\n"].concat(), config);
            message.extend_from_slice(&tail);
        }
        if !self.trailers.is_empty() {
            crate::mail::record_trailers(config, Some(ctx.root()?), &self.trailers, Some(message))?;
        }
        Ok(())
    }

    fn append(&mut self, text: &[u8]) {
        let bytes = self.message.get_or_insert_default();
        if !bytes.is_empty() {
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(text);
        if !bytes.ends_with(b"\n") {
            bytes.push(b'\n');
        }
    }

    /// Squash conflicts leave two pieces: the commit list, followed by
    /// MERGE_MSG's conflict block. An explicit message wins over both.
    pub(super) fn squash_message(&self, ctx: &Context<'_>) -> Result<Option<Vec<u8>>> {
        if self.supplied || self.reuse.is_some() {
            return Ok(None);
        }
        let dir = &ctx.repo.layout.git_dir;
        let path = dir.join("SQUASH_MSG");
        let mut text = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::io("read", path, e)),
        };
        let path = dir.join("MERGE_MSG");
        match fs::read(&path) {
            Ok(extra) => text.extend_from_slice(&extra),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(Error::io("read", path, e)),
        }
        if self.cleanup != Cleanup::Verbatim {
            clean(&mut text)?;
        }
        Ok(Some(text))
    }

    pub(super) fn read(&self) -> Result<Vec<u8>> {
        let mut bytes = if let Some(file) = &self.file {
            if file == std::path::Path::new("-") {
                let mut bytes = Vec::new();
                io::stdin().lock().read_to_end(&mut bytes).map_err(|e| Error::io("read", "stdin", e))?;
                bytes
            } else {
                fs::read(file).map_err(|e| Error::io("read", file, e))?
            }
        } else {
            self.message.clone().unwrap_or_default()
        };
        if self.cleanup != Cleanup::Verbatim {
            clean(&mut bytes)?;
        }
        Ok(bytes)
    }
}

// Explicit --author bypasses Config::author. Apply ident.c's boundary rules to both fields.
fn ident_field(field: &[u8]) -> Vec<u8> {
    let crud = |b: &u8| matches!(*b, 0..=32 | b',' | b':' | b';' | b'<' | b'>' | b'"' | b'\\' | b'\'');
    let mut clean: Vec<_> = field.iter().copied().skip_while(crud).filter(|&b| b != b'>').collect();
    while clean.last().is_some_and(crud) {
        clean.pop();
    }
    clean
}

// Search all reachable commits by mapped identity, newest first.
fn find_author<H: fori_core::HashKind>(ctx: &Context<'_>, pattern: &OsStr) -> Result<OsString> {
    let mut query = crate::log::MessageQuery::default();
    let term = [b"--author=".as_slice(), pattern.as_bytes()].concat();
    query.option(b"-i");
    query.option(&term);
    let filter = query.compile(ctx, false)?.ok_or_else(|| Error::invalid("missing author pattern"))?;
    let mut fmt = crate::pretty::Format { use_map: true, ..Default::default() };
    fmt.map.load(ctx)?;
    let store = ctx.objects::<H>()?;
    let mut history = crate::ranges::history(ctx, &store)?;
    let mut range = crate::ranges::Range::default();
    range.add(ctx, &store, &mut history, b"--all")?;
    let mut walk = history.walk(&range.tips, Default::default())?;
    let mut page = fori_history::Page::default();
    let mut scratch = Vec::new();
    while walk.read_page(fori_history::Need::Bodies, 1, &mut page)? {
        for (_, raw) in page.bodies() {
            if filter.matches(raw, b"", &fmt, &mut scratch)? {
                let person = fmt.map.apply(crate::pretty::Person::parse(raw, b"author "));
                return Ok(OsString::from_vec([person.name, b" <", person.email, b">"].concat()));
            }
        }
    }
    Err(Error::invalid(format!(
        "--author '{}' is not 'Name <email>' and matches no existing author",
        pattern.to_string_lossy()
    )))
}

// Unlike GIT_AUTHOR_DATE, --date accepts informal time words. Leave
// calendar validation and local offset calculation to the shared parser.
fn author_date(value: &str) -> Result<String> {
    let error = match fori_repo::parse_date(value) {
        Ok(date) => return Ok(date),
        Err(err) => err,
    };
    if !matches!(error.reason(), fori_core::Reason::Invalid(_)) {
        return Err(error);
    }
    match crate::rev_list::approximate(value, true) {
        Ok(seconds) => {
            let stamp =
                jiff::Timestamp::from_second(i64::try_from(seconds).map_err(|_| Error::invalid("invalid date"))?)
                    .map_err(|_| Error::invalid("invalid date"))?;
            let local = stamp.to_zoned_datetime(fori_repo::local_zone());
            return Ok(format!("{seconds} {}", local.strftime("%z")));
        }
        Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => {
            return Err(Error::invalid(format!("invalid date format: {value}")));
        }
        Err(_) => (),
    }
    let mut clock = None;
    let mut date = String::new();
    for word in value.split_ascii_whitespace() {
        let time = if word.eq_ignore_ascii_case("midnight") {
            "00:00:00"
        } else if word.eq_ignore_ascii_case("noon") {
            "12:00:00"
        } else if word.eq_ignore_ascii_case("tea") {
            "17:00:00"
        } else {
            date.push_str(word);
            date.push(' ');
            continue;
        };
        if clock.replace(time).is_some() {
            return Err(error);
        }
    }
    let Some(clock) = clock else { return Err(error) };
    date.push_str(clock);
    fori_repo::parse_date(&date)
}

// Git commit.c:ignored_log_message_bytes excludes trailing comments and
// the uncommented conflict list written by older versions.
pub(super) fn message_end(message: &[u8], comment: &[u8]) -> usize {
    let (mut end, mut offset, mut conflicts) = (0, 0, false);
    for line in message.split_inclusive(|&c| c == b'\n') {
        offset += line.len();
        if line == b"\n" || line.starts_with(comment) {
            continue;
        }
        if line == b"Conflicts:\n" {
            conflicts = true;
        } else if !conflicts || !line.starts_with(b"\t") {
            conflicts = false;
            end = offset;
        }
    }
    end
}

pub(crate) fn trailer(message: &mut Vec<u8>, line: &[u8], config: &fori_repo::Config) {
    if message.ends_with(line) {
        return;
    }
    // Git trailer.c: a mixed final paragraph needs a recognized trailer
    // and at least one trailer per four lines; a lone colon isn't enough.
    let has_trailers =
        message.windows(2).rposition(|w| w == b"\n\n").and_then(|n| message.get(n.saturating_add(2)..)).is_some_and(
            |paragraph| {
                let mut known = false;
                let (mut fields, mut other) = (0usize, 0usize);
                for row in paragraph.split(|&b| b == b'\n').filter(|s| !s.is_empty()) {
                    if row.starts_with(b"(cherry picked from commit ") {
                        known = true;
                        fields += 1;
                        continue;
                    }
                    let Some(key) = row
                        .iter()
                        .position(|&b| b == b':')
                        .and_then(|n| row.get(..n))
                        .filter(|k| !k.is_empty() && k.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-'))
                    else {
                        other += 1;
                        continue;
                    };
                    fields += 1;
                    known |= key.eq_ignore_ascii_case(b"signed-off-by")
                        || config.entries().any(|(_, name, _)| {
                            name.strip_prefix(b"trailer.")
                                .and_then(|k| k.split(|&c| c == b'.').next())
                                .is_some_and(|n| n.eq_ignore_ascii_case(key))
                        });
                }
                fields > 0 && (other == 0 || known && fields.saturating_mul(3) >= other)
            },
        );
    if !message.is_empty() && !has_trailers {
        message.push(b'\n');
    }
    message.extend_from_slice(line);
}

/// Git interprets invalid UTF-8 bytes in the commit buffer as Latin-1.
pub(crate) fn repair_utf8(bytes: &mut Vec<u8>) {
    // Git commit.c: Unicode noncharacters are valid Rust scalars, but
    // each byte of their encoding is repaired separately as Latin-1.
    fn noncharacter(ch: char) -> bool {
        matches!(ch, '\u{fdd0}'..='\u{fdef}') || (u32::from(ch) & 0xffff) >= 0xfffe
    }
    if bytes.is_ascii() || std::str::from_utf8(bytes).is_ok_and(|s| !s.chars().any(noncharacter)) {
        return;
    }
    let mut fixed = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        for ch in chunk.valid().chars() {
            if noncharacter(ch) {
                fixed.extend(ch.encode_utf8(&mut [0; 4]).bytes().map(char::from));
            } else {
                fixed.push(ch);
            }
        }
        fixed.extend(chunk.invalid().iter().copied().map(char::from));
    }
    *bytes = fixed.into_bytes();
    // Git commit.c: commit_utf8_warn.
    let _ = std::io::Write::write_all(&mut io::stderr(), b"Warning: commit message did not conform to UTF-8.\nYou may want to amend it after fixing the message, or set the config\nvariable i18n.commitEncoding to the encoding your project uses.\n");
}

/// Default non-editor cleanup: remove trailing spaces and squeeze blank lines; retain comments.
pub(super) fn clean(bytes: &mut Vec<u8>) -> Result<()> {
    if bytes.contains(&0) {
        return Err(Error::invalid("NUL in commit message"));
    }
    let mut clean = Vec::with_capacity(bytes.len());
    let mut blank = false;
    for line in bytes.split(|b| *b == b'\n') {
        let line = line.trim_ascii_end();
        if line.is_empty() {
            blank = !clean.is_empty();
            continue;
        }
        if blank {
            clean.push(b'\n');
            blank = false;
        }
        clean.extend_from_slice(line);
        clean.push(b'\n');
    }
    *bytes = clean;
    Ok(())
}
