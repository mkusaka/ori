//! Command-owned Trace2 streams. Keep the observations private until we
//! know that the driver has not refused this invocation.
use fori_core::trace::target;

use fori_core::{FileDigest, HashKind, Sha1, trace::Event};
use fori_repo::{Config, DiscoverOptions, Layout, Pattern, Scope};
use jiff::Timestamp;
use std::path::Path;
use std::{
    env,
    ffi::{OsStr, OsString},
    fmt::Write,
    os::unix::ffi::OsStrExt,
    sync::{Mutex, OnceLock},
    time::Instant,
};

static ACTIVE: OnceLock<Mutex<Session>> = OnceLock::new();

fn with(f: impl FnOnce(&mut Session)) {
    if let Some(active) = ACTIVE.get()
        && let Ok(mut session) = active.lock()
    {
        f(&mut session);
    }
}

fn setting(config: &Config, var: &str, key: &str) -> Option<String> {
    env::var(var).ok().or_else(|| {
        if key.is_empty() {
            return None;
        }
        config.raw(key)?;
        config
            .entries()
            .rev()
            .find(|(src, k, _)| matches!(src.scope, Scope::System | Scope::Global) && *k == key.as_bytes())
            .and_then(|(_, _, v)| v.map(|b| String::from_utf8_lossy(b).into_owned()))
    })
}

fn selectors(value: &str) -> impl Iterator<Item = &str> {
    value.split(',').map(str::trim_ascii).filter(|s| !s.is_empty())
}

fn enabled(value: &str) -> bool {
    !["", "0", "false", "no", "off"].iter().any(|v| value.eq_ignore_ascii_case(v))
}

#[derive(Default)]
struct Stream {
    target: String,
    brief: bool,
    lines: Vec<String>,
}

impl Stream {
    fn new(cfg: &Config, var: &str, key: &str, brief_var: &str, brief_key: &str) -> Self {
        // A target is not a config boolean. For instance, "off" is an
        // invalid filename that Git diagnoses rather than silently ignoring.
        let Some(target) =
            setting(cfg, var, key).filter(|s| !s.is_empty() && s != "0" && !s.eq_ignore_ascii_case("false"))
        else {
            return Self::default();
        };
        let brief = setting(cfg, brief_var, brief_key).is_some_and(|s| enabled(&s));
        Self { target, brief, lines: Vec::new() }
    }
    fn on(&self) -> bool {
        !self.target.is_empty()
    }
}

struct Session {
    normal: Stream,
    perf: Stream,
    event: Stream,
    setup: Stream,
    legacy: Stream,
    packets: Stream,
    refs: Stream,
    encoding: Stream,
    bloom: Option<[usize; 4]>,
    pack: bool,
    pack_target: Option<String>,
    spool: Option<std::io::Result<std::fs::File>>,
    performance: Stream,
    sid: String,
    main_thread: std::thread::ThreadId,
    worktree: Option<std::path::PathBuf>,
    hierarchy: String,
    listed_params: bool,
    start: Instant,
    limit: usize,
    nesting: usize,
    debug: bool,
    redact: bool,
}

fn sid() -> String {
    let parent = env::var("GIT_TRACE2_PARENT_SID").unwrap_or_default();
    let host = fori_repo::hostname().map_or_else(
        || "Localhost".to_owned(),
        |host| {
            let mut digest = <Sha1 as HashKind>::File::default();
            digest.update(host.as_bytes());
            format!("H{:.8}", digest.finish().to_string())
        },
    );
    let stamp = Timestamp::now().strftime("%Y%m%dT%H%M%S%.6fZ").to_string();
    let sep = if parent.is_empty() { "" } else { "/" };
    format!("{parent}{sep}{stamp}-{host}-P{:08x}", std::process::id())
}

fn json(text: &str) -> String {
    let mut result = String::from("\"");
    for c in text.chars() {
        match c {
            '\\' | '"' => {
                result.push('\\');
                result.push(c);
            }
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            c if c < ' ' => {
                let _ = write!(result, "\\u{:04x}", u32::from(c));
            }
            _ => result.push(c),
        }
    }
    result.push('"');
    result
}

fn redact(text: &str) -> String {
    let mut out = String::new();
    let mut tail = text;
    while let Some((before, rest)) = tail.split_once("://") {
        out.push_str(before);
        out.push_str("://");
        let authority = rest.split(['/', '?', '#', ' ', '\t', '\n']).next().unwrap_or_default();
        if let Some((info, _)) = authority.rsplit_once('@')
            && let Some((user, _)) = info.split_once(':')
        {
            out.push_str(user);
            out.push_str(":<REDACTED>");
            tail = rest.strip_prefix(info).unwrap_or(rest);
        } else {
            tail = rest;
        }
    }
    out.push_str(tail);
    out
}

