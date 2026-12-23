//! Transports that a separate program, `git remote-<name>`, implements. Ported
//! from transport-helper.c.

use crate::connect::GitConnectService;
use crate::cstdlib::c_str;
use crate::fetch_object_info::FetchObjectInfoResults;
use crate::hash::{HashAlgo, ObjectId};
use crate::hex::{hex2chr, parse_oid_hex};
use crate::list_objects_filter_options::ListObjectsFilterChoice;
use crate::object_name::repo_get_oid;
use crate::oid_array::OidArray;
use crate::protocol::{ProtocolVersion, get_protocol_version_config};
use crate::quote::{quote_c_style, unquote_c_style};
use crate::refs::{ActionOnErr, REF_ISSYMREF, RESOLVE_REF_READING, get_main_ref_store};
use crate::refspec::Refspec;
use crate::remote::{
    Ref, RefList, RefPtr, RefPushReport, RefStatus, alloc_ref, have_git_dir, known_hash_algo, resolve_remote_symref,
};
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::sigchain;
use crate::stdio::{Stream, exit};
use crate::strbuf;
use crate::string_list::StringList;
use crate::tempfile::register_tempfile;
use crate::transport::*;
use crate::usage::{b, errno, io_strerror};
use crate::wrapper::{close, getenv, rename, write_in_full, xread, xwrite};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static DEBUG: AtomicBool = AtomicBool::new(false);

macro_rules! debug {
    ($($arg:tt)*) => {
        if DEBUG.load(Relaxed) {
            eprintf!($($arg)*);
        }
    };
}

/// `struct helper_data`
pub(crate) struct HelperData {
    name: Vec<u8>,
    helper: Option<ChildProcess>,
    out: Option<Stream>,
    fetch: bool,
    import: bool,
    bidi_import: bool,
    export: bool,
    option: bool,
    push: bool,
    connect: bool,
    stateless_connect: bool,
    signed_tags: bool,
    check_connectivity: bool,
    no_disconnect_req: bool,
    no_private_update: bool,
    object_format: bool,
    /// As an optimization, the transport code may invoke fetch before
    /// get_refs_list. If this happens, and if the transport helper doesn't support
    /// connect or stateless_connect, we need to invoke get_refs_list ourselves if we
    /// haven't already done so. Keep track of whether we have invoked get_refs_list.
    get_refs_list_called: bool,
    export_marks: Option<Vec<u8>>,
    import_marks: Option<Vec<u8>>,
    /// These go from remote name (as in "list") to private name
    rs: Refspec,
    /// Transport options for fetch-pack/send-pack (should one of those be
    /// invoked).
    pub(crate) transport_options: GitTransportOptions,
}

impl HelperData {
    /// `transport_helper_init()`
    pub(crate) fn new(name: &[u8]) -> HelperData {
        transport_check_allowed(name);
        if getenv("GIT_TRANSPORT_HELPER_DEBUG").is_some() {
            DEBUG.store(true, Relaxed);
        }
        HelperData {
            name: name.to_vec(),
            helper: None,
            out: None,
            fetch: false,
            import: false,
            bidi_import: false,
            export: false,
            option: false,
            push: false,
            connect: false,
            stateless_connect: false,
            signed_tags: false,
            check_connectivity: false,
            no_disconnect_req: false,
            no_private_update: false,
            object_format: false,
            get_refs_list_called: false,
            export_marks: None,
            import_marks: None,
            rs: Refspec::new_fetch(known_hash_algo()),
            transport_options: GitTransportOptions::default(),
        }
    }

    /// The descriptors to write to and to read from.
    fn fds(&self) -> (i32, i32) {
        self.helper.as_ref().map_or((-1, -1), |helper| (helper.in_, helper.out))
    }

    fn sendline(&self, buffer: &[u8]) {
        if !self.send_gently(buffer) {
            die_errno!("full write to remote helper failed");
        }
    }

    /// `write_constant_gently()`
    fn send_gently(&self, buffer: &[u8]) -> bool {
        debug!("Debug: Remote helper: -> {}", b(buffer));
        write_in_full(self.fds().0, buffer)
    }

    fn recvline(&mut self) -> Option<Vec<u8>> {
        recvline_fh(self.out.as_mut()?)
    }

    fn recvline_or_exit(&mut self) -> Vec<u8> {
        self.recvline().unwrap_or_else(|| exit(128))
    }

    /// A line that is read as a string, which ends at a NUL.
    fn recv_string(&mut self) -> Option<Vec<u8>> {
        self.recvline().map(|line| c_str(&line).to_vec())
    }

    fn take_capability(&mut self, line: &[u8]) {
        let capname = line.strip_prefix(b"*").unwrap_or(line);
        debug!("Debug: Got cap {}\n", b(capname));
        match capname {
            b"fetch" => self.fetch = true,
            b"option" => self.option = true,
            b"push" => self.push = true,
            b"import" => self.import = true,
            b"bidi-import" => self.bidi_import = true,
            b"export" => self.export = true,
            b"check-connectivity" => self.check_connectivity = true,
            b"connect" => self.connect = true,
            b"stateless-connect" => self.stateless_connect = true,
            b"signed-tags" => self.signed_tags = true,
            _ => {
                if let Some(arg) = capname.strip_prefix(b"refspec ") {
                    self.rs.append(arg);
                } else if let Some(arg) = capname.strip_prefix(b"export-marks ") {
                    self.export_marks = Some(arg.to_vec());
                } else if let Some(arg) = capname.strip_prefix(b"import-marks ") {
                    self.import_marks = Some(arg.to_vec());
                } else if capname.starts_with(b"no-private-update") {
                    self.no_private_update = true;
                } else if capname.starts_with(b"object-format") {
                    self.object_format = true;
                } else if line.starts_with(b"*") {
                    die!(
                        "unknown mandatory capability {}; this remote helper probably needs newer version of Git",
                        b(capname)
                    );
                }
            }
        }
    }

