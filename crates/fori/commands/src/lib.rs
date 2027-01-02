//! One module for each command; each owns the order of its effects.
#![forbid(unsafe_code)]

mod add;
mod alias;
mod am;
mod annotate;
mod apply;
mod archive;
mod backfill;
mod bisect;
mod blame;
mod bounded;
mod branch;
mod bugreport;
mod bundle;
mod cat_file;
mod check_attr;
mod check_ignore;
mod check_mailmap;
mod checkout_index;
mod cherry;
mod clean;
mod clone;
pub(crate) mod colour;
mod column;
mod commit;
mod commit_graph;
mod commit_tree;
mod config;
mod count_objects;
mod credential;
mod deletion;
mod describe;
mod diagnose;
mod diff;
mod diff_tree;
mod difftool;
mod difftool_helper;
mod effects;
mod envsubst;
mod fast_export;
mod fast_import;
mod fetch;
mod fetch_pack;
mod filter_branch;
mod fmt_merge_msg;
mod for_each_ref;
mod for_each_repo;
mod format_patch;
mod format_rev;
mod fsck;
mod gc;
mod get_tar_commit_id;
mod grep;
#[cfg(test)]
mod guard_tests;
mod hash_object;
mod help;
mod history;
mod hook;
mod index_pack;
mod init;
mod last_modified;
mod log;
mod ls_files;
mod ls_remote;
mod ls_tree;
mod mail;
mod maintenance;
mod merge;
mod merge_base;
mod merge_file;
mod merge_index;
mod merge_one_file;
mod merge_ours;
mod merge_recursive;
mod merge_tree;
mod mergetool;
mod mktag;
mod mktree;
mod monitor;
mod multi_pack_index;
mod mv;
mod name_rev;
mod notes;
mod options;
mod pack_objects;
mod pack_redundant;
mod pager;
mod patch_id;
mod pretty;
mod prune;
mod prune_packed;
mod pull;
mod push;
mod quiltimport;
mod range_diff;
mod ranges;
mod read_tree;
mod reflog;
mod refs;
mod remote;
mod remote_ext;
mod remote_http;
mod repack;
mod replace;
mod replay;
mod repo;
mod request_pull;
mod rerere;
mod reset;
mod restore;
mod rev_list;
mod rev_parse;
mod revision;
mod rm;
mod sequence;
mod shortlog;
mod show;
mod show_branch;
mod show_index;
mod show_ref;
mod signature;
mod sparse_checkout;
mod stage;
mod stash;
mod status;
mod stripspace;
mod submodule;
mod switch;
mod tag;
mod trace;
mod transfer;
mod unpack_file;
mod unpack_objects;
mod update_index;
mod update_ref;
mod update_server_info;
mod url_parse;
mod var;
mod verify_pack;
mod verify_signature;
mod version;
mod web_browse;
mod whatchanged;
mod work_path;
mod working;
mod worktree;
mod write_tree;

/// A cleaner that can read a `.gitattributes` that only the index still has.
/// The object store is opened when such a file is first asked for.
fn cleaner<'a, H: HashKind>(
    repo: &'a Repository,
    index: &'a fori_index::Index<H>,
) -> Result<fori_work::Cleaner<'a, H>> {
    let mut store = None;
    let read = move |id: &fori_core::Id<H>, out: &mut Vec<u8>| {
        let store = match &mut store {
            Some(store) => store,
            none => none.insert(ObjectStore::<H>::open(
                &repo.layout.objects_dir,
                &StoreOptions { alternates: repo.layout.alternates.clone(), ..Default::default() },
            )?),
        };
        store.read(id, out).map(|_| ())
    };
    fori_work::Cleaner::with_blobs(repo, index, Box::new(read))
}

use fori_core::{Error, HashKind, Reason, Result};
use fori_odb::{ObjectStore, StoreOptions};
use fori_repo::Repository;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitStatus {
    Success,
    Failure,
    NoMatch,
    AlreadyExists,
    ConfigWrite,
    ConfigNothing,
    ConfigPattern,
    Fatal,
    Usage,
    Negative,
    Code(u8),
}

