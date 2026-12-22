//! Remotes that promise to have the objects which are missing in a partial
//! clone. Ported from promisor-remote.c.

use crate::config::{config_error_nonbool, git_config_bool, git_config_string, git_die_config, parse_config_key};
use crate::config::{repo_config, repo_config_set_gently};
use crate::ctype::{isalnum, iscntrl};
use crate::hash::ObjectId;
use crate::odb::OBJECT_INFO_SKIP_FETCH_OBJECT;
use crate::packfile::is_promisor_object;
use crate::parse::{git_env_bool, git_env_ulong};
use crate::refs::{REFNAME_ALLOW_ONELEVEL, check_refname_format};
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, finish_command, prepare_other_repo_env, start_command};
use crate::stdio::Stream;
use crate::strbuf::{addstr_urlencode, trim_trailing_dir_sep};
use crate::string_list::{STRING_LIST_SPLIT_NONEMPTY, STRING_LIST_SPLIT_TRIM, StringList};
use crate::trace2;
use crate::url::url_percent_decode;
use crate::urlmatch::{UrlInfo, url_normalize, url_normalize_pattern};
use crate::usage::b;
use crate::wildmatch::wildmatch;
use std::cell::{Cell, OnceCell, RefCell};
use std::cmp::Ordering;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Information in its fields come from remote.XXX config entries or
/// from extensions.partialclone, except for `accepted` which comes
/// from protocol v2 capabilities exchange.
#[derive(Debug, Default)]
pub struct PromisorRemote {
    pub name: Vec<u8>,
    pub partial_clone_filter: RefCell<Option<Vec<u8>>>,
    pub advertised_filter: RefCell<Option<Vec<u8>>>,
    pub accepted: Cell<bool>,
}

/// The promisor remotes of a repository, once they have been read.
pub(crate) type PromisorRemoteConfig = RefCell<Option<Rc<[Rc<PromisorRemote>]>>>;

/// `LAZY_FETCH_DEPTH_ENVIRONMENT`
const LAZY_FETCH_DEPTH_ENVIRONMENT: &str = "GIT_INTERNAL_LAZY_FETCH_DEPTH";

/// Returns whether the fetch succeeded.
fn fetch_objects(repo: &'static Repository, remote_name: &[u8], oids: &[ObjectId], depth: i32) -> bool {
    let mut child = ChildProcess { git_cmd: true, in_: -1, ..Default::default() };
    if !repo.is_the_repository() {
        prepare_other_repo_env(&mut child.env, repo.git_dir());
    }
    child.args(["-c", "fetch.negotiationAlgorithm=noop", "fetch"]);
    child.arg(remote_name);
    child.args(["--no-tags", "--no-write-fetch-head", "--recurse-submodules=no", "--filter=blob:none", "--stdin"]);
    if repo.config_get_bool("promisor.quiet") == Some(true) {
        child.arg("--quiet");
    }
    child.env(format!("{LAZY_FETCH_DEPTH_ENVIRONMENT}={}", depth + 1));
    if start_command(&mut child) != 0 {
        die!("promisor-remote: unable to fork off fetch subprocess");
    }
    let mut child_in = Stream::from_fd(child.in_);

    trace2::data_intmax("promisor", Some(repo), "fetch_count", oids.len() as i64);

    for oid in oids {
        child_in.write(format!("{oid}\n").as_bytes());
        if child_in.error() {
            die_errno!("promisor-remote: could not write to fetch subprocess");
        }
    }
    if !child_in.close() {
        die_errno!("promisor-remote: could not close stdin to fetch subprocess");
    }
    finish_command(&mut child) == 0
}

fn promisor_remote_new(remotes: &mut Vec<Rc<PromisorRemote>>, remote_name: &[u8]) -> Option<Rc<PromisorRemote>> {
    if remote_name.starts_with(b"/") {
        warning!("promisor remote name cannot begin with '/': {}", b(remote_name));
        return None;
    }
    let r = Rc::new(PromisorRemote { name: remote_name.to_vec(), ..Default::default() });
    remotes.push(r.clone());
    Some(r)
}