    /// Sends an option line. Returns 0 if it was accepted, -1 upon an error and 1
    /// if it is not supported.
    fn send_option(&mut self, line: &[u8]) -> i32 {
        self.sendline(line);
        let reply = self.recv_string().unwrap_or_else(|| exit(128));
        match reply.as_slice() {
            b"ok" => 0,
            _ if reply.starts_with(b"error") => -1,
            b"unsupported" => 1,
            _ => {
                warning!("{} unexpectedly said: '{}'", b(&self.name), b(&reply));
                1
            }
        }
    }

    fn quoted_option(&mut self, name: &str, value: &[u8]) -> i32 {
        let mut buf = xstrfmt!("option {} ", name);
        quote_c_style(value, &mut buf, 0);
        buf.push(b'\n');
        self.send_option(&buf)
    }

    /// The private name of a ref.
    fn private_name(&self, name: &[u8]) -> Option<Vec<u8>> {
        self.rs.apply(name)
    }

    /// `disconnect_helper()`
    fn disconnect(&mut self) -> i32 {
        let (Some(mut helper), out) = (self.helper.take(), self.out.take()) else { return 0 };
        debug!("Debug: Disconnecting.\n");
        if !self.no_disconnect_req {
            // Ignore write errors; there's nothing we can do, since we're about to
            // close the pipe anyway. And the most likely error is EPIPE due to the
            // helper dying to report an error itself.
            sigchain::push_ignore(libc::SIGPIPE);
            xwrite(helper.in_, b"\n");
            sigchain::pop(libc::SIGPIPE);
        }
        close(helper.in_);
        close(helper.out);
        if let Some(out) = out {
            out.close();
        }
        finish_command(&mut helper)
    }
}

/// A line without its end.
fn recvline_fh(helper: &mut Stream) -> Option<Vec<u8>> {
    debug!("Debug: Remote helper: Waiting...\n");
    let mut line = Vec::new();
    if !strbuf::getline(&mut line, helper) {
        debug!("Debug: Remote helper quit.\n");
        return None;
    }
    debug!("Debug: Remote helper: <- {}\n", b(c_str(&line)));
    Some(line)
}

fn xdup(fd: i32) -> i32 {
    // SAFETY: duplicates a descriptor.
    let duped = unsafe { libc::dup(fd) };
    if duped < 0 {
        die_errno!("dup failed");
    }
    duped
}

/// A stream on a duplicate, as closing the stream will close the descriptor, and
/// stuff like taking over will require the descriptor to remain.
fn dup_helper_output(fd: i32) -> Stream {
    // SAFETY: duplicates a descriptor.
    let duped = unsafe { libc::dup(fd) };
    if duped < 0 {
        die_errno!("can't dup helper output fd");
    }
    Stream::from_fd(duped)
}

fn remove_ext_force(url: &[u8]) -> &[u8] {
    match url.iter().position(|c| *c == b':') {
        Some(colon) if url.get(colon + 1) == Some(&b':') => &url[colon + 2..],
        _ => url,
    }
}

fn connect_service_cmd(service: GitConnectService) -> &'static str {
    match service {
        GitConnectService::UploadPack => "git-upload-pack",
        GitConnectService::ReceivePack => "git-receive-pack",
        GitConnectService::UploadArchive => "git-upload-archive",
    }
}

fn is_uptodate(ref_: &Ref) -> bool {
    ref_.status.get() == RefStatus::UpToDate
}

/// The name of the ref to ask for.
fn wanted_name(ref_: &Ref) -> Vec<u8> {
    ref_.symref.borrow().clone().unwrap_or_else(|| ref_.name.clone())
}

fn read_ref(refname: &[u8]) -> ObjectId {
    get_main_ref_store(the_repository()).read_ref(refname).unwrap_or_else(|| die!("could not read ref {}", b(refname)))
}

/// Where the reports of a push belong.
struct PushUpdateRefState {
    hint: usize,
    /// There is one to add to.
    report: bool,
    new_report: bool,
}

fn push_update_ref_option(line: &[u8], state: &mut PushUpdateRefState, hint: Option<&Ref>) {
    let Some(hint) = hint.filter(|_| state.report || state.new_report) else {
        die!("'option' without a matching 'ok/error' directive");
    };
    let mut reports = hint.report.borrow_mut();
    if std::mem::take(&mut state.new_report) {
        reports.push(RefPushReport::default());
        state.report = true;
    }
    let Some(report) = reports.last_mut() else { return };
    let (key, val) = match line.iter().position(|c| *c == b' ') {
        Some(space) => (&line[..space], Some(&line[space + 1..])),
        None => (line, None),
    };
    let parse_oid = || Some(parse_oid_hex(val?, the_repository().hash_algo())?.0);
    match key {
        b"refname" => report.ref_name = val.map(<[u8]>::to_vec),
        b"old-oid" => report.old_oid = parse_oid().or(report.old_oid),
        b"new-oid" => report.new_oid = parse_oid().or(report.new_oid),
        b"forced-update" => report.forced_update = true,
        _ => {}
    }
}

