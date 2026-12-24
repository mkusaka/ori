//! Configured remotes and branches, and lists of refs. Ported from remote.c.
//!
//! Upstream links `struct ref` into lists that share elements. Here a list is a
//! vector of counted references, and the fields that change afterwards are cells.

mod ref_list;
mod tracking;

pub use ref_list::*;
pub use tracking::*;

use crate::config::{ConfigScope, KeyValueInfo, config_error_nonbool, git_config_bool, git_config_string};
use crate::config::{parse_config_key, repo_config};
use crate::ctype::isspace;
use crate::dir::{is_dot_or_dotdot, starts_with_dot_dot_slash_native, starts_with_dot_slash_native};
use crate::hash::HashAlgo;
use crate::path::repo_git_path;
use crate::refs::{REF_ISSYMREF, get_main_ref_store, repo_default_branch_name, repo_dwim_ref};
use crate::refspec::{Refspec, RefspecItem, valid_fetch_refspec};
use crate::repository::{Repository, leak, the_repository};
use crate::strbuf;
use crate::string_list::StringList;
use crate::strmap::StrMap;
use crate::transport::parse_transport_option;
use crate::url::url_is_local_not_ssh;
use crate::urlmatch::url_normalize;
use crate::usage::b;
use crate::wrapper::fopen_or_warn;
use std::cell::{Cell, RefCell};

type OptBytes = RefCell<Option<Vec<u8>>>;

/// Where a remote comes from.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum RemoteOrigin {
    #[default]
    Unconfigured,
    Config,
    Remotes,
    Branches,
}

/// `enum follow_remote_head_settings`
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum FollowRemoteHead {
    #[default]
    Unconfigured,
    Never,
    Create,
    Warn,
    Always,
}
pub const BUILTIN_FOLLOW_REMOTE_HEAD_DFLT: FollowRemoteHead = FollowRemoteHead::Create;

#[derive(Debug)]
pub struct Remote {
    /// The user's nickname for the remote.
    pub name: &'static [u8],
    pub origin: Cell<RemoteOrigin>,
    pub configured_in_repo: Cell<bool>,
    pub foreign_vcs: OptBytes,
    /// All of the URLs configured for the remote.
    pub url: RefCell<Vec<Vec<u8>>>,
    /// All of the push URLs configured for the remote.
    pub pushurl: RefCell<Vec<Vec<u8>>>,
    pub push: RefCell<Refspec>,
    pub fetch: RefCell<Refspec>,
    /// The setting for whether to fetch tags (as a separate rule from the
    /// configured refspecs);
    /// -1 to never fetch tags
    /// 0 to auto-follow tags on heuristic (default)
    /// 1 to always auto-follow tags
    /// 2 to always fetch tags
    pub fetch_tags: Cell<i32>,
    pub skip_default_update: Cell<bool>,
    pub mirror: Cell<bool>,
    pub prune: Cell<Option<bool>>,
    pub prune_tags: Cell<Option<bool>>,
    /// The configured helper programs to run on the remote side, for
    /// Git-native protocols.
    pub receivepack: OptBytes,
    pub uploadpack: OptBytes,
    /// The proxy to use for curl (http, https, ftp, etc.) URLs.
    pub http_proxy: OptBytes,
    /// The method used for authenticating against `http_proxy`.
    pub http_proxy_authmethod: OptBytes,
    pub server_options: RefCell<StringList>,
    pub negotiation_restrict: RefCell<StringList>,
    pub negotiation_include: RefCell<StringList>,
    pub follow_remote_head: Cell<FollowRemoteHead>,
    pub no_warn_branch: OptBytes,
}

/// The configuration for a branch. It can be looked up with
/// `branch_get(Some(name))` for `refs/heads/{name}`, or with `branch_get(None)`
/// for HEAD.
#[derive(Debug)]
pub struct Branch {
    /// The short name of the branch.
    pub name: &'static [u8],
    /// The full path for the branch ref.
    pub refname: &'static [u8],
    /// The name of the remote listed in the configuration.
    pub remote_name: OptBytes,
    pub pushremote_name: OptBytes,
    /// True if `set_merge()` has been called to finalize the merge array.
    set_merge: Cell<bool>,
    /// The refspecs used for the merge lines. That is, `merge[i].dst` is a local
    /// tracking ref which should be merged into this branch by default.
    pub merge: RefCell<Vec<RefspecItem>>,
    push_tracking_ref: OptBytes,
}

pub type BranchRef = &'static Branch;
pub type RemoteRef = &'static Remote;