fn promisor_remote_config(remotes: &mut Vec<Rc<PromisorRemote>>, var: &[u8], value: Option<&[u8]>) -> i32 {
    // A name that is missing is treated like an empty one.
    let Some((name, subkey)) = parse_config_key(var, b"remote") else { return 0 };
    let name = name.unwrap_or_default();
    let lookup = |remotes: &[Rc<PromisorRemote>]| remotes.iter().find(|r| r.name == name).cloned();
    match subkey {
        b"promisor" => {
            if git_config_bool(var, value) && lookup(remotes).is_none() {
                promisor_remote_new(remotes, name);
            }
            0
        }
        b"partialclonefilter" => match lookup(remotes).or_else(|| promisor_remote_new(remotes, name)) {
            Some(r) => {
                let mut filter = None;
                let ret = git_config_string(&mut filter, var, value);
                *r.partial_clone_filter.borrow_mut() = filter;
                ret
            }
            None => 0,
        },
        _ => 0,
    }
}

/// `promisor_remote_init()`: the remotes in the order in which to try them.
fn promisor_remotes(r: &'static Repository) -> Rc<[Rc<PromisorRemote>]> {
    if let Some(remotes) = &*r.promisor_remote_config.borrow() {
        return remotes.clone();
    }
    let mut remotes: Vec<Rc<PromisorRemote>> = Vec::new();
    repo_config(Some(r), &mut |var, value, _| promisor_remote_config(&mut remotes, var, value));
    if let Some(name) = r.repository_format_partial_clone.get() {
        // It is tried last.
        match remotes.iter().position(|remote| remote.name == name) {
            Some(i) => remotes[i..].rotate_left(1),
            None => _ = promisor_remote_new(&mut remotes, name),
        }
    }
    let remotes: Rc<[Rc<PromisorRemote>]> = remotes.into();
    *r.promisor_remote_config.borrow_mut() = Some(remotes.clone());
    remotes
}

pub fn repo_promisor_remote_reinit(r: &'static Repository) {
    *r.promisor_remote_config.borrow_mut() = None;
    promisor_remotes(r);
}

/// Finds the remote of the given name, or the first one.
pub fn repo_promisor_remote_find(r: &'static Repository, remote_name: Option<&[u8]>) -> Option<Rc<PromisorRemote>> {
    promisor_remotes(r).iter().find(|remote| remote_name.is_none_or(|name| remote.name == name)).cloned()
}

pub fn repo_has_promisor_remote(r: &'static Repository) -> bool {
    !promisor_remotes(r).is_empty()
}

/// Has any promisor remote been accepted by the client?
pub fn repo_has_accepted_promisor_remote(r: &'static Repository) -> bool {
    promisor_remotes(r).iter().any(|p| p.accepted.get())
}

/// Fetch the remaining objects from the known promisor remotes. If
/// `accepted_only` is true, ignore promisor remotes with their `accepted`
/// member unset, and otherwise those which have it set.
///
/// When a fetch from a remote fails, the objects that are still
/// missing are computed, and `remaining` is updated accordingly before trying
/// the next remote.
///
/// Return whether all the requested objects have been fetched.
fn try_promisor_remotes(
    repo: &'static Repository,
    remaining: &mut Vec<ObjectId>,
    depth: i32,
    accepted_only: bool,
) -> bool {
    for r in promisor_remotes(repo).iter() {
        if accepted_only != r.accepted.get() {
            continue;
        }
        if !fetch_objects(repo, &r.name, remaining, depth) {
            if remaining.len() == 1 {
                continue;
            }
            remaining.retain(|oid| repo.objects().read_object_info(oid, None, OBJECT_INFO_SKIP_FETCH_OBJECT).is_err());
            if !remaining.is_empty() {
                continue;
            }
        }
        return true;
    }
    false
}

const MAX_LAZY_FETCH_DEPTH: i32 = 5;

/// Lazily fetch the objects from the promisor remotes, trying the accepted ones
/// first. See [`try_promisor_remotes`].
fn lazy_fetch_objects(repo: &'static Repository, remaining: &mut Vec<ObjectId>) -> bool {
    let depth = git_env_ulong(LAZY_FETCH_DEPTH_ENVIRONMENT, 0) as i32;
    if git_env_bool("GIT_NO_LAZY_FETCH", false) {
        static WARNING_SHOWN: AtomicBool = AtomicBool::new(false);
        if !WARNING_SHOWN.swap(true, Relaxed) {
            warning!("lazy fetching disabled; some objects may not be available");
        }
        return false;
    }
    if depth >= MAX_LAZY_FETCH_DEPTH {
        static WARNING_SHOWN: AtomicBool = AtomicBool::new(false);
        if !WARNING_SHOWN.swap(true, Relaxed) {
            warning!(
                "too many nested lazy fetches ({}); is a promisor remote pointing at the repository itself?",
                depth
            );
        }
        return false;
    }
    // Try accepted remotes first (those the server told us to use)
    try_promisor_remotes(repo, remaining, depth, true) || try_promisor_remotes(repo, remaining, depth, false)
}

