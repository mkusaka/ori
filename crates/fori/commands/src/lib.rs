//! One module for each command; each owns the order of its effects.
#![forbid(unsafe_code)]

mod add;
mod branch;
mod cat_file;
mod checkout_index;
mod commit;
mod config;
mod count_objects;
mod diff;
mod diff_tree;
mod effects;
mod fetch;
mod for_each_ref;
mod index_pack;
mod log;
mod ls_files;
mod ls_remote;
mod merge_base;
mod merge_file;
mod options;
mod pack_objects;
mod pretty;
mod ranges;
mod read_tree;
mod refs;
mod remote;
mod reset;
mod restore;
mod rev_list;
mod rev_parse;
mod revision;
mod show;
mod show_ref;
mod stage;
mod status;
mod switch;
mod tag;
mod transfer;
mod update_ref;
mod verify_pack;
mod working;
mod worktree;
mod write_tree;

use fori_core::{Error, HashKind, Reason, Result};
use fori_odb::{ObjectStore, StoreOptions};
use fori_repo::Repository;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ExitStatus {
    Success = 0,
    Failure = 1,
    NoMatch = 2,
    AlreadyExists = 3,
    ConfigWrite = 4,
    ConfigNothing = 5,
    ConfigPattern = 6,
    Fatal = 128,
    Usage = 129,
}

pub(crate) struct Context<'a> {
    pub repo: Repository,
    pub out: &'a mut dyn Write,
    pub cwd: PathBuf,
    pub optional_locks: bool,
    pub overrides: Vec<OsString>,
    pub git_dir: Option<OsString>,
    storage: std::cell::OnceCell<fori_repo::Storage>,
    author_env: Option<[OsString; 3]>,
}

impl Context<'_> {
    fn root(&self) -> Result<&std::path::Path> {
        self.repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("this operation must be run in a work tree"))
    }

    fn storage(&self) -> Result<fori_repo::Storage> {
        if let Some(opts) = self.storage.get() {
            return Ok(*opts);
        }
        let opts = fori_repo::Storage::new(&self.repo.config)?;
        Ok(*self.storage.get_or_init(|| opts))
    }

    fn objects<H: HashKind>(&self) -> Result<ObjectStore<H>> {
        let layout = &self.repo.layout;
        let opts = self.storage()?;
        ObjectStore::open(
            &layout.objects_dir,
            &StoreOptions {
                alternates: layout.alternates.clone(),
                compression: Some(opts.loose_compression),
                fsync_loose: opts.fsync_loose,
                shared_repository: opts.shared_repository,
                delta_cache_bytes: opts.delta_cache_bytes,
            },
        )
    }

    fn line(&mut self, bytes: &[u8]) -> Result<()> {
        self.out.write_all(bytes).and_then(|()| self.out.write_all(b"\n")).map_err(output_error)
    }
}

fn output_error(e: io::Error) -> Error {
    Error::io("write", "stdout", e)
}

type Driver = fn(&mut Context<'_>, &[OsString]) -> Result<ExitStatus>;

const COMMANDS: &[(&[u8], Driver)] = &[
    (b"check-ref-format", refs::check),
    (b"var", refs::var),
    (b"rev-parse", rev_parse::run),
    (b"rev-list", rev_list::run),
    (b"merge-base", merge_base::run),
    (b"merge-file", merge_file::run),
    (b"for-each-ref", for_each_ref::run),
    (b"branch", branch::run),
    (b"pack-refs", refs::pack),
    (b"refs", refs::run),
    (b"show-ref", show_ref::run),
    (b"status", status::run),
    (b"add", add::run),
    (b"read-tree", read_tree::run),
    (b"reset", reset::run),
    (b"restore", restore::run),
    (b"switch", switch::run),
    (b"checkout", switch::checkout),
    (b"worktree", worktree::run),
    (b"write-tree", write_tree::run),
    (b"tag", tag::run),
    (b"update-ref", update_ref::run),
    (b"symbolic-ref", update_ref::symbolic),
    (b"diff", diff_tree::diff),
    (b"diff-tree", diff_tree::run),
    (b"diff-index", diff_tree::index),
    (b"diff-files", diff_tree::files),
    (b"commit", commit::run),
    (b"count-objects", count_objects::run),
    (b"verify-pack", verify_pack::run),
    (b"config", config::run),
    (b"cat-file", cat_file::run),
    (b"checkout-index", checkout_index::run),
    (b"index-pack", index_pack::run),
    (b"pack-objects", pack_objects::run),
    (b"ls-files", ls_files::run),
    (b"log", log::run),
    (b"show", log::show),
    (b"fetch", fetch::run),
    (b"ls-remote", ls_remote::run),
    (b"remote", remote::run),
];

pub fn run(args: &[OsString]) -> ExitStatus {
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let result = options::dispatch(args, &mut out);
    let flushed = out.flush().map_err(output_error);
    match flushed.and(result) {
        Ok(status) => status,
        Err(e) => {
            if matches!(e.reason(),Reason::Io{source,..} if source.kind()==io::ErrorKind::BrokenPipe) {
                fori_core::broken_pipe()
            }
            if let Reason::Locked(path) = e.reason() {
                // Git lockfile.c:unable_to_lock_message.
                let _ = writeln!(
                    io::stderr().lock(),
                    "fatal: Unable to create '{}': File exists.\n\nAnother git process seems to be running in this repository, or the lock file may be stale",
                    path.display()
                );
            } else {
                let _ = writeln!(io::stderr().lock(), "fatal: {e}");
            }
            ExitStatus::Fatal
        }
    }
}
