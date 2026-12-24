//! The transports that move objects between repositories. Ported from
//! transport.c.

mod push_status;

pub use push_status::*;

use crate::branch::{BRANCH_CONFIG_VERBOSE, install_branch_config};
use crate::bundle::{BundleHeader, VERIFY_BUNDLE_FSCK, is_bundle, read_bundle_header, unbundle};
use crate::bundle_uri::BundleList;
use crate::config::{config_error_nonbool, repo_config};
use crate::connect::*;
use crate::cstdlib::StrCase;
use crate::fetch_object_info::{FetchObjectInfoResults, fetch_object_info};
use crate::fetch_pack::{
    FetchPackArgs, fetch_pack, fetch_pack_fsck_config, fetch_pack_fsck_objects, negotiate_using_fetch,
    report_unmatched_refs,
};
use crate::hash::{HashAlgo, ObjectId};
use crate::hook::{FeedPipe, RunHooksOpt, run_hooks_opt};
use crate::list_objects_filter_options::ListObjectsFilterOptions;
use crate::oid_array::OidArray;
use crate::oidset::OidSet;
use crate::parse::{git_env_bool, strtoimax};
use crate::pkt_line::{
    PACKET_READ_CHOMP_NEWLINE, PACKET_READ_DIE_ON_ERR_PACKET, PACKET_READ_GENTLE_ON_EOF, PacketReader, packet_flush,
};
use crate::protocol::ProtocolVersion;
use crate::refs::{ActionOnErr, REF_ISSYMREF, RESOLVE_REF_READING, get_main_ref_store};
use crate::refspec::{Refspec, RefspecItem};
use crate::remote::*;
use crate::repository::{Repository, the_repository};
use crate::run_command::ChildProcess;
use crate::send_pack::{ERROR_SEND_PACK_BAD_REF_STATUS, PushCert, SendPackArgs, send_pack};
use crate::sideband::sideband_apply_url_config;
use crate::stdio;
use crate::string_list::StringList;
use crate::submodule::{PushRemote, find_unpushed_submodules, push_unpushed_submodules};
use crate::trace2;
use crate::transport_helper::HelperData;
use crate::url::{is_url, is_urlschemechar, url_is_local_not_ssh};
use crate::usage::{b, errno};
use crate::wrapper::{close, cstr, getenv, s_isreg, stat, unlink_or_warn, write_in_full};
use push_status::{push_had_errors, transport_color_config};
use std::ffi::{CStr, CString};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering::SeqCst};