/// Takes note of what the helper says about a ref.
fn push_update_ref_status(buf: &[u8], state: &mut PushUpdateRefState, remote_refs: &[RefPtr]) {
    if let Some(line) = buf.strip_prefix(b"option ") {
        push_update_ref_option(line, state, remote_refs.get(state.hint).map(|hint| &**hint));
        return;
    }
    state.report = false;
    state.new_report = false;

    let (mut status, rest) = if let Some(rest) = buf.strip_prefix(b"ok ") {
        (RefStatus::Ok, rest)
    } else if let Some(rest) = buf.strip_prefix(b"error ") {
        (RefStatus::RemoteReject, rest)
    } else {
        die!("expected ok/error, helper said '{}'", b(buf));
    };
    let (refname, mut msg) = match rest.iter().position(|c| *c == b' ') {
        Some(space) => {
            let msg = &rest[space + 1..];
            (&rest[..space], Some(unquote_c_style(msg).map_or_else(|| msg.to_vec(), |(msg, _)| c_str(&msg).to_vec())))
        }
        None => (rest, None),
    };
    let mut forced = false;
    let known = match msg.as_deref() {
        Some(b"no match") => Some(RefStatus::None),
        Some(b"up to date") => Some(RefStatus::UpToDate),
        Some(b"non-fast forward") => Some(RefStatus::RejectNonFastForward),
        Some(b"already exists") => Some(RefStatus::RejectAlreadyExists),
        Some(b"fetch first") => Some(RefStatus::RejectFetchFirst),
        Some(b"needs force") => Some(RefStatus::RejectNeedsForce),
        Some(b"stale info") => Some(RefStatus::RejectStale),
        Some(b"remote ref updated since checkout") => Some(RefStatus::RejectRemoteUpdated),
        Some(b"forced update") => {
            forced = true;
            Some(status)
        }
        Some(b"expecting report") => Some(RefStatus::ExpectingReport),
        _ => None,
    };
    if let Some(known) = known {
        status = known;
        msg = None;
    }

    let is_named = |ref_: &RefPtr| ref_.name == refname;
    let later = remote_refs.iter().skip(state.hint).position(is_named).map(|at| state.hint + at);
    let Some(at) = later.or_else(|| remote_refs.iter().position(is_named)) else {
        state.hint = remote_refs.len();
        warning!("helper reported unexpected status of {}", b(refname));
        return;
    };
    state.hint = at;
    let hint = &remote_refs[at];
    // Earlier, the ref was marked not to be pushed, so ignore the ref status
    // reported by the remote helper if the latter is 'no match'.
    if hint.status.get() != RefStatus::None && status == RefStatus::None {
        return;
    }
    state.new_report = status == RefStatus::Ok;
    hint.status.set(status);
    hint.forced_update.set(hint.forced_update.get() | forced);
    *hint.remote_status.borrow_mut() = msg;
}

impl Transport {
    fn helper(&mut self) -> &mut HelperData {
        match &mut self.kind {
            TransportKind::Helper(data) => data,
            _ => BUG!("not a remote helper"),
        }
    }

    /// `get_helper()`: starts the helper unless it runs already.
    fn start_helper(&mut self) -> &mut HelperData {
        if self.helper().helper.is_some() {
            return self.helper();
        }
        let repo = the_repository();
        let program = xstrfmt!("remote-{}", b(&self.helper().name));
        let class: &'static str = String::from_utf8_lossy(&program).into_owned().leak();
        let args = vec![program, self.remote.name.to_vec(), remove_ext_force(&self.url).to_vec()];
        let env = if have_git_dir() { vec![xstrfmt!("GIT_DIR={}", b(repo.git_dir()))] } else { Vec::new() };
        let mut helper = ChildProcess {
            args,
            env,
            in_: -1,
            out: -1,
            git_cmd: true,
            silent_exec_failure: true,
            trace2_child_class: Some(class),
            ..Default::default()
        };
        let data = self.helper();
        let code = start_command(&mut helper);
        if code < 0 && errno() == libc::ENOENT {
            die!("unable to find remote helper for '{}'", b(&data.name));
        } else if code != 0 {
            exit(code);
        }
        data.no_disconnect_req = false;
        data.rs = Refspec::new_fetch(known_hash_algo());
        data.out = Some(dup_helper_output(helper.out));
        data.helper = Some(helper);

        let aborted = |data: &HelperData| -> ! { die!("remote helper '{}' aborted session", b(&data.name)) };
        sigchain::push_ignore(libc::SIGPIPE);
        if !data.send_gently(b"capabilities\n") {
            aborted(data);
        }
        sigchain::pop(libc::SIGPIPE);
        loop {
            let Some(line) = data.recv_string() else { aborted(data) };
            if line.is_empty() {
                break;
            }
            data.take_capability(&line);
        }
        if data.rs.items.is_empty() && (data.import || data.bidi_import || data.export) {
            warning!("this remote helper should implement refspec capability");
        }
        debug!("Debug: Capabilities complete.\n");
        self.standard_options();
        self.helper()
    }

    pub(crate) fn set_helper_option_list(&mut self, name: &str, list: &StringList) -> i32 {
        let data = self.start_helper();
        if !data.option {
            return 1;
        }
        list.strings().map(|value| data.quoted_option(name, value)).find(|ret| *ret != 0).unwrap_or(0)
    }

    pub(crate) fn set_helper_option(&mut self, name: &str, value: Option<&[u8]>) -> i32 {
        let data = self.start_helper();
        if !data.option || [TRANS_OPT_UPLOADPACK, TRANS_OPT_RECEIVEPACK, TRANS_OPT_KEEP].contains(&name) {
            return 1;
        }
        if [TRANS_OPT_THIN, TRANS_OPT_FOLLOWTAGS, TRANS_OPT_DEEPEN_RELATIVE].contains(&name) {
            return data.send_option(&xstrfmt!("option {} {}\n", name, value.is_some()));
        }
        data.quoted_option(name, value.unwrap_or_default())
    }

