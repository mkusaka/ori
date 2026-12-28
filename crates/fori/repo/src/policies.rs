use crate::{Config, Repository, Storage};
use fori_core::{Error, Result};
use fori_refs::LockTimeout;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Abbrev {
    Auto,
    Full,
    Length(usize),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafeCrlf {
    Warn,
    Reject,
    Off,
}
#[derive(Debug, Default)]
pub struct Driver {
    pub clean: Option<Vec<u8>>,
    pub smudge: Option<Vec<u8>>,
    pub process: Option<Vec<u8>>,
    pub required: bool,
}
#[derive(Debug)]
pub struct Conversion {
    pub auto: bool,
    pub input: bool,
    pub crlf: bool,
    pub safe: SafeCrlf,
    drivers: HashMap<Vec<u8>, Driver>,
    roundtrip: Option<Vec<u8>>,
}
impl Conversion {
    pub fn check_roundtrip(&self, name: &[u8]) -> bool {
        self.roundtrip
            .as_deref()
            .unwrap_or(b"SHIFT-JIS")
            .split(|b| *b == b',' || b.is_ascii_whitespace())
            .any(|label| label.eq_ignore_ascii_case(name))
    }
    pub fn driver(&self, name: &[u8]) -> Option<&Driver> {
        self.drivers.get(name)
    }
    fn new(c: &Config) -> Result<Self> {
        let input = c.get("core.autocrlf").is_some_and(|v| v.eq_ignore_ascii_case(b"input"));
        let auto = !input && c.boolean("core.autocrlf", false)?;
        let crlf = auto || !input && c.get("core.eol").is_some_and(|v| v.eq_ignore_ascii_case(b"crlf"));
        let safe = if c.raw("core.safecrlf").is_none()
            || c.get("core.safecrlf").is_some_and(|v| v.eq_ignore_ascii_case(b"warn"))
        {
            SafeCrlf::Warn
        } else if c.boolean("core.safecrlf", false)? {
            SafeCrlf::Reject
        } else {
            SafeCrlf::Off
        };
        let mut drivers = HashMap::<Vec<u8>, Driver>::new();
        for (_, key, value) in c.entries() {
            let Some(key) = key.strip_prefix(b"filter.") else { continue };
            let Some(dot) = memchr::memrchr(b'.', key) else { continue };
            let (name, field) = key.split_at(dot);
            let command = || value.map(<[u8]>::to_vec).ok_or_else(|| Error::invalid("missing filter command"));
            match field {
                b".clean" => drivers.entry(name.to_vec()).or_default().clean = Some(command()?),
                b".smudge" => drivers.entry(name.to_vec()).or_default().smudge = Some(command()?),
                b".process" => drivers.entry(name.to_vec()).or_default().process = Some(command()?),
                b".required" => drivers.entry(name.to_vec()).or_default().required = crate::config::boolean(value)?,
                _ => (),
            }
        }
        let roundtrip = match c.raw("core.checkroundtripencoding") {
            Some(None) => return Err(Error::invalid("missing core.checkRoundtripEncoding value")),
            v => v.flatten().map(Vec::from),
        };
        Ok(Self { input, auto, crlf, safe, drivers, roundtrip })
    }
}
#[derive(Debug)]
pub struct Policies {
    pub storage: Storage,
    pub loose_timeout: LockTimeout,
    pub packed_timeout: LockTimeout,
    pub table_timeout: LockTimeout,
    pub geometric_factor: u8,
    pub stat: fori_index::StatOptions,
    pub conversion: Conversion,
    pub abbrev: Abbrev,
}
impl Policies {
    pub fn from(c: &Config) -> Result<Self> {
        let timeout = |key, default| LockTimeout::from_millis(c.integer(key, default)?);
        let abbrev = match c.raw("core.abbrev") {
            None => Abbrev::Auto,
            Some(Some(v)) if v.eq_ignore_ascii_case(b"auto") => Abbrev::Auto,
            Some(v) if matches!(crate::config::boolean(v), Ok(false)) => Abbrev::Full,
            _ => {
                let len = c.integer("core.abbrev", 0)?;
                if !(4..=64).contains(&len) {
                    return Err(Error::invalid("invalid core.abbrev"));
                }
                Abbrev::Length(len as usize)
            }
        };
        Ok(Self {
            storage: Storage::new(c)?,
            loose_timeout: timeout("core.filesreflocktimeout", 100)?,
            packed_timeout: timeout("core.packedrefstimeout", 1000)?,
            table_timeout: timeout("reftable.locktimeout", 100)?,
            geometric_factor: u8::try_from(c.integer("reftable.geometricfactor", 2)?)
                .map_err(|_| Error::invalid("invalid reftable geometric factor"))?,
            stat: fori_index::StatOptions {
                check_device: false,
                check_stat: !c.get("core.checkstat").is_some_and(|s| s.eq_ignore_ascii_case(b"minimal")),
                trust_ctime: c.boolean("core.trustctime", true)?,
                file_mode: c.boolean("core.filemode", true)?,
                symlinks: c.boolean("core.symlinks", true)?,
                nanoseconds: c.boolean("core.usenanosec", false)?,
            },
            conversion: Conversion::new(c)?,
            abbrev,
        })
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UntrackedPolicy {
    Keep,
    Write,
    Remove,
}
#[derive(Clone, Copy, Debug)]
pub struct CachePolicy {
    pub setting: UntrackedPolicy,
    pub disabled: bool,
    pub force: bool,
    pub all: bool,
}
impl Repository {
    pub fn untracked_policy(&self) -> Result<CachePolicy> {
        let setting = match self.config.raw("core.untrackedcache").and_then(|v| crate::config::boolean(v).ok()) {
            Some(false) => UntrackedPolicy::Remove,
            Some(true) => UntrackedPolicy::Write,
            None if self.config.boolean("feature.manyfiles", false)? => UntrackedPolicy::Write,
            None => UntrackedPolicy::Keep,
        };
        Ok(CachePolicy {
            setting,
            disabled: crate::discover::env_bool("GIT_DISABLE_UNTRACKED_CACHE", false)?,
            force: crate::discover::env_bool("GIT_FORCE_UNTRACKED_CACHE", setting == UntrackedPolicy::Write)?,
            all: self.config.get("status.showuntrackedfiles") == Some(b"all"),
        })
    }
    pub fn policies(&self) -> Result<&Policies> {
        if let Some(p) = self.policies.get() {
            return Ok(p);
        }
        let p = Policies::from(&self.config)?;
        Ok(self.policies.get_or_init(|| p))
    }
}