/// Fetches all requested objects from all promisor remotes, trying them one at
/// a time until all objects are fetched.
///
/// Callers are responsible for filtering out OIDs that are already present
/// locally before calling this function: every supplied OID is sent in the
/// fetch request, even if the object already exists in the local object
/// store. (Only after a fetch failure does this function fall back to
/// stripping already-present OIDs from the list before trying the next
/// configured promisor remote.) Callers should also deduplicate the OIDs.
///
/// To test for local presence without triggering a lazy fetch (which would
/// defeat the purpose of batching), use `has_object(.., 0)` or
/// `read_object_info()` with `OBJECT_INFO_FOR_PREFETCH`.
pub fn promisor_remote_get_direct(repo: &'static Repository, oids: &[ObjectId]) {
    if oids.is_empty() {
        return;
    }
    let mut remaining = oids.to_vec();
    if !lazy_fetch_objects(repo, &mut remaining)
        && let Some(oid) = remaining.iter().find(|oid| is_promisor_object(repo, oid))
    {
        die!("could not fetch {} from promisor remote", oid);
    }
}

fn allow_unsanitized(ch: u8) -> bool {
    !matches!(ch, b',' | b';' | b'%') && ch > 32 && ch < 127
}

/// All the fields used in "promisor-remote" protocol capability,
/// including the mandatory "name" and "url" ones.
const PROMISOR_FIELD_NAME: &str = "name";
const PROMISOR_FIELD_URL: &str = "url";
/// Filter used for partial clone
const PROMISOR_FIELD_FILTER: &str = "partialCloneFilter";
/// Authentication token for the remote
const PROMISOR_FIELD_TOKEN: &str = "token";

/// Optional fields that can be used in the
/// "promisor-remote" protocol capability (others must be
/// ignored). Each field should correspond to a configurable property
/// of a remote that can be relevant for the client.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Filter,
    Token,
}

impl Field {
    fn by_name(name: &[u8]) -> Option<Field> {
        if name.eq_ignore_ascii_case(PROMISOR_FIELD_FILTER.as_bytes()) {
            Some(Field::Filter)
        } else if name.eq_ignore_ascii_case(PROMISOR_FIELD_TOKEN.as_bytes()) {
            Some(Field::Token)
        } else {
            None
        }
    }
}

fn strcasecmp(a: &[u8], b: &[u8]) -> Ordering {
    a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase())
}

/// The names of optional fields in the value of `config_key`.
fn fields_from_config(config_key: &str) -> Rc<StringList> {
    let mut fields_list = StringList::with_cmp(strcasecmp);
    if let Some(fields) = the_repository().config_get_string(config_key).filter(|f| !f.is_empty()) {
        fields_list.split_f(&fields, b",", None, STRING_LIST_SPLIT_TRIM | STRING_LIST_SPLIT_NONEMPTY);
        fields_list.filter(|item| {
            let known = Field::by_name(&item.string).is_some();
            if !known {
                warning!("unsupported field '{}' in '{}' config", b(&item.string), config_key);
            }
            known
        });
    }
    Rc::new(fields_list)
}

/// Defines functions that read a list of fields once.
macro_rules! field_lists {
    ($($name:ident $key:literal)*) => { $(
        fn $name() -> Rc<StringList> {
            thread_local! { static LIST: OnceCell<Rc<StringList>> = const { OnceCell::new() } }
            LIST.with(|list| list.get_or_init(|| fields_from_config($key)).clone())
        }
    )* };
}
field_lists! {
    fields_sent "promisor.sendFields"
    fields_checked "promisor.checkFields"
    fields_stored "promisor.storeFields"
}