pub(super) fn alias<'a>(name: &OsStr, args: impl Iterator<Item = &'a OsStr>, shell: bool) {
    with(|s| {
        let name = name.to_string_lossy();
        let (words, argv) = s.argv(args);
        s.record(
            "alias",
            &format!("alias {name} -> {words}"),
            &format!("alias:{name} argv:[{words}]"),
            &format!("\"alias\":{},\"argv\":{argv}", json(&name)),
            Default::default(),
        );
        if shell {
            s.name("_run_shell_alias_");
        } else if s.legacy.on() {
            s.legacy
                .lines
                .push(format!("{}trace: alias expansion: {name} => {words}\n", legacy_prefix(s.legacy.brief)));
        }
    });
}

pub(super) fn alias_query() {
    with(|s| s.name("_run_git_alias_"));
}

pub(super) fn legacy(message: std::fmt::Arguments<'_>) {
    with(|s| {
        if s.legacy.on() {
            s.legacy.lines.push(format!("{}{message}\n", legacy_prefix(s.legacy.brief)));
        }
    });
}

pub(super) fn local(config: &Config) {
    with(|s| s.params(config, true, None));
}

pub(super) struct Setup<'a> {
    pub layout: &'a Layout,
    pub cwd: &'a Path,
    pub explicit: Option<&'a OsStr>,
}

pub(super) fn implicit_bare(config: &Config, path: &Path) {
    if ACTIVE.get().is_none() {
        begin(config, None, "", None);
    }
    with(|s| {
        s.observe(Event::Data { category: "setup", key: "implicit-bare-repository", value: &path.to_string_lossy() })
    });
}

pub(super) fn early(cwd: &Path, options: DiscoverOptions<'_>, name: &str) -> fori_core::Result<()> {
    begin(&Config::early(cwd)?, None, name, Some((cwd, options)));
    Ok(())
}