#[derive(Default)]
struct Rewrite {
    base: Vec<u8>,
    instead_of: Vec<Vec<u8>>,
}
type Rewrites = RefCell<Vec<Rewrite>>;

/// What is known about the remotes and branches of a repository.
#[derive(Default)]
pub struct RemoteState {
    remotes: RefCell<Vec<RemoteRef>>,
    remotes_by_name: RefCell<StrMap<RemoteRef>>,
    branches: RefCell<StrMap<BranchRef>>,
    current_branch: Cell<Option<BranchRef>>,
    pushremote_name: OptBytes,
    rewrites: Rewrites,
    rewrites_push: Rewrites,
    initialized: Cell<bool>,
}

fn alias_url(url: &[u8], rewrites: &Rewrites) -> Option<Vec<u8>> {
    let rewrites = rewrites.borrow();
    let mut longest: Option<(&[u8], &[u8])> = None;
    for rewrite in rewrites.iter() {
        for instead_of in &rewrite.instead_of {
            if url.starts_with(instead_of) && longest.is_none_or(|(_, l)| l.len() < instead_of.len()) {
                longest = Some((&rewrite.base, instead_of));
            }
        }
    }
    longest.map(|(base, instead_of)| [base, &url[instead_of.len()..]].concat())
}

fn add_or_clear(urls: &RefCell<Vec<Vec<u8>>>, url: &[u8]) {
    if url.is_empty() { urls.borrow_mut().clear() } else { urls.borrow_mut().push(url.to_vec()) }
}

fn make_rewrite<'a>(rewrites: &'a mut Vec<Rewrite>, base: &[u8]) -> &'a mut Rewrite {
    let i = rewrites.iter().position(|r| r.base == base).unwrap_or_else(|| {
        rewrites.push(Rewrite { base: base.to_vec(), instead_of: Vec::new() });
        rewrites.len() - 1
    });
    &mut rewrites[i]
}

impl RemoteState {
    /// `remote_state_clear()`
    pub fn clear(&self) {
        self.remotes.take();
        self.remotes_by_name.take();
        self.branches.take();
        self.current_branch.set(None);
        self.pushremote_name.take();
        self.rewrites.take();
        self.rewrites_push.take();
        self.initialized.set(false);
    }

    /// Leaves an empty state behind.
    pub fn take(&self) -> RemoteState {
        let state = RemoteState::default();
        state.swap(self);
        state
    }

    pub fn replace(&self, state: RemoteState) {
        self.swap(&state);
    }

    fn swap(&self, other: &RemoteState) {
        self.remotes.swap(&other.remotes);
        self.remotes_by_name.swap(&other.remotes_by_name);
        self.branches.swap(&other.branches);
        self.current_branch.swap(&other.current_branch);
        self.pushremote_name.swap(&other.pushremote_name);
        self.rewrites.swap(&other.rewrites);
        self.rewrites_push.swap(&other.rewrites_push);
        self.initialized.swap(&other.initialized);
    }

    fn add_pushurl_alias(&self, remote: &Remote, url: &[u8]) {
        if let Some(alias) = alias_url(url, &self.rewrites_push) {
            add_or_clear(&remote.pushurl, &alias);
        }
    }

    fn add_url_alias(&self, remote: &Remote, url: &[u8]) {
        add_or_clear(&remote.url, alias_url(url, &self.rewrites).as_deref().unwrap_or(url));
        self.add_pushurl_alias(remote, url);
    }

    fn make_remote(&self, name: &[u8]) -> RemoteRef {
        if let Some(remote) = self.remotes_by_name.borrow().get(name) {
            return remote;
        }
        let algo = known_hash_algo();
        let remote: RemoteRef = Box::leak(Box::new(Remote {
            name: leak(name),
            origin: Cell::default(),
            configured_in_repo: Cell::default(),
            foreign_vcs: RefCell::default(),
            url: RefCell::default(),
            pushurl: RefCell::default(),
            push: RefCell::new(Refspec::new_push(algo)),
            fetch: RefCell::new(Refspec::new_fetch(algo)),
            fetch_tags: Cell::new(0),
            skip_default_update: Cell::default(),
            mirror: Cell::default(),
            prune: Cell::default(),
            prune_tags: Cell::default(),
            receivepack: RefCell::default(),
            uploadpack: RefCell::default(),
            http_proxy: RefCell::default(),
            http_proxy_authmethod: RefCell::default(),
            server_options: RefCell::default(),
            negotiation_restrict: RefCell::default(),
            negotiation_include: RefCell::default(),
            follow_remote_head: Cell::default(),
            no_warn_branch: RefCell::default(),
        }));
        self.remotes.borrow_mut().push(remote);
        self.remotes_by_name.borrow_mut().put(name, remote);
        remote
    }