/// Struct for promisor remotes involved in the "promisor-remote"
/// protocol capability.
///
/// Except for `name` and `local_name`, each <member> in this struct
/// and its <value> should correspond (either on the client side or on
/// the server side) to a "remote.<name>.<member>" config variable set
/// to <value> where "<name>" is a promisor remote name.
#[derive(Clone, Debug, Default)]
struct PromisorInfo {
    /// name the server advertised
    name: Vec<u8>,
    /// name used locally (may be auto-generated)
    local_name: Option<Vec<u8>>,
    url: Vec<u8>,
    filter: Option<Vec<u8>>,
    token: Option<Vec<u8>>,
}

impl PromisorInfo {
    fn local_name(&self) -> &[u8] {
        self.local_name.as_ref().unwrap_or(&self.name)
    }

    fn field(&self, field: Field) -> Option<&[u8]> {
        match field {
            Field::Filter => self.filter.as_deref(),
            Field::Token => self.token.as_deref(),
        }
    }
}

/// `remote.<name>.<field>`; dies if it has no value.
fn remote_config(repo: &'static Repository, name: &[u8], field: &[u8]) -> Option<Vec<u8>> {
    let key = [b"remote.", name, b".", field].concat();
    let value = repo.config().get_last(&key)?.value.clone();
    if value.is_none() {
        config_error_nonbool(&key);
        git_die_config(repo, &key, None);
    }
    value
}

/// Promisor remote information from the config. Except `name` and `url`, only
/// members specified by `field_names` are set.
fn promisor_config_info_list(repo: &'static Repository, field_names: &StringList) -> StringList<PromisorInfo> {
    let mut list = StringList::new();
    for r in promisor_remotes(repo).iter() {
        let config = |field: &[u8]| remote_config(the_repository(), &r.name, field).filter(|v| !v.is_empty());
        // Only add remotes with a non empty URL
        let Some(url) = config(b"url") else { continue };
        let mut info = PromisorInfo { name: r.name.clone(), url, ..Default::default() };
        for field in field_names.strings() {
            match Field::by_name(field) {
                Some(Field::Filter) => info.filter = config(field).or(info.filter),
                Some(Field::Token) => info.token = config(field).or(info.token),
                None => BUG!("invalid field '{}'", b(field)),
            }
        }
        list.append(r.name.as_slice()).util = Some(info);
    }
    list
}