    /// Sets an option to "true".
    fn enable_helper_option(&mut self, name: &str) -> i32 {
        self.set_helper_option(name, Some(b"true"))
    }

    fn standard_options(&mut self) {
        let progress = self.progress.to_string();
        self.set_helper_option("progress", Some(progress.as_bytes()));
        let verbosity = (self.verbose + 1).to_string();
        self.set_helper_option("verbosity", Some(verbosity.as_bytes()));
        let family: &[u8] = match self.family {
            // this is already the default, do not break old remote helpers by
            // setting "all" here
            TransportFamily::All => return,
            TransportFamily::Ipv4 => b"ipv4",
            TransportFamily::Ipv6 => b"ipv6",
        };
        self.set_helper_option("family", Some(family));
    }

    /// `release_helper()`
    pub(crate) fn disconnect_helper(&mut self) -> i32 {
        self.helper().disconnect()
    }

    fn do_take_over(&mut self) {
        let data = self.helper();
        let Some(helper) = data.helper.take() else { BUG!("the helper does not run") };
        if let Some(out) = data.out.take() {
            out.close();
        }
        let options = std::mem::take(&mut data.transport_options);
        self.take_over(helper, options);
    }

    fn fetch_with_fetch(&mut self, to_fetch: &[RefPtr]) -> i32 {
        let mut buf = Vec::new();
        for posn in to_fetch.iter().filter(|posn| !is_uptodate(posn)) {
            addf!(buf, "fetch {} {}\n", posn.old_oid.get(), b(&wanted_name(posn)));
        }
        buf.push(b'\n');
        let data = self.helper();
        data.sendline(&buf);

        let mut lockfiles = Vec::new();
        let locked = !self.pack_lockfiles.is_empty();
        let data = self.helper();
        loop {
            let received = data.recvline_or_exit();
            let line = c_str(&received);
            let options = &mut data.transport_options;
            if let Some(name) = line.strip_prefix(b"lock ") {
                if locked || !lockfiles.is_empty() {
                    warning!("{} also locked {}", b(&data.name), b(name));
                } else {
                    lockfiles.push((name.to_vec(), register_tempfile(name)));
                }
            } else if data.check_connectivity
                && options.check_self_contained_and_connected
                && line == b"connectivity-ok"
            {
                options.self_contained_and_connected = true;
            } else if received.is_empty() {
                break;
            } else {
                warning!("{} unexpectedly said: '{}'", b(&data.name), b(line));
            }
        }
        for (name, registered) in lockfiles {
            self.pack_lockfiles.append(name).util = Some(registered);
        }
        the_repository().objects().reprepare();
        0
    }

    fn get_importer(&mut self) -> Option<ChildProcess> {
        let debug = DEBUG.load(Relaxed);
        let data = self.start_helper();
        let (helper_in, helper_out) = data.fds();
        let mut fastimport = ChildProcess { in_: xdup(helper_out), git_cmd: true, ..Default::default() };
        fastimport.args(["fast-import", "--allow-unsafe-features", if debug { "--stats" } else { "--quiet" }]);
        if data.bidi_import {
            fastimport.arg(format!("--cat-blob-fd={}", xdup(helper_in)));
        }
        (start_command(&mut fastimport) == 0).then_some(fastimport)
    }

    fn get_exporter(&mut self, revlist_args: &[Vec<u8>]) -> Option<ChildProcess> {
        let data = self.start_helper();
        // we need to duplicate helper->in because we want to use it after
        // fastexport is done with it.
        // SAFETY: duplicates a descriptor.
        let out = unsafe { libc::dup(data.fds().0) };
        if out < 0 {
            error_errno!("could not dup helper output fd");
            return None;
        }
        let mut fastexport = ChildProcess { out, git_cmd: true, ..Default::default() };
        let signed_tags = if data.signed_tags { "--signed-tags=verbatim" } else { "--signed-tags=warn-strip" };
        fastexport.args(["fast-export", "--use-done-feature", signed_tags]);
        if let Some(marks) = &data.export_marks {
            fastexport.arg(xstrfmt!("--export-marks={}.tmp", b(marks)));
        }
        if let Some(marks) = &data.import_marks {
            fastexport.arg(xstrfmt!("--import-marks={}", b(marks)));
        }
        fastexport.args(revlist_args);
        (start_command(&mut fastexport) == 0).then_some(fastexport)
    }

    fn fetch_with_import(&mut self, to_fetch: &[RefPtr]) -> i32 {
        let Some(mut fastimport) = self.get_importer() else { die!("couldn't run fast-import") };
        let data = self.helper();
        let wanted = || to_fetch.iter().filter(|posn| !is_uptodate(posn));
        for posn in wanted() {
            data.sendline(&xstrfmt!("import {}\n", b(&wanted_name(posn))));
        }
        // remote-helpers that advertise the bidi-import capability are required to
        // buffer the complete batch of import commands until this newline before
        // sending data to fast-import. These helpers read back data from
        // fast-import on their stdin, which could be mixed with import commands,
        // otherwise.
        data.sendline(b"\n");

        if finish_command(&mut fastimport) != 0 {
            die!("error while running fast-import");
        }

        // The fast-import stream of a remote helper that advertises the "refspec"
        // capability writes to the refs named after the right hand side of the first
        // refspec matching each ref we were fetching.
        //
        // (If no "refspec" capability was specified, for historical reasons we
        // default to the equivalent of *:*.)
        //
        // Store the result in old_oid. Callers such as "git fetch" can use the value
        // to write feedback to the terminal, populate FETCH_HEAD, and determine what
        // new value should be written to peer_ref if the update is a fast-forward or
        // this is a forced update.
        for posn in wanted() {
            let name = wanted_name(posn);
            let private = if data.rs.items.is_empty() { Some(name) } else { data.private_name(&name) };
            if let Some(private) = private {
                posn.old_oid.set(read_ref(&private));
            }
        }
        0
    }