impl ExitStatus {
    pub fn code(self) -> u8 {
        match self {
            Self::Success => 0,
            Self::Failure => 1,
            Self::NoMatch => 2,
            Self::AlreadyExists => 3,
            Self::ConfigWrite => 4,
            Self::ConfigNothing => 5,
            Self::ConfigPattern => 6,
            Self::Fatal => 128,
            Self::Usage => 129,
            Self::Negative => 255,
            Self::Code(code) => code,
        }
    }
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
    paging: bool,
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

    /// Opt in only at display call sites. A corrupt optional accelerator
    /// may be bypassed here, never for verification or mutation planning.
    fn display_objects<H: HashKind>(&self) -> Result<ObjectStore<H>> {
        let mut store = self.objects::<H>()?;
        store.configure_midx_reader(self.repo.config.boolean("core.multipackindex", true)?, |msg| {
            eprintln!("error: {msg}")
        })?;
        Ok(store)
    }

    fn objects<H: HashKind>(&self) -> Result<ObjectStore<H>> {
        let layout = &self.repo.layout;
        let opts = self.storage()?;
        ObjectStore::open(
            &layout.objects_dir,
            &StoreOptions {
                alternates: layout.alternates.clone(),
                compression: Some(opts.loose_compression),
                fsync_method: opts.fsync_method,
                fsync_loose: opts.fsync_loose,
                shared_repository: opts.shared_repository,
                delta_cache_bytes: opts.delta_cache_bytes,
                in_memory_reverse_index: !self.repo.config.boolean("pack.readreverseindex", true)?,
            },
        )
    }

    fn line(&mut self, bytes: &[u8]) -> Result<()> {
        self.out.write_all(bytes).and_then(|()| self.out.write_all(b"\n")).map_err(output_error)
    }
}

fn validate_advice(config: &fori_repo::Config, base: &std::path::Path, use_ui: bool) -> Result<()> {
    // Git validates every recognized setting before the global switch suppresses hints.
    for (index, entry) in config.entries().enumerate() {
        validate_advice_entry(config, base, index, entry, use_ui)?;
    }
    Ok(())
}

fn validate_advice_entry(
    config: &fori_repo::Config,
    base: &std::path::Path,
    index: usize,
    entry: (&fori_repo::Source, &[u8], Option<&[u8]>),
    use_ui: bool,
) -> Result<()> {
    let (_, key, value) = entry;
    if matches!(key, b"color.advice.hint" | b"color.advice.reset") {
        return validate_colour_slot(config, base, index, entry);
    }
    if key == b"color.advice" || use_ui && key == b"color.ui" {
        return validate_colour_bool(key, value);
    }
    if key.starts_with(b"advice.")
        && let Err(error) = transfer::config::boolean(key, value)
        && help::CONFIG_KEYS.lines().any(|name| name.as_bytes().eq_ignore_ascii_case(key))
    {
        return Err(error);
    }
    Ok(())
}

fn validate_colour_bool(key: &[u8], value: Option<&[u8]>) -> Result<()> {
    if let Some(raw) = value
        && ![b"auto".as_slice(), b"always", b"never"].iter().any(|v| raw.eq_ignore_ascii_case(v))
    {
        transfer::config::boolean(key, value)?;
    }
    Ok(())
}

fn validate_colour_slot(
    config: &fori_repo::Config,
    base: &std::path::Path,
    index: usize,
    (source, key, value): (&fori_repo::Source, &[u8], Option<&[u8]>),
) -> Result<()> {
    let name = String::from_utf8_lossy(key);
    match value {
        Some(raw) if colour::parse(raw).is_ok() => return Ok(()),
        Some(raw) => eprintln!("error: invalid color value: {}", String::from_utf8_lossy(raw)),
        None => eprintln!("error: missing value for '{name}'"),
    }
    if let (Some(path), Some(line)) = (&source.file, config.entry_line(index)) {
        let path = path.strip_prefix(base).unwrap_or(path);
        return Err(Error::invalid(format!(
            "bad config variable '{name}' in file '{}' at line {line}",
            path.display()
        )));
    }
    Err(Error::invalid(format!("unable to parse '{name}' from command-line config")))
}

fn advice(config: &fori_repo::Config, key: &str) -> Result<bool> {
    Ok(fori_repo::env_bool("GIT_ADVICE", true)? && config.boolean(key, true)?)
}

fn output_error(e: io::Error) -> Error {
    Error::io("write", "stdout", e)
}