/// Prepare a "promisor-remote" advertisement by a server.
/// Check the value of "promisor.advertise" and maybe the configured
/// promisor remotes, if any, to prepare information to send in an
/// advertisement.
/// Return value is None if no promisor remote advertisement should be
/// made. Otherwise it contains the names and urls of the advertised
/// promisor remotes separated by ';'. See gitprotocol-v2(5).
pub fn promisor_remote_info(repo: &'static Repository) -> Option<Vec<u8>> {
    if the_repository().config_get_bool("promisor.advertise") != Some(true) {
        return None;
    }
    let config_info = promisor_config_info_list(repo, &fields_sent());
    if config_info.is_empty() {
        return None;
    }
    let mut sb = Vec::new();
    for p in config_info.iter().filter_map(|item| item.util.as_ref()) {
        if !sb.is_empty() {
            sb.push(b';');
        }
        addf!(sb, "{}=", PROMISOR_FIELD_NAME);
        addstr_urlencode(&mut sb, &p.name, allow_unsanitized);
        for (field, value) in [
            (PROMISOR_FIELD_URL, Some(&p.url)),
            (PROMISOR_FIELD_FILTER, p.filter.as_ref()),
            (PROMISOR_FIELD_TOKEN, p.token.as_ref()),
        ] {
            if let Some(value) = value {
                addf!(sb, ",{}=", field);
                addstr_urlencode(&mut sb, value, allow_unsanitized);
            }
        }
    }
    Some(sb)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AcceptPromisor {
    None,
    KnownUrl,
    KnownName,
    All,
}

/// Check that the advertised fields match the local configuration.
///
/// When `config_entry` is None ([`AcceptPromisor::All`] mode), every checked
/// field must match at least one remote in `config_info`.
///
/// When `config_entry` is a specific remote's config, the
/// checked fields are compared against that single remote only.
fn all_fields_match(
    advertised: &PromisorInfo,
    config_info: &StringList<PromisorInfo>,
    config_entry: Option<&PromisorInfo>,
) -> bool {
    fields_checked().strings().filter_map(Field::by_name).all(|field| {
        let Some(value) = advertised.field(field) else { return false };
        match config_entry {
            Some(p) => p.field(field) == Some(value),
            None => config_info.iter().filter_map(|item| item.util.as_ref()).any(|p| p.field(field) == Some(value)),
        }
    })
}

fn has_control_char(s: &[u8]) -> bool {
    s.iter().any(|&c| iscntrl(c))
}

struct AllowedUrl {
    remote_name: Option<Vec<u8>>,
    pattern_info: UrlInfo,
}

/// `valid_remote_name()` of remote.c: whether
/// "refs/heads/test:refs/remotes/<name>/test" is a refspec for fetching.
/// Neither a ':' nor a '*' that only one side has is valid in one.
fn valid_remote_name(name: &[u8]) -> bool {
    !name.contains(&b'*') && check_refname_format(&[b"refs/remotes/", name, b"/test"].concat(), REFNAME_ALLOW_ONELEVEL)
}

fn valid_accept_url(url: &[u8]) -> Option<AllowedUrl> {
    let (remote_name, pattern) = match url.iter().position(|&c| c == b'=') {
        Some(eq) => (Some(&url[..eq]), &url[eq + 1..]),
        None => (None, url),
    };
    if let Some(name) = remote_name.filter(|name| !valid_remote_name(name)) {
        warning!(
            "invalid remote name '{}' before '=' sign in '{}' from promisor.acceptFromServerUrl config",
            b(name),
            b(url)
        );
        return None;
    }
    if !has_control_char(pattern)
        && let Ok(pattern_info) = url_normalize_pattern(pattern)
    {
        return Some(AllowedUrl { remote_name: remote_name.map(<[u8]>::to_vec), pattern_info });
    }
    warning!("invalid url pattern '{}' in '{}' from promisor.acceptFromServerUrl config", b(pattern), b(url));
    None
}

fn load_accept_from_server_url(repo: &'static Repository) -> Vec<AllowedUrl> {
    let urls = repo.config_get_string_multi("promisor.acceptfromserverurl").ok().flatten().unwrap_or_default();
    urls.iter().filter_map(|url| valid_accept_url(url)).collect()
}

fn match_one_url(pi: &UrlInfo, ui: &UrlInfo) -> bool {
    // Schemes must match exactly. They are case-folded by
    // url_normalize(), so comparing bytes suffices.
    //
    // Ports must match exactly. url_normalize() strips default
    // ports (like 443 for https), so length and content
    // comparisons are sufficient.
    //
    // Match host and path separately to prevent a '*' in the host
    // portion of the pattern from matching across the '/'
    // boundary into the path.
    pi.url[..pi.scheme_len] == ui.url[..ui.scheme_len]
        && pi.port() == ui.port()
        && wildmatch(pi.host(), ui.host(), 0)
        && wildmatch(pi.path(), ui.path(), 0)
}

fn url_matches_accept_list<'a>(accept_urls: &'a [AllowedUrl], url: &[u8]) -> Option<&'a AllowedUrl> {
    let url_info = url_normalize(url).ok()?;
    accept_urls.iter().find(|allowed| match_one_url(&allowed.pattern_info, &url_info))
}

/// Sanitize the buffer to make it a valid remote name coming from the
/// server by:
///
/// - replacing any non alphanumeric character with a '-'
/// - stripping any leading '-',
/// - condensing multiple '-' into one,
/// - prepending "promisor-auto-",
/// - validating the result.
fn sanitize_remote_name(buf: &[u8], url: &[u8]) -> Option<Vec<u8>> {
    let mut words = buf.split(|&c| !isalnum(c)).filter(|word| !word.is_empty()).peekable();
    if words.peek().is_none() {
        warning!("couldn't generate a valid remote name from advertised url '{}', ignoring this remote", b(url));
        return None;
    }
    let mut name = b"promisor-auto".to_vec();
    for word in words {
        name.push(b'-');
        name.extend_from_slice(word);
    }
    if !valid_remote_name(&name) {
        warning!(
            "generated remote name '{}' from advertised url '{}' is invalid, ignoring this remote",
            b(&name),
            b(url)
        );
        return None;
    }
    Some(name)
}

fn promisor_remote_name_from_url(url: &[u8]) -> Option<Vec<u8>> {
    let Ok(info) = url_normalize(url) else {
        warning!("couldn't normalize advertised url '{}', ignoring this remote", b(url));
        return None;
    };
    let mut path = info.path().to_vec();
    trim_trailing_dir_sep(&mut path);
    let path = path.strip_suffix(b".git").unwrap_or(&path);
    sanitize_remote_name(&[info.host(), info.port(), path].join(&b'-'), url)
}