    fn run_connect(&mut self, command: &str) -> bool {
        let data = self.start_helper();
        // Yes, dup the pipe another time, as we need unbuffered version of input
        // pipe.
        let mut input = dup_helper_output(data.fds().1);
        input.set_unbuffered();

        data.sendline(command.as_bytes());
        let reply = recvline_fh(&mut input).unwrap_or_else(|| exit(128));
        let connected = match c_str(&reply) {
            b"" => {
                data.no_disconnect_req = true;
                debug!("Debug: Smart transport connection ready.\n");
                true
            }
            b"fallback" => {
                debug!("Debug: Falling back to dumb transport.\n");
                false
            }
            _ => die!("unknown response to connect: {}", b(c_str(&reply))),
        };
        input.close();
        connected
    }

    fn process_connect_service(&mut self, service: GitConnectService, exec: &[u8]) -> bool {
        let cmd = connect_service_cmd(service);
        // Handle --upload-pack and friends. This is fire and forget... just warn if
        // it fails.
        if cmd.as_bytes() != exec {
            let r = self.set_helper_option("servpath", Some(exec));
            if r > 0 {
                warning!("setting remote service path not supported by protocol");
            } else if r < 0 {
                warning!("invalid remote service path");
            }
        }
        let data = self.helper();
        if data.connect {
            return self.run_connect(&format!("connect {cmd}\n"));
        }
        if data.stateless_connect
            && get_protocol_version_config() == ProtocolVersion::V2
            && service != GitConnectService::ReceivePack
        {
            let connected = self.run_connect(&format!("stateless-connect {cmd}\n"));
            self.stateless_rpc |= connected;
            return connected;
        }
        false
    }

    /// Whether the transport speaks the native protocol now.
    fn process_connect(&mut self, for_push: bool) -> bool {
        let options = &self.helper().transport_options;
        let (service, exec) = if for_push {
            (GitConnectService::ReceivePack, options.receivepack.clone())
        } else {
            (GitConnectService::UploadPack, options.uploadpack.clone())
        };
        let connected = self.process_connect_service(service, &exec);
        if connected {
            self.do_take_over();
        }
        connected
    }

    pub(crate) fn connect_helper(&mut self, service: GitConnectService, exec: &[u8]) -> [i32; 2] {
        // Start it so connect is inited.
        self.start_helper();
        if !self.process_connect_service(service, exec) {
            die!("can't connect to subservice {}", connect_service_cmd(service));
        }
        let (helper_in, helper_out) = self.helper().fds();
        self.do_take_over();
        [helper_out, helper_in]
    }

    pub(crate) fn helper_fetch_refs(&mut self, to_fetch: &[RefPtr]) -> i32 {
        self.start_helper();
        if self.process_connect(false) {
            return self.fetch_refs_list(to_fetch);
        }

        // If we reach here, then the server, the client, and/or the transport
        // helper does not support protocol v2. --negotiate-only requires protocol
        // v2.
        let data = self.helper();
        if data.transport_options.acked_commits.is_some() {
            warning!("--negotiate-only requires protocol v2");
            return -1;
        }
        if !data.get_refs_list_called {
            // We do not care about the list of refs returned, but only that the
            // "list" command was sent.
            self.get_refs_list_using_list(false);
        }
        if to_fetch.iter().all(|ref_| is_uptodate(ref_)) {
            return 0;
        }

        let cloning = self.cloning;
        let data = self.helper();
        let options = &mut data.transport_options;
        let wants = [
            (data.check_connectivity && options.check_self_contained_and_connected, "check-connectivity"),
            (cloning, "cloning"),
            (options.update_shallow, "update-shallow"),
            (options.refetch, "refetch"),
        ];
        let filter = (options.filter_options.choice != ListObjectsFilterChoice::Disabled)
            .then(|| options.filter_options.expand_spec().to_vec());
        let restricted = options.negotiation_restrict_tips.is_some();
        for (_, name) in wants.into_iter().filter(|(want, _)| *want) {
            self.enable_helper_option(name);
        }
        if let Some(spec) = filter {
            self.set_helper_option("filter", Some(&spec));
        }
        if restricted {
            warning!("ignoring {} because the protocol does not support it.", "--negotiation-restrict");
        }

        let data = self.helper();
        if data.fetch {
            return self.fetch_with_fetch(to_fetch);
        }
        if data.import {
            return self.fetch_with_import(to_fetch);
        }
        -1
    }

    pub(crate) fn helper_fetch_object_info(&mut self, oids: &OidArray, results: &mut FetchObjectInfoResults) -> i32 {
        self.start_helper();
        if self.process_connect(false) {
            return self.fetch_object_info(oids, results);
        }
        die!("object-info requires protocol v2");
    }

