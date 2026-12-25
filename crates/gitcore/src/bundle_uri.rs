//! Bundles that a server or a URI offers in order to speed up fetches. Ported
//! from bundle-uri.c.

use crate::bundle::{VERIFY_BUNDLE_FSCK, VERIFY_BUNDLE_QUIET, is_bundle, read_bundle_header, unbundle};
use crate::config::{
    ConfigErrorAction, ConfigScope, ParseOptions, ValuePattern, config_error_nonbool,
    git_config_from_file_with_options, parse_config_key, repo_config, repo_config_set_multivar_gently,
};
use crate::copy::copy_file;
use crate::cstdlib::{c_str, strtoumax};
use crate::fetch_pack::fetch_pack_fsck_objects;
use crate::parse::{git_parse_int, git_parse_maybe_bool};
use crate::pkt_line::{PacketReadStatus, PacketReader, PacketWriter};
use crate::qsort::qsort_by_key;
use crate::refs::{ActionOnErr, get_main_ref_store};
use crate::remote::relative_url;
use crate::repository::Repository;
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::stdio::Stream;
use crate::strbuf;
use crate::strmap::StrMap;
use crate::trace2;
use crate::usage::b;
use crate::wrapper::{close, unlink, unlink_or_warn};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `struct remote_bundle_info`: information for a single bundle URI. This may be
/// initialized simply by a given URI or might have additional metadata
/// associated with it if the bundle was advertised by a bundle list.
#[derive(Debug, Default)]
pub struct RemoteBundleInfo {
    /// A name given to the bundle for reference by other bundle infos.
    pub id: Vec<u8>,
    /// The location of the remote bundle so it can be downloaded on-demand.
    pub uri: RefCell<Option<Vec<u8>>>,
    /// If the bundle has been downloaded, the file storing its contents.
    pub file: RefCell<Option<Vec<u8>>>,
    /// Has the bundle been unbundled successfully?
    pub unbundled: Cell<bool>,
    /// If the bundle is part of a list with the creationToken heuristic, then we
    /// use this member for sorting the bundles.
    pub creation_token: Cell<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BundleListMode {
    None,
    All,
    Any,
}

/// `struct bundle_list`: an unordered set of bundles, as well as information
/// about the bundle listing, such as version and mode.
#[derive(Debug)]
pub struct BundleList {
    pub version: i32,
    pub mode: BundleListMode,
    /// By ID, which several bundles can share. The order is that of upstream.
    bundles: StrMap<Vec<Rc<RemoteBundleInfo>>>,
    /// The URI that provided the list, or the URI of the Git remote in the case of
    /// the 'bundle-uri' protocol v2 command. The base for any relative URIs
    /// advertised by the bundle list.
    pub base_uri: Option<Vec<u8>>,
    /// `BUNDLE_HEURISTIC_CREATIONTOKEN`, which helps reduce the number of
    /// downloaded bundles. There is no other one.
    pub creation_token_heuristic: bool,
}

impl Default for BundleList {
    fn default() -> Self {
        BundleList {
            // Implied defaults.
            mode: BundleListMode::All,
            version: 1,
            bundles: StrMap::new(),
            base_uri: None,
            creation_token_heuristic: false,
        }
    }
}

const CREATION_TOKEN: &str = "creationToken";

/// `sscanf("%PRIu64")`
fn scan_u64(value: &[u8]) -> Option<u64> {
    let (n, len) = strtoumax(value);
    (len != 0).then_some(n)
}

impl BundleList {
    pub fn is_empty(&self) -> bool {
        self.bundles.is_empty()
    }

    fn all(&self) -> Vec<Rc<RemoteBundleInfo>> {
        self.bundles.iter().flat_map(|(_, infos)| infos.iter().cloned()).collect()
    }

    /// `hashmap_add()`
    fn add(&mut self, info: RemoteBundleInfo) -> Rc<RemoteBundleInfo> {
        let info = Rc::new(info);
        self.bundles.get_or_insert_with(&info.id, Vec::new).insert(0, info.clone());
        info
    }

