//! Seed bundles stay private until the reader closes. A helper get publishes
//! only a complete download and must never replace an existing destination.
use fori_core::{Error, FileMode, Result, TempFile};
use fori_net::http_settings::Settings;
use std::{fs, io, path::Path};

pub(crate) struct Download(TempFile);

impl Download {
    pub(crate) fn prepare_bundles(objects: &Path) -> Result<()> {
        let dir = objects.join("bundles");
        fs::create_dir_all(&dir).map_err(|e| Error::io("create bundle directory", &dir, e))
    }

    pub(crate) fn receive(&mut self, options: Settings, cwd: &Path, url: &[u8]) -> io::Result<()> {
        options.download(cwd, &crate::transfer::anonymize(url), &mut self.0)
    }

    pub(crate) fn bundle() -> Result<Self> {
        TempFile::new(&std::env::temp_dir(), FileMode::Private).map(Self)
    }

    pub(crate) fn file(&self) -> &fs::File {
        self.0.file()
    }

    /// Report a delayed write error once the contents were read.
    pub(crate) fn finish(self) -> Result<()> {
        self.0.discard()
    }

    pub(crate) fn path(&self) -> &Path {
        self.0.path()
    }

    pub(crate) fn get(options: Settings, cwd: &Path, url: &[u8], target: &Path) -> Result<()> {
        let mut download = Self(TempFile::new(cwd, FileMode::Normal)?);
        download.receive(options, cwd, url).map_err(|_| {
            // Git remote-curl.c:parse_get, without the possibly sensitive URL.
            Error::invalid("failed to download file at URL")
        })?;
        download.0.persist_new(target)
    }
}