    /// Returns false if the helper went away.
    fn push_update_refs_status(&mut self, remote_refs: &[RefPtr], flags: u32) -> bool {
        let data = self.helper();
        let mut state = PushUpdateRefState { hint: 0, report: false, new_report: false };
        loop {
            let Some(line) = data.recvline() else { return false };
            if line.is_empty() {
                break;
            }
            push_update_ref_status(c_str(&line), &mut state, remote_refs);
        }
        if flags & TRANSPORT_PUSH_DRY_RUN != 0 || data.rs.items.is_empty() || data.no_private_update {
            return true;
        }

        // propagate back the update to the remote namespace
        let update = |name: &[u8], new_oid| {
            if let Some(private) = data.private_name(name) {
                let refs = get_main_ref_store(the_repository());
                refs.update_ref(Some(b"update by helper"), &private, &new_oid, None, 0, ActionOnErr::Msg);
            }
        };
        for ref_ in remote_refs.iter().filter(|ref_| ref_.status.get() == RefStatus::Ok) {
            let reports = ref_.report.borrow();
            if reports.is_empty() {
                update(&ref_.name, ref_.new_oid.get());
            }
            for report in reports.iter() {
                let name = report.ref_name.as_ref().unwrap_or(&ref_.name);
                update(name, report.new_oid.unwrap_or(ref_.new_oid.get()));
            }
        }
        true
    }

    fn set_common_push_options(&mut self, flags: u32) {
        let name = self.helper().name.clone();
        if flags & TRANSPORT_PUSH_DRY_RUN != 0 {
            if self.enable_helper_option("dry-run") != 0 {
                die!("helper {} does not support dry-run", b(&name));
            }
        } else if flags & TRANSPORT_PUSH_CERT_ALWAYS != 0 {
            if self.enable_helper_option(TRANS_OPT_PUSH_CERT) != 0 {
                die!("helper {} does not support --signed", b(&name));
            }
        } else if flags & TRANSPORT_PUSH_CERT_IF_ASKED != 0
            && self.set_helper_option(TRANS_OPT_PUSH_CERT, Some(b"if-asked")) != 0
        {
            die!("helper {} does not support --signed=if-asked", b(&name));
        }
        if flags & TRANSPORT_PUSH_ATOMIC != 0 && self.enable_helper_option(TRANS_OPT_ATOMIC) != 0 {
            die!("helper {} does not support --atomic", b(&name));
        }
        if flags & TRANSPORT_PUSH_FORCE_IF_INCLUDES != 0 && self.enable_helper_option(TRANS_OPT_FORCE_IF_INCLUDES) != 0
        {
            die!("helper {} does not support --{}", b(&name), TRANS_OPT_FORCE_IF_INCLUDES);
        }
        if flags & TRANSPORT_PUSH_OPTIONS != 0 {
            for option in self.push_options.clone().iter().flat_map(StringList::strings) {
                if self.set_helper_option("push-option", Some(option)) != 0 {
                    die!("helper {} does not support 'push-option'", b(&name));
                }
            }
        }
    }

    fn push_refs_with_push(&mut self, remote_refs: &[RefPtr], flags: u32) -> i32 {
        let mirror = flags & TRANSPORT_PUSH_MIRROR != 0;
        if !self.start_helper().push {
            return 1;
        }
        let mut buf = Vec::new();
        let mut cas_options = Vec::new();
        for ref_ in remote_refs {
            let peer = ref_.peer();
            if peer.is_none() && !mirror {
                continue;
            }
            // Check for statuses set by set_ref_status_for_push()
            match ref_.status.get() {
                RefStatus::RejectNonFastForward
                | RefStatus::RejectStale
                | RefStatus::RejectAlreadyExists
                | RefStatus::RejectRemoteUpdated => {
                    if flags & TRANSPORT_PUSH_ATOMIC != 0 {
                        reject_atomic_push(remote_refs, mirror);
                        return 0;
                    }
                    continue;
                }
                RefStatus::UpToDate => continue,
                _ => {}
            }
            if flags & TRANSPORT_PUSH_FORCE != 0 {
                ref_.force.set(true);
            }
            buf.extend_from_slice(b"push ");
            if !ref_.deletion.get() {
                if ref_.force.get() {
                    buf.push(b'+');
                }
                match peer {
                    Some(peer) => buf.extend_from_slice(&peer.name),
                    None => addf!(buf, "{}", ref_.new_oid.get()),
                }
            }
            addf!(buf, ":{}\n", b(&ref_.name));

            // The "--force-with-lease" options without explicit values to expect have
            // already been expanded into the ref->old_oid_expect[] field; we can
            // ignore transport->smart_options->cas altogether and instead can
            // enumerate them from the refs.
            if ref_.expect_old_sha1.get() {
                cas_options.push(xstrfmt!("{}:{}", b(&ref_.name), ref_.old_oid_expect.get()));
            }
        }
        if buf.is_empty() {
            return 0;
        }
        for cas_option in &cas_options {
            self.set_helper_option("cas", Some(cas_option));
        }
        self.set_common_push_options(flags);

        buf.push(b'\n');
        self.helper().sendline(&buf);
        i32::from(!self.push_update_refs_status(remote_refs, flags))
    }