    /// `print_bundle_list()`
    pub fn print(&self, fp: &mut Stream) {
        let mode = match self.mode {
            BundleListMode::All => "all",
            BundleListMode::Any => "any",
            BundleListMode::None => "<unknown>",
        };
        fp.printf(format_args!("[bundle]\n\tversion = {}\n\tmode = {}\n", self.version, mode));
        if self.creation_token_heuristic {
            fp.printf(format_args!("\theuristic = {CREATION_TOKEN}\n"));
        }
        for info in self.all() {
            fp.printf(format_args!("[bundle \"{}\"]\n", b(&info.id)));
            match &*info.uri.borrow() {
                Some(uri) => fp.printf(format_args!("\turi = {}\n", b(uri))),
                None => fp.printf(format_args!("\t# uri = (missing)\n")),
            }
            if info.creation_token.get() != 0 {
                fp.printf(format_args!("\t{CREATION_TOKEN} = {}\n", info.creation_token.get()));
            }
        }
    }

    /// Given a key-value pair, updates the state of the bundle list. Returns 0 if
    /// the key-value pair is understood, -1 if the key is not understood or the
    /// value is malformed.
    fn update(&mut self, key: &[u8], value: Option<&[u8]>) -> i32 {
        let Some((subsection, subkey)) = parse_config_key(key, b"bundle") else { return -1 };
        let Some(id) = subsection.filter(|subsection| !subsection.is_empty()) else {
            match (subkey, value) {
                (b"version", _) => match value.and_then(git_parse_int) {
                    Some(1) => self.version = 1,
                    _ => return -1,
                },
                (b"mode" | b"heuristic", None) => return config_error_nonbool(key),
                (b"mode", Some(b"all")) => self.mode = BundleListMode::All,
                (b"mode", Some(b"any")) => self.mode = BundleListMode::Any,
                (b"mode", _) => return -1,
                // Ignore unknown heuristics.
                (b"heuristic", Some(value)) if value == CREATION_TOKEN.as_bytes() => {
                    self.creation_token_heuristic = true;
                }
                // Ignore other unknown global keys.
                _ => {}
            }
            return 0;
        };

        // Check for an existing bundle with this <id>, or create one if necessary.
        let bundle = match self.bundles.get(id).and_then(|infos| infos.first()) {
            Some(bundle) => bundle.clone(),
            None => self.add(RemoteBundleInfo { id: id.to_vec(), ..Default::default() }),
        };
        match (subkey, value) {
            (b"uri" | b"creationtoken", None) => return config_error_nonbool(key),
            (b"uri", Some(value)) => {
                if bundle.uri.borrow().is_some() {
                    return -1;
                }
                let uri = relative_url(self.base_uri.as_deref().unwrap_or_default(), value, None);
                *bundle.uri.borrow_mut() = Some(uri);
            }
            (b"creationtoken", Some(value)) => match scan_u64(value) {
                Some(token) => bundle.creation_token.set(token),
                None => warning!("could not parse bundle list key {} with value '{}'", CREATION_TOKEN, b(value)),
            },
            // At this point, we ignore any information that we don't understand,
            // assuming it to be hints for a heuristic the client does not
            // currently understand.
            _ => {}
        }
        0
    }