    fn make_branch(&self, name: &[u8]) -> BranchRef {
        self.branches.borrow_mut().get_or_insert_with(name, || {
            Box::leak(Box::new(Branch {
                name: leak(name),
                refname: leak([b"refs/heads/", name].concat()),
                remote_name: RefCell::default(),
                pushremote_name: RefCell::default(),
                set_merge: Cell::default(),
                merge: RefCell::default(),
                push_tracking_ref: RefCell::default(),
            }))
        })
    }

    fn die_on_missing_branch(&self, branch: Option<BranchRef>) {
        // No branch is always valid because it represents detached HEAD.
        let Some(branch) = branch else { return };
        if !self.branches.borrow().get(branch.name).is_some_and(|found| std::ptr::eq(*found, branch)) {
            die!("branch {} was not found in the repository", b(branch.name));
        }
    }

    fn handle_config(&self, key: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        if let Some((name, subkey)) = parse_config_key(key, b"branch") {
            // There is no subsection.
            let Some(name) = name else { return 0 };
            // There is a subsection, but it is empty.
            if name.is_empty() {
                return -1;
            }
            let branch = self.make_branch(name);
            return match (subkey, value) {
                (b"remote", _) => set_string(&branch.remote_name, key, value),
                (b"pushremote", _) => set_string(&branch.pushremote_name, key, value),
                (b"merge", None) => config_error_nonbool(key),
                (b"merge", Some(value)) => {
                    branch.merge.borrow_mut().push(RefspecItem { src: Some(value.to_vec()), ..Default::default() });
                    0
                }
                _ => 0,
            };
        }
        if let Some((name, subkey)) = parse_config_key(key, b"url") {
            let Some(name) = name else { return 0 };
            let rewrites = match subkey {
                b"insteadof" => &self.rewrites,
                b"pushinsteadof" => &self.rewrites_push,
                _ => return 0,
            };
            let Some(value) = value else { return config_error_nonbool(key) };
            make_rewrite(&mut rewrites.borrow_mut(), name).instead_of.push(value.to_vec());
        }

        let Some((name, subkey)) = parse_config_key(key, b"remote") else { return 0 };
        // Handle remote.* variables
        let Some(name) = name else {
            return if subkey == b"pushdefault" { set_string(&self.pushremote_name, key, value) } else { 0 };
        };
        // Handle remote.<name>.* variables
        let rest = &key[b"remote.".len()..];
        if name.starts_with(b"/") {
            warning!("config remote shorthand cannot begin with '/': {}", b(rest));
            return 0;
        }
        // An empty name counts as unterminated: `remote..url` makes ".url".
        let remote = self.make_remote(if name.is_empty() { rest } else { name });
        remote.origin.set(RemoteOrigin::Config);
        if matches!(kvi.scope, ConfigScope::Local | ConfigScope::Worktree) {
            remote.configured_in_repo.set(true);
        }
        remote.handle_config(key, subkey, value)
    }

    fn alias_all_urls(&self) {
        for remote in self.remotes.borrow().iter() {
            for url in remote.pushurl.borrow_mut().iter_mut() {
                if let Some(alias) = alias_url(url, &self.rewrites) {
                    *url = alias;
                }
            }
            let add_pushurl_aliases = remote.pushurl.borrow().is_empty();
            for url in remote.url.borrow_mut().iter_mut() {
                if add_pushurl_aliases {
                    self.add_pushurl_alias(remote, url);
                }
                if let Some(alias) = alias_url(url, &self.rewrites) {
                    *url = alias;
                }
            }
        }
    }

    /// `remotes_remote_for_branch()`: the name, and whether it was configured
    /// for the branch.
    fn remote_for_branch(&self, branch: Option<BranchRef>) -> (Vec<u8>, bool) {
        if let Some(name) = branch.and_then(|branch| branch.remote_name.borrow().clone()) {
            return (name, true);
        }
        match self.remotes.borrow().as_slice() {
            [remote] => (remote.name.to_vec(), false),
            _ => (b"origin".to_vec(), false),
        }
    }

    fn pushremote_for_branch(&self, branch: Option<BranchRef>) -> (Vec<u8>, bool) {
        let name = branch.and_then(|branch| branch.pushremote_name.borrow().clone());
        match name.or_else(|| self.pushremote_name.borrow().clone()) {
            Some(name) => (name, true),
            None => self.remote_for_branch(branch),
        }
    }
}

