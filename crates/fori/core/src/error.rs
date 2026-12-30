use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::{fmt, io};

/// An error with what is needed to report it and to choose the exit status. One pointer wide, so that results stay small in inner loops.
pub struct Error(Box<Detail>);

// Keep the broad Corrupt classification for callers handling damaged objects.
struct Detail {
    reason: Reason,
    hash_path_mismatch: bool,
    ref_published: bool,
    required_compaction_failure: bool,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug)]
pub enum Reason {
    /// A call of the system failed.
    Io { action: &'static str, path: PathBuf, source: io::Error },
    /// Someone else holds the lock at this path.
    Locked(PathBuf),
    /// Bytes from outside that are not what they have to be.
    Corrupt(Cow<'static, str>),
    /// An object that is named but not there, in hexadecimal digits.
    Missing(String),
    /// What the user asked for does not make sense in this repository.
    Invalid(String),
    /// Something of Git that fori does not have yet. Reported before anything is changed.
    Unsupported(Cow<'static, str>),
    /// The contents are part of an attack on SHA-1.
    Collision,
}

impl Error {
    pub fn io(action: &'static str, path: impl AsRef<Path>, source: io::Error) -> Self {
        Reason::Io { action, path: path.as_ref().to_owned(), source }.into()
    }

    pub fn corrupt(what: impl Into<Cow<'static, str>>) -> Self {
        Reason::Corrupt(what.into()).into()
    }

    pub fn hash_path_mismatch(actual: impl fmt::Display) -> Self {
        let mut error = Self::corrupt(format!("{actual}: hash-path mismatch"));
        error.0.hash_path_mismatch = true;
        error
    }

    pub fn is_hash_path_mismatch(&self) -> bool {
        self.0.hash_path_mismatch
    }

    /// Mark a failure following a successful reference publication, without changing its cause.
    pub fn after_ref_publication(mut self) -> Self {
        self.0.ref_published = true;
        self
    }

    /// The reference transaction took effect. This says nothing about subsequent command steps.
    pub fn is_ref_published(&self) -> bool {
        self.0.ref_published
    }

    /// Automatic compaction selected a segment after the reference transaction was published.
    pub fn required_compaction_failure(mut self) -> Self {
        self.0.required_compaction_failure = true;
        self.after_ref_publication()
    }

    pub fn is_required_compaction_failure(&self) -> bool {
        self.0.required_compaction_failure
    }

    pub fn invalid(what: impl Into<String>) -> Self {
        Reason::Invalid(what.into()).into()
    }

    pub fn unsupported(what: impl Into<Cow<'static, str>>) -> Self {
        Reason::Unsupported(what.into()).into()
    }

    /// Use only in preflight, before running children or publishing any change.
    pub fn refused(setting: impl fmt::Display) -> Self {
        Self::unsupported(format!("{setting}; nothing was changed"))
    }

    /// Do not print an option's value: it may contain credentials or a command.
    pub fn refused_option(command: &str, option: &[u8]) -> Self {
        let key = option.split(|&b| b == b'=').next().unwrap_or_default();
        Self::refused(format_args!("{command} {}", key.escape_ascii()))
    }

    pub fn reason(&self) -> &Reason {
        &self.0.reason
    }

    /// Whether a file or directory was not there.
    pub fn is_not_found(&self) -> bool {
        matches!(self.reason(), Reason::Io { source, .. } if source.kind() == io::ErrorKind::NotFound)
    }
}

impl From<Reason> for Error {
    #[cold]
    fn from(reason: Reason) -> Self {
        Self(Box::new(Detail {
            reason,
            hash_path_mismatch: false,
            ref_published: false,
            required_compaction_failure: false,
        }))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.reason() {
            Reason::Io { action, path, source } => write!(f, "cannot {action} '{}': {source}", path.display()),
            Reason::Locked(path) => write!(f, "'{}' exists: another Git process may be at work", path.display()),
            Reason::Corrupt(what) => write!(f, "corrupt data: {what}"),
            Reason::Missing(id) => write!(f, "object {id} is missing"),
            Reason::Invalid(what) => f.write_str(what),
            Reason::Unsupported(what) => write!(f, "not supported by fori yet: {what}"),
            Reason::Collision => f.write_str("the contents are part of a collision attack on SHA-1"),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.reason().fmt(f)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self.reason() {
            Reason::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