    fn push_refs_with_export(&mut self, remote_refs: &[RefPtr], flags: u32) -> i32 {
        if self.helper().rs.items.is_empty() {
            die!("remote-helper doesn't support push; refspec needed");
        }
        self.set_common_push_options(flags);
        if flags & TRANSPORT_PUSH_FORCE != 0 && self.enable_helper_option("force") != 0 {
            warning!("helper {} does not support '--force'", b(&self.helper().name));
        }
        let repo: &'static Repository = the_repository();
        let data = self.start_helper();
        data.sendline(b"export\n");

        let mut revlist_args = Vec::new();
        for ref_ in remote_refs {
            if let Some(private) = data.private_name(&ref_.name)
                && let Some(oid) = repo_get_oid(repo, &private)
            {
                revlist_args.push([b"^", &private[..]].concat());
                ref_.old_oid.set(oid);
            }
            let Some(peer) = ref_.peer() else { continue };
            if ref_.name != peer.name {
                let refspec = if ref_.deletion.get() {
                    [b":", &ref_.name[..]].concat()
                } else {
                    // Follow symbolic refs (mainly for HEAD).
                    let resolved = get_main_ref_store(repo).resolve_ref_unsafe(&peer.name, RESOLVE_REF_READING);
                    let resolved = resolved.ok().filter(|r| r.flags & REF_ISSYMREF != 0);
                    let name = resolved.map_or_else(|| peer.name.clone(), |r| r.name);
                    [&name[..], b":", &ref_.name].concat()
                };
                revlist_args.push(b"--refspec".to_vec());
                revlist_args.push(refspec);
            }
            if !ref_.deletion.get() {
                revlist_args.push(peer.name.clone());
            }
        }

        let Some(mut exporter) = self.get_exporter(&revlist_args) else { die!("couldn't run fast-export") };
        if finish_command(&mut exporter) != 0 {
            die!("error while running fast-export");
        }
        if !self.push_update_refs_status(remote_refs, flags) {
            return 1;
        }
        if let Some(marks) = &self.helper().export_marks {
            let tmp = [marks, &b".tmp"[..]].concat();
            if rename(&tmp, marks) != 0 {
                warning_errno!("could not rename '{}' to '{}'", b(&tmp), b(marks));
            }
        }
        0
    }

    pub(crate) fn helper_push_refs(&mut self, remote_refs: &[RefPtr], flags: u32) -> i32 {
        if self.process_connect(true) {
            return self.push_refs(remote_refs, flags);
        }
        if remote_refs.is_empty() {
            eprintf!(
                "No refs in common and none specified; doing nothing.\n\
                 Perhaps you should specify a branch.\n"
            );
            return 0;
        }
        let data = self.helper();
        if data.push {
            return self.push_refs_with_push(remote_refs, flags);
        }
        if data.export {
            return self.push_refs_with_export(remote_refs, flags);
        }
        -1
    }

    pub(crate) fn helper_get_refs_list(
        &mut self,
        for_push: bool,
        options: Option<&mut TransportLsRefsOptions>,
    ) -> RefList {
        self.start_helper();
        if self.process_connect(for_push) {
            return self.get_refs_list(for_push, options);
        }
        self.get_refs_list_using_list(for_push)
    }

    fn get_refs_list_using_list(&mut self, for_push: bool) -> RefList {
        self.helper().get_refs_list_called = true;
        if self.start_helper().object_format {
            self.enable_helper_option("object-format");
        }
        let data = self.helper();
        data.sendline(if data.push && for_push { b"list for-push\n" } else { b"list\n" });

        let mut refs = RefList::new();
        let mut hash_algo = self.hash_algo;
        let data = self.helper();
        loop {
            let line = data.recv_string().unwrap_or_else(|| exit(128));
            if line.is_empty() {
                break;
            }
            if line.starts_with(b":") {
                if let Some(value) = line.strip_prefix(b":object-format ") {
                    hash_algo =
                        HashAlgo::by_name(value).unwrap_or_else(|| die!("unsupported object format '{}'", b(value)));
                }
                continue;
            }
            let mut fields = line.splitn(3, |c| *c == b' ');
            let (Some(value), Some(name)) = (fields.next(), fields.next()) else {
                die!("malformed response in ref list: {}", b(&line));
            };
            let ref_ = alloc_ref(name);
            if let Some(target) = value.strip_prefix(b"@") {
                *ref_.symref.borrow_mut() = Some(target.to_vec());
            } else if !value.starts_with(b"?") {
                // As in C, what precedes an invalid digit counts.
                let mut raw = vec![0; hash_algo.rawsz()];
                for (byte, digits) in raw.iter_mut().zip(value.chunks(2)) {
                    let Some(decoded) = hex2chr(digits) else { break };
                    *byte = decoded;
                }
                ref_.old_oid.set(ObjectId::from_raw(&raw, hash_algo));
            }
            if fields.next().is_some_and(|attrs| attrs.split(|c| *c == b' ').any(|attr| attr == b"unchanged")) {
                ref_.status.set(RefStatus::UpToDate);
                ref_.old_oid.set(read_ref(name));
            }
            refs.push(ref_);
        }
        debug!("Debug: Read ref listing.\n");
        self.hash_algo = hash_algo;
        for ref_ in &refs {
            resolve_remote_symref(ref_, &refs);
        }
        refs
    }

    pub(crate) fn helper_get_bundle_uri(&mut self) -> i32 {
        self.start_helper();
        if self.process_connect(false) {
            return self.get_bundle_uri();
        }
        -1
    }
}

/// Linux pipes can buffer 65536 bytes at once (and most platforms can buffer
/// less), so attempt reads and writes with up to that size.
const BUFFERSIZE: usize = 65536;

static TRANSFER_DEBUG: AtomicBool = AtomicBool::new(false);