fn set_string(dest: &OptBytes, key: &[u8], value: Option<&[u8]>) -> i32 {
    dest.take();
    git_config_string(&mut dest.borrow_mut(), key, value)
}

impl Remote {
    fn handle_config(&self, key: &[u8], subkey: &[u8], value: Option<&[u8]>) -> i32 {
        let set_first = |dest: &OptBytes, more: fn() -> i32| {
            let Some(value) = value else { return config_error_nonbool(key) };
            if dest.borrow().is_some() {
                more();
            } else {
                *dest.borrow_mut() = Some(value.to_vec());
            }
            0
        };
        match subkey {
            b"mirror" => self.mirror.set(git_config_bool(key, value)),
            b"skipdefaultupdate" | b"skipfetchall" => self.skip_default_update.set(git_config_bool(key, value)),
            b"prune" => self.prune.set(Some(git_config_bool(key, value))),
            b"prunetags" => self.prune_tags.set(Some(git_config_bool(key, value))),
            b"receivepack" => {
                return set_first(&self.receivepack, || error!("more than one receivepack given, using the first"));
            }
            b"uploadpack" => {
                return set_first(&self.uploadpack, || error!("more than one uploadpack given, using the first"));
            }
            b"tagopt" => match value {
                None => warning!("missing value for '{}'", b(key)),
                Some(b"--no-tags") => self.fetch_tags.set(-1),
                Some(b"--tags") => self.fetch_tags.set(2),
                Some(_) => {}
            },
            b"proxy" => return set_string(&self.http_proxy, key, value),
            b"proxyauthmethod" => return set_string(&self.http_proxy_authmethod, key, value),
            b"vcs" => return set_string(&self.foreign_vcs, key, value),
            b"serveroption" => return parse_transport_option(key, value, &mut self.server_options.borrow_mut()),
            b"negotiationrestrict" => {
                return parse_transport_option(key, value, &mut self.negotiation_restrict.borrow_mut());
            }
            b"negotiationinclude" => {
                return parse_transport_option(key, value, &mut self.negotiation_include.borrow_mut());
            }
            b"url" | b"pushurl" | b"push" | b"fetch" | b"followremotehead" => {
                let Some(value) = value else { return config_error_nonbool(key) };
                match subkey {
                    b"url" => add_or_clear(&self.url, value),
                    b"pushurl" => add_or_clear(&self.pushurl, value),
                    b"push" => self.push.borrow_mut().append(value),
                    b"fetch" => self.fetch.borrow_mut().append(value),
                    _ => self.set_follow_remote_head(value),
                }
            }
            _ => {}
        }
        0
    }

    /// NEEDSWORK: this is validated/warned about here, during config parsing,
    /// regardless of whether the fetch that triggered this parse will ever
    /// consult it for this particular remote. See fetch.c's deferred handling of
    /// fetch.followRemoteHEAD for the pattern this should likely follow.
    fn set_follow_remote_head(&self, value: &[u8]) {
        self.follow_remote_head.set(match value {
            b"never" => FollowRemoteHead::Never,
            b"create" => FollowRemoteHead::Create,
            b"always" => FollowRemoteHead::Always,
            _ => {
                let no_warn_branch = value.strip_prefix(b"warn-if-not-");
                if no_warn_branch.is_none() && value != b"warn" {
                    warning!("unrecognized followRemoteHEAD value '{}' ignored", b(value));
                    return;
                }
                *self.no_warn_branch.borrow_mut() = no_warn_branch.map(<[u8]>::to_vec);
                FollowRemoteHead::Warn
            }
        });
    }

    fn is_valid(&self) -> bool {
        !self.url.borrow().is_empty()
    }

    /// `remote_is_configured()`
    pub fn is_configured(&self, in_repo: bool) -> bool {
        if in_repo { self.configured_in_repo.get() } else { self.origin.get() != RemoteOrigin::Unconfigured }
    }

    /// `remote_has_url()`
    pub fn has_url(&self, url: &[u8]) -> bool {
        self.url.borrow().iter().any(|u| u == url)
    }