    /// Reads a bundle list where the key=value pairs are provided in config file
    /// format.
    pub fn parse_config_format(&mut self, uri: &[u8], filename: &[u8]) -> i32 {
        if self.base_uri.is_none() {
            // If the URI does not end with a trailing slash, then remove the
            // filename portion of the path. This is important for relative URIs.
            let mut base_uri = uri.to_vec();
            strbuf::strip_file_from_path(&mut base_uri);
            self.base_uri = Some(base_uri);
        }
        let opts = ParseOptions { error_action: Some(ConfigErrorAction::Error), ..Default::default() };
        let mut update = |key: &[u8], value: Option<&[u8]>, _: &_| self.update(key, value);
        let mut result = git_config_from_file_with_options(&mut update, filename, ConfigScope::Unknown, opts);

        if result == 0 && self.mode == BundleListMode::None {
            warning!("bundle list at '{}' has no mode", b(uri));
            result = 1;
        }
        if result == 0 {
            for bundle in self.all().iter().filter(|bundle| bundle.uri.borrow().is_none()) {
                error!("bundle list at '{}': bundle '{}' has no uri", b(uri), b(&bundle.id));
                result = 1;
            }
        }
        result
    }
}

fn find_temp_filename(r: &'static Repository) -> Option<Vec<u8>> {
    // Find a temporary filename that is available. This is briefly racy, but
    // unlikely to collide.
    let (fd, name) = r.objects().mkstemp("bundles/tmp_uri_XXXXXX");
    if fd < 0 {
        warning!("failed to create temporary file");
        return None;
    }
    close(fd);
    unlink(&name);
    Some(name)
}

fn download_https_uri_to_file(file: &[u8], uri: &[u8]) -> i32 {
    // The protocol we speak with git-remote-https(1) uses a space to separate
    // between URI and file, so the URI itself must not contain a space. If it did,
    // an adversary could change the location where the downloaded file is being
    // written to.
    //
    // Similarly, we use newlines to separate commands from one another.
    // Consequently, neither the URI nor the file must contain a newline or
    // otherwise an adversary could inject arbitrary commands.
    //
    // TODO: Restricting newlines in the target paths may break valid usecases,
    //       even if those are a bit more on the esoteric side. If this ever
    //       becomes a problem we should probably think about alternatives. One
    //       alternative could be to use NUL-delimited requests in
    //       git-remote-http(1). Another alternative could be to use URL quoting.
    if uri.iter().any(|c| b" \n".contains(c)) {
        return error!("bundle-uri: URI is malformed: '{}'", b(file));
    }
    if file.contains(&b'\n') {
        return error!("bundle-uri: filename is malformed: '{}'", b(file));
    }

    let mut cp = ChildProcess {
        args: vec![b"git-remote-https".to_vec(), uri.to_vec()],
        in_: -1,
        out: -1,
        err: -1,
        ..Default::default()
    };
    if start_command(&mut cp) != 0 {
        return 1;
    }
    let mut child_in = Stream::from_fd(cp.in_);
    let mut child_out = Stream::from_fd(cp.out);
    child_in.printf(format_args!("capabilities\n"));
    child_in.flush();

    let mut found_get = false;
    let mut line = Vec::new();
    while strbuf::getline(&mut line, &mut child_out) && !line.is_empty() {
        found_get |= c_str(&line) == b"get";
    }
    let mut result = 0;
    if found_get {
        child_in.printf(format_args!("get {} {}\n\n", b(uri), b(file)));
    } else {
        result = error!("insufficient capabilities");
    }
    child_in.close();
    if finish_command(&mut cp) != 0 {
        result = 1;
    }
    child_out.close();
    result
}

fn copy_uri_to_file(r: &'static Repository, filename: &[u8], uri: &[u8]) -> i32 {
    if uri.starts_with(b"https:") || uri.starts_with(b"http:") {
        return download_https_uri_to_file(filename, uri);
    }
    // Copy as a file
    let path = uri.strip_prefix(b"file://").unwrap_or(uri);
    if copy_file(r, filename, path, 0) { 0 } else { -1 }
}

fn unbundle_from_file(r: &'static Repository, file: &[u8]) -> i32 {
    let Some((bundle_fd, header)) = read_bundle_header(file) else { return 1 };
    // Skip the reachability walk here, since we will be adding a reachable ref
    // pointing to the new tips, which will reach the prerequisite commits.
    let flags = VERIFY_BUNDLE_QUIET | if fetch_pack_fsck_objects() { VERIFY_BUNDLE_FSCK } else { 0 };
    if unbundle(r, &header, bundle_fd, &[], flags, b"") != 0 {
        return 1;
    }

    // Convert all refs/heads/ from the bundle into refs/bundles/ in the local
    // repository.
    let refs = get_main_ref_store(r);
    for (name, oid) in &header.references {
        let Some(branch_name) = name.strip_prefix(b"refs/") else { continue };
        let bundle_ref = [b"refs/bundles/", branch_name].concat();
        let old_oid = refs.read_ref(&bundle_ref);
        refs.update_ref(Some(b"fetched bundle"), &bundle_ref, oid, old_oid.as_ref(), 0, ActionOnErr::Msg);
    }
    0
}

fn sort_by_creation_token(list: &BundleList) -> Vec<Rc<RemoteBundleInfo>> {
    let mut bundles = list.all();
    qsort_by_key(&mut bundles, |bundle| std::cmp::Reverse(bundle.creation_token.get()));
    bundles
}

fn fetch_bundles_by_token(r: &'static Repository, list: &mut BundleList) -> i32 {
    // Sorted by creationToken in decreasing order.
    let bundles = sort_by_creation_token(list);
    let Some(newest) = bundles.first() else { return 0 };

    // If fetch.bundleCreationToken exists, parses to a uint64t, and is not
    // strictly smaller than the maximum creation token in the bundle list, then do
    // not download any bundles.
    let mut max_creation_token = 0;
    if let Some(value) = r.config_get_value("fetch.bundlecreationtoken") {
        max_creation_token = value.and_then(|value| scan_u64(&value)).unwrap_or(0);
        if newest.creation_token.get() <= max_creation_token {
            return 0;
        }
    }

    // Attempt to download and unbundle the minimum number of bundles by
    // creationToken in decreasing order. If we fail to unbundle (after a
    // successful download) then move to the next non-downloaded bundle and attempt
    // downloading. Once we succeed in applying a bundle, move to the previous
    // unapplied bundle and attempt to unbundle it again.
    //
    // In the case of a fresh clone, we will likely download all of the bundles
    // before successfully unbundling the oldest one, then the rest of the bundles
    // unbundle successfully in increasing order of creationToken.
    //
    // If there are existing objects, then this process may terminate early when all
    // required commits from "new" bundles exist in the repo's object store.
    let mut new_max_creation_token = 0;
    let mut deeper = false;
    let mut cur = 0;
    while let Some(bundle) = bundles.get(cur) {
        // If we need to dig into bundles below the previous creation token value,
        // then likely we are in an erroneous state due to missing or invalid
        // bundles. Halt the process instead of continuing to download extra data.
        if bundle.creation_token.get() <= max_creation_token {
            break;
        }
        let mut downloaded = true;
        if bundle.file.borrow().is_none() {
            // Not downloaded yet. Try downloading.
            //
            // Note that the file is set if a download was attempted, even if it
            // failed to download.
            if fetch_bundle_uri_internal(r, bundle, 1, list) != 0 {
                // Mark as unbundled so we do not retry, and try looking deeper in
                // the list.
                bundle.unbundled.set(true);
                deeper = true;
                downloaded = false;
            } else if !is_bundle(bundle.file.borrow().as_deref().unwrap_or_default()) {
                // We expect bundles when using creationTokens.
                let uri = bundle.uri.borrow();
                warning!("file downloaded from '{}' is not a bundle", b(uri.as_deref().unwrap_or_default()));
                break;
            }
        }
        let file = bundle.file.borrow().clone();
        if let Some(file) = file.filter(|_| downloaded && !bundle.unbundled.get()) {
            // This was downloaded, but not successfully unbundled. Try unbundling
            // again. Upon failure try looking deeper in the list, otherwise retry
            // bundles that previously failed to unbundle.
            deeper = unbundle_from_file(r, &file) != 0;
            if !deeper {
                bundle.unbundled.set(true);
                new_max_creation_token = new_max_creation_token.max(bundle.creation_token.get());
            }
        }
        // If it was downloaded and unbundled successfully, skip it by moving in the
        // same direction as the previous step.
        if deeper {
            cur += 1;
        } else if cur > 0 {
            cur -= 1;
        } else {
            // We succeed if the loop moves up from the first bundle. If it reaches
            // the end of the list, we have a failure no matter which bundles we
            // apply from the list.
            let value = new_max_creation_token.to_string();
            let key = b"fetch.bundleCreationToken";
            if repo_config_set_multivar_gently(r, key, Some(value.as_bytes()), ValuePattern::Any, false) != 0 {
                warning!("failed to store maximum creation token");
            }
            return 0;
        }
    }
    1
}

fn download_bundle_list(
    r: &'static Repository,
    local_list: &BundleList,
    global_list: &mut BundleList,
    depth: i32,
) -> i32 {
    let mut found = false;
    for bundle in local_list.all() {
        // Only count the download if it succeeded. If our mode is `Any`, then we
        // will want to try other URIs in the list in case they work instead.
        //
        // To be opportunistic as possible, we continue iterating and download as
        // many bundles as we can, so we can apply the ones that work, even in `All`
        // mode.
        if local_list.mode != BundleListMode::Any || !found {
            found |= fetch_bundle_uri_internal(r, &bundle, depth + 2, global_list) == 0;
        }
    }
    0
}

fn fetch_bundle_list_in_config_format(
    r: &'static Repository,
    global_list: &mut BundleList,
    uri: &[u8],
    file: &[u8],
    depth: i32,
) -> i32 {
    let mut list_from_bundle = BundleList::default();
    let result = list_from_bundle.parse_config_format(uri, file);
    if result != 0 {
        return result;
    }
    if list_from_bundle.mode == BundleListMode::None {
        warning!("unrecognized bundle mode from URI '{}'", b(uri));
        return -1;
    }
    // If this list uses the creationToken heuristic, then the URIs it advertises
    // are expected to be bundles, not nested lists. We can drop 'global_list' and
    // 'depth'.
    if list_from_bundle.creation_token_heuristic {
        global_list.creation_token_heuristic = true;
        return fetch_bundles_by_token(r, &mut list_from_bundle);
    }
    download_bundle_list(r, &list_from_bundle, global_list, depth)
}

/// This limits the recursion on `fetch_bundle_uri_internal()` when following
/// bundle lists.
const MAX_BUNDLE_URI_DEPTH: i32 = 4;

/// Recursively downloads all bundles advertised at the given URI to files. If
/// the file is a bundle, then adds it to the given 'list'. Otherwise, expects a
/// bundle list and recurses on the URIs in that list according to the list mode.
fn fetch_bundle_uri_internal(
    r: &'static Repository,
    bundle: &RemoteBundleInfo,
    depth: i32,
    list: &mut BundleList,
) -> i32 {
    if depth >= MAX_BUNDLE_URI_DEPTH {
        warning!("exceeded bundle URI recursion limit ({})", MAX_BUNDLE_URI_DEPTH);
        return -1;
    }
    let Some(uri) = bundle.uri.borrow().clone() else {
        return error!("bundle '{}' has no uri", b(&bundle.id));
    };
    if bundle.file.borrow().is_none() {
        *bundle.file.borrow_mut() = find_temp_filename(r);
    }
    let Some(file) = bundle.file.borrow().clone() else { return -1 };

    let mut result = copy_uri_to_file(r, &file, &uri);
    if result != 0 {
        warning!("failed to download bundle from URI '{}'", b(&uri));
    } else if !is_bundle(&file) {
        result = fetch_bundle_list_in_config_format(r, list, &uri, &file, depth);
        if result != 0 {
            warning!("file at URI '{}' is not a bundle or bundle list", b(&uri));
        }
    } else {
        // Copy the bundle and insert it into the global list.
        let file = RefCell::new(Some(file.clone()));
        list.add(RemoteBundleInfo { id: bundle.id.clone(), file, ..Default::default() });
    }
    if result != 0 {
        unlink(&file);
    }
    result
}

fn unbundle_all_bundles(r: &'static Repository, list: &BundleList) {
    // Iterate through all bundles looking for ones that can successfully
    // unbundle. If any succeed, then perhaps another will succeed in the next
    // attempt.
    let attempt_unbundle = |info: &Rc<RemoteBundleInfo>| {
        let file = info.file.borrow().clone();
        let Some(file) = file.filter(|_| !info.unbundled.get()) else { return false };
        let unbundled = unbundle_from_file(r, &file) == 0;
        info.unbundled.set(unbundled);
        unbundled
    };
    while list.all().iter().any(attempt_unbundle) {}
}

fn unlink_bundles(list: &BundleList) {
    for file in list.all().iter().filter_map(|info| info.file.take()) {
        unlink_or_warn(&file);
    }
}

/// Fetches data from the given 'uri' and unbundles the bundle data found based
/// on that information.
///
/// Returns non-zero if no bundle information is found at the given 'uri', and
/// whether the fetched list has a heuristic value. Such a value indicates that
/// the list was designed for incremental fetches.
pub fn fetch_bundle_uri(r: &'static Repository, uri: &[u8]) -> (i32, bool) {
    trace2::region_enter("fetch", "fetch-bundle-uri", Some(r));
    // If a bundle is added to this global list, then it is required.
    let mut list = BundleList::default();
    let mut result = 0;
    // Do not fetch an empty bundle URI. An empty bundle URI could signal that a
    // configured bundle URI has been disabled.
    if !uri.is_empty() {
        let bundle = RemoteBundleInfo { uri: RefCell::new(Some(uri.to_vec())), ..Default::default() };
        result = fetch_bundle_uri_internal(r, &bundle, 0, &mut list);
        if result == 0 {
            unbundle_all_bundles(r, &list);
        }
    }
    unlink_bundles(&list);
    trace2::region_leave("fetch", "fetch-bundle-uri", Some(r));
    (result, list.creation_token_heuristic)
}

/// Given a bundle list that was already advertised (likely by the bundle-uri
/// protocol v2 verb), fetches and unbundles the bundles according to the bundle
/// strategy of that list, which must have a base URI.
///
/// Returns non-zero if there was an error trying to download the list or any of
/// its advertised bundles.
pub fn fetch_bundle_list(r: &'static Repository, list: &mut BundleList) -> i32 {
    // If the creationToken heuristic is used, then the URIs advertised by 'list'
    // are not nested lists and instead direct bundles. We do not need to use
    // global_list.
    if list.creation_token_heuristic {
        return fetch_bundles_by_token(r, list);
    }
    // If a bundle is added to this global list, then it is required.
    let mut global_list = BundleList::default();
    let result = download_bundle_list(r, list, &mut global_list, 0);
    if result == 0 {
        unbundle_all_bundles(r, &global_list);
    }
    unlink_bundles(&global_list);
    result
}

/// Whether to offer the capability.
pub fn bundle_uri_advertise(r: &'static Repository) -> bool {
    // As in C, a value that is not a boolean turns it on.
    r.config_get_value("uploadpack.advertisebundleuris")
        .is_some_and(|value| git_parse_maybe_bool(value.as_deref()).unwrap_or(true))
}

pub fn bundle_uri_command(r: &'static Repository, request: &mut PacketReader<'_>) -> i32 {
    let writer = PacketWriter::new(1);
    if request.read() == PacketReadStatus::Normal {
        die!("bundle-uri: unexpected argument: '{}'", b(c_str(request.line().unwrap_or_default())));
    }
    if request.status != PacketReadStatus::Flush {
        die!("bundle-uri: expected flush after arguments");
    }
    // Read all "bundle.*" config lines to the client as key=value packet lines.
    repo_config(Some(r), &mut |key, value, _| {
        if key.starts_with(b"bundle.") {
            match value.filter(|value| !value.is_empty()) {
                Some(value) => writer.write(format_args!("{}={}", b(key), b(value))),
                None => warning!("config '{}' has no value", b(key)),
            }
        }
        0
    });
    writer.flush();
    0
}

/// Parses a "key=value" packet line from the bundle-uri verb. Returns 0 on
/// success and non-zero on error.
pub fn bundle_uri_parse_line(list: &mut BundleList, line: &[u8]) -> i32 {
    if line.is_empty() {
        return error!("bundle-uri: got an empty line");
    }
    let Some(equals) = line.iter().position(|c| *c == b'=') else {
        return error!("bundle-uri: line is not of the form 'key=value'");
    };
    if equals == 0 || equals + 1 == line.len() {
        return error!("bundle-uri: line has empty key or value");
    }
    list.update(&line[..equals], Some(&line[equals + 1..]))
}
