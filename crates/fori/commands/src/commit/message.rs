use crate::Context;
use fori_core::{Error, Result};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::PathBuf,
};

#[derive(Default)]
pub(super) struct Options {
    pub(super) all: bool,
    pub(super) amend: bool,
    pub(super) allow_empty: bool,
    pub(super) allow_empty_message: bool,
    pub(super) signing: Signing,
    pub(super) verify: bool,
    pub(super) quiet: bool,
    pub(super) reuse: Option<OsString>,
    pub(super) reset_author: bool,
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
    pub(super) fn parse(args: &[OsString]) -> Result<Option<Self>> {
        let mut opts = Self { verify: true, ..Self::default() };
        let mut iter = args.iter();
        let mut no_edit = false;
        while let Some(arg) = iter.next() {
            let mut flag = arg.as_bytes();
            match flag {
                b"--all" => opts.all = true,
                b"--no-edit" => no_edit = true,
                b"--reset-author" => opts.reset_author = true,
                arg if matches!(
                    arg.split(|&b| b == b'=').next(),
                    Some(b"--author" | b"--date" | b"--reuse-message")
                ) =>
                {
                    let mut parts = arg.splitn(2, |&b| b == b'=');
                    let key = parts.next().unwrap_or_default();
                    let value = match parts.next() {
                        Some(value) => OsStr::from_bytes(value).to_owned(),
                        None => {
                            let Some(value) = iter.next() else { return Ok(None) };
                            value.clone()
                        }
                    };
                    match key {
                        b"--author" => opts.author = Some(value),
                        b"--date" => opts.date = Some(value),
                        _ => opts.reuse = Some(value),
                    }
                }
                b"--allow-empty" => opts.allow_empty = true,
                b"--allow-empty-message" => opts.allow_empty_message = true,
                b"--no-gpg-sign" => opts.signing = Signing::Disabled,
                b"--gpg-sign" => opts.signing = Signing::Key(Vec::new()),
                arg if arg.starts_with(b"--gpg-sign=") => {
                    opts.signing = Signing::Key(arg.strip_prefix(b"--gpg-sign=").unwrap_or_default().to_vec());
                }
                arg if arg.starts_with(b"--message=") => {
                    opts.append(arg.strip_prefix(b"--message=").unwrap_or_default())
                }
                arg if arg.starts_with(b"--file=") => {
                    opts.file = Some(OsStr::from_bytes(arg.strip_prefix(b"--file=").unwrap_or_default()).into());
                }
                b"--amend" => opts.amend = true,
                b"--no-verify" => opts.verify = false,
                b"--quiet" => opts.quiet = true,
                b"--message" => {
                    opts.append(iter.next().ok_or_else(|| Error::invalid("missing commit message"))?.as_bytes())
                }
                b"--file" => opts.file = Some(iter.next().ok_or_else(|| Error::invalid("missing file"))?.into()),
                b"--" if iter.len() == 0 => break,
                _ if flag == b"-" || flag.starts_with(b"--") => {
                    return Err(Error::unsupported("commit option or pathspec"));
                }
                _ if flag.starts_with(b"-") => {
                    flag = flag.strip_prefix(b"-").unwrap_or_default();
                    while let Some((&opt, tail)) = flag.split_first() {
                        match opt {
                            b'a' => opts.all = true,
                            b'q' => opts.quiet = true,
                            b'n' => opts.verify = false,
                            b'S' => {
                                opts.signing = Signing::Key(tail.to_vec());
                                break;
                            }
                            b'm' | b'F' | b'C' => {
                                let value = if tail.is_empty() {
                                    let Some(value) = iter.next() else { return Ok(None) };
                                    value.as_bytes()
                                } else {
                                    tail
                                };
                                match opt {
                                    b'm' => opts.append(value),
                                    b'C' => opts.reuse = Some(OsStr::from_bytes(value).to_owned()),
                                    _ => opts.file = Some(OsStr::from_bytes(value).into()),
                                }
                                break;
                            }
                            _ => return Err(Error::unsupported("commit option")),
                        }
                        flag = tail;
                    }
                }
                _ => return Err(Error::unsupported("partial commit")),
            }
        }
        if opts.message.is_some() && opts.file.is_some() {
            return Err(Error::invalid("options '-m' and '-F' cannot be used together"));
        }
        if opts.reset_author && (opts.author.is_some() || (!opts.amend && opts.reuse.is_none())) {
            return Err(Error::invalid("incompatible --reset-author"));
        }
        if opts.message.is_none() && opts.file.is_none() {
            if opts.reuse.is_none() {
                if !no_edit || !opts.amend {
                    return Err(Error::unsupported("interactive commit editor"));
                }
                opts.reuse = Some("HEAD".into());
            }
        } else if opts.reuse.is_some() {
            return Err(Error::invalid("options '-m' or '-F' and '-C' cannot be used together"));
        }
        Ok(Some(opts))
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
            let mail = parts.next().ok_or_else(|| Error::unsupported("author lookup by pattern"))?;
            let mail = mail.strip_suffix(b">").ok_or_else(|| Error::invalid("invalid author"))?;
            if name.trim_ascii().is_empty() || value.contains(&b'\n') || mail.iter().any(|b| matches!(b, b'<' | b'>')) {
                return Err(Error::invalid("invalid author"));
            }
            [name.trim_ascii(), b" <", mail.trim_ascii(), b">"].concat()
        } else {
            identity.to_vec()
        };
        let date = if let Some(value) = &self.date {
            fori_repo::parse_date(value.to_str().ok_or_else(|| Error::invalid("invalid date"))?)?.into_bytes()
        } else {
            stamp.trim_ascii().to_vec()
        };
        *author = [identity.as_slice(), b" ", &date].concat();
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

    pub(super) fn read(&self, ctx: &Context<'_>) -> Result<Vec<u8>> {
        let mut bytes = if let Some(file) = &self.file {
            if file == std::path::Path::new("-") {
                let mut bytes = Vec::new();
                io::stdin().lock().read_to_end(&mut bytes).map_err(|e| Error::io("read", "stdin", e))?;
                bytes
            } else {
                let path = ctx.cwd.join(file);
                fs::read(&path).map_err(|e| Error::io("read", path, e))?
            }
        } else {
            self.message.clone().unwrap_or_default()
        };
        clean(&mut bytes)?;
        Ok(bytes)
    }
}

/// Git interprets invalid UTF-8 bytes in the commit buffer as Latin-1.
pub(super) fn repair_utf8(bytes: &mut Vec<u8>) {
    if std::str::from_utf8(bytes).is_ok() {
        return;
    }
    let mut fixed = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        fixed.push_str(chunk.valid());
        fixed.extend(chunk.invalid().iter().copied().map(char::from));
    }
    *bytes = fixed.into_bytes();
    let _ = std::io::Write::write_all(&mut io::stderr(), b"Warning: commit message did not conform to UTF-8.\n");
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