fn set_remote_config(repo: &'static Repository, name: &[u8], field: &str, value: &[u8]) {
    let key = [b"remote.", name, b".", field.as_bytes()].concat();
    repo_config_set_gently(repo, &key, Some(value));
}

fn configure_auto_promisor_remote(
    repo: &'static Repository,
    name: &[u8],
    url: &[u8],
    advertised_as: &[u8],
    reuse: bool,
) {
    if !reuse {
        eprintf!("Auto-creating promisor remote '{}' for URL '{}'\n", b(name), b(url));
        set_remote_config(repo, name, "url", url);
    }
    // NB: when reusing, this promotes an existing non-promisor remote
    set_remote_config(repo, name, "promisor", b"true");
    set_remote_config(repo, name, "advertisedAs", advertised_as);
}

const MAX_REMOTES_WITH_SIMILAR_NAMES: usize = 20;

/// Return the allocated local name, or None on failure
fn handle_matching_allowed_url(
    repo: &'static Repository,
    allowed_name: Option<&[u8]>,
    remote_url: &[u8],
    remote_name: &[u8],
) -> Option<Vec<u8>> {
    let basename = match allowed_name {
        Some(name) => name.to_vec(),
        None => promisor_remote_name_from_url(remote_url)?,
    };
    for i in 0..MAX_REMOTES_WITH_SIMILAR_NAMES {
        let name = if i == 0 { basename.clone() } else { xstrfmt!("{}-{}", b(&basename), i) };
        let reuse = match remote_config(repo, &name, b"url") {
            None => false,                                    // Free to use
            Some(existing) if existing == remote_url => true, // Same URL, so safe to reuse
            Some(_) => continue,
        };
        configure_auto_promisor_remote(repo, &name, remote_url, remote_name, reuse);
        return Some(name);
    }
    warning!("too many remotes accepted with name like '{}-X', ignoring this remote", b(&basename));
    None
}

fn should_accept_new_remote_url(
    repo: &'static Repository,
    accept_urls: &[AllowedUrl],
    advertised: &mut PromisorInfo,
) -> bool {
    let name = url_matches_accept_list(accept_urls, &advertised.url).and_then(|allowed| {
        handle_matching_allowed_url(repo, allowed.remote_name.as_deref(), &advertised.url, &advertised.name)
    });
    let accepted = name.is_some();
    advertised.local_name = name.or(advertised.local_name.take());
    accepted
}

fn should_accept_remote(
    repo: &'static Repository,
    accept: AcceptPromisor,
    advertised: &mut PromisorInfo,
    accept_urls: &[AllowedUrl],
    config_info: &StringList<PromisorInfo>,
    reload_config: &mut bool,
) -> bool {
    // Get config info for that promisor remote
    let Some(p) = config_info.lookup(&advertised.name).and_then(|item| item.util.as_ref()) else {
        // We don't know about that remote
        if should_accept_new_remote_url(repo, accept_urls, advertised) {
            *reload_config = true;
            return true;
        }
        return accept == AcceptPromisor::All && all_fields_match(advertised, config_info, None);
    };
    let same_url = p.url == advertised.url;

    // Known remote in the allowlist?
    if same_url && url_matches_accept_list(accept_urls, &advertised.url).is_some() {
        return all_fields_match(advertised, config_info, Some(p));
    }
    match accept {
        AcceptPromisor::All => return all_fields_match(advertised, config_info, None),
        AcceptPromisor::KnownName => return all_fields_match(advertised, config_info, Some(p)),
        AcceptPromisor::KnownUrl | AcceptPromisor::None => {}
    }
    if !same_url {
        warning!(
            "known remote named '{}' but with URL '{}' instead of '{}', ignoring this remote",
            b(&advertised.name),
            b(&p.url),
            b(&advertised.url)
        );
        return false;
    }
    accept == AcceptPromisor::KnownUrl && all_fields_match(advertised, config_info, Some(p))
}

/// `url_percent_decode()`; upstream's strings end at a decoded NUL.
fn percent_decode(value: &[u8]) -> Vec<u8> {
    let mut value = url_percent_decode(value);
    value.truncate(value.iter().position(|&c| c == 0).unwrap_or(value.len()));
    value
}