/// Prints a debug message of the bidirectional transfer loop.
macro_rules! transfer_debug {
    ($($arg:tt)*) => {
        if TRANSFER_DEBUG.load(Relaxed) {
            eprintf!("Transfer loop debugging: {}\n", format!($($arg)*));
        }
    };
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StreamState {
    /// More data may be coming in this direction.
    Transferring,
    /// No more data coming in this direction, flushing rest of data.
    Flushing,
    /// Transfer in this direction finished.
    Finished,
}

/// Unidirectional transfer.
struct UnidirectionalTransfer {
    src: i32,
    dest: i32,
    dest_is_sock: bool,
    state: StreamState,
    buf: Vec<u8>,
    src_name: &'static str,
    dest_name: &'static str,
}

impl UnidirectionalTransfer {
    fn new(src: i32, dest: i32, dest_is_sock: bool, src_name: &'static str, dest_name: &'static str) -> Self {
        let state = StreamState::Transferring;
        UnidirectionalTransfer { src, dest, dest_is_sock, state, buf: Vec::new(), src_name, dest_name }
    }

    /// Closes the target (for writing) if transfer has finished.
    fn close_if_finished(&mut self) {
        if self.state == StreamState::Flushing && self.buf.is_empty() {
            self.state = StreamState::Finished;
            if self.dest_is_sock {
                // SAFETY: only takes a descriptor.
                unsafe { libc::shutdown(self.dest, libc::SHUT_WR) };
            } else {
                close(self.dest);
            }
            transfer_debug!("Closed {}.", self.dest_name);
        }
    }

    /// Tries to read data from source into buffer. If buffer is full, no data is
    /// read. Returns whether it succeeded.
    fn do_read(&mut self) -> bool {
        let used = self.buf.len();
        if used == BUFFERSIZE {
            return true; // No space for more.
        }
        transfer_debug!("{} is readable", self.src_name);
        self.buf.resize(BUFFERSIZE, 0);
        let bytes = xread(self.src, &mut self.buf[used..]);
        self.buf.truncate(used + usize::try_from(bytes).unwrap_or(0));
        if bytes < 0 {
            error_errno!("read({}) failed", self.src_name);
            return false;
        }
        if bytes == 0 {
            transfer_debug!("{} EOF (with {} bytes in buffer)", self.src_name, used);
            self.state = StreamState::Flushing;
        } else {
            transfer_debug!("Read {} bytes from {} (buffer now at {})", bytes, self.src_name, self.buf.len());
        }
        true
    }

    /// Tries to write data from buffer into destination. If buffer is empty, no
    /// data is written. Returns whether it succeeded.
    fn do_write(&mut self) -> bool {
        if self.buf.is_empty() {
            return true; // Nothing to write.
        }
        transfer_debug!("{} is writable", self.dest_name);
        let bytes = xwrite(self.dest, &self.buf);
        let Ok(written) = usize::try_from(bytes) else {
            error_errno!("write({}) failed", self.dest_name);
            return false;
        };
        if written > 0 {
            self.buf.drain(..written);
            transfer_debug!("Wrote {} bytes to {} (buffer now at {})", written, self.dest_name, self.buf.len());
        }
        true
    }

    /// `udt_copy_task_routine()`
    fn copy(mut self) -> bool {
        while self.state != StreamState::Finished {
            if self.state == StreamState::Transferring && !self.do_read() || !self.do_write() {
                return false;
            }
            self.close_if_finished();
        }
        true
    }
}

/// Copies data from stdin to output and from input to stdout simultaneously.
/// Returns 0 on success, 1 on failure.
pub fn bidirectional_transfer_loop(input: i32, output: i32) -> i32 {
    TRANSFER_DEBUG.store(getenv("GIT_TRANSLOOP_DEBUG").is_some(), Relaxed);
    let ptg = UnidirectionalTransfer::new(input, 1, false, "remote input", "stdout");
    let gtp = UnidirectionalTransfer::new(0, output, input == output, "stdin", "remote output");
    let spawn = |transfer: UnidirectionalTransfer| {
        std::thread::Builder::new()
            .spawn(move || transfer.copy())
            .unwrap_or_else(|err| die!("can't start thread for copying data: {}", io_strerror(&err)))
    };
    // Spawn the transfer tasks and then wait for them.
    let threads = [("Git to program copy", spawn(gtp)), ("Program to git copy", spawn(ptg))];
    let mut ret = 0;
    for (name, thread) in threads {
        if !thread.join().unwrap_or(false) {
            error!("{} thread failed", name);
            ret = 1;
        }
    }
    ret
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forced_helpers() {
        assert_eq!(remove_ext_force(b"ext::cmd arg"), b"cmd arg");
        assert_eq!(remove_ext_force(b"http://host"), b"http://host");
        assert_eq!(remove_ext_force(b"path"), b"path");
    }

    #[test]
    fn push_reports() {
        let refs: RefList = ["refs/heads/a", "refs/heads/b"].map(alloc_ref).into();
        let mut state = PushUpdateRefState { hint: 0, report: false, new_report: false };
        for line in [
            "ok refs/heads/b",
            "option refname refs/heads/c",
            "option forced-update",
            "ok refs/heads/b",
            "option refname refs/heads/d",
            "error refs/heads/a non-fast forward",
        ] {
            push_update_ref_status(line.as_bytes(), &mut state, &refs);
        }
        let reports = refs[1].report.borrow();
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].ref_name.as_deref(), Some(&b"refs/heads/c"[..]));
        assert!(reports[0].forced_update && !reports[1].forced_update);
        assert_eq!(refs[0].status.get(), RefStatus::RejectNonFastForward);
        assert_eq!(*refs[0].remote_status.borrow(), None);
        push_update_ref_status(b"error refs/heads/a \"quoted \\\"why\\\"\"", &mut state, &refs);
        assert_eq!(refs[0].remote_status.borrow().as_deref(), Some(&b"quoted \"why\""[..]));
    }
}