pub(super) fn begin(
    config: &Config,
    layout: Option<Setup<'_>>,
    name: &str,
    lookup: Option<(&Path, DiscoverOptions<'_>)>,
) {
    if ACTIVE.get().is_some() {
        with(|s| {
            if let Some(layout) = layout {
                s.repository(layout);
            }
            s.name(name);
            if !s.listed_params {
                s.params(config, false, lookup);
            }
        });
        return;
    }
    let normal = Stream::new(config, "GIT_TRACE2", "trace2.normaltarget", "GIT_TRACE2_BRIEF", "trace2.normalbrief");
    let perf = Stream::new(config, "GIT_TRACE2_PERF", "trace2.perftarget", "GIT_TRACE2_PERF_BRIEF", "trace2.perfbrief");
    let event =
        Stream::new(config, "GIT_TRACE2_EVENT", "trace2.eventtarget", "GIT_TRACE2_EVENT_BRIEF", "trace2.eventbrief");
    let legacy = Stream::new(config, "GIT_TRACE", "", "GIT_TRACE_BARE", "");
    let setup = Stream::new(config, "GIT_TRACE_SETUP", "", "GIT_TRACE_BARE", "");
    let performance = Stream::new(config, "GIT_TRACE_PERFORMANCE", "", "GIT_TRACE_BARE", "");
    let pack_target = env::var("GIT_TRACE_PACKFILE").ok().filter(|s| enabled(s));
    let packets = Stream::new(config, "GIT_TRACE_PACKET", "", "GIT_TRACE_BARE", "");
    let encoding = Stream::new(config, "GIT_TRACE_WORKING_TREE_ENCODING", "", "GIT_TRACE_BARE", "");
    let refs = Stream::new(config, "GIT_TRACE_REFS", "", "GIT_TRACE_BARE", "");
    let advertise = config.boolean("transfer.advertisesid", false).unwrap_or(false);
    if !(normal.on()
        || perf.on()
        || event.on()
        || setup.on()
        || legacy.on()
        || performance.on()
        || pack_target.is_some()
        || packets.on()
        || encoding.on()
        || refs.on())
    {
        if advertise {
            fori_core::trace::advertise(sid());
        }
        return;
    }
    let mut s = Session {
        normal,
        perf,
        event,
        setup,
        legacy,
        packets,
        refs,
        encoding,
        bloom: None,
        pack: false,
        pack_target,
        spool: None,
        performance,
        start: Instant::now(),
        sid: sid(),
        main_thread: std::thread::current().id(),
        worktree: None,
        hierarchy: env::var("GIT_TRACE2_PARENT_NAME").unwrap_or_default(),
        listed_params: false,
        nesting: setting(config, "GIT_TRACE2_EVENT_NESTING", "trace2.eventnesting")
            .and_then(|v| v.parse().ok())
            .filter(|&n| n > 0)
            .unwrap_or(2),
        limit: setting(config, "GIT_TRACE2_MAX_FILES", "trace2.maxfiles")
            .and_then(|v| v.parse().ok())
            .unwrap_or_default(),
        debug: setting(config, "GIT_TRACE2_DST_DEBUG", "trace2.destinationdebug").is_some_and(|s| enabled(&s)),
        redact: env::var("GIT_TRACE2_REDACT").map_or(true, |v| enabled(&v)),
    };
    let (args, argv) = s.argv(env::args_os().collect::<Vec<_>>().iter().map(OsString::as_os_str));
    s.record("version", "version 2.98.0", "2.98.0", r#""evt":"4","exe":"2.98.0""#, Default::default());
    s.record("start", &format!("start {args}"), &args, &format!("\"argv\":{argv}"), s.timed());
    if cfg!(target_os = "linux") && (s.normal.on() || s.event.on() || s.perf.on()) {
        s.ancestry();
    }
    if let Some(layout) = layout {
        s.repository(layout);
    }
    if !name.is_empty() {
        s.name(name);
        s.params(config, false, lookup);
    }
    if advertise {
        fori_core::trace::advertise(s.sid.clone());
    }
    if s.encoding.on() || s.legacy.on() {
        fori_core::trace::install_encoding(|context, path, label, bytes| {
            with(|s| {
                let label = String::from_utf8_lossy(label);
                if context == "roundtrip" {
                    if s.legacy.on() {
                        s.legacy.lines.push(format!(
                            "{}Checking roundtrip encoding for {label}...\n",
                            legacy_prefix(s.legacy.brief)
                        ));
                    }
                } else if s.encoding.on() {
                    let path = String::from_utf8_lossy(path);
                    let mut line =
                        format!("{}{context} ({path}, considered {label}):\n", legacy_prefix(s.encoding.brief));
                    for (i, &byte) in bytes.iter().enumerate() {
                        let ch = if byte.is_ascii_graphic() { char::from(byte) } else { ' ' };
                        let end = if i % 8 == 7 || i + 1 == bytes.len() { '\n' } else { ' ' };
                        let _ = write!(line, "| \x1b[2m{i:2}:\x1b[0m {byte:2x} \x1b[2m{ch}\x1b[0m{end}");
                    }
                    line.push('\n');
                    s.encoding.lines.push(line);
                }
            })
        });
    }
    if s.refs.on() {
        fori_core::trace::install_refs(|line| {
            with(|s| s.refs.lines.push(format!("{}{line}\n", legacy_prefix(s.refs.brief))))
        });
    }
    if s.perf.on() || s.event.on() {
        fori_core::trace::install_metrics(|category, key, values| with(|s| s.metrics(category, key, values)));
        fori_core::trace::install_bloom(|stats| {
            with(|s| {
                let values = [stats.missing, stats.maybe, stats.negative, stats.false_positive];
                for (sum, n) in s.bloom.get_or_insert([0; 4]).iter_mut().zip(values) {
                    *sum = sum.saturating_add(n);
                }
            })
        });
    }
    if s.pack_target.is_some() {
        fori_core::trace::install_pack(|bytes| {
            with(|s| {
                use std::io::Write;
                // Unlink the private spool immediately. A late refusal must not
                // create the destination or retain the pack in memory.
                let spool = s.spool.get_or_insert_with(|| {
                    let tmp = fori_core::TempFile::new(&env::temp_dir(), fori_core::FileMode::Private)
                        .map_err(|_| std::io::Error::other("cannot stage pack trace"))?;
                    tmp.file().try_clone()
                });
                if let Ok(file) = spool
                    && let Err(err) = file.write_all(bytes)
                {
                    *spool = Err(err);
                }
            })
        });
    }
    if s.packets.on() {
        fori_core::trace::install_packet(|out, bytes| with(|s| s.packet(out, bytes)));
    }
    if ACTIVE.set(Mutex::new(s)).is_ok() {
        fori_core::trace::install(|e| with(|s| s.observe(e)));
    }
}

#[derive(Default)]
struct Columns<'a> {
    abs: Option<f64>,
    rel: Option<f64>,
    category: &'a str,
    repo: &'a str,
    nesting: usize,
}

thread_local! {
    static REGIONS: std::cell::RefCell<Vec<Instant>> = const { std::cell::RefCell::new(Vec::new()) };
}

impl Session {
    fn timed(&self) -> Columns<'static> {
        Columns { abs: Some(self.start.elapsed().as_secs_f64()), ..Default::default() }
    }

    fn argv<'a>(&self, args: impl Iterator<Item = &'a OsStr>) -> (String, String) {
        let args: Vec<_> = args
            .map(|v| if self.redact { OsString::from(redact(&v.to_string_lossy())) } else { v.to_owned() })
            .collect();
        let bytes = crate::alias::trace_line("", args.iter().map(OsString::as_os_str));
        let words = String::from_utf8_lossy(&bytes).trim_start_matches("trace: : ").trim_end().to_owned();
        let array = args.iter().map(|s| json(&s.to_string_lossy())).collect::<Vec<_>>().join(",");
        (words, format!("[{array}]"))
    }

    fn event_header(&self, kind: &str, thread: &str, now: Timestamp, line: u32) -> String {
        let mut text = format!(r#"{{"event":"{kind}","sid":{},"thread":{}"#, json(&self.sid), json(thread));
        if !self.event.brief || matches!(kind, "version" | "atexit") {
            let _ = write!(text, ",\"time\":\"{now:.6}\"");
        }
        if !self.event.brief {
            let _ = write!(text, ",\"file\":\"trace.rs\",\"line\":{line}");
        }
        text
    }

    #[track_caller]
    fn record(&mut self, kind: &str, normal: &str, perf: &str, fields: &str, cols: Columns<'_>) {
        let now = Timestamp::now();
        let current = std::thread::current();
        let fallback;
        let thread = if current.id() == self.main_thread {
            "main"
        } else {
            fallback = format!("{:?}", current.id());
            current.name().unwrap_or(&fallback)
        };
        let location = std::panic::Location::caller();
        let line = location.line();
        let header = |width| {
            let time = now.to_zoned_datetime(jiff::tz::TimeZone::system());
            format!("{} {:<width$}", time.strftime("%H:%M:%S%.6f"), format!("trace.rs:{line}"))
        };
        if self.normal.on() && !normal.is_empty() {
            let prefix = if self.normal.brief { String::new() } else { header(34) };
            self.normal.lines.push(format!("{prefix}{normal}\n"));
        }
        if self.perf.on() {
            let prefix = if self.perf.brief { String::new() } else { format!("{} | ", header(28)) };
            let depth = self.sid.matches('/').count();
            let time = |t: Option<f64>| t.map_or_else(String::new, |v| format!("{v:.6}"));
            self.perf.lines.push(format!(
                "{prefix}d{depth} | {:24} | {kind:12} | {:3} | {:>9} | {:>9} | {:12.12} | {perf}\n",
                thread,
                cols.repo,
                time(cols.abs),
                time(cols.rel),
                cols.category
            ));
        }
        if self.event.on() && cols.nesting <= self.nesting {
            let mut text = self.event_header(kind, thread, now, line);
            if !cols.repo.is_empty() && kind != "def_repo" {
                text.push_str(",\"repo\":1");
            }
            if let Some(t) = cols.abs
                && matches!(kind, "start" | "exit" | "atexit" | "data" | "data_json")
            {
                let _ = write!(text, ",\"t_abs\":{t:.6}");
            }
            if let Some(t) = cols.rel {
                let _ = write!(text, ",\"t_rel\":{t:.6}");
            }
            let _ = writeln!(text, ",{fields}}}");
            self.event.lines.push(text);
        }
    }

    fn ancestry(&mut self) {
        let Some(parent) = rustix::process::getppid() else { return };
        let mut pid = parent.as_raw_nonzero().get();
        let mut seen = std::collections::HashSet::new();
        let mut names = Vec::new();
        while pid > 0 && seen.insert(pid) {
            let Ok(raw) = std::fs::read(format!("/proc/{pid}/stat")) else { break };
            let stat = String::from_utf8_lossy(&raw);
            // comm is unescaped: spaces and closing parentheses are legal.
            let Some((_, rest)) = stat.split_once('(') else { break };
            let Some((name, fields)) = rest.rsplit_once(')') else { break };
            let Some(next) = fields.split_ascii_whitespace().nth(1).and_then(|p| p.parse().ok()) else { break };
            names.push(name.to_owned());
            pid = next;
        }
        if !names.is_empty() {
            let array = names.iter().map(|n| json(n)).collect::<Vec<_>>().join(",");
            self.record(
                "cmd_ancestry",
                &format!("cmd_ancestry {}", names.join(" <- ")),
                &format!("ancestry:[{}]", names.join(" ")),
                &format!("\"ancestry\":[{array}]"),
                Default::default(),
            );
        }
    }

    fn name(&mut self, name: &str) {
        if !self.hierarchy.is_empty() {
            self.hierarchy.push('/');
        }
        self.hierarchy.push_str(name);
        let label = format!("{name} ({})", self.hierarchy);
        self.record(
            "cmd_name",
            &format!("cmd_name {label}"),
            &label,
            &format!("\"name\":{},\"hierarchy\":{}", json(name), json(&self.hierarchy)),
            Default::default(),
        );
    }

    fn params(&mut self, cfg: &Config, local_only: bool, lookup: Option<(&Path, DiscoverOptions<'_>)>) {
        self.listed_params = true;
        if !(self.normal.on() || self.event.on() || self.perf.on()) {
            return;
        }
        if let Some(keys) = setting(cfg, "GIT_TRACE2_CONFIG_PARAMS", "trace2.configparams")
            && selectors(&keys).next().is_some()
        {
            let patterns: Vec<_> = selectors(&keys).map(|k| Pattern::new(k.as_bytes(), false, true)).collect();
            // Early and projected commands may not have loaded the selected
            // values. Never use the additional read for selectors or policy.
            let full = lookup.and_then(|(cwd, options)| Config::trace_values(cwd, &options).ok());
            let values = full.as_ref().unwrap_or(cfg);
            for (src, k, v) in values.entries().filter(|(_, k, _)| patterns.iter().any(|p| p.matches(k))) {
                if src.scope == Scope::Worktree || (local_only && src.scope != Scope::Local) {
                    continue;
                }
                let scope = format!("{:?}", src.scope).to_ascii_lowercase();
                self.param(&scope, &String::from_utf8_lossy(k), v.map(String::from_utf8_lossy).as_deref());
            }
        }
        if !local_only && let Some(keys) = setting(cfg, "GIT_TRACE2_ENV_VARS", "trace2.envvars") {
            for key in selectors(&keys).filter(|k| !k.contains('=')) {
                if let Some(v) = env::var_os(key) {
                    self.param("command", key, Some(&v.to_string_lossy()));
                }
            }
        }
    }

    fn param(&mut self, scope: &str, key: &str, value: Option<&str>) {
        let category = format!("scope:{scope}");
        let mut fields = format!("\"scope\":{},\"param\":{}", json(scope), json(key));
        let mut normal = format!("def_param {category} {key}");
        let mut perf = key.to_owned();
        if let Some(v) = value {
            let v = if self.redact { redact(v) } else { v.to_owned() };
            let _ = write!(fields, ",\"value\":{}", json(&v));
            let _ = write!(normal, "={v}");
            let _ = write!(perf, ":{v}");
        }
        self.record("def_param", &normal, &perf, &fields, Columns { category: &category, ..Default::default() });
    }

    fn repository(&mut self, Setup { layout, cwd, explicit }: Setup<'_>) {
        if let Some(tree) = &layout.worktree {
            self.worktree = Some(tree.clone());
            let path = tree.to_string_lossy();
            self.record(
                "def_repo",
                &format!("worktree {path}"),
                &format!("worktree:{path}"),
                &format!("\"repo\":1,\"worktree\":{}", json(&path)),
                Columns { repo: "r1", ..Default::default() },
            );
        }
        if self.setup.on() {
            let root = layout.worktree.as_deref().filter(|tree| cwd.starts_with(tree)).unwrap_or(cwd);
            // Explicit spellings survive only when discovery stayed in cwd
            // and the argument named the directory itself, not a gitfile.
            let git = match explicit {
                Some(path) if cwd == root && !cwd.join(path).is_file() => Path::new(path),
                None if layout.git_dir == root.join(".git")
                    && !cwd.starts_with(&layout.git_dir)
                    && (cwd == root || env::var_os("GIT_WORK_TREE").is_none()) =>
                {
                    Path::new(".git")
                }
                None if layout.git_dir == root => Path::new("."),
                _ => &layout.git_dir,
            };
            let common = if layout.common_dir == layout.git_dir { git } else { &layout.common_dir };
            let tree = layout.worktree.as_ref().map_or_else(|| "(null)".into(), |p| p.display().to_string());
            let prefix =
                if layout.prefix.is_empty() { "(null)".into() } else { String::from_utf8_lossy(&layout.prefix) };
            for (key, value) in [
                ("git_dir", git.display().to_string()),
                ("git_common_dir", common.display().to_string()),
                ("worktree", tree),
                ("cwd", root.display().to_string()),
                ("prefix", prefix.into_owned()),
            ] {
                self.setup.lines.push(format!("{}setup: {key}: {value}\n", legacy_prefix(self.setup.brief)));
            }
        }
    }

    fn packet(&mut self, outgoing: bool, bytes: &[u8]) {
        let name = fori_core::trace::packet_identity().or_else(|| self.hierarchy.rsplit('/').next()).unwrap_or("git");
        let direction = if outgoing { '>' } else { '<' };
        let mut line = format!("{}packet: {name:>12}{direction} ", legacy_prefix(self.packets.brief));
        if bytes.starts_with(b"PACK") || bytes.starts_with(b"\x01PACK") {
            self.pack = true;
            line.push_str("PACK ...");
        } else if self.pack && bytes.first() == Some(&1) {
            return;
        } else {
            if bytes == b"0000" {
                self.pack = false;
            }
            for &b in bytes {
                match b {
                    b'\n' => (),
                    32..=126 => line.push(char::from(b)),
                    _ => {
                        let _ = write!(line, "\\{b:o}");
                    }
                }
            }
        }
        line.push('\n');
        self.packets.lines.push(line);
    }

    fn metrics(&mut self, category: &str, key: &str, values: &[(&str, u64)]) {
        let mut value = String::from("{");
        for (i, (name, n)) in values.iter().enumerate() {
            if i != 0 {
                value.push(',');
            }
            let _ = write!(value, "{}:{n}", json(name));
        }
        value.push('}');
        REGIONS.with_borrow(|regions| {
            let nesting = regions.len().saturating_add(1);
            let indent = "..".repeat(regions.len());
            let rel = Some(regions.last().unwrap_or(&self.start).elapsed().as_secs_f64());
            self.record(
                "data_json",
                "",
                &format!("{indent}{key}:{value}"),
                &format!(r#""nesting":{nesting},"category":{},"key":{},"value":{value}"#, json(category), json(key)),
                Columns { repo: "r1", category, nesting, rel, ..self.timed() },
            );
        });
    }

    fn observe(&mut self, event: Event<'_>) {
        match event {
            Event::ChildStart { id, class, command } => {
                if self.normal.on() || self.perf.on() || self.event.on() {
                    command.env("GIT_TRACE2_PARENT_SID", &self.sid).env("GIT_TRACE2_PARENT_NAME", &self.hierarchy);
                }
                use fori_core::trace::ChildClass;
                let (class, shell, hook) = match class {
                    ChildClass::Named(name) => (name, matches!(name, "shell_alias" | "subprocess"), None),
                    ChildClass::Hook { name, shell } => ("hook", shell, Some(name)),
                };
                let prepared = || std::iter::once(command.get_program()).chain(command.get_args());
                let (words, argv) = match class {
                    "shell_alias" | "hook" if shell => self.argv(command.get_args().skip(2)),
                    "subprocess" => self.argv(subprocess_argv(command)),
                    // Both the program and its arguments may come from --config-env.
                    "browser" => self.argv(std::iter::once(OsStr::new("<REDACTED>"))),
                    _ => self.argv(prepared()),
                };
                if self.legacy.on() {
                    if matches!(class, "dashed" | "git_alias") {
                        self.legacy.lines.push(format!("{}trace: exec: {words}\n", legacy_prefix(self.legacy.brief)));
                    }
                    self.legacy
                        .lines
                        .push(format!("{}trace: run_command: {words}\n", legacy_prefix(self.legacy.brief)));
                    if shell {
                        let (actual, _) = self.argv(prepared());
                        self.legacy
                            .lines
                            .push(format!("{}trace: start_command: {actual}\n", legacy_prefix(self.legacy.brief)));
                    }
                }
                let indent = REGIONS.with_borrow(|regions| "..".repeat(regions.len()));
                let mut perf = format!("{indent}[ch{id}] class:{class}");
                let mut fields = format!("\"child_id\":{id},\"child_class\":{}", json(class));
                if let Some(name) = hook {
                    let _ = write!(perf, " hook:{name}");
                    let _ = write!(fields, ",\"hook_name\":{}", json(name));
                }
                let _ = write!(perf, " argv:[{words}]");
                let _ = write!(fields, ",\"use_shell\":{shell},\"argv\":{argv}");
                self.record("child_start", &format!("child_start[{id}] {words}"), &perf, &fields, self.timed());
                if matches!(class, "git_alias" | "shell_alias") {
                    // Shared append destinations must see the resolver before the
                    // child. Directory targets get one complete file per session.
                    for (key, stream) in [
                        ("GIT_TRACE2", &mut self.normal),
                        ("GIT_TRACE2_PERF", &mut self.perf),
                        ("GIT_TRACE2_EVENT", &mut self.event),
                        ("GIT_TRACE", &mut self.legacy),
                    ] {
                        let path = &stream.target;
                        if !stream.on() || Path::new(path).is_dir() || target::socket_path(path).is_some() {
                            continue;
                        }
                        if let Err(e) = target::publish_with_discard(path, "", 0, &stream.lines, || None) {
                            destination_error(key, path, e, key != "GIT_TRACE", self.debug);
                            stream.target.clear();
                        }
                        stream.lines.clear();
                    }
                }
            }
            Event::ChildExit { id, pid, code, start } => {
                let t = start.elapsed().as_secs_f64();
                let indent = REGIONS.with_borrow(|regions| "..".repeat(regions.len()));
                self.record(
                    "child_exit",
                    &format!("child_exit[{id}] pid:{pid} code:{code} elapsed:{t:.6}"),
                    &format!("{indent}[ch{id}] pid:{pid} code:{code}"),
                    &format!("\"child_id\":{id},\"pid\":{pid},\"code\":{code}"),
                    Columns { rel: Some(t), ..self.timed() },
                );
            }
            Event::Mode(mode) => self.record(
                "cmd_mode",
                &format!("cmd_mode {mode}"),
                mode,
                &format!("\"name\":{}", json(mode)),
                Default::default(),
            ),
            Event::Region { category, label, leaving, detail } => REGIONS.with_borrow_mut(|regions| {
                let (kind, rel) = if leaving {
                    ("region_leave", regions.pop().map(|start| start.elapsed().as_secs_f64()))
                } else {
                    ("region_enter", None)
                };
                let nesting = regions.len().saturating_add(1);
                let indent = "..".repeat(regions.len());
                let mut perf = format!("{indent}label:{label}");
                let mut fields =
                    format!("\"nesting\":{nesting},\"category\":{},\"label\":{}", json(category), json(label));
                if category == "hook" {
                    if !leaving {
                        let jobs = match detail {
                            Some(fori_core::trace::Detail::Number(n)) => n,
                            _ => 1,
                        };
                        let _ = write!(perf, " max:{jobs}");
                        let _ = write!(fields, ",\"msg\":\"max:{jobs}\"");
                    }
                } else if let Some(fori_core::trace::Detail::Number(n)) = detail {
                    let _ = write!(perf, " {n}");
                    let _ = write!(fields, ",\"msg\":\"{n}\"");
                }
                if let Some(fori_core::trace::Detail::Path(path)) = detail {
                    let path = self
                        .worktree
                        .as_ref()
                        .and_then(|root| path.strip_prefix(root).ok())
                        .unwrap_or(path)
                        .to_string_lossy();
                    if self.performance.on()
                        && category == "index"
                        && label == "do_read_index"
                        && let Some(seconds) = rel
                    {
                        self.performance.lines.push(format!(
                            "{}performance: {seconds:.9} s:  read cache {path}\n",
                            legacy_prefix(self.performance.brief)
                        ));
                    }
                    let _ = write!(perf, " {path}");
                    let _ = write!(fields, ",\"msg\":{}", json(&path));
                }
                let repo = if matches!(
                    category,
                    "index" | "status" | "dir" | "pack-objects" | "fetch-pack" | "negotiation_v2"
                ) && self.worktree.is_some()
                {
                    "r1"
                } else {
                    ""
                };
                self.record(kind, "", &perf, &fields, Columns { category, nesting, rel, repo, ..self.timed() });
                if !leaving {
                    regions.push(Instant::now());
                }
            }),
            Event::Data { category, key, value } => REGIONS.with_borrow(|regions| {
                let nesting = regions.len().saturating_add(1);
                let indent = "..".repeat(regions.len());
                let rel = Some(regions.last().unwrap_or(&self.start).elapsed().as_secs_f64());
                let repo = if matches!(
                    category,
                    "index"
                        | "paint_down_to_common"
                        | "promisor"
                        | "read_directory"
                        | "commit-graph"
                        | "pack-objects"
                        | "negotiation_v2"
                        | "connectivity"
                ) && self.worktree.is_some()
                {
                    "r1"
                } else {
                    ""
                };
                self.record(
                    "data",
                    "",
                    &format!("{indent}{key}:{value}"),
                    &format!(
                        "\"nesting\":{nesting},\"category\":{},\"key\":{},\"value\":{}",
                        json(category),
                        json(key),
                        json(value)
                    ),
                    Columns { category, nesting, rel, repo, ..self.timed() },
                );
            }),
            Event::Parallel(jobs) => {
                if self.legacy.on() {
                    self.legacy.lines.push(format!(
                        "{}run_processes_parallel: preparing to run up to {jobs} tasks\n",
                        legacy_prefix(self.legacy.brief)
                    ));
                }
            }
            Event::Builtin(name, args) => {
                if self.legacy.on() {
                    let words =
                        [OsStr::new("git"), OsStr::new(name)].into_iter().chain(args.iter().map(OsString::as_os_str));
                    let (args, _) = self.argv(words);
                    self.legacy.lines.push(format!("{}trace: built-in: {args}\n", legacy_prefix(self.legacy.brief)));
                }
            }
        }
    }
}

// A process filter is one configured command. The shell's extra $0 is not a filter argument.
fn subprocess_argv(command: &std::process::Command) -> impl Iterator<Item = &OsStr> {
    let args = command.get_args();
    let skip = if command.get_program() == "/bin/sh" && command.get_args().next() == Some(OsStr::new("-c")) {
        args.len()
    } else {
        0
    };
    std::iter::once(command.get_program()).chain(args).skip(skip)
}

#[test]
fn filter_command_is_traced_once() {
    use std::process::Command;
    for args in [vec!["-c", "filter cmd"], vec!["-c", "filter cmd", "filter cmd"]] {
        assert!(subprocess_argv(Command::new("/bin/sh").args(args)).eq(["filter cmd"]));
    }
    assert!(subprocess_argv(&Command::new("filter")).eq(["filter"]));
    assert!(subprocess_argv(Command::new("filter").args(["-c", "a"])).eq(["filter", "-c", "a"]));
}

fn legacy_prefix(bare: bool) -> String {
    if bare {
        return String::new();
    }
    let local = Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::system());
    format!("{} {:24}", local.strftime("%H:%M:%S%.6f"), format!("trace.rs:{}", line!()))
}

fn destination_error(key: &str, path: &str, failure: target::Failure, trace2: bool, debug: bool) {
    use target::Failure;
    let (Failure::Open(err) | Failure::Write(err)) = &failure;
    let message = err.to_string();
    let reason = message.split_once(" (os error ").map_or(message.as_str(), |(text, _)| text);
    if matches!(failure, Failure::Write(_)) {
        let reason = if err.kind() == std::io::ErrorKind::NotFound && matches!(path.as_bytes(), [b'3'..=b'9']) {
            "Bad file descriptor"
        } else {
            reason
        };
        if !trace2 {
            eprintln!("warning: unable to write trace for {key}: {reason}");
        } else if debug {
            eprintln!("warning: unable to write trace to '{key}': {reason}");
        }
    } else if trace2 && let Some(socket) = target::socket_path(path) {
        if debug {
            if !Path::new(socket).is_absolute() {
                eprintln!("warning: trace2: invalid AF_UNIX path '{socket}' for '{key}' tracing");
            } else {
                eprintln!("warning: trace2: could not connect to socket '{socket}' for '{key}' tracing: {reason}");
            }
        }
    } else if !Path::new(path).is_absolute() {
        if trace2 {
            eprintln!("warning: trace2: unknown value for '{key}': '{path}'");
        } else {
            eprintln!(
                "warning: unknown trace value for '{key}': {path}\n         If you want to trace into a file, then please set {key}\n         to an absolute pathname (starting with /)"
            );
        }
    } else if !trace2 {
        eprintln!("warning: could not open '{path}' for tracing: {reason}");
    } else if debug {
        eprintln!("warning: trace2: could not open '{path}' for '{key}' tracing: {reason}");
    }
}

pub(super) fn finish(code: u8) {
    with(|s| {
        for kind in ["exit", "atexit"] {
            if kind == "atexit" {
                if let Some([missing, maybe, negative, false_positive]) = s.bloom {
                    s.metrics(
                        "bloom",
                        "statistics",
                        &[
                            ("filter_not_present", missing as u64),
                            ("maybe", maybe as u64),
                            ("definitely_not", negative as u64),
                            ("false_positive", false_positive as u64),
                        ],
                    );
                }
                // Trace2 flushes counters in registration order, not by
                // name or by which thread happened to increment one first.
                let mut counts = fori_core::trace::take_counts().into_iter().collect::<Vec<_>>();
                counts.sort_by_key(|(key, _)| match *key {
                    ("fsync", "writeout-only") => 0,
                    ("fsync", "hardware-flush") => 1,
                    _ => 2,
                });
                for ((category, name), count) in counts {
                    s.record(
                        "counter",
                        &format!("counter {category}/{name} value:{count}"),
                        &format!("name:{name} value:{count}"),
                        &format!("\"category\":{},\"name\":{},\"count\":{count}", json(category), json(name)),
                        Columns { category, ..Default::default() },
                    );
                }
            }
            let t = s.start.elapsed().as_secs_f64();
            s.record(
                kind,
                &format!("{kind} elapsed:{t:.6} code:{code}"),
                &format!("code:{code}"),
                &format!("\"code\":{code}"),
                Columns { abs: Some(t), ..Default::default() },
            );
        }
        if let (Some(path), Some(spool)) = (&s.pack_target, s.spool.take())
            && let Err(err) = spool.and_then(|file| target::publish_pack(path, file))
        {
            eprintln!("warning: unable to write pack trace: {err}");
        }
        if s.performance.on() {
            let (args, _) = s.argv(env::args_os().collect::<Vec<_>>().iter().map(OsString::as_os_str));
            s.performance.lines.push(format!(
                "{}performance: {:.9} s: git command: {args}\n",
                legacy_prefix(s.performance.brief),
                s.start.elapsed().as_secs_f64()
            ));
        }
        for (key, stream) in [("GIT_TRACE2", &s.normal), ("GIT_TRACE2_PERF", &s.perf), ("GIT_TRACE2_EVENT", &s.event)] {
            let discard = || {
                (key == "GIT_TRACE2_EVENT").then(|| {
                    let mut line = s.event_header("too_many_files", "main", Timestamp::now(), line!());
                    line.push_str("}\n");
                    line
                })
            };
            let path = &stream.target;
            if let Err(e) = target::publish_with_discard(path, &s.sid, s.limit, &stream.lines, discard) {
                destination_error(key, path, e, true, s.debug);
            }
        }
        for (key, stream) in [
            ("GIT_TRACE_SETUP", &s.setup),
            ("GIT_TRACE", &s.legacy),
            ("GIT_TRACE_PACKET", &s.packets),
            ("GIT_TRACE_REFS", &s.refs),
            ("GIT_TRACE_WORKING_TREE_ENCODING", &s.encoding),
            ("GIT_TRACE_PERFORMANCE", &s.performance),
        ] {
            let path = &stream.target;
            if let Err(err) = target::publish_with_discard(path, "", 0, &stream.lines, || None) {
                destination_error(key, path, err, false, false);
            }
        }
    });
}