fn parse_one_advertised_remote(remote_info: &[u8]) -> Option<PromisorInfo> {
    let mut info = PromisorInfo::default();
    for elem in remote_info.split(|&c| c == b',') {
        let Some(eq) = elem.iter().position(|&c| c == b'=') else {
            warning!("invalid element '{}' from remote info", b(elem));
            continue;
        };
        let value = || percent_decode(&elem[eq + 1..]);
        match std::str::from_utf8(&elem[..eq]) {
            Ok(PROMISOR_FIELD_NAME) => info.name = value(),
            Ok(PROMISOR_FIELD_URL) => info.url = value(),
            Ok(PROMISOR_FIELD_FILTER) => info.filter = Some(value()),
            Ok(PROMISOR_FIELD_TOKEN) => info.token = Some(value()),
            _ => {}
        }
    }
    if info.name.is_empty() || info.url.is_empty() {
        warning!(
            "server advertised a promisor remote without a name or URL: '{}', ignoring this remote",
            b(remote_info)
        );
        return None;
    }
    Some(info)
}

fn store_one_field(
    repo: &'static Repository,
    remote_name: &[u8],
    field_name: &str,
    field_key: &str,
    advertised: &[u8],
    current: Option<&[u8]>,
) -> bool {
    if current == Some(advertised) {
        return false;
    }
    eprintf!(
        "Storing new {} from server for remote '{}'.\n    '{}' -> '{}'\n",
        field_name,
        b(remote_name),
        b(current.unwrap_or_default()),
        b(advertised)
    );
    set_remote_config(repo, remote_name, field_key, advertised);
    true
}

/// `struct list_objects_filter_options`
#[derive(Default)]
struct ListObjectsFilterOptions;

impl ListObjectsFilterOptions {
    /// `gently_parse_list_objects_filter()` of list-objects-filter-options.c
    fn gently_parse(&mut self, arg: &[u8]) -> Result<(), Vec<u8>> {
        die!("not ported: parsing the object filter '{}'", b(arg))
    }

    /// `expand_list_objects_filter_spec()`; `None` without any filter.
    fn expand_spec(&self) -> Option<Vec<u8>> {
        None
    }
}

/// Check that a filter is valid by parsing it
fn valid_filter(filter: &[u8], remote_name: &[u8]) -> bool {
    let res = ListObjectsFilterOptions.gently_parse(filter);
    if let Err(err) = &res {
        warning!("invalid filter '{}' for remote '{}' will not be stored: {}", b(filter), b(remote_name), b(err));
    }
    res.is_ok()
}

fn valid_token(token: &[u8], remote_name: &[u8]) -> bool {
    if has_control_char(token) {
        warning!("invalid token '{}' for remote '{}' will not be stored", b(token), b(remote_name));
        return false;
    }
    true
}

struct StoreInfo {
    repo: &'static Repository,
    config_info: StringList<PromisorInfo>,
    store_filter: bool,
    store_token: bool,
}

impl StoreInfo {
    fn new(repo: &'static Repository) -> StoreInfo {
        let fields_to_store = fields_stored();
        let mut config_info = promisor_config_info_list(repo, &fields_to_store);
        config_info.sort();
        StoreInfo {
            repo,
            config_info,
            store_filter: fields_to_store.has_string(PROMISOR_FIELD_FILTER.as_bytes()),
            store_token: fields_to_store.has_string(PROMISOR_FIELD_TOKEN.as_bytes()),
        }
    }

    /// `promisor_store_advertised_fields()`: returns whether to reload the
    /// configuration.
    fn store_advertised_fields(&self, advertised: &PromisorInfo) -> bool {
        // Get existing config info for the advertised promisor
        // remote. This ensures the remote is already configured on
        // the client side.
        let remote_name = advertised.local_name();
        let Some(p) = self.config_info.lookup(remote_name).and_then(|item| item.util.as_ref()) else { return false };
        let mut reload_config = false;
        if self.store_filter
            && let Some(filter) = advertised.filter.as_deref().filter(|filter| valid_filter(filter, remote_name))
        {
            let key = PROMISOR_FIELD_FILTER;
            reload_config |= store_one_field(self.repo, remote_name, "filter", key, filter, p.filter.as_deref());
        }
        if self.store_token
            && let Some(token) = advertised.token.as_deref().filter(|token| valid_token(token, remote_name))
        {
            let key = PROMISOR_FIELD_TOKEN;
            reload_config |= store_one_field(self.repo, remote_name, "token", key, token, p.token.as_deref());
        }
        reload_config
    }
}