    /// `push_url_of_remote()`
    pub fn push_urls(&self) -> std::cell::Ref<'_, Vec<Vec<u8>>> {
        if self.pushurl.borrow().is_empty() { self.url.borrow() } else { self.pushurl.borrow() }
    }

    /// `remote_find_tracking()`: reads the refspec's src (or dst) and sets the
    /// other fields.
    pub fn find_tracking(&self, refspec: &mut RefspecItem) -> bool {
        self.fetch.borrow().find_match(refspec)
    }

    fn warn_about_deprecated_type(&self, kind: &str) {
        let name = b(self.name);
        warning!(
            "reading remote from \"{}/{}\", which is nominated for removal.\n\
             \n\
             If you still use the \"remotes/\" directory it is recommended to\n\
             migrate to config-based remotes:\n\
             \n\
             \tgit remote rename {} {}\n\
             \n\
             If you cannot, please let us know why you still need to use it by\n\
             sending an e-mail to <git@vger.kernel.org>.",
            kind,
            name,
            name,
            name
        );
    }

    fn read_remotes_file(&self, repo: &'static Repository) {
        let Some(mut f) = fopen_or_warn(&repo_git_path(repo, [b"remotes/", self.name].concat())) else { return };
        self.warn_about_deprecated_type("remotes");
        self.configured_in_repo.set(true);
        self.origin.set(RemoteOrigin::Remotes);
        let mut buf = Vec::new();
        while strbuf::getline(&mut buf, &mut f) {
            strbuf::rtrim(&mut buf);
            let buf = strbuf::until_nul(&buf);
            if let Some(v) = buf.strip_prefix(b"URL:") {
                repo.remote_state.add_url_alias(self, skip_spaces(v));
            } else if let Some(v) = buf.strip_prefix(b"Push:") {
                self.push.borrow_mut().append(skip_spaces(v));
            } else if let Some(v) = buf.strip_prefix(b"Pull:") {
                self.fetch.borrow_mut().append(skip_spaces(v));
            }
        }
    }

    fn read_branches_file(&self, repo: &'static Repository) {
        let Some(mut f) = fopen_or_warn(&repo_git_path(repo, [b"branches/", self.name].concat())) else { return };
        self.warn_about_deprecated_type("branches");
        let mut buf = Vec::new();
        strbuf::getline(&mut buf, &mut f);
        strbuf::trim(&mut buf);
        if buf.is_empty() {
            return;
        }
        self.configured_in_repo.set(true);
        self.origin.set(RemoteOrigin::Branches);
        let buf = strbuf::until_nul(&buf);

        // The branches file would have URL and optionally #branch specified. The
        // default (or specified) branch is fetched and stored in the local
        // branch matching the remote name.
        let (url, frag) = match buf.iter().position(|c| *c == b'#') {
            Some(at) => (&buf[..at], buf[at + 1..].to_vec()),
            None => (buf, repo_default_branch_name(repo, false)),
        };
        repo.remote_state.add_url_alias(self, url);
        self.fetch.borrow_mut().append(&xstrfmt!("refs/heads/{}:refs/heads/{}", b(&frag), b(self.name)));

        // Cogito compatible push: push current HEAD to remote #branch (master if
        // missing)
        self.push.borrow_mut().append(&xstrfmt!("HEAD:refs/heads/{}", b(&frag)));
        self.fetch_tags.set(1); // always auto-follow
    }

    fn validate_url(&self) {
        let Some(value) = the_repository().config_get_string_tmp("transfer.credentialsinurl") else { return };
        let warn_not_die = match value.as_slice() {
            b"warn" => true,
            b"die" => false,
            b"allow" => return,
            _ => die!("unrecognized value transfer.credentialsInUrl: '{}'", b(&value)),
        };
        for url in self.url.borrow().iter() {
            let Ok(info) = url_normalize(url) else { continue };
            if info.passwd_off == 0 {
                continue;
            }
            let tail = &info.url[info.passwd_off + info.passwd_len..];
            let redacted = [&info.url[..info.passwd_off], b"<redacted>", tail].concat();
            if warn_not_die {
                warning!("URL '{}' uses plaintext credentials", b(&redacted));
            } else {
                die!("URL '{}' uses plaintext credentials", b(&redacted));
            }
        }
    }
}

fn skip_spaces(s: &[u8]) -> &[u8] {
    &s[s.iter().take_while(|c| isspace(**c)).count()..]
}

/// The hash algorithm of the repository. Outside of one, the refs of a remote
/// still need an "unset" object name; upstream uses zeros without an algorithm.
pub(crate) fn known_hash_algo() -> HashAlgo {
    the_repository().hash_algo_opt().unwrap_or(HashAlgo::Sha1)
}

pub(crate) fn have_git_dir() -> bool {
    crate::setup::have_repository() || the_repository().has_git_dir()
}