/// `struct git_transport_options`
#[derive(Clone, Default)]
pub struct GitTransportOptions {
    pub thin: bool,
    pub keep: bool,
    pub followtags: bool,
    pub check_self_contained_and_connected: bool,
    pub self_contained_and_connected: bool,
    pub update_shallow: bool,
    pub reject_shallow: bool,
    pub deepen_relative: bool,
    pub refetch: bool,
    /// See documentation of corresponding field in [`FetchPackArgs`].
    pub from_promisor: bool,
    /// If this transport supports connect or stateless-connect, the
    /// corresponding field in [`FetchPackArgs`] is copied here after fetching.
    pub connectivity_checked: bool,
    pub depth: i32,
    pub deepen_since: Option<Vec<u8>>,
    pub deepen_not: Option<StringList>,
    pub uploadpack: Vec<u8>,
    pub receivepack: Vec<u8>,
    pub cas: Option<Rc<PushCasOption>>,
    pub filter_options: ListObjectsFilterOptions,
    /// This is only used during fetch. See the documentation of these member
    /// names in [`FetchPackArgs`].
    ///
    /// These fields are only supported by transports that support connect or
    /// stateless_connect. Set this field directly instead of using
    /// [`Transport::set_option`].
    pub negotiation_restrict_tips: Option<OidArray>,
    pub negotiation_include_tips: Option<OidArray>,
    /// If set, whenever [`Transport::fetch_refs`] is called, add known common
    /// commits to this set instead of fetching any packfiles.
    pub acked_commits: Option<OidSet>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum TransportFamily {
    #[default]
    All,
    Ipv4,
    Ipv6,
}

pub const TRANSPORT_PUSH_ALL: u32 = 1 << 0;
pub const TRANSPORT_PUSH_FORCE: u32 = 1 << 1;
pub const TRANSPORT_PUSH_DRY_RUN: u32 = 1 << 2;
pub const TRANSPORT_PUSH_MIRROR: u32 = 1 << 3;
pub const TRANSPORT_PUSH_PORCELAIN: u32 = 1 << 4;
pub const TRANSPORT_PUSH_SET_UPSTREAM: u32 = 1 << 5;
pub const TRANSPORT_RECURSE_SUBMODULES_CHECK: u32 = 1 << 6;
pub const TRANSPORT_PUSH_PRUNE: u32 = 1 << 7;
pub const TRANSPORT_RECURSE_SUBMODULES_ON_DEMAND: u32 = 1 << 8;
pub const TRANSPORT_PUSH_NO_HOOK: u32 = 1 << 9;
pub const TRANSPORT_PUSH_FOLLOW_TAGS: u32 = 1 << 10;
pub const TRANSPORT_PUSH_CERT_ALWAYS: u32 = 1 << 11;
pub const TRANSPORT_PUSH_CERT_IF_ASKED: u32 = 1 << 12;
pub const TRANSPORT_PUSH_ATOMIC: u32 = 1 << 13;
pub const TRANSPORT_PUSH_OPTIONS: u32 = 1 << 14;
pub const TRANSPORT_RECURSE_SUBMODULES_ONLY: u32 = 1 << 15;
pub const TRANSPORT_PUSH_FORCE_IF_INCLUDES: u32 = 1 << 16;
pub const TRANSPORT_PUSH_AUTO_UPSTREAM: u32 = 1 << 17;

// Transport options which apply to git:// and scp-style URLs

/// The program to use on the remote side to send a pack
pub const TRANS_OPT_UPLOADPACK: &str = "uploadpack";
/// The program to use on the remote side to receive a pack
pub const TRANS_OPT_RECEIVEPACK: &str = "receivepack";
/// Transfer the data as a thin pack if set
pub const TRANS_OPT_THIN: &str = "thin";
/// Keep the pack that was transferred if set
pub const TRANS_OPT_KEEP: &str = "keep";
/// Limit the depth of the fetch if set
pub const TRANS_OPT_DEPTH: &str = "depth";
/// Limit the depth of the fetch based on time if set
pub const TRANS_OPT_DEEPEN_SINCE: &str = "deepen-since";
/// Limit the deepen of the fetch if set
pub const TRANS_OPT_DEEPEN_RELATIVE: &str = "deepen-relative";
/// Aggressively fetch annotated tags if possible
pub const TRANS_OPT_FOLLOWTAGS: &str = "followtags";
/// Reject shallow repo transport
pub const TRANS_OPT_REJECT_SHALLOW: &str = "rejectshallow";
/// Accept refs that may update .git/shallow without --depth
pub const TRANS_OPT_UPDATE_SHALLOW: &str = "updateshallow";
/// Send push certificates
pub const TRANS_OPT_PUSH_CERT: &str = "pushcert";
/// Indicate that these objects are being fetched by a promisor
pub const TRANS_OPT_FROM_PROMISOR: &str = "from-promisor";
/// Filter objects for partial clone and fetch
pub const TRANS_OPT_LIST_OBJECTS_FILTER: &str = "filter";
/// Refetch all objects without negotiating
pub const TRANS_OPT_REFETCH: &str = "refetch";
/// Request atomic (all-or-nothing) updates when pushing
pub const TRANS_OPT_ATOMIC: &str = "atomic";
/// Require remote changes to be integrated locally.
pub const TRANS_OPT_FORCE_IF_INCLUDES: &str = "force-if-includes";

/// `struct transport_ls_refs_options`
#[derive(Debug, Default)]
pub struct TransportLsRefsOptions {
    /// Optionally, a list of ref prefixes can be provided which can be sent to
    /// the server (when communicating using protocol v2) to enable it to limit
    /// the ref advertisement. Since ref filtering is done on the server's end (and
    /// only when using protocol v2), [`Transport::get_remote_refs`] could return
    /// refs which don't match the provided ref_prefixes.
    pub ref_prefixes: Vec<Vec<u8>>,
    /// If the remote reports HEAD as pointing to an unborn branch,
    /// [`Transport::get_remote_refs`] stores the unborn branch here.
    pub unborn_head_target: Option<Vec<u8>>,
}

/// What reads and writes a bundle file.
pub(crate) struct BundleTransportData {
    /// The file, behind the header.
    fd: Option<i32>,
    header: Option<BundleHeader>,
}

/// What speaks the native protocol.
#[derive(Default)]
pub(crate) struct GitTransportData {
    options: GitTransportOptions,
    conn: Option<Connection>,
    fd: [i32; 2],
    finished_handshake: bool,
    version: Option<ProtocolVersion>,
    extra_have: OidArray,
    shallow: OidArray,
    /// It continues to use the connection of a helper.
    taken_over: bool,
}

/// `struct transport_vtable` and the data that belongs to it.
pub(crate) enum TransportKind {
    Helper(Box<HelperData>),
    Bundle(BundleTransportData),
    Git(Box<GitTransportData>),
}

/// `struct transport`
pub struct Transport {
    pub(crate) kind: TransportKind,
    pub remote: RemoteRef,
    pub url: Vec<u8>,
    /// Set by [`Transport::get_remote_refs`].
    remote_refs: Option<RefList>,
    got_remote_bundle_uri: bool,
    /// The results of "command=bundle-uri", if both sides support the
    /// "bundle-uri" capability.
    pub bundles: BundleList,
    /// Transports that call take-over destroys the data specific to the transport
    /// type while doing so, and cannot be reused.
    pub cannot_reuse: bool,
    /// A hint from caller that it will be performing a clone, not normal fetch.
    /// IOW the repository is guaranteed empty.
    pub cloning: bool,
    /// Indicates that the transport is connected via a half-duplex connection and
    /// should operate in stateless-rpc mode.
    pub stateless_rpc: bool,
    /// These strings will be passed to the {pre, post}-receive hook, on the
    /// remote side, if both sides support the push options capability.
    pub push_options: Option<StringList>,
    /// These strings will be passed to the remote side on each command request, if
    /// both sides support the server-option capability.
    pub server_options: Option<StringList>,
    pub pack_lockfiles: PackLockfiles,
    pub verbose: i32,
    /// Transports should not set this directly, and should use this value without
    /// having to check isatty(2), -q/--quiet (verbose < 0), etc. - checking has
    /// already been done in [`Transport::set_verbosity`].
    pub progress: bool,
    pub family: TransportFamily,
    /// The hash algorithm used by the remote. Only known after fetching the remote
    /// refs.
    pub hash_algo: HashAlgo,
}

fn is_file(url: &[u8]) -> bool {
    stat(url).is_some_and(|st| s_isreg(st.st_mode))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProtocolAllowConfig {
    Never,
    UserOnly,
    Always,
}

fn parse_protocol_config(key: &[u8], value: &[u8]) -> ProtocolAllowConfig {
    match value {
        v if v.strcaseeq(b"always") => ProtocolAllowConfig::Always,
        v if v.strcaseeq(b"never") => ProtocolAllowConfig::Never,
        v if v.strcaseeq(b"user") => ProtocolAllowConfig::UserOnly,
        _ => die!("unknown value for config '{}': {}", b(key), b(value)),
    }
}

fn get_protocol_config(type_: &[u8]) -> ProtocolAllowConfig {
    // First check the per-protocol config. If defined, fallback to user-defined
    // default for unknown protocols.
    let own_key = xstrfmt!("protocol.{}.allow", b(type_));
    for key in [&own_key[..], b"protocol.allow"] {
        if let Some(value) = the_repository().config_get_string(key) {
            return parse_protocol_config(key, &value);
        }
    }
    // fallback to built-in defaults
    match type_ {
        // known safe
        b"http" | b"https" | b"git" | b"ssh" => ProtocolAllowConfig::Always,
        // known scary; err on the side of caution
        b"ext" => ProtocolAllowConfig::Never,
        // unknown; by default let them be used only directly by the user
        _ => ProtocolAllowConfig::UserOnly,
    }
}

/// Checks whether a transport is allowed by the environment.
///
/// `type_` should generally be the URL scheme, as described in
/// Documentation/git.adoc
///
/// `from_user` specifies if the transport was given by the user. If unknown, the
/// environment determines it.
pub fn is_transport_allowed(type_: &[u8], from_user: Option<bool>) -> bool {
    if let Some(allow_list) = getenv("GIT_ALLOW_PROTOCOL") {
        return allow_list.split(|c| *c == b':').any(|allowed| allowed == type_);
    }
    match get_protocol_config(type_) {
        ProtocolAllowConfig::Always => true,
        ProtocolAllowConfig::Never => false,
        ProtocolAllowConfig::UserOnly => from_user.unwrap_or_else(|| git_env_bool("GIT_PROTOCOL_FROM_USER", true)),
    }
}

/// Checks whether a transport is allowed by the environment, and dies otherwise.
pub fn transport_check_allowed(type_: &[u8]) {
    if !is_transport_allowed(type_, None) {
        die!("transport '{}' not allowed", b(type_));
    }
}

/// A multi-valued option of a remote; an empty value clears the list.
pub fn parse_transport_option(var: &[u8], value: Option<&[u8]>, transport_options: &mut StringList) -> i32 {
    match value {
        None => return config_error_nonbool(var),
        Some(b"") => transport_options.clear(),
        Some(value) => {
            transport_options.append(value);
        }
    }
    0
}

/// Strips username (and password) from a URL.
pub fn transport_anonymize_url(url: &[u8]) -> Vec<u8> {
    let anonymized = || {
        let anon_part = url.iter().position(|c| *c == b'@').filter(|_| !url_is_local_not_ssh(url))? + 1;
        let Some(scheme_end) = url.windows(3).position(|w| w == b"://") else {
            // cannot be "me@there:/path/name" without a colon
            return url[anon_part..].contains(&b':').then(|| url[anon_part..].to_vec());
        };
        // make sure scheme is reasonable: RFC 1738 2.1
        if !url[..scheme_end].iter().all(|c| c.is_ascii_alphanumeric() || b"+.-".contains(c)) {
            return None;
        }
        // @ past the first slash does not count
        let host = scheme_end + 3;
        if url[host..].iter().position(|c| *c == b'/').is_some_and(|slash| host + slash < anon_part) {
            return None;
        }
        Some([&url[..host], &url[anon_part..]].concat())
    };
    anonymized().unwrap_or_else(|| url.to_vec())
}

/// Returns whether the option is known.
fn set_git_option(opts: &mut GitTransportOptions, name: &str, value: Option<&[u8]>) -> bool {
    let set = value.is_some();
    match name {
        TRANS_OPT_UPLOADPACK => opts.uploadpack = value.unwrap_or_default().to_vec(),
        TRANS_OPT_RECEIVEPACK => opts.receivepack = value.unwrap_or_default().to_vec(),
        TRANS_OPT_THIN => opts.thin = set,
        TRANS_OPT_FOLLOWTAGS => opts.followtags = set,
        TRANS_OPT_KEEP => opts.keep = set,
        TRANS_OPT_UPDATE_SHALLOW => opts.update_shallow = set,
        TRANS_OPT_DEPTH => {
            opts.depth = value.map_or(0, |value| match strtoimax(value, 0) {
                (depth, used) if used == value.len() => depth as i32,
                _ => die!("transport: invalid depth option '{}'", b(value)),
            });
        }
        TRANS_OPT_DEEPEN_SINCE => opts.deepen_since = value.map(<[u8]>::to_vec),
        TRANS_OPT_DEEPEN_RELATIVE => opts.deepen_relative = set,
        TRANS_OPT_FROM_PROMISOR => opts.from_promisor = set,
        TRANS_OPT_LIST_OBJECTS_FILTER => {
            opts.filter_options.die_if_populated();
            opts.filter_options.parse(value.unwrap_or_default());
        }
        TRANS_OPT_REFETCH => opts.refetch = set,
        TRANS_OPT_REJECT_SHALLOW => opts.reject_shallow = set,
        _ => return false,
    }
    true
}

/// A `.keep` file in a list that a signal handler can walk at any time, as
/// entries are never freed.
struct PackLockfile {
    next: AtomicPtr<PackLockfile>,
    name: CString,
    held: AtomicBool,
}

static PACK_LOCKFILES: AtomicPtr<PackLockfile> = AtomicPtr::new(std::ptr::null_mut());

/// The `.keep` files that protect the received packs until the references are
/// updated, by the names that index-pack or the helper gave.
#[derive(Default)]
pub struct PackLockfiles(Vec<&'static PackLockfile>);

impl PackLockfiles {
    pub fn append(&mut self, name: &[u8]) {
        let next = AtomicPtr::default();
        let lockfile = Box::leak(Box::new(PackLockfile { next, name: cstr(name), held: AtomicBool::new(true) }));
        let mut last = &PACK_LOCKFILES;
        while let Err(other) = last.compare_exchange(std::ptr::null_mut(), lockfile, SeqCst, SeqCst) {
            // SAFETY: entries are leaked boxes, and shared once they are here.
            last = unsafe { &(*other).next };
        }
        self.0.push(lockfile);
    }

    pub fn names(&self) -> impl Iterator<Item = &[u8]> {
        self.0.iter().map(|lockfile| lockfile.name.to_bytes())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The transport is gone, and with it the interest in the files.
impl Drop for PackLockfiles {
    fn drop(&mut self) {
        self.0.iter().for_each(|lockfile| lockfile.held.store(false, SeqCst));
    }
}

fn held_pack_lockfiles() -> impl Iterator<Item = &'static CStr> {
    let mut next = &PACK_LOCKFILES;
    std::iter::from_fn(move || {
        // SAFETY: entries are leaked boxes.
        let lockfile = unsafe { next.load(SeqCst).as_ref() }?;
        next = &lockfile.next;
        Some(lockfile)
    })
    .filter(|lockfile| lockfile.held.load(SeqCst))
    .map(|lockfile| lockfile.name.as_c_str())
}

/// [`Transport::unlock_pack`] of all transports, for the end of the process.
pub fn unlock_packs_at_exit() {
    held_pack_lockfiles().for_each(|name| _ = unlink_or_warn(name.to_bytes()));
}

/// Async-signal-safe.
pub fn unlock_packs_in_signal_handler() {
    // SAFETY: unlink() is async-signal-safe, and the names are never freed.
    held_pack_lockfiles().for_each(|name| _ = unsafe { libc::unlink(name.as_ptr()) });
}

impl Transport {
    /// `transport_get()`: a transport suitable for the URL, by default the first
    /// one of the remote.
    pub fn new(remote: RemoteRef, url: Option<&[u8]>) -> Transport {
        let progress = stderr_is_tty();
        let url = url.map_or_else(|| remote.url.borrow()[0].clone(), <[u8]>::to_vec);
        let scheme_len = url.iter().enumerate().take_while(|(i, c)| is_urlschemechar(*i == 0, **c)).count();
        let explicit = url[scheme_len..].starts_with(b"::").then(|| url[..scheme_len].to_vec());
        let helper = explicit.or_else(|| remote.foreign_vcs.borrow().clone());

        let builtin = ["file://", "git://", "ssh://", "git+ssh://", "ssh+git://"]; // the last two are deprecated
        let kind = if let Some(helper) = helper {
            TransportKind::Helper(Box::new(HelperData::new(&helper)))
        } else if url.starts_with(b"rsync:") {
            die!("git-over-rsync is no longer supported");
        } else if url_is_local_not_ssh(&url) && is_file(&url) && is_bundle(&url) {
            transport_check_allowed(b"file");
            TransportKind::Bundle(BundleTransportData { fd: None, header: None })
        } else if !is_url(&url) || builtin.iter().any(|scheme| url.starts_with(scheme.as_bytes())) {
            // These are builtin smart transports; "allowed" transports will be
            // checked individually in git_connect.
            let mut data = GitTransportData::default();
            data.options.filter_options.allow_auto_filter = true;
            TransportKind::Git(Box::new(data))
        } else {
            // Unknown protocol in URL. Pass to external handler.
            let handler = url.split(|c| *c == b':').next().unwrap_or_default();
            TransportKind::Helper(Box::new(HelperData::new(handler)))
        };

        let mut transport = Transport {
            kind,
            remote,
            url,
            remote_refs: None,
            got_remote_bundle_uri: false,
            bundles: BundleList::default(),
            cannot_reuse: false,
            cloning: false,
            stateless_rpc: false,
            push_options: None,
            server_options: None,
            pack_lockfiles: PackLockfiles::default(),
            verbose: 0,
            progress,
            family: TransportFamily::All,
            hash_algo: HashAlgo::Sha1,
        };
        if let Some(options) = transport.smart_options() {
            options.thin = true;
            options.uploadpack = remote.uploadpack.borrow().clone().unwrap_or_else(|| b"git-upload-pack".to_vec());
            options.receivepack = remote.receivepack.borrow().clone().unwrap_or_else(|| b"git-receive-pack".to_vec());
        }
        sideband_apply_url_config(&transport.url);
        transport
    }

    /// If the transport is at least potentially smart, the options to use in case
    /// it actually turns out to be smart.
    pub fn smart_options(&mut self) -> Option<&mut GitTransportOptions> {
        match &mut self.kind {
            TransportKind::Helper(data) => Some(&mut data.transport_options),
            TransportKind::Git(data) => Some(&mut data.options),
            TransportKind::Bundle(_) => None,
        }
    }

    fn git(&mut self) -> &mut GitTransportData {
        match &mut self.kind {
            TransportKind::Git(data) => data,
            _ => BUG!("not a smart transport"),
        }
    }

    /// `transport_take_over()`: continues with the connection of a helper.
    pub(crate) fn take_over(&mut self, helper: ChildProcess, options: GitTransportOptions) {
        let fd = [helper.out, helper.in_];
        let conn = Some(Connection::Process(Box::new(helper)));
        let data = GitTransportData { options, conn, fd, taken_over: true, ..Default::default() };
        self.kind = TransportKind::Git(Box::new(data));
        self.cannot_reuse = true;
    }

    /// Returns 0 if the option was used, -1 if the value is invalid and 1 if no
    /// one knows it.
    pub fn set_option(&mut self, name: &str, value: Option<&[u8]>) -> i32 {
        let known = self.smart_options().is_some_and(|options| set_git_option(options, name, value));
        let protocol_reports = match &self.kind {
            TransportKind::Helper(_) => self.set_helper_option(name, value),
            _ => 1,
        };
        if known { 0 } else { protocol_reports }
    }

    /// `TRANS_OPT_DEEPEN_NOT`: limits the depth of the fetch based on revs.
    pub fn set_deepen_not(&mut self, revs: &StringList) -> i32 {
        let known = self.smart_options().map(|options| options.deepen_not = Some(revs.clone())).is_some();
        let protocol_reports = match &self.kind {
            TransportKind::Helper(_) => self.set_helper_option_list("deepen-not", revs),
            _ => 1,
        };
        if known { 0 } else { protocol_reports }
    }

    /// `transport_set_verbosity()`
    pub fn set_verbosity(&mut self, verbosity: i32, force_progress: Option<bool>) {
        if verbosity >= 1 {
            self.verbose = verbosity.min(3);
        }
        if verbosity < 0 {
            self.verbose = -1;
        }
        // Rules used to determine whether to report progress (processing aborts
        // when a rule is satisfied):
        //
        //   . Report progress, if force_progress is true (ie. --progress).
        //   . Don't report progress, if force_progress is false (ie.
        //     --no-progress).
        //   . Don't report progress, if verbosity < 0 (ie. -q/--quiet ).
        //   . Report progress if isatty(2) is 1.
        self.progress = force_progress.unwrap_or_else(|| verbosity >= 0 && stderr_is_tty());
    }

    fn connect_setup(&mut self, for_push: bool) {
        let mut flags = if self.verbose > 0 { CONNECT_VERBOSE } else { 0 };
        flags |= match self.family {
            TransportFamily::All => 0,
            TransportFamily::Ipv4 => CONNECT_IPV4,
            TransportFamily::Ipv6 => CONNECT_IPV6,
        };
        let url = self.url.clone();
        let data = self.git();
        if data.conn.is_some() {
            return;
        }
        let (service, prog) = if for_push {
            (GitConnectService::ReceivePack, &data.options.receivepack)
        } else {
            (GitConnectService::UploadPack, &data.options.uploadpack)
        };
        if let Some((conn, fd)) = git_connect(&url, service, prog, flags) {
            data.conn = Some(conn);
            data.fd = fd;
        }
    }

    /// Closes the connection. Returns whether the other side succeeded.
    fn close_connection(&mut self) -> bool {
        let data = self.git();
        close(data.fd[0]);
        if data.fd[1] >= 0 {
            close(data.fd[1]);
        }
        finish_connect(data.conn.take()) == 0
    }

    fn die_if_server_options(&self) {
        if self.server_options.as_ref().is_some_and(|options| !options.is_empty()) {
            advise!("see protocol.version in 'git help config' for more details");
            die!("server options require protocol version 2 or later");
        }
    }

    /// Obtains the protocol version from the transport and remembers it, first
    /// connecting if not already connected.
    ///
    /// If the protocol version is one that allows skipping the listing of remote
    /// refs, and must_list_refs is false, the listing of remote refs is skipped and
    /// this function returns no refs. Otherwise, this function returns the list of
    /// remote refs.
    fn handshake(
        &mut self,
        for_push: bool,
        options: Option<&mut TransportLsRefsOptions>,
        must_list_refs: bool,
    ) -> RefList {
        self.connect_setup(for_push);
        let fd = self.git().fd;
        let read_options = PACKET_READ_CHOMP_NEWLINE | PACKET_READ_GENTLE_ON_EOF | PACKET_READ_DIE_ON_ERR_PACKET;
        let mut reader = PacketReader::new(fd[0], None, read_options);
        let version = discover_version(&mut reader);
        let mut refs = RefList::new();
        if version == ProtocolVersion::V2 {
            if self.server_options.as_ref().is_none_or(StringList::is_empty) {
                let configured = self.remote.server_options.borrow();
                if !configured.is_empty() {
                    self.server_options = Some(configured.clone());
                }
            }
            trace_server_sid(server_feature_v2("session-id"));
            if must_list_refs {
                let server_options = self.server_options.as_ref();
                refs = get_remote_refs(fd[1], &mut reader, for_push, options, server_options, self.stateless_rpc);
            }
        } else {
            self.die_if_server_options();
            let flags = if for_push { REF_NORMAL } else { 0 };
            let data = self.git();
            refs = get_remote_heads(&mut reader, flags, Some(&mut data.extra_have), Some(&mut data.shallow));
            trace_server_sid(server_feature_value("session-id"));
        }
        let data = self.git();
        data.version = Some(version);
        data.finished_handshake = true;
        self.hash_algo = reader.hash_algo;
        if reader.line_peeked() {
            BUG!("buffer must be empty at the end of handshake()");
        }
        refs
    }

    fn read_bundle(&mut self) -> &BundleHeader {
        let TransportKind::Bundle(data) = &mut self.kind else { BUG!("not a bundle") };
        if let Some(fd) = data.fd.take() {
            close(fd);
        }
        let Some((fd, header)) = read_bundle_header(&self.url) else {
            die!("could not read bundle '{}'", b(&self.url));
        };
        self.hash_algo = header.hash_algo;
        data.fd = Some(fd);
        data.header.insert(header)
    }

    fn get_refs_from_bundle(&mut self, for_push: bool) -> RefList {
        if for_push {
            return RefList::new();
        }
        let header = self.read_bundle();
        let to_ref = |(name, oid): &(Vec<u8>, ObjectId)| {
            let ref_ = alloc_ref(name.as_slice());
            ref_.old_oid.set(*oid);
            ref_
        };
        // C puts each one in front of the others.
        header.references.iter().rev().map(to_ref).collect()
    }

    fn fetch_refs_from_bundle(&mut self) -> i32 {
        let extra_index_pack_args = if self.progress { vec![b"-v".to_vec()] } else { Vec::new() };
        if matches!(&self.kind, TransportKind::Bundle(data) if data.header.is_none()) {
            self.read_bundle();
        }
        let flags = if fetch_pack_fsck_objects() { VERIFY_BUNDLE_FSCK } else { 0 };
        let mut msg_types = Vec::new();
        let mut fsck_config = |var: &[u8], value: Option<&[u8]>, _: &_| {
            // An unrelated variable yields 1.
            fetch_pack_fsck_config(var, value, &mut msg_types).min(0)
        };
        repo_config(Some(the_repository()), &mut fsck_config);
        let TransportKind::Bundle(BundleTransportData { fd, header: Some(header) }) = &mut self.kind else {
            BUG!("not a bundle");
        };
        // `unbundle()` closes the file descriptor
        let fd = fd.take().unwrap_or(-1);
        unbundle(the_repository(), header, fd, &extra_index_pack_args, flags, &msg_types)
    }

    pub(crate) fn get_refs_list(&mut self, for_push: bool, options: Option<&mut TransportLsRefsOptions>) -> RefList {
        match &self.kind {
            TransportKind::Helper(_) => self.helper_get_refs_list(for_push, options),
            TransportKind::Bundle(_) => self.get_refs_from_bundle(for_push),
            TransportKind::Git(_) => self.handshake(for_push, options, true),
        }
    }

    /// `transport_get_remote_refs()`: retrieves refs from a remote.
    pub fn get_remote_refs(&mut self, options: Option<&mut TransportLsRefsOptions>) -> RefList {
        if self.remote_refs.is_none() {
            self.remote_refs = Some(self.get_refs_list(false, options));
        }
        self.remote_refs.clone().unwrap_or_default()
    }

    pub(crate) fn get_bundle_uri(&mut self) -> i32 {
        if matches!(self.kind, TransportKind::Helper(_)) {
            return self.helper_get_bundle_uri();
        }
        if !self.git().finished_handshake {
            self.handshake(false, None, false);
        }
        // "Support" protocol v0 and v2 without bundle-uri support by silently
        // degrading to a NOOP.
        if !server_supports_v2("bundle-uri") {
            return 0;
        }
        let fd = self.git().fd;
        let mut reader = PacketReader::new(fd[0], None, PACKET_READ_CHOMP_NEWLINE | PACKET_READ_GENTLE_ON_EOF);
        get_remote_bundle_uri(fd[1], &mut reader, &mut self.bundles, self.stateless_rpc)
    }

    /// `transport_get_remote_bundle_uri()`: retrieves bundle URI(s) from a remote.
    /// Populates `bundles`.
    pub fn get_remote_bundle_uri(&mut self) -> i32 {
        // Check config only once.
        if std::mem::replace(&mut self.got_remote_bundle_uri, true) {
            return 0;
        }
        // Don't request bundle-uri from the server unless configured to do so by
        // the transfer.bundleURI=true config option.
        if !the_repository().config_get_bool("transfer.bundleuri").unwrap_or(false) {
            return 0;
        }
        self.bundles.base_uri.get_or_insert_with(|| self.url.clone());
        if matches!(self.kind, TransportKind::Bundle(_)) {
            return error!("bundle-uri operation not supported by protocol");
        }
        if self.get_bundle_uri() < 0 {
            return error!("could not retrieve server-advertised bundle-uri list");
        }
        0
    }

    fn fetch_object_info_via_pack(&mut self, oids: &OidArray, results: &mut FetchObjectInfoResults) -> i32 {
        self.connect_setup(false);
        let fd = self.git().fd;
        let read_options = PACKET_READ_CHOMP_NEWLINE | PACKET_READ_GENTLE_ON_EOF | PACKET_READ_DIE_ON_ERR_PACKET;
        let mut reader = PacketReader::new(fd[0], None, read_options);
        let version = discover_version(&mut reader);
        self.git().version = Some(version);
        self.hash_algo = reader.hash_algo;
        let server_options = self.server_options.as_ref();
        fetch_object_info(version, server_options, &oids.oid, &mut reader, results, self.stateless_rpc, fd[1]);
        if self.close_connection() { 0 } else { -1 }
    }

    /// `transport_fetch_object_info()`: fetches the object info from remote.
    pub fn fetch_object_info(&mut self, oids: &OidArray, results: &mut FetchObjectInfoResults) -> i32 {
        match &self.kind {
            TransportKind::Helper(_) => self.helper_fetch_object_info(oids, results),
            TransportKind::Bundle(_) => die!("remote does not support object-info"),
            TransportKind::Git(_) => self.fetch_object_info_via_pack(oids, results),
        }
    }

    fn fetch_refs_via_pack(&mut self, to_fetch: &[RefPtr]) -> i32 {
        let mut listed = RefList::new();
        if !self.git().finished_handshake {
            let must_list_refs = to_fetch.iter().any(|ref_| !ref_.exact_oid.get());
            listed = self.handshake(false, None, must_list_refs);
        }
        let Some(version) = self.git().version else { BUG!("unknown protocol version") };
        if version <= ProtocolVersion::V1 {
            self.die_if_server_options();
        }

        let mut ret = 0;
        let (stateless_rpc, server_options) = (self.stateless_rpc, self.server_options.clone());
        let (verbose, progress, cloning) = (self.verbose, self.progress, self.cloning);
        let data = self.git();
        let options = &mut data.options;
        if let Some(acked_commits) = &mut options.acked_commits {
            if version < ProtocolVersion::V2 {
                warning!("--negotiate-only requires protocol v2");
                ret = -1;
            } else if !server_supports_feature("fetch", "wait-for-done", false) {
                warning!("server does not support wait-for-done");
                ret = -1;
            } else {
                negotiate_using_fetch(
                    options.negotiation_restrict_tips.as_ref(),
                    server_options.as_ref(),
                    stateless_rpc,
                    data.fd,
                    acked_commits,
                    options.negotiation_include_tips.as_ref(),
                );
            }
            return if self.close_connection() { ret } else { -1 };
        }

        let mut args = FetchPackArgs {
            keep_pack: options.keep,
            lock_pack: true,
            use_thin_pack: options.thin,
            include_tag: options.followtags,
            verbose: verbose > 1,
            quiet: verbose < 0,
            no_progress: !progress,
            depth: options.depth,
            deepen_since: options.deepen_since.clone(),
            deepen_not: options.deepen_not.clone(),
            deepen_relative: options.deepen_relative,
            check_self_contained_and_connected: options.check_self_contained_and_connected,
            cloning,
            update_shallow: options.update_shallow,
            from_promisor: options.from_promisor,
            filter_options: options.filter_options.clone(),
            refetch: options.refetch,
            stateless_rpc,
            server_options,
            negotiation_restrict_tips: options.negotiation_restrict_tips.clone(),
            negotiation_include_tips: options.negotiation_include_tips.clone(),
            reject_shallow_remote: options.reject_shallow,
            ..Default::default()
        };
        // `fetch_pack()` drops duplicates.
        let mut sought = to_fetch.to_vec();
        let known = if listed.is_empty() { self.remote_refs.clone().unwrap_or_default() } else { listed };
        let mut pack_lockfiles = std::mem::take(&mut self.pack_lockfiles);
        let data = self.git();
        let shallow = &mut data.shallow;
        let refs =
            fetch_pack(&mut args, &mut data.fd, &known, &mut sought, shallow, Some(&mut pack_lockfiles), version);
        data.finished_handshake = false;
        data.options.self_contained_and_connected = args.self_contained_and_connected;
        data.options.connectivity_checked = args.connectivity_checked;
        self.pack_lockfiles = pack_lockfiles;

        if refs.is_empty() {
            ret = -1;
        }
        if report_unmatched_refs(&sought) {
            ret = -1;
        }
        if self.close_connection() { ret } else { -1 }
    }

    pub(crate) fn fetch_refs_list(&mut self, to_fetch: &[RefPtr]) -> i32 {
        match &self.kind {
            TransportKind::Helper(_) => self.helper_fetch_refs(to_fetch),
            TransportKind::Bundle(_) => self.fetch_refs_from_bundle(),
            TransportKind::Git(_) => self.fetch_refs_via_pack(to_fetch),
        }
    }

    /// `transport_fetch_refs()`
    pub fn fetch_refs(&mut self, refs: &[RefPtr]) -> i32 {
        let is_equal = |rm: &RefPtr| {
            !rm.old_oid.get().is_null() && rm.peer().is_some_and(|peer| peer.old_oid.get() == rm.old_oid.get())
        };
        let heads: RefList = refs.iter().filter(|rm| !is_equal(rm)).cloned().collect();
        // When deepening of a shallow repository is requested, then local and
        // remote refs are likely to still be equal. Just feed them all to the fetch
        // method in that case. This condition shouldn't be met in a non-deepening
        // fetch (see builtin/fetch.c:quickfetch()).
        self.fetch_refs_list(if heads.is_empty() { refs } else { &heads })
    }

    fn git_transport_push(&mut self, remote_refs: &[RefPtr], flags: u32) -> i32 {
        if !transport_color_config() {
            return -1;
        }
        if !self.git().finished_handshake {
            self.handshake(true, None, true);
        }
        let mut args = SendPackArgs {
            url: Some(self.url.clone()),
            send_mirror: flags & TRANSPORT_PUSH_MIRROR != 0,
            force_update: flags & TRANSPORT_PUSH_FORCE != 0,
            use_thin_pack: self.git().options.thin,
            verbose: self.verbose > 0,
            quiet: self.verbose < 0,
            progress: self.progress,
            dry_run: flags & TRANSPORT_PUSH_DRY_RUN != 0,
            porcelain: flags & TRANSPORT_PUSH_PORCELAIN != 0,
            atomic: flags & TRANSPORT_PUSH_ATOMIC != 0,
            push_options: self.push_options.clone(),
            negotiation_include: self.remote.negotiation_include.borrow().clone(),
            negotiation_restrict: self.remote.negotiation_restrict.borrow().clone(),
            push_cert: if flags & TRANSPORT_PUSH_CERT_ALWAYS != 0 {
                PushCert::Always
            } else if flags & TRANSPORT_PUSH_CERT_IF_ASKED != 0 {
                PushCert::IfAsked
            } else {
                PushCert::Never
            },
            ..Default::default()
        };
        let data = self.git();
        if data.version == Some(ProtocolVersion::V2) {
            die!("support for protocol v2 not implemented yet");
        }
        let is_socket = data.conn.as_ref().is_some_and(Connection::is_socket);
        let mut ret = send_pack(the_repository(), &mut args, &mut data.fd, is_socket, remote_refs, &data.extra_have);
        // Ignore the specific error code to maintain consistent behavior with the
        // "push_refs()" function across different transports, such as
        // "push_refs_with_push()" for HTTP protocol.
        if ret == ERROR_SEND_PACK_BAD_REF_STATUS {
            ret = 0;
        }
        close(data.fd[1]);
        close(data.fd[0]);
        ret |= finish_connect(data.conn.take());
        data.finished_handshake = false;
        ret
    }

    pub(crate) fn push_refs(&mut self, remote_refs: &[RefPtr], flags: u32) -> i32 {
        match &self.kind {
            TransportKind::Helper(_) => self.helper_push_refs(remote_refs, flags),
            TransportKind::Bundle(_) => BUG!("cannot push to a bundle"),
            TransportKind::Git(_) => self.git_transport_push(remote_refs, flags),
        }
    }

    /// `transport_push()`. Returns the exit code and why refs were rejected
    /// (`REJECT_*`).
    pub fn push(&mut self, r: &'static Repository, rs: &mut Refspec, flags: u32) -> (i32, u32) {
        let set = |flag: u32| flags & flag != 0;
        let (verbose, quiet) = (self.verbose > 0, self.verbose < 0);
        let porcelain = set(TRANSPORT_PUSH_PORCELAIN);
        let pretend = set(TRANSPORT_PUSH_DRY_RUN);

        if !transport_color_config() || matches!(self.kind, TransportKind::Bundle(_)) {
            return (-1, 0);
        }
        let local_refs = get_local_heads();
        if check_push_refs(&local_refs, rs) < 0 {
            return (-1, 0);
        }
        let mut options = TransportLsRefsOptions::default();
        rs.ref_prefixes(&mut options.ref_prefixes);

        trace2::region_enter("transport_push", "get_refs_list", Some(r));
        let mut remote_refs = self.get_refs_list(true, Some(&mut options));
        trace2::region_leave("transport_push", "get_refs_list", Some(r));

        let mut match_flags = MATCH_REFS_NONE;
        for (flag, match_flag) in [
            (TRANSPORT_PUSH_ALL, MATCH_REFS_ALL),
            (TRANSPORT_PUSH_MIRROR, MATCH_REFS_MIRROR),
            (TRANSPORT_PUSH_PRUNE, MATCH_REFS_PRUNE),
            (TRANSPORT_PUSH_FOLLOW_TAGS, MATCH_REFS_FOLLOW_TAGS),
        ] {
            if set(flag) {
                match_flags |= match_flag;
            }
        }
        if match_push_refs(&local_refs, &mut remote_refs, rs, match_flags) != 0 {
            return (-1, 0);
        }

        let remote = self.remote;
        if let Some(cas) = self.smart_options().and_then(|options| options.cas.clone()).filter(|cas| !cas.is_empty()) {
            cas.apply(Some(remote), &remote_refs);
        }
        set_ref_status_for_push(&remote_refs, set(TRANSPORT_PUSH_MIRROR), set(TRANSPORT_PUSH_FORCE));

        if !set(TRANSPORT_PUSH_NO_HOOK) && self.run_pre_push_hook(&remote_refs) != 0 {
            return (-1, 0);
        }
        self.push_submodules(r, &remote_refs, rs, flags);

        let mut push_ret = 0;
        if !set(TRANSPORT_RECURSE_SUBMODULES_ONLY) {
            trace2::region_enter("transport_push", "push_refs", Some(r));
            push_ret = self.push_refs(&remote_refs, flags);
            trace2::region_leave("transport_push", "push_refs", Some(r));
        }
        let err = push_had_errors(&remote_refs);
        let ret = push_ret | i32::from(err);

        let mut reject_reasons = 0;
        if !quiet || err {
            reject_reasons = transport_print_push_status(&self.url, &remote_refs, verbose || porcelain, porcelain);
        }
        if set(TRANSPORT_PUSH_SET_UPSTREAM) {
            self.set_upstreams(&remote_refs, pretend);
        }
        if !set(TRANSPORT_PUSH_DRY_RUN | TRANSPORT_RECURSE_SUBMODULES_ONLY) {
            let tracking_remote = repo_remote_for_push_tracking(r, self.remote);
            for ref_ in &remote_refs {
                transport_update_tracking_ref(tracking_remote, ref_, verbose);
            }
        }
        if porcelain && push_ret == 0 {
            stdio::puts("Done");
        } else if !quiet && ret == 0 && !transport_refs_pushed(&remote_refs) {
            // stable plumbing output; do not modify or localize
            eprintf!("Everything up-to-date\n");
        }
        (ret, reject_reasons)
    }

    /// Pushes the submodules, or checks that they have been pushed.
    fn push_submodules(&self, r: &'static Repository, remote_refs: &[RefPtr], rs: &Refspec, flags: u32) {
        let push = flags & (TRANSPORT_RECURSE_SUBMODULES_ON_DEMAND | TRANSPORT_RECURSE_SUBMODULES_ONLY) != 0;
        let pretend = flags & TRANSPORT_PUSH_DRY_RUN != 0;
        let check = flags & TRANSPORT_RECURSE_SUBMODULES_CHECK != 0 || push && !pretend;
        if !(push || check) || the_repository().is_bare() {
            return;
        }
        let new_commits = || {
            let mut commits = OidArray::default();
            remote_refs
                .iter()
                .map(|r| r.new_oid.get())
                .filter(|oid| !oid.is_null())
                .for_each(|oid| commits.append(oid));
            commits
        };
        let name: &[u8] = self.remote.name;
        if push {
            trace2::region_enter("transport_push", "push_submodules", Some(r));
            let configured = self.remote.origin.get() != RemoteOrigin::Unconfigured;
            let options: Vec<Vec<u8>> =
                self.push_options.iter().flat_map(StringList::strings).map(<[u8]>::to_vec).collect();
            let remote = PushRemote { name, configured };
            let pushed = push_unpushed_submodules(r, &mut new_commits(), &remote, rs, &options, pretend);
            trace2::region_leave("transport_push", "push_submodules", Some(r));
            if !pushed {
                die!("failed to push all needed submodules");
            }
        }
        if check {
            trace2::region_enter("transport_push", "check_submodules", Some(r));
            let needs_pushing = find_unpushed_submodules(r, &mut new_commits(), name);
            trace2::region_leave("transport_push", "check_submodules", Some(r));
            if !needs_pushing.is_empty() {
                die_with_unpushed_submodules(&needs_pushing);
            }
        }
    }

    fn run_pre_push_hook(&self, remote_refs: &[RefPtr]) -> i32 {
        let feed = |r: &RefPtr, hook_stdin_fd: i32| {
            // skip refs which won't be pushed
            if let RefStatus::RejectNonFastForward
            | RefStatus::RejectRemoteUpdated
            | RefStatus::RejectStale
            | RefStatus::UpToDate = r.status.get()
            {
                return 0;
            }
            let Some(peer) = r.peer() else { return 0 };
            let line = xstrfmt!("{} {} {} {}\n", b(&peer.name), r.new_oid.get(), b(&r.name), r.old_oid.get());
            // We do not mind if a hook does not read all refs.
            if write_in_full(hook_stdin_fd, &line) || errno() == libc::EPIPE { 0 } else { -1 }
        };
        let feed_all = || -> FeedPipe<'_> {
            let mut refs = remote_refs.iter();
            Box::new(move |fd| refs.next().map_or(1, |r| feed(r, fd)))
        };
        let opt = RunHooksOpt {
            args: vec![self.remote.name.to_vec(), self.url.clone()],
            feed_pipe: Some(Box::new(feed_all)),
            // pre-push hooks keep stdout and stderr separate by default for backwards
            // compatibility. When the user opts into parallel execution via
            // hook.jobs > 1 or -j, the hook machinery will turn this on so that
            // run-command can de-interleave the outputs.
            stdout_to_stderr: false,
            ..Default::default()
        };
        run_hooks_opt(Some(the_repository()), "pre-push", opt)
    }

    fn set_upstreams(&self, refs: &[RefPtr], pretend: bool) {
        for ref_ in refs {
            // Check suitability for tracking. Must be successful / already
            // up-to-date ref create/modify (not delete).
            if !matches!(ref_.status.get(), RefStatus::Ok | RefStatus::UpToDate) || ref_.new_oid.get().is_null() {
                continue;
            }
            let Some(peer) = ref_.peer() else { continue };

            // Follow symbolic refs (mainly for HEAD).
            let resolved = get_main_ref_store(the_repository()).resolve_ref_unsafe(&peer.name, RESOLVE_REF_READING);
            let localname = match resolved {
                Ok(r) if r.flags & REF_ISSYMREF != 0 && r.name.starts_with(b"refs/heads/") => r.name,
                _ => peer.name.clone(),
            };

            // Both source and destination must be local branches.
            let Some(local) = localname.strip_prefix(b"refs/heads/") else { continue };
            let Some(remote) = ref_.name.strip_prefix(b"refs/heads/") else { continue };
            let origin: &[u8] = self.remote.name;
            if !pretend {
                let flag = if self.verbose < 0 { 0 } else { BRANCH_CONFIG_VERBOSE };
                install_branch_config(flag, local, Some(origin), &ref_.name);
            } else if self.verbose >= 0 {
                printf!(_("Would set upstream of '{}' to '{}' of '{}'\n"), b(local), b(remote), b(origin));
            }
        }
    }

    /// `transport_connect()`: the descriptors to read from and to write to.
    pub fn connect(&mut self, service: GitConnectService, exec: &[u8]) -> [i32; 2] {
        match &mut self.kind {
            TransportKind::Helper(_) => self.connect_helper(service, exec),
            TransportKind::Git(data) if !data.taken_over => {
                if let Some((conn, fd)) = git_connect(&self.url, service, exec, 0) {
                    data.conn = Some(conn);
                    data.fd = fd;
                }
                data.fd
            }
            _ => die!("operation not supported by protocol"),
        }
    }

    /// `transport_unlock_pack()`: unlocks all packfiles locked by the transport.
    pub fn unlock_pack(&mut self) {
        self.pack_lockfiles.names().for_each(|name| _ = unlink_or_warn(name));
        self.pack_lockfiles = PackLockfiles::default();
    }

    /// `transport_disconnect()`
    pub fn disconnect(mut self) -> i32 {
        match &mut self.kind {
            TransportKind::Helper(_) => return self.disconnect_helper(),
            TransportKind::Bundle(data) => {
                if let Some(fd) = data.fd {
                    close(fd);
                }
            }
            TransportKind::Git(data) => {
                if data.conn.is_some() {
                    if data.finished_handshake && !self.stateless_rpc {
                        packet_flush(data.fd[1]);
                    }
                    self.close_connection();
                }
            }
        }
        0
    }
}

fn stderr_is_tty() -> bool {
    // SAFETY: isatty only inspects the descriptor.
    unsafe { libc::isatty(2) == 1 }
}

fn trace_server_sid(server_sid: Option<Vec<u8>>) {
    if let Some(sid) = server_sid {
        trace2::data_string("transfer", None, "server-sid", sid);
    }
}

fn die_with_unpushed_submodules(needs_pushing: &StringList) -> ! {
    eprintf!(_("The following submodule paths contain changes that can\nnot be found on any remote:\n"));
    for path in needs_pushing.strings() {
        eprintf!("  {}\n", b(path));
    }
    eprintf!(_("\nPlease try\n\n\
         \tgit push --recurse-submodules=on-demand\n\n\
         or cd to the path and use\n\n\
         \tgit push\n\n\
         to push them to a remote.\n\n"));
    die!("Aborting.");
}

fn update_one_tracking_ref(remote: RemoteRef, refname: &[u8], new_oid: &ObjectId, deletion: bool, verbose: bool) {
    let mut rs = RefspecItem { src: Some(refname.to_vec()), ..Default::default() };
    if !remote.find_tracking(&mut rs) {
        return;
    }
    let dst = rs.dst.unwrap_or_default();
    if verbose {
        eprintf!("updating local tracking ref '{}'\n", b(&dst));
    }
    let refs = get_main_ref_store(the_repository());
    if deletion {
        refs.delete_ref(None, &dst, None, 0);
    } else {
        refs.update_ref(Some(b"update by push"), &dst, new_oid, None, 0, ActionOnErr::Msg);
    }
}

pub fn transport_update_tracking_ref(remote: RemoteRef, ref_: &Ref, verbose: bool) {
    if !matches!(ref_.status.get(), RefStatus::Ok | RefStatus::UpToDate) {
        return;
    }
    let reports = ref_.report.borrow();
    if reports.is_empty() {
        update_one_tracking_ref(remote, &ref_.name, &ref_.new_oid.get(), ref_.deletion.get(), verbose);
    }
    for report in reports.iter() {
        let refname = report.ref_name.as_ref().unwrap_or(&ref_.name);
        let new_oid = report.new_oid.unwrap_or(ref_.new_oid.get());
        update_one_tracking_ref(remote, refname, &new_oid, new_oid.is_null(), verbose);
    }
}

/// Common method used by transport_helper.rs and send_pack.rs.
pub fn reject_atomic_push(remote_refs: &[RefPtr], mirror_mode: bool) {
    // Mark other refs as failed
    for ref_ in remote_refs.iter().filter(|ref_| mirror_mode || ref_.peer().is_some()) {
        if let RefStatus::None | RefStatus::Ok | RefStatus::ExpectingReport = ref_.status.get() {
            ref_.status.set(RefStatus::AtomicPushFailed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anonymized_urls() {
        for (url, expect) in [
            ("https://user:pass@host/path", "https://host/path"),
            ("https://host/a@b", "https://host/a@b"),
            ("me@there:/path/name", "there:/path/name"),
            ("me@there", "me@there"),
            ("h_x://me@there/", "h_x://me@there/"),
            ("/local/a@b:c", "/local/a@b:c"),
            ("ssh://me@host", "ssh://host"),
        ] {
            assert_eq!(b(&transport_anonymize_url(url.as_bytes())).to_string(), expect, "{url}");
        }
    }

    #[test]
    fn git_options() {
        let mut options = GitTransportOptions::default();
        assert!(set_git_option(&mut options, TRANS_OPT_DEPTH, Some(b"0x10")));
        assert_eq!(options.depth, 16);
        assert!(set_git_option(&mut options, TRANS_OPT_DEPTH, None));
        assert_eq!(options.depth, 0);
        assert!(set_git_option(&mut options, TRANS_OPT_THIN, Some(b"yes")));
        assert!(options.thin);
        assert!(!set_git_option(&mut options, "servpath", Some(b"x")));
    }
}