fn accept_from_server(repo: &'static Repository) -> AcceptPromisor {
    let key = "promisor.acceptfromserver";
    let Some(accept) = repo.config_get_string_tmp(key) else { return AcceptPromisor::None };
    match accept.to_ascii_lowercase().as_slice() {
        b"" | b"none" => AcceptPromisor::None,
        b"knownurl" => AcceptPromisor::KnownUrl,
        b"knownname" => AcceptPromisor::KnownName,
        b"all" => AcceptPromisor::All,
        _ => {
            warning!("unknown '{}' value for '{}' config option", b(&accept), key);
            AcceptPromisor::None
        }
    }
}

fn filter_promisor_remote(repo: &'static Repository, info: &[u8]) -> Vec<PromisorInfo> {
    let mut accepted_remotes = Vec::new();
    let accept = accept_from_server(repo);
    // Load and validate the acceptFromServerUrl config
    let accept_urls = load_accept_from_server_url(repo);
    if accept == AcceptPromisor::None && accept_urls.is_empty() {
        return accepted_remotes;
    }

    // Parse remote info received
    let mut config_info: StringList<PromisorInfo> = StringList::new();
    let mut store_info = None;
    let mut reload_config = false;
    for item in info.split(|&c| c == b';') {
        let Some(mut advertised) = parse_one_advertised_remote(item) else { continue };
        if config_info.is_empty() {
            config_info = promisor_config_info_list(repo, &fields_checked());
            config_info.sort();
        }
        if should_accept_remote(repo, accept, &mut advertised, &accept_urls, &config_info, &mut reload_config) {
            let store_info = store_info.get_or_insert_with(|| StoreInfo::new(repo));
            reload_config |= store_info.store_advertised_fields(&advertised);
            accepted_remotes.push(advertised);
        }
    }

    if reload_config {
        repo_promisor_remote_reinit(repo);
    }

    // Apply accepted remotes to the stable repo state
    for info in &accepted_remotes {
        if let Some(r) = repo_promisor_remote_find(repo, Some(info.local_name())) {
            r.accepted.set(true);
            if info.filter.is_some() {
                *r.advertised_filter.borrow_mut() = info.filter.clone();
            }
        }
    }
    accepted_remotes
}

/// Prepare a reply to a "promisor-remote" advertisement from a server.
/// Check the value of "promisor.acceptfromserver" and maybe the
/// configured promisor remotes, if any, to prepare the reply. Returns the
/// names of the accepted promisor remotes separated by ';' if
/// any. See gitprotocol-v2(5).
pub fn promisor_remote_reply(info: &[u8]) -> Option<Vec<u8>> {
    let accepted_remotes = filter_promisor_remote(the_repository(), info);
    let encode = |info: &PromisorInfo| {
        let mut name = Vec::new();
        addstr_urlencode(&mut name, &info.name, allow_unsanitized);
        name
    };
    let names: Vec<_> = accepted_remotes.iter().map(encode).collect();
    (!names.is_empty()).then(|| names.join(&b';'))
}

/// Set the `accepted` flag for some promisor remotes. Useful on the
/// server side when some promisor remotes have been accepted by the
/// client.
pub fn mark_promisor_remotes_as_accepted(r: &'static Repository, remotes: &[u8]) {
    for remote in remotes.split(|&c| c == b';') {
        let decoded_remote = percent_decode(remote);
        match repo_promisor_remote_find(r, Some(&decoded_remote)) {
            Some(p) => p.accepted.set(true),
            None => warning!("accepted promisor remote '{}' not found", b(&decoded_remote)),
        }
    }
}

/// Use the filters from the accepted remotes to create a combined
/// filter (useful in `--filter=auto` mode).
pub fn promisor_remote_construct_filter(repo: &'static Repository) -> Option<Vec<u8>> {
    let mut filter_options = ListObjectsFilterOptions;
    for r in promisor_remotes(repo).iter().filter(|r| r.accepted.get()) {
        if let Some(filter) = &*r.advertised_filter.borrow()
            && let Err(err) = filter_options.gently_parse(filter)
        {
            warning!("promisor remote '{}' advertised invalid filter '{}': {}", b(&r.name), b(filter), b(&err));
        }
    }
    filter_options.expand_spec()
}
