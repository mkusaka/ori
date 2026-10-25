use std::fmt;

/// A failure carrying the exact text and exit status Git reports for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Printed as `fatal: <msg>`, exit 128.
    Fatal(String),
    /// Printed verbatim (usage text or `error: ...` lines), exit 129.
    Usage(String),
    /// Usage/help block printed to stdout, exit 129.
    UsageHelp(String),
    /// Output printed to stdout, then exit with the given status.
    Output(i32, String),
    /// Printed verbatim when non-empty, then exit with the given status.
    Exit(i32, String),
}

impl Error {
    pub fn fatal(msg: impl Into<String>) -> Self {
        Self::Fatal(msg.into())
    }

    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Fatal(_) => 128,
            Self::Usage(_) | Self::UsageHelp(_) => 129,
            Self::Output(code, _) | Self::Exit(code, _) => *code,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fatal(msg) => write!(f, "fatal: {msg}"),
            Self::Usage(msg) | Self::UsageHelp(msg) | Self::Output(_, msg) | Self::Exit(_, msg) => {
                f.write_str(msg)
            }
        }
    }
}

impl std::error::Error for Error {}

impl From<String> for Error {
    fn from(msg: String) -> Self {
        Self::Fatal(msg)
    }
}

impl From<&str> for Error {
    fn from(msg: &str) -> Self {
        Self::Fatal(msg.to_owned())
    }
}

impl From<std::io::Error> for Error {
    fn from(err: std::io::Error) -> Self {
        Self::Fatal(err.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