fn read_config(repo: &'static Repository, early: bool) -> &'static RemoteState {
    let state = &repo.remote_state;
    if state.initialized.replace(true) {
        return state;
    }
    state.current_branch.set(None);
    if crate::setup::have_repository()
        && !early
        && let Ok(head) = get_main_ref_store(repo).resolve_ref_unsafe(b"HEAD", 0)
        && head.flags & REF_ISSYMREF != 0
        && let Some(name) = head.name.strip_prefix(b"refs/heads/")
    {
        state.current_branch.set(Some(state.make_branch(name)));
    }
    repo_config(Some(repo), &mut |key, value, kvi| state.handle_config(key, value, kvi));
    state.alias_all_urls();
    state
}

fn valid_remote_nick(name: &[u8]) -> bool {
    // remote nicknames cannot contain slashes
    !name.is_empty() && !is_dot_or_dotdot(name) && !name.contains(&b'/')
}

type GetDefault = fn(&RemoteState, Option<BranchRef>) -> (Vec<u8>, bool);

fn remotes_remote_get_1(repo: &'static Repository, name: Option<&[u8]>, get_default: GetDefault) -> Option<RemoteRef> {
    let state = &repo.remote_state;
    let (name, name_given) = match name {
        Some(name) => (name.to_vec(), true),
        None => get_default(state, state.current_branch.get()),
    };
    let remote = state.make_remote(&name);
    if valid_remote_nick(&name) && have_git_dir() {
        if !remote.is_valid() {
            remote.read_remotes_file(repo);
        }
        if !remote.is_valid() {
            remote.read_branches_file(repo);
        }
    }
    if name_given && !remote.is_valid() {
        state.add_url_alias(remote, &name);
    }
    if !remote.is_valid() {
        return None;
    }
    remote.validate_url();
    Some(remote)
}

fn remotes_remote_get(repo: &'static Repository, name: Option<&[u8]>) -> Option<RemoteRef> {
    remotes_remote_get_1(repo, name, RemoteState::remote_for_branch)
}

/// Finds a remote by name. `None` returns the default remote, given the current
/// branch and configuration.
pub fn remote_get(name: Option<&[u8]>) -> Option<RemoteRef> {
    read_config(the_repository(), false);
    remotes_remote_get(the_repository(), name)
}

/// Like `remote_get()`, without looking at the current branch.
pub fn remote_get_early(name: Option<&[u8]>) -> Option<RemoteRef> {
    read_config(the_repository(), true);
    remotes_remote_get(the_repository(), name)
}

pub fn pushremote_get(name: Option<&[u8]>) -> Option<RemoteRef> {
    read_config(the_repository(), false);
    remotes_remote_get_1(the_repository(), name, RemoteState::pushremote_for_branch)
}

/// Iterates over the remotes until `f` returns something other than zero.
pub fn repo_for_each_remote(repo: &'static Repository, f: &mut dyn FnMut(RemoteRef) -> i32) -> i32 {
    let state = read_config(repo, false);
    let mut i = 0;
    loop {
        let Some(remote) = state.remotes.borrow().get(i).copied() else { return 0 };
        let result = f(remote);
        if result != 0 {
            return result;
        }
        i += 1;
    }
}

pub fn for_each_remote(f: &mut dyn FnMut(RemoteRef) -> i32) -> i32 {
    repo_for_each_remote(the_repository(), f)
}

/// The name of the remote for the branch, and whether it is explicitly
/// configured.
pub fn remote_for_branch(branch: Option<BranchRef>) -> (Vec<u8>, bool) {
    let state = read_config(the_repository(), false);
    state.die_on_missing_branch(branch);
    state.remote_for_branch(branch)
}

pub fn pushremote_for_branch(branch: Option<BranchRef>) -> (Vec<u8>, bool) {
    let state = read_config(the_repository(), false);
    state.die_on_missing_branch(branch);
    state.pushremote_for_branch(branch)
}

pub fn remote_ref_for_branch(branch: Option<BranchRef>, for_push: bool) -> Option<Vec<u8>> {
    let repo = the_repository();
    let state = read_config(repo, false);
    state.die_on_missing_branch(branch);
    let branch = branch?;
    if !for_push {
        return branch.merge.borrow().first()?.src.clone();
    }
    let (remote_name, _) = state.pushremote_for_branch(Some(branch));
    let remote = remotes_remote_get(repo, Some(&remote_name))?;
    let push = remote.push.borrow();
    push.apply(branch.refname)
}

fn set_merge(repo: &'static Repository, branch: BranchRef) {
    if branch.set_merge.get() {
        return; // already run
    }
    let remote_name = branch.remote_name.borrow().clone();
    let Some(remote_name) = remote_name.filter(|_| !branch.merge.borrow().is_empty()) else {
        // no merge config; let's make sure we don't confuse callers
        branch.merge.take();
        return;
    };
    branch.set_merge.set(true);

    let remote = remotes_remote_get(repo, Some(&remote_name));
    let mut merges = branch.merge.take();
    for merge in &mut merges {
        if remote.is_some_and(|remote| remote.find_tracking(merge)) || remote_name != b"." {
            continue;
        }
        let src = merge.src.clone().unwrap_or_default();
        merge.dst = Some(match repo_dwim_ref(repo, &src, false) {
            (1, Some((_, name))) => name,
            _ => src,
        });
    }
    *branch.merge.borrow_mut() = merges;
}

/// The branch of that name, whether it exists or not. `None` is the current
/// branch, if there is one.
pub fn repo_branch_get(repo: &'static Repository, name: Option<&[u8]>) -> Option<BranchRef> {
    let state = read_config(repo, false);
    let branch = match name {
        None | Some(b"" | b"HEAD") => state.current_branch.get()?,
        Some(name) => state.make_branch(name),
    };
    set_merge(repo, branch);
    Some(branch)
}

pub fn branch_get(name: Option<&[u8]>) -> Option<BranchRef> {
    repo_branch_get(the_repository(), name)
}

pub fn repo_default_remote(repo: &'static Repository) -> Vec<u8> {
    let state = read_config(repo, false);
    state.remote_for_branch(repo_branch_get(repo, None)).0
}

pub fn repo_remote_from_url(repo: &'static Repository, url: &[u8]) -> Option<&'static [u8]> {
    let state = read_config(repo, false);
    let rewritten = alias_url(url, &state.rewrites);
    let url = rewritten.as_deref().unwrap_or(url);
    state.remotes.borrow().iter().find(|remote| remote.has_url(url)).map(|remote| remote.name)
}

/// `get_remote_group()`: a configuration callback that adds the members of the
/// group `name` to the list.
pub fn get_remote_group(key: &[u8], value: Option<&[u8]>, name: &[u8], list: &mut StringList) -> i32 {
    if key.strip_prefix(b"remotes.") == Some(name) {
        let Some(value) = value else { return config_error_nonbool(key) };
        // split list by white space
        for word in value.split(|c| b" \t\n".contains(c)).filter(|word| !word.is_empty()) {
            list.append(word);
        }
    }
    0
}

/// Whether `name` is a group or a configured remote; adds what it stands for.
pub fn add_remote_or_group(name: &[u8], list: &mut StringList) -> bool {
    let prev_nr = list.len();
    repo_config(Some(the_repository()), &mut |key, value, _| get_remote_group(key, value, name, list));
    if list.len() == prev_nr {
        let Some(remote) = remote_get(Some(name)).filter(|remote| remote.is_configured(false)) else { return false };
        list.append(remote.name);
    }
    true
}

/// Returns true if it was the last chop before ':'.
fn chop_last_dir(remoteurl: &mut Vec<u8>, is_relative: bool) -> bool {
    if let Some(at) = remoteurl.iter().rposition(|c| *c == b'/') {
        remoteurl.truncate(at);
        return false;
    }
    if let Some(at) = remoteurl.iter().rposition(|c| *c == b':') {
        remoteurl.truncate(at);
        return true;
    }
    if is_relative || remoteurl == b"." {
        die!("cannot strip one component off url '{}'", b(remoteurl));
    }
    *remoteurl = b".".to_vec();
    false
}

/// The `url` argument is the URL that navigates to the submodule origin
/// repo. When relative, this URL is relative to the superproject origin
/// URL repo. The `up_path` argument, if specified, is the relative
/// path that navigates from the submodule working tree to the superproject
/// working tree. Returns the origin URL of the submodule.
///
/// Return either an absolute URL or filesystem path (if the superproject
/// origin URL is an absolute URL or filesystem path, respectively) or a
/// relative file system path (if the superproject origin URL is a relative
/// file system path).
///
/// When the output is a relative file system path, the path is either
/// relative to the submodule working tree, if up_path is specified, or to
/// the superproject working tree otherwise.
///
/// NEEDSWORK: This works incorrectly on the domain and protocol part.
/// ```text
/// remote_url      url              outcome          expectation
/// http://a.com/b  ../c             http://a.com/c   as is
/// http://a.com/b/ ../c             http://a.com/c   same as previous line, but
///                                                   ignore trailing slash in url
/// http://a.com/b  ../../c          http://c         error out
/// http://a.com/b  ../../../c       http:/c          error out
/// http://a.com/b  ../../../../c    http:c           error out
/// http://a.com/b  ../../../../../c    .:c           error out
/// http://a.com/b  http://d.org/e   http://d.org/e   as is
/// ```
/// NEEDSWORK: Given how `chop_last_dir()` works, this function is broken
/// when a local part has a colon in its path component, too.
pub fn relative_url(remote_url: &[u8], url: &[u8], up_path: Option<&[u8]>) -> Vec<u8> {
    if !url_is_local_not_ssh(url) || url.starts_with(b"/") {
        return url.to_vec();
    }
    if remote_url.is_empty() {
        BUG!("invalid empty remote_url");
    }
    let mut remoteurl = remote_url.strip_suffix(b"/").unwrap_or(remote_url).to_vec();
    let is_relative = url_is_local_not_ssh(&remoteurl) && !remoteurl.starts_with(b"/");
    // Prepend a './' to ensure all relative remoteurls start with './' or '../'
    if is_relative && !starts_with_dot_slash_native(&remoteurl) && !starts_with_dot_dot_slash_native(&remoteurl) {
        remoteurl.splice(..0, *b"./");
    }
    // When the url starts with '../', remove that and the last directory in
    // remoteurl.
    let mut url = url;
    let mut colonsep = false;
    loop {
        if starts_with_dot_dot_slash_native(url) {
            url = &url[3..];
            colonsep |= chop_last_dir(&mut remoteurl, is_relative);
        } else if starts_with_dot_slash_native(url) {
            url = &url[2..];
        } else {
            break;
        }
    }
    let mut out = remoteurl;
    out.push(if colonsep { b':' } else { b'/' });
    out.extend_from_slice(url.strip_suffix(b"/").unwrap_or(url));
    let out = if starts_with_dot_slash_native(&out) { out[2..].to_vec() } else { out };
    match up_path {
        Some(up_path) if is_relative => [up_path, &out].concat(),
        _ => out,
    }
}

pub fn valid_remote_name(name: &[u8]) -> bool {
    valid_fetch_refspec(&xstrfmt!("refs/heads/test:refs/remotes/{}/test", b(name)), known_hash_algo())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_urls() {
        let check = |up: Option<&str>, remote: &str, url: &str, expected: &str| {
            let out = relative_url(remote.as_bytes(), url.as_bytes(), up.map(str::as_bytes));
            assert_eq!(b(&out).to_string(), expected, "{up:?} {remote} {url}");
        };
        // A part of the cases of upstream's t0060.
        check(Some("../"), "../foo", "../submodule", "../../submodule");
        check(Some("../"), "../foo/bar", "../submodule", "../../foo/submodule");
        check(Some("../"), "./foo", "../submodule", "../submodule");
        check(Some("../"), "//somewhere else/repo", "../../subrepo", "//subrepo");
        check(Some("../"), "//somewhere else/repo", "../../../subrepo", "/subrepo");
        check(Some("../"), "//somewhere else/repo", "../../../../subrepo", "subrepo");
        check(Some("../"), "foo", "../submodule", "../submodule");
        check(None, "../foo", "../submodule", "../submodule");
        check(None, "foo", "../submodule", "submodule");
        check(None, "foo/bar", "../sub/a/b/c", "foo/sub/a/b/c");
        check(None, "user@host:path/to/repo", "../subrepo", "user@host:path/to/subrepo");
        check(None, "user@host:repo", "../subrepo", "user@host:subrepo");
        check(None, "helper:://hostname/repo", "../../../subrepo", "helper::/subrepo");
        check(None, "helper:://hostname/repo", "../../../../subrepo", "helper::subrepo");
        check(None, "helper:://hostname/repo", "../../../../../subrepo", "helper:subrepo");
        check(None, "helper:://hostname/repo", "../../../../../../subrepo", ".:subrepo");
        check(None, "ssh://hostname:22/repo", "../../subrepo", "ssh://subrepo");
        check(None, "http://a.com/b/", "../c/", "http://a.com/c");
        check(None, "/a/b", "ssh://x/y", "ssh://x/y");
    }

    #[test]
    fn rewrites_prefer_the_longest_match() {
        let rewrites = Rewrites::default();
        for (base, from) in [("a:", "https://"), ("b:", "https://x/"), ("c:", "https://x/")] {
            make_rewrite(&mut rewrites.borrow_mut(), base.as_bytes()).instead_of.push(from.into());
        }
        assert_eq!(alias_url(b"https://y/z", &rewrites).as_deref(), Some(&b"a:y/z"[..]));
        assert_eq!(alias_url(b"https://x/z", &rewrites).as_deref(), Some(&b"b:z"[..]));
        assert_eq!(alias_url(b"ssh://x/z", &rewrites), None);
    }
}