type Driver = fn(&mut Context<'_>, &[OsString]) -> Result<ExitStatus>;

pub(crate) struct Standalone<'a> {
    pub config: fori_repo::Config,
    pub cwd: PathBuf,
    pub overrides: Vec<OsString>,
    pub out: &'a mut dyn Write,
}

type StandaloneDriver = fn(&mut Standalone<'_>, &[OsString]) -> Result<ExitStatus>;

#[derive(Clone, Copy)]
enum Needs {
    Repository(Driver),
    RepositoryIfThere(Driver, StandaloneDriver),
    Nothing(StandaloneDriver),
}

// Rows with no setup column require a repository. Carry the appropriate
// driver in each variant so that a missing repository cannot reach Context.
macro_rules! commands {
    (@row $driver:path) => { Needs::Repository($driver) };
    (@row $driver:path, Nothing) => { Needs::Nothing($driver) };
    (@row $driver:path, RepositoryIfThere($fallback:path)) => { Needs::RepositoryIfThere($driver, $fallback) };
    ($(($name:literal, $driver:path $(, $setup:ident $(($fallback:path))?)?)),* $(,)?) => {
        &[$(($name,commands!(@row $driver $(, $setup $(($fallback))?)?))),*]
    };
}

const COMMANDS: &[(&[u8], Needs)] = commands![
    (b"init", init::run, Nothing),
    (b"init-db", init::run, Nothing),
    (b"version", version::run, Nothing),
    (b"help", help::run, RepositoryIfThere(help::standalone)),
    (b"web--browse", web_browse::run, RepositoryIfThere(web_browse::standalone)),
    (b"sh-i18n--envsubst", envsubst::run, Nothing),
    (b"clone", clone::run, Nothing),
    (b"check-ref-format", refs::check, RepositoryIfThere(refs::standalone)),
    (b"var", var::run, RepositoryIfThere(var::standalone)),
    (b"rev-parse", rev_parse::run),
    (b"range-diff", range_diff::run),
    (b"rev-list", rev_list::run),
    (b"merge-base", merge_base::run),
    (b"merge-file", merge_file::run, RepositoryIfThere(merge_file::standalone)),
    (b"merge-index", merge_index::run),
    (b"merge-one-file", merge_one_file::run),
    (b"merge-octopus", merge_recursive::octopus::run),
    (b"merge-ours", merge_ours::run),
    (b"merge-recursive", merge_recursive::recursive),
    (b"merge-recursive-ours", merge_recursive::recursive),
    (b"merge-recursive-theirs", merge_recursive::recursive),
    (b"merge-resolve", merge_recursive::resolve),
    (b"merge-subtree", merge_recursive::subtree),
    (b"merge-tree", merge_tree::run),
    (b"mergetool", mergetool::run),
    (b"merge", merge::run),
    (b"cherry-pick", sequence::cherry_pick),
    (b"revert", sequence::revert),
    (b"rebase", sequence::rebase::run),
    (b"rerere", rerere::run),
    (b"fmt-merge-msg", fmt_merge_msg::run),
    (b"for-each-ref", for_each_ref::run),
    (b"for-each-repo", for_each_repo::run, RepositoryIfThere(for_each_repo::standalone)),
    (b"credential", credential::run, RepositoryIfThere(credential::standalone)),
    (b"credential-store", credential::store::run, RepositoryIfThere(credential::store::standalone)),
    (b"credential-cache", credential::cache::run, Nothing),
    (b"credential-cache--daemon", credential::cache::serve, Nothing),
    (b"gc", gc::run),
    (b"get-tar-commit-id", get_tar_commit_id::run, RepositoryIfThere(get_tar_commit_id::standalone)),
    (b"grep", grep::run, RepositoryIfThere(grep::standalone)),
    (b"fsck", fsck::run),
    (b"fsck-objects", fsck::run),
    (b"annotate", annotate::run),
    (b"backfill", backfill::run),
    (b"bisect", bisect::run),
    (b"blame", blame::run),
    (b"pickaxe", blame::run),
    (b"branch", branch::run),
    (b"bugreport", bugreport::run, RepositoryIfThere(bugreport::standalone)),
    (b"diagnose", diagnose::run),
    (b"bundle", bundle::run, RepositoryIfThere(bundle::standalone)),
    (b"pack-refs", refs::pack),
    (b"notes", notes::run),
    (b"reflog", reflog::run),
    (b"refs", refs::run),
    (b"show-index", show_index::run, RepositoryIfThere(show_index::standalone)),
    (b"show-ref", show_ref::run),
    (b"stash", stash::run),
    (b"status", status::run),
    (b"submodule", submodule::run),
    (b"submodule--helper", submodule::helper),
    (b"add", add::run),
    (b"sparse-checkout", sparse_checkout::run),
    (b"stage", add::run),
    (b"am", am::run),
    (b"apply", apply::run, RepositoryIfThere(apply::standalone)),
    (b"archive", archive::run, RepositoryIfThere(archive::standalone)),
    (b"format-patch", format_patch::run),
    (b"format-rev", format_rev::run),
    (b"read-tree", read_tree::run),
    (b"reset", reset::run),
    (b"restore", restore::run),
    (b"mv", mv::run),
    (b"rm", rm::run),
    (b"clean", clean::run),
    (b"switch", switch::run),
    (b"checkout", switch::checkout),
    (b"worktree", worktree::run),
    (b"whatchanged", whatchanged::run),
    (b"write-tree", write_tree::run),
    (b"mktag", mktag::run),
    (b"mktree", mktree::run),
    (b"shortlog", shortlog::run, RepositoryIfThere(shortlog::standalone)),
    (b"quiltimport", quiltimport::run),
    (b"request-pull", request_pull::run),
    (b"stripspace", stripspace::run, RepositoryIfThere(stripspace::standalone)),
    (b"tag", tag::run),
    (b"update-index", update_index::run),
    (b"update-ref", update_ref::run),
    (b"symbolic-ref", update_ref::symbolic),
    (b"diff", diff_tree::diff, RepositoryIfThere(diff_tree::no_index::standalone)),
    (b"describe", describe::run),
    (b"name-rev", name_rev::run),
    (b"difftool", difftool::run, RepositoryIfThere(difftool_helper::no_index)),
    (b"difftool--helper", difftool_helper::run, RepositoryIfThere(difftool_helper::standalone)),
    (b"diff-pairs", diff_tree::diff_pairs::run),
    (b"diff-tree", diff_tree::run),
    (b"diff-index", diff_tree::index),
    (b"diff-files", diff_tree::files),
    (b"commit", commit::run),
    (b"commit-graph", commit_graph::run),
    (b"update-server-info", update_server_info::run),
    (b"url-parse", url_parse::run, Nothing),
    (b"history", history::run),
    (b"hook", hook::run, RepositoryIfThere(hook::standalone)),
    (b"commit-tree", commit_tree::run),
    (b"count-objects", count_objects::run),
    (b"verify-commit", verify_signature::commit),
    (b"verify-pack", verify_pack::run, RepositoryIfThere(verify_pack::standalone)),
    (b"verify-tag", verify_signature::tag),
    (b"config", config::run, RepositoryIfThere(config::standalone)),
    (b"cat-file", cat_file::run),
    (b"check-attr", check_attr::run),
    (b"check-ignore", check_ignore::run),
    (b"check-mailmap", check_mailmap::run),
    (b"cherry", cherry::run),
    (b"column", column::run, RepositoryIfThere(column::standalone)),
    (b"hash-object", hash_object::run, RepositoryIfThere(hash_object::standalone)),
    (b"interpret-trailers", mail::interpret, RepositoryIfThere(mail::interpret_standalone)),
    (b"mailinfo", mail::mailinfo, RepositoryIfThere(mail::info_standalone)),
    (b"mailsplit", mail::mailsplit, RepositoryIfThere(mail::split_standalone)),
    (b"checkout-index", checkout_index::run),
    (b"http-fetch", transfer::receive::http_fetch),
    (b"index-pack", index_pack::run, RepositoryIfThere(index_pack::standalone)),
    (b"unpack-file", unpack_file::run),
    (b"unpack-objects", unpack_objects::run),
    (b"maintenance", maintenance::run),
    (b"multi-pack-index", multi_pack_index::run),
    (b"pack-objects", pack_objects::run),
    (b"pack-redundant", pack_redundant::run),
    (b"patch-id", patch_id::run, RepositoryIfThere(patch_id::standalone)),
    (b"prune", prune::run),
    (b"prune-packed", prune_packed::run),
    (b"repack", repack::run),
    (b"repo", repo::run),
    (b"replace", replace::run),
    (b"replay", replay::run),
    (b"ls-files", ls_files::run),
    (b"last-modified", last_modified::run),
    (b"ls-tree", ls_tree::run),
    (b"log", log::run),
    (b"show", log::show),
    (b"show-branch", show_branch::run),
    (b"fast-export", fast_export::run),
    (b"fast-import", fast_import::run),
    (b"fetch", fetch::run),
    (b"filter-branch", filter_branch::run),
    (b"fetch-pack", fetch_pack::run),
    (b"send-pack", push::send_pack),
    (b"pull", pull::run),
    (b"push", push::run),
    (b"ls-remote", ls_remote::run, RepositoryIfThere(ls_remote::standalone)),
    (b"remote", remote::run),
    (b"remote-ext", remote_ext::run, Nothing),
    (b"remote-http", remote_http::run, RepositoryIfThere(remote_http::standalone)),
    (b"remote-https", remote_http::run, RepositoryIfThere(remote_http::standalone)),
];

fn lock_holder(path: &std::path::Path) -> Option<String> {
    use rustix::{
        fs::{Mode, OFlags, open},
        io::Errno,
        process::{Pid, test_kill_process},
    };
    use std::io::Read;

    // The PID file is advisory, including when this invocation did not enable it.
    let mut name = path.file_stem()?.to_owned();
    name.push("~pid.lock");
    let fd = open(
        path.with_file_name(name),
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .ok()?;
    let file = std::fs::File::from(fd);
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(64).read_to_string(&mut text).ok()?;
    if text.len() == 64 {
        return None;
    }
    let id = text.trim_end().strip_prefix("pid ")?.parse::<i32>().ok()?;
    if id <= 0 {
        return None;
    }
    match test_kill_process(Pid::from_raw(id)?) {
        Ok(()) | Err(Errno::PERM) => Some(format!(
            "Lock may be held by process {id}; if no git process is running, the lock file may be stale (PIDs can be reused)"
        )),
        Err(Errno::SRCH) => Some(format!(
            "Lock was held by process {id}, which is no longer running; the lock file appears to be stale"
        )),
        Err(_) => None,
    }
}

pub fn run(args: &[OsString]) -> ExitStatus {
    execute(args, false)
}

/// Only the standalone driver accepts its own command line on re-exec.
pub fn run_cli(args: &[OsString]) -> ExitStatus {
    execute(args, true)
}

fn execute(args: &[OsString], cli: bool) -> ExitStatus {
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let result = options::dispatch_with(args, &mut out, cli);
    let flushed = out.flush().map_err(output_error);
    let refused = matches!(&result, Err(e) if matches!(e.reason(), Reason::Unsupported(_)));
    let status = match flushed.and(result) {
        Ok(status) => status,
        Err(e) => {
            if matches!(e.reason(),Reason::Io{source,..} if source.kind()==io::ErrorKind::BrokenPipe) {
                fori_core::broken_pipe()
            }
            if let Reason::Io { action: "create temporary object directory", path, source } = e.reason() {
                let cwd = std::env::current_dir().ok();
                let path = cwd.as_ref().and_then(|dir| path.strip_prefix(dir).ok()).unwrap_or(path);
                let message = source.to_string();
                let reason = message.split_once(" (os error ").map_or(message.as_str(), |(text, _)| text);
                let _ = writeln!(
                    io::stderr().lock(),
                    "error: unable to create temporary object directory in {}: {reason}\nfatal: failed to start object transaction",
                    path.display()
                );
            } else if let Reason::Locked(path) = e.reason() {
                // Git lockfile.c:unable_to_lock_message.
                let _ = writeln!(
                    io::stderr().lock(),
                    "fatal: Unable to create '{}': File exists.\n\n{}",
                    path.display(),
                    lock_holder(path).as_deref().unwrap_or(
                        "Another git process seems to be running in this repository, or the lock file may be stale"
                    )
                );
            } else {
                let _ = writeln!(io::stderr().lock(), "fatal: {e}");
            }
            ExitStatus::Fatal
        }
    };
    if !refused {
        trace::finish(status.code());
    }
    status
}
