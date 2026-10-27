use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use ori_core::date::{Date, parse_with_tz, timezone_offset};
use ori_core::ident::Identity;
use ori_core::object::typed::{Commit, Tag};
use ori_core::object::{GitObject, ObjectKind};
use ori_core::packfile::{PackInputObject, PackWriteOptions, PackWriter};
use ori_core::refs::{ExpectedValue, RefChange, RefValue};
use ori_core::repo::Repository;
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git fast-import [<options>]";
const HELP: &str = "usage: git fast-import [<options>]\n\nCommon\n    --date-format <fmt>   format of the commit/tag dates\n    --stats               display some basic statistics (objects, packfiles and memory)\n    --quiet               disable the output shown by --stats\n    --force               force updating modified existing branches\n    --done                require a terminating 'done' command\n    --max-pack-size <n>   maximum size of each output pack file\n    --big-file-threshold <n>\n                          maximum size of a blob that will be deltified\n    --depth <n>           maximum delta depth\n    --active-branches <n> maximum number of branches to maintain active\n\nMarks\n    --import-marks <file> import marks from <file>\n    --import-marks-if-exists <file>\n                          import marks from <file> if the file exists\n    --export-marks <file> dump marks to <file>\n    --[no-]relative-marks are --(import|export)-marks= paths relative to '.git/info/fast-import'?\n\nSubmodule rewrite\n    --rewrite-submodules-from <name:filename>\n                          rewrite object IDs for submodule <name> from <filename>\n    --rewrite-submodules-to <name:filename>\n                          rewrite object IDs for submodule <name> to <filename>\n\nSigning\n    --signed-commits <mode>\n                          how to handle signed commits\n    --signed-tags <mode>  how to handle signed tags\n\n";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help"),
    Opt::boolean(None, "quiet", false, "disable statistics output"),
    Opt::boolean(None, "stats", true, "show statistics"),
    Opt::boolean(None, "force", false, "force updating existing branches"),
    Opt::boolean(None, "done", false, "require a done command"),
    Opt::boolean(
        None,
        "allow-unsafe-features",
        false,
        "allow unsafe stream features",
    ),
    Opt::boolean(
        None,
        "relative-marks",
        true,
        "resolve marks paths relative to the repository",
    ),
    Opt::string_list(None, "import-marks", "file", false, "load marks from file"),
    Opt::string_list(
        None,
        "import-marks-if-exists",
        "file",
        false,
        "load marks if the file exists",
    ),
    Opt::string_list(None, "export-marks", "file", false, "write marks to file"),
    Opt::string(
        None,
        "date-format",
        "format",
        false,
        "select the date format",
    ),
    Opt::string(
        None,
        "cat-blob-fd",
        "fd",
        false,
        "write query responses to a file descriptor",
    ),
    Opt::integer(
        None,
        "active-branches",
        "n",
        false,
        "maximum active branches",
    ),
    Opt::integer(None, "max-pack-size", "n", false, "maximum pack size"),
    Opt::integer(
        None,
        "big-file-threshold",
        "n",
        false,
        "blob delta threshold",
    ),
    Opt::integer(None, "depth", "n", false, "maximum delta depth"),
    Opt::string(
        None,
        "export-pack-edges",
        "file",
        false,
        "write pack edge information",
    ),
    Opt::string_list(
        None,
        "rewrite-submodules-from",
        "name:filename",
        false,
        "rewrite submodule object ids from marks",
    ),
    Opt::string_list(
        None,
        "rewrite-submodules-to",
        "name:filename",
        false,
        "rewrite submodule object ids to marks",
    ),
    Opt::string(
        None,
        "signed-commits",
        "mode",
        false,
        "handling of signed commits",
    ),
    Opt::string(
        None,
        "signed-tags",
        "mode",
        false,
        "handling of signed tags",
    ),
];

#[derive(Default)]
struct ImportState {
    marks: BTreeMap<u64, ObjectId>,
    branches: BTreeMap<String, Option<ObjectId>>,
    done: bool,
    require_done: bool,
    relative_marks: bool,
    marks_dir: Option<PathBuf>,
    commandline_marks: BTreeSet<u64>,
    commandline_import_marks: bool,
    import_marks_feature_seen: bool,
    non_fast_forward_skipped: bool,
    import_options_seen: bool,
    unsafe_features: bool,
    date_format: String,
    force: bool,
    quiet: bool,
    pack_depth: usize,
    response_fd: i32,
    export_pack_edges: Option<PathBuf>,
    submodule_rewrites: BTreeMap<ObjectId, ObjectId>,
}

struct ActiveCommit {
    refname: String,
    tree: BTreeMap<Vec<u8>, FileEntry>,
    parents: Vec<ObjectId>,
    author: Option<Identity>,
    committer: Option<Identity>,
    author_raw: Option<Vec<u8>>,
    committer_raw: Option<Vec<u8>>,
    message: Option<Vec<u8>>,
    encoding: Option<Vec<u8>>,
    mark: Option<u64>,
}

#[derive(Clone)]
struct FileEntry {
    mode: u32,
    oid: ObjectId,
}

struct Stream<R> {
    reader: R,
    pending: Option<Vec<u8>>,
}

impl<R: BufRead> Stream<R> {
    fn line(&mut self) -> Result<Option<Vec<u8>>> {
        if let Some(line) = self.pending.take() {
            return Ok(Some(line));
        }
        let mut line = Vec::new();
        let n = self.reader.read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(None);
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        Ok(Some(line))
    }

    fn put_back(&mut self, line: Vec<u8>) {
        self.pending = Some(line);
    }

    fn data(&mut self, header: &[u8]) -> Result<Vec<u8>> {
        let arg = header
            .strip_prefix(b"data ")
            .ok_or_else(|| corrupt("expected data command"))?;
        if let Some(delimiter) = arg.strip_prefix(b"<<") {
            let mut body = Vec::new();
            loop {
                let line = self.line()?.ok_or_else(|| corrupt("EOF in data"))?;
                if line == delimiter {
                    break;
                }
                body.extend_from_slice(&line);
                body.push(b'\n');
            }
            return Ok(body);
        }
        let count = std::str::from_utf8(arg)
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|count| *count <= 512 * 1024 * 1024)
            .ok_or_else(|| corrupt("invalid data length"))?;
        let mut body = vec![0; count];
        self.reader
            .read_exact(&mut body)
            .map_err(|_| corrupt("EOF in data"))?;
        let available = self.reader.fill_buf()?;
        if available.first() == Some(&b'\n') {
            self.reader.consume(1);
            if self.reader.fill_buf()?.first() == Some(&b'\n') {
                self.reader.consume(1);
                if self.reader.fill_buf()?.first() == Some(&b'\n') {
                    return Err(corrupt("too many empty lines after data"));
                }
            }
        }
        Ok(body)
    }
}

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::Output(0, HELP.to_owned()));
    }
    if !parsed.arguments.is_empty() {
        return Err(Error::Usage(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    let mut before = repo.all_object_ids()?;
    let mut state = ImportState {
        require_done: parsed.is_set("done"),
        relative_marks: parsed.is_set("relative-marks"),
        force: parsed.is_set("force"),
        quiet: parsed.is_set("quiet"),
        date_format: parsed
            .value("date-format")
            .and_then(|value| value.to_str())
            .unwrap_or("raw")
            .to_owned(),
        pack_depth: parsed.integer("depth").unwrap_or(50).max(0) as usize,
        response_fd: parsed
            .value("cat-blob-fd")
            .map(|value| value.to_string_lossy().parse::<i32>())
            .transpose()
            .map_err(|_| usage("cat-blob-fd must be a nonnegative integer"))?
            .unwrap_or(1),
        export_pack_edges: parsed.value("export-pack-edges").map(PathBuf::from),
        unsafe_features: parsed.is_set("allow-unsafe-features"),
        ..ImportState::default()
    };
    if state.response_fd < 0 {
        return Err(usage("cat-blob-fd must be a nonnegative integer"));
    }
    state.submodule_rewrites = load_submodule_rewrites(
        parsed.values("rewrite-submodules-from"),
        parsed.values("rewrite-submodules-to"),
    )?;
    if let Some(path) = &state.export_pack_edges {
        fs::write(path, [])?;
    }
    if !matches!(
        state.date_format.as_str(),
        "raw" | "raw-permissive" | "rfc2822" | "now"
    ) {
        return Err(usage("invalid date format"));
    }
    for value in parsed.values("import-marks") {
        state.commandline_import_marks = true;
        let path = marks_path(&repo, value, state.relative_marks)?;
        load_marks(&repo, &path, &mut state.marks)?;
        state.commandline_marks.extend(state.marks.keys().copied());
    }
    for value in parsed.values("import-marks-if-exists") {
        state.commandline_import_marks = true;
        let path = marks_path(&repo, value, state.relative_marks)?;
        if path.exists() {
            load_marks(&repo, &path, &mut state.marks)?;
            state.commandline_marks.extend(state.marks.keys().copied());
        }
    }
    let mut stream = Stream {
        reader: BufReader::new(io::stdin().lock()),
        pending: None,
    };
    while let Some(line) = next_command(&mut stream)? {
        if line.starts_with(b"#") {
            continue;
        }
        if !line.starts_with(b"option ") && !line.starts_with(b"feature ") {
            state.import_options_seen = true;
        }
        if line.is_empty() {
            continue;
        }
        if let Some(text) = line.strip_prefix(b"progress ") {
            if !state.quiet {
                io::stdout().write_all(b"progress ")?;
                io::stdout().write_all(text)?;
                io::stdout().write_all(b"\n")?;
                io::stdout().flush()?;
            }
            continue;
        }
        match line.as_slice() {
            b"blob" => import_blob(&repo, &mut stream, &mut state)?,
            b"checkpoint" => {
                checkpoint(
                    &repo,
                    &mut before,
                    &mut state,
                    parsed.values("export-marks"),
                )?;
            }
            b"done" => {
                state.done = true;
                break;
            }
            _ if line.starts_with(b"commit ") => {
                import_commit(&repo, &mut stream, &mut state, line[7..].to_vec())?;
            }
            _ if line.starts_with(b"tag ") => {
                import_tag(&repo, &mut stream, &mut state, &line[4..])?
            }
            _ if line.starts_with(b"reset ") => {
                import_reset(&repo, &mut stream, &mut state, &line[6..])?
            }
            _ if line == b"alias" => import_alias(&repo, &mut stream, &mut state)?,
            _ if line.starts_with(b"feature ") => process_feature(
                &repo,
                &mut state,
                &line[8..],
                parsed.is_set("allow-unsafe-features"),
            )?,
            _ if line.starts_with(b"option ") => process_option(&mut state, &line[7..])?,
            _ if line.starts_with(b"get-mark ") => {
                let number = parse_mark(&line[9..])?;
                let oid = state
                    .marks
                    .get(&number)
                    .ok_or_else(|| corrupt(format!("mark :{number} not found")))?;
                write_response(&state, format!("{oid}\n").as_bytes())?;
            }
            _ if line.starts_with(b"cat-blob ") => respond_cat_blob(&repo, &state, &line[9..])?,
            _ if line.starts_with(b"ls ") => respond_ls(&repo, &state, None, None, &line[3..])?,
            _ => {
                return Err(corrupt(format!(
                    "unsupported command: {}",
                    String::from_utf8_lossy(&line)
                )));
            }
        }
    }
    if state.require_done && !state.done {
        return Err(corrupt("stream ends without 'done' command"));
    }
    checkpoint(
        &repo,
        &mut before,
        &mut state,
        parsed.values("export-marks"),
    )?;
    if state.non_fast_forward_skipped {
        return Err(Error::Exit(1, String::new()));
    }
    Ok(())
}

fn next_data_header<R: BufRead>(stream: &mut Stream<R>) -> Result<Vec<u8>> {
    loop {
        let line = stream
            .line()?
            .ok_or_else(|| corrupt("missing inline data"))?;
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        if line.starts_with(b"data ") {
            return Ok(line);
        }
        return Err(corrupt("expected data command for inline content"));
    }
}

fn next_command<R: BufRead>(stream: &mut Stream<R>) -> Result<Option<Vec<u8>>> {
    loop {
        let Some(line) = stream.line()? else {
            return Ok(None);
        };
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        return Ok(Some(line));
    }
}

fn import_blob<R: BufRead>(
    repo: &Repository,
    stream: &mut Stream<R>,
    state: &mut ImportState,
) -> Result<()> {
    let mut mark = None;
    let mut data = None;
    loop {
        let line = stream.line()?.ok_or_else(|| corrupt("EOF in blob"))?;
        if line.is_empty() {
            break;
        }
        if line.starts_with(b"mark ") {
            mark = Some(parse_mark(&line[5..])?);
        } else if line.starts_with(b"original-oid ") {
        } else if line.starts_with(b"data ") {
            state.import_options_seen = true;
            data = Some(stream.data(&line)?);
            break;
        } else {
            return Err(corrupt("expected mark, original-oid, or data in blob"));
        }
    }
    let oid = repo.write_object(&GitObject {
        kind: ObjectKind::Blob,
        data: data.ok_or_else(|| corrupt("missing blob data"))?,
    })?;
    if let Some(mark) = mark {
        state.marks.insert(mark, oid);
    }
    Ok(())
}

fn import_commit<R: BufRead>(
    repo: &Repository,
    stream: &mut Stream<R>,
    state: &mut ImportState,
    ref_bytes: Vec<u8>,
) -> Result<()> {
    let raw_ref = std::str::from_utf8(&ref_bytes).map_err(|_| corrupt("invalid refname"))?;
    let refname = raw_ref.to_owned();
    let allow_onelevel = !refname.contains('/');
    if !ori_core::refs::valid_refname(&refname, allow_onelevel, false) {
        return Err(corrupt(format!("Invalid branch name: {raw_ref}")));
    }
    let mut branch = ActiveCommit {
        refname: refname.clone(),
        tree: BTreeMap::new(),
        parents: Vec::new(),
        author: None,
        committer: None,
        author_raw: None,
        committer_raw: None,
        message: None,
        encoding: None,
        mark: None,
    };
    let mut initial_loaded = false;
    while let Some(line) = stream.line()? {
        if line.is_empty() {
            let Some(next) = next_command(stream)? else {
                break;
            };
            if next == b"done"
                || next == b"alias"
                || next.starts_with(b"commit ")
                || next.starts_with(b"blob")
                || next.starts_with(b"tag ")
                || next.starts_with(b"reset ")
                || next.starts_with(b"feature ")
                || next.starts_with(b"option ")
                || next.starts_with(b"checkpoint")
                || next.starts_with(b"progress ")
                || next.starts_with(b"get-mark ")
                || next.starts_with(b"cat-blob ")
                || next.starts_with(b"ls ")
            {
                stream.put_back(next);
                break;
            }
            stream.put_back(next);
            continue;
        }
        if line.starts_with(b"#") {
            continue;
        }
        if line.starts_with(b"mark ") {
            branch.mark = Some(parse_mark(&line[5..])?);
        } else if line.starts_with(b"original-oid ") {
        } else if line.starts_with(b"author ") {
            branch.author = Some(parse_stream_identity(&line[7..], &state.date_format)?);
            branch.author_raw = Some(line[7..].to_vec());
        } else if line.starts_with(b"committer ") {
            branch.committer = Some(parse_stream_identity(&line[10..], &state.date_format)?);
            branch.committer_raw = Some(line[10..].to_vec());
        } else if line.starts_with(b"encoding ") {
            branch.encoding = Some(line[9..].to_vec());
        } else if line.starts_with(b"data ") {
            branch.message = Some(stream.data(&line)?);
        } else if line.starts_with(b"from ") {
            let oid = resolve_dataref(repo, state, &line[5..])?;
            if oid != ObjectId::null(repo.hash) {
                branch.parents.clear();
                branch.parents.push(oid);
                branch.tree = tree_map(repo, oid)?;
            } else {
                branch.parents.clear();
                branch.tree.clear();
            }
            initial_loaded = true;
        } else if line.starts_with(b"merge ") {
            let oid = resolve_dataref(repo, state, &line[6..])?;
            if oid != ObjectId::null(repo.hash) {
                branch.parents.push(oid);
            }
        } else if line == b"deleteall" {
            if !initial_loaded {
                initialize_branch(repo, state, &mut branch)?;
                initial_loaded = true;
            }
            branch.tree.clear();
        } else if line.starts_with(b"M ")
            || line.starts_with(b"D ")
            || line.starts_with(b"C ")
            || line.starts_with(b"R ")
            || line.starts_with(b"N ")
        {
            if !initial_loaded {
                initialize_branch(repo, state, &mut branch)?;
                initial_loaded = true;
            }
            apply_file_command(repo, stream, state, &mut branch.tree, &line)?;
        } else if line.starts_with(b"ls ") {
            if !initial_loaded {
                initialize_branch(repo, state, &mut branch)?;
                initial_loaded = true;
            }
            respond_ls(repo, state, Some(&branch.tree), branch.mark, &line[3..])?;
        } else if line.starts_with(b"cat-blob ") {
            respond_cat_blob(repo, state, &line[9..])?;
        } else {
            stream.put_back(line);
            break;
        }
    }
    if !initial_loaded {
        initialize_branch(repo, state, &mut branch)?;
    }
    let committer = branch
        .committer
        .ok_or_else(|| corrupt("missing committer"))?;
    let author = branch.author.unwrap_or_else(|| committer.clone());
    let message = branch
        .message
        .ok_or_else(|| corrupt("missing commit message"))?;
    let index = index_from_map(repo, &branch.tree)?;
    let tree = repo.write_tree_from_index(&index, true)?;
    let mut extra_headers = Vec::new();
    if let Some(encoding) = branch.encoding {
        let mut header = b"encoding ".to_vec();
        header.extend_from_slice(&encoding);
        extra_headers.push(header);
    }
    let commit = Commit {
        tree,
        parents: branch.parents,
        author,
        committer,
        extra_headers,
        message,
    };
    let mut object = commit.into_object(repo.hash)?;
    if state.date_format == "raw-permissive" {
        if let Some(raw) = branch.author_raw {
            replace_commit_header(&mut object.data, b"author ", &raw);
        }
        if let Some(raw) = branch.committer_raw {
            replace_commit_header(&mut object.data, b"committer ", &raw);
        }
    }
    let oid = repo.write_object(&object)?;
    if let Some(mark) = branch.mark {
        state.marks.insert(mark, oid);
    }
    state.branches.insert(refname, Some(oid));
    Ok(())
}

fn initialize_branch(
    repo: &Repository,
    state: &ImportState,
    branch: &mut ActiveCommit,
) -> Result<()> {
    match state.branches.get(&branch.refname).copied() {
        Some(Some(tip)) => {
            branch.parents = vec![tip];
            branch.tree = tree_map(repo, tip)?;
        }
        Some(None) => {}
        None => {
            if let Ok(tip) = repo.resolve_ref(&branch.refname) {
                branch.parents = vec![tip];
                branch.tree = tree_map(repo, tip)?;
            }
        }
    }
    Ok(())
}

fn import_tag<R: BufRead>(
    repo: &Repository,
    stream: &mut Stream<R>,
    state: &mut ImportState,
    name: &[u8],
) -> Result<()> {
    let name = std::str::from_utf8(name).map_err(|_| corrupt("invalid tag name"))?;
    let refname = if name.starts_with("refs/tags/") {
        name.to_owned()
    } else {
        format!("refs/tags/{name}")
    };
    if !ori_core::refs::valid_refname(&refname, false, false) {
        return Err(corrupt("invalid tag name"));
    }
    let mut mark = None;
    let mut target = None;
    let mut tagger = None;
    let mut message = None;
    while let Some(line) = stream.line()? {
        if line.is_empty() {
            break;
        }
        if line.starts_with(b"#") {
            continue;
        }
        if line.starts_with(b"mark ") {
            mark = Some(parse_mark(&line[5..])?);
        } else if line.starts_with(b"from ") {
            target = Some(resolve_dataref(repo, state, &line[5..])?);
        } else if line.starts_with(b"tagger ") {
            tagger = Some(parse_stream_identity(&line[7..], &state.date_format)?);
        } else if line.starts_with(b"original-oid ") {
        } else if line.starts_with(b"data ") {
            message = Some(stream.data(&line)?);
            break;
        } else {
            stream.put_back(line);
            break;
        }
    }
    let target = target.ok_or_else(|| corrupt("missing tag target"))?;
    let target_obj = repo.read_object(&target)?;
    let tag = Tag {
        object: target,
        target_type: target_obj.kind,
        name: name
            .strip_prefix("refs/tags/")
            .unwrap_or(name)
            .as_bytes()
            .to_vec(),
        tagger,
        extra_headers: Vec::new(),
        message: message.ok_or_else(|| corrupt("missing tag message"))?,
    };
    let oid = repo.write_object(&tag.into_object(repo.hash)?)?;
    if let Some(mark) = mark {
        state.marks.insert(mark, oid);
    }
    state.branches.insert(refname, Some(oid));
    Ok(())
}

fn import_reset<R: BufRead>(
    repo: &Repository,
    stream: &mut Stream<R>,
    state: &mut ImportState,
    name: &[u8],
) -> Result<()> {
    let raw_name = std::str::from_utf8(name).map_err(|_| corrupt("invalid refname"))?;
    let name = raw_name.to_owned();
    if !ori_core::refs::valid_refname(&name, !name.contains('/'), false) {
        return Err(corrupt("invalid refname"));
    }
    let mut target = None;
    if let Some(line) = stream.line()? {
        if line.starts_with(b"from ") {
            target = Some(resolve_dataref(repo, state, &line[5..])?);
        } else if !line.is_empty() {
            stream.put_back(line);
        }
    }
    if let Some(oid) = target {
        state.branches.insert(
            name.clone(),
            (oid != ObjectId::null(repo.hash)).then_some(oid),
        );
    } else if state.branches.contains_key(&name) {
        state.branches.insert(name, None);
    }
    Ok(())
}

fn import_alias<R: BufRead>(
    repo: &Repository,
    stream: &mut Stream<R>,
    state: &mut ImportState,
) -> Result<()> {
    let mark = stream.line()?.ok_or_else(|| corrupt("EOF in alias"))?;
    let mark = parse_mark(
        mark.strip_prefix(b"mark ")
            .ok_or_else(|| corrupt("expected mark in alias"))?,
    )?;
    let to = stream.line()?.ok_or_else(|| corrupt("EOF in alias"))?;
    let oid = resolve_dataref(
        repo,
        state,
        to.strip_prefix(b"to ")
            .ok_or_else(|| corrupt("expected to in alias"))?,
    )?;
    state.marks.insert(mark, oid);
    if let Some(blank) = stream.line()?
        && !blank.is_empty()
    {
        stream.put_back(blank);
    }
    Ok(())
}

fn process_feature(
    repo: &Repository,
    state: &mut ImportState,
    feature: &[u8],
    unsafe_flag: bool,
) -> Result<()> {
    if state.import_options_seen {
        return Err(corrupt(
            "feature command must be before any non-feature command",
        ));
    }
    let text = std::str::from_utf8(feature).map_err(|_| corrupt("invalid feature"))?;
    let (name, value) = text.split_once('=').unwrap_or((text, ""));
    match name {
        "done" => state.require_done = true,
        "force" => state.force = true,
        "relative-marks" => state.relative_marks = true,
        "no-relative-marks" => state.relative_marks = false,
        "date-format" => state.date_format = value.to_owned(),
        "get-mark" | "cat-blob" | "ls" | "notes" => {}
        "export-marks" | "import-marks" | "import-marks-if-exists" => {
            if name != "export-marks" && state.import_marks_feature_seen {
                return Err(corrupt("multiple import-marks features are not allowed"));
            }
            if name != "export-marks" {
                state.import_marks_feature_seen = true;
            }
            if !unsafe_flag {
                return Err(corrupt(format!("feature '{name}' is not allowed")));
            }
            state.unsafe_features = true;
            let path = marks_path(repo, std::ffi::OsStr::new(value), state.relative_marks)?;
            match name {
                "export-marks" => state.marks_dir = Some(path),
                "import-marks" if !state.commandline_import_marks => {
                    merge_stream_marks(repo, &path, state)?
                }
                "import-marks" => (),
                "import-marks-if-exists" if path.exists() && !state.commandline_import_marks => {
                    merge_stream_marks(repo, &path, state)?
                }
                "import-marks-if-exists" => (),
                _ if path.exists() => merge_stream_marks(repo, &path, state)?,
                _ => (),
            }
        }
        other => {
            return Err(corrupt(format!(
                "This version of fast-import does not support feature '{other}'."
            )));
        }
    }
    Ok(())
}

fn process_option(state: &mut ImportState, option: &[u8]) -> Result<()> {
    if state.import_options_seen {
        return Err(corrupt("option command must be the first command"));
    }
    let original = std::str::from_utf8(option).map_err(|_| corrupt("invalid option command"))?;
    if let Some((vcs, _)) = original.split_once(' ')
        && vcs != "git"
    {
        return Ok(());
    }
    let text = original.strip_prefix("git ").unwrap_or(original);
    if let Some(value) = text.strip_prefix("date-format=") {
        state.date_format = value.to_owned();
    } else if text == "force" {
        state.force = true;
    } else if text == "quiet" {
        state.quiet = true;
    } else if text == "stats" {
        state.quiet = false;
    } else if let Some(value) = text.strip_prefix("depth=") {
        state.pack_depth = value.parse().map_err(|_| corrupt("invalid depth option"))?;
    } else if let Some(value) = text.strip_prefix("cat-blob-fd=") {
        let fd = value
            .parse::<i32>()
            .ok()
            .filter(|fd| *fd >= 0)
            .ok_or_else(|| corrupt("cat-blob-fd must be a nonnegative integer"))?;
        let _ = fd;
    } else if text.starts_with("import-marks")
        || text.starts_with("export-marks")
        || text == "force"
    {
        return Err(corrupt("option command may not change import semantics"));
    } else {
        return Err(corrupt(format!("unsupported option: {text}")));
    }
    Ok(())
}

fn apply_file_command<R: BufRead>(
    repo: &Repository,
    stream: &mut Stream<R>,
    state: &mut ImportState,
    tree: &mut BTreeMap<Vec<u8>, FileEntry>,
    line: &[u8],
) -> Result<()> {
    if line.starts_with(b"M ") {
        let (mode_text, dataref_path) =
            split_first_space(&line[2..]).ok_or_else(|| corrupt("invalid file modify"))?;
        let mode = parse_mode(mode_text)?;
        let (dataref, path) =
            split_first_space(dataref_path).ok_or_else(|| corrupt("invalid file modify"))?;
        let mut path = decode_path(path, "path")?;
        if mode == 0o040000 {
            if path.last() == Some(&b'/') {
                path.pop();
            }
            validate_path_allow_root(&path)?;
        } else {
            validate_path(&path)?;
        }
        if path == b".gitmodules" && mode == 0o120000 {
            return Err(corrupt("invalid path"));
        }
        if mode == 0o160000 && dataref == b"inline" {
            return Err(corrupt("inline data is not allowed for gitlinks"));
        }
        let oid = if dataref == b"inline" {
            let payload = next_data_header(stream)?;
            let data = stream.data(&payload)?;
            repo.write_object(&GitObject {
                kind: ObjectKind::Blob,
                data,
            })?
        } else if mode == 0o160000 {
            let text = std::str::from_utf8(dataref).map_err(|_| corrupt("invalid dataref"))?;
            if let Some(mark) = text.strip_prefix(':') {
                resolve_dataref(repo, state, format!(":{mark}").as_bytes())?
            } else {
                let hash = match text.len() {
                    40 => ori_core::hash::HashKind::Sha1,
                    64 => ori_core::hash::HashKind::Sha256,
                    _ => return Err(corrupt("invalid gitlink object id")),
                };
                let old_oid = ObjectId::from_hex(hash, text)
                    .map_err(|_| corrupt("invalid gitlink object id"))?;
                if let Some(new_oid) = state.submodule_rewrites.get(&old_oid) {
                    *new_oid
                } else if hash == repo.hash {
                    old_oid
                } else {
                    return Err(corrupt("unmapped gitlink object id"));
                }
            }
        } else {
            resolve_dataref(repo, state, dataref)?
        };
        let oid = if mode == 0o160000 {
            state.submodule_rewrites.get(&oid).copied().unwrap_or(oid)
        } else {
            oid
        };
        if mode == 0o040000 {
            let source = tree_map(repo, oid)?;
            remove_path(tree, &path);
            remove_ancestors(tree, &path);
            for (old_path, entry) in source {
                let mut new_path = path.clone();
                if !new_path.is_empty() {
                    new_path.push(b'/');
                }
                new_path.extend_from_slice(&old_path);
                tree.insert(new_path, entry);
            }
        } else {
            if mode == 0o160000 {
                if let Ok(object) = repo.read_object(&oid)
                    && object.kind != ObjectKind::Commit
                {
                    return Err(corrupt("gitlink target is not a commit"));
                }
            } else if repo.read_object(&oid)?.kind != ObjectKind::Blob {
                return Err(corrupt("object is not a blob"));
            }
            remove_path(tree, &path);
            remove_ancestors(tree, &path);
            tree.insert(path, FileEntry { mode, oid });
        }
        return Ok(());
    }
    if line.starts_with(b"D ") {
        let path = decode_path(&line[2..], "path")?;
        validate_path_allow_root_named(&path, "path")?;
        remove_path(tree, &path);
        return Ok(());
    }
    if line.starts_with(b"C ") || line.starts_with(b"R ") {
        let rename = line[0] == b'R';
        let (source, dest) = split_two_paths(&line[2..])?;
        validate_path_allow_root_named(&source, "source")?;
        validate_path_allow_root_named(&dest, "dest")?;
        let selected = tree
            .iter()
            .filter(|(path, _)| **path == source || is_child_path(path, &source))
            .map(|(path, entry)| (path.clone(), entry.clone()))
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Err(corrupt("copy source does not exist"));
        }
        remove_path(tree, &dest);
        remove_ancestors(tree, &dest);
        if rename {
            remove_path(tree, &source);
        }
        for (old, entry) in selected {
            let suffix_start = if old.as_slice() == source {
                source.len()
            } else if source.is_empty() {
                0
            } else {
                source.len() + 1
            };
            let suffix = &old[suffix_start..];
            let mut new = dest.clone();
            if !new.is_empty() && !suffix.is_empty() {
                new.push(b'/');
            }
            new.extend_from_slice(suffix);
            tree.insert(new, entry);
        }
        return Ok(());
    }
    if line.starts_with(b"N ") {
        let mut fields = line[2..].splitn(2, |byte| *byte == b' ');
        let dataref = fields
            .next()
            .ok_or_else(|| corrupt("invalid note modify"))?;
        let target = fields
            .next()
            .ok_or_else(|| corrupt("invalid note modify"))?;
        let data = if dataref == b"inline" {
            let payload = next_data_header(stream)?;
            repo.write_object(&GitObject {
                kind: ObjectKind::Blob,
                data: stream.data(&payload)?,
            })?
        } else {
            resolve_dataref(repo, state, dataref)?
        };
        let commit = resolve_dataref(repo, state, target)?;
        let path = commit.to_hex().into_bytes();
        tree.insert(
            path,
            FileEntry {
                mode: 0o100644,
                oid: data,
            },
        );
        return Ok(());
    }
    Err(corrupt("unsupported file command"))
}

fn respond_ls(
    repo: &Repository,
    state: &ImportState,
    active: Option<&BTreeMap<Vec<u8>, FileEntry>>,
    active_mark: Option<u64>,
    argument: &[u8],
) -> Result<()> {
    let (tree, path) = if argument.starts_with(b"\"") {
        (
            active.cloned().unwrap_or_default(),
            decode_path(argument, "path")?,
        )
    } else if let Some((dataref, path)) = split_first_space(argument) {
        let current_mark = active_mark
            .map(|mark| format!(":{mark}"))
            .is_some_and(|mark| mark.as_bytes() == dataref);
        let tree = if current_mark {
            active.cloned().unwrap_or_default()
        } else {
            tree_map(repo, resolve_dataref(repo, state, dataref)?)?
        };
        (tree, decode_path(path, "path")?)
    } else {
        (
            active.cloned().unwrap_or_default(),
            decode_path(argument, "path")?,
        )
    };
    validate_path_allow_root_named(&path, "path")?;
    let output = if let Some(entry) = tree.get(&path) {
        format!(
            "{:06o} {} {}\t{}\n",
            entry.mode,
            object_type(repo, entry.oid)?,
            entry.oid,
            String::from_utf8_lossy(&path)
        )
    } else if tree.keys().any(|key| is_child_path(key, &path)) {
        let id = tree_oid_for_prefix(repo, &tree, &path)?;
        format!("040000 tree {id}\t{}\n", String::from_utf8_lossy(&path))
    } else {
        format!("missing {}\n", String::from_utf8_lossy(&path))
    };
    write_response(state, output.as_bytes())
}

fn respond_cat_blob(repo: &Repository, state: &ImportState, dataref: &[u8]) -> Result<()> {
    let oid = resolve_dataref(repo, state, dataref)?;
    let object = repo.read_object(&oid)?;
    if object.kind != ObjectKind::Blob {
        return Err(corrupt("object is not a blob"));
    }
    let mut output = format!("{oid} blob {}\n", object.data.len()).into_bytes();
    output.extend_from_slice(&object.data);
    output.push(b'\n');
    write_response(state, &output)
}

fn write_response(state: &ImportState, bytes: &[u8]) -> Result<()> {
    if state.response_fd == 1 {
        let mut stdout = io::stdout().lock();
        stdout.write_all(bytes)?;
        stdout.flush()?;
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::fd::FromRawFd;
        // Duplicate the inherited descriptor so dropping the File does not close the caller's fd.
        let fd = unsafe { libc::dup(state.response_fd) };
        if fd < 0 {
            return Err(corrupt(format!(
                "cannot duplicate file descriptor {}",
                state.response_fd
            )));
        }
        let mut output = unsafe { fs::File::from_raw_fd(fd) };
        output.write_all(bytes)?;
        output.flush()?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = bytes;
        Err(corrupt("cat-blob-fd is only supported on Unix"))
    }
}

fn object_type(repo: &Repository, oid: ObjectId) -> Result<&'static str> {
    Ok(match repo.read_object(&oid)?.kind {
        ObjectKind::Blob => "blob",
        ObjectKind::Tree => "tree",
        ObjectKind::Commit => "commit",
        ObjectKind::Tag => "tag",
    })
}

fn tree_map(repo: &Repository, oid: ObjectId) -> Result<BTreeMap<Vec<u8>, FileEntry>> {
    let entries = repo.read_tree_entries(&oid.to_hex())?;
    Ok(entries
        .into_iter()
        .map(|entry| {
            (
                entry.path,
                FileEntry {
                    mode: entry.mode,
                    oid: entry.oid,
                },
            )
        })
        .collect())
}

fn index_from_map(
    repo: &Repository,
    tree: &BTreeMap<Vec<u8>, FileEntry>,
) -> Result<ori_core::index::Index> {
    let mut index = ori_core::index::Index::new(2, repo.hash)?;
    // The map is already in index order and import commands keep it free of
    // file/directory conflicts, so skip `Index::insert`'s linear checks.
    index.entries = tree
        .iter()
        .map(|(path, file)| ori_core::index::IndexEntry {
            ctime_seconds: 0,
            ctime_nanoseconds: 0,
            mtime_seconds: 0,
            mtime_nanoseconds: 0,
            dev: 0,
            ino: 0,
            mode: file.mode,
            uid: 0,
            gid: 0,
            size: 0,
            oid: file.oid,
            flags: Default::default(),
            path: path.clone(),
        })
        .collect();
    Ok(index)
}

fn tree_oid_for_prefix(
    repo: &Repository,
    tree: &BTreeMap<Vec<u8>, FileEntry>,
    prefix: &[u8],
) -> Result<ObjectId> {
    if prefix.is_empty() {
        return repo.write_tree_from_index(&index_from_map(repo, tree)?, true);
    }
    let mut subtree = BTreeMap::new();
    for (path, entry) in tree.iter().filter(|(path, _)| is_child_path(path, prefix)) {
        subtree.insert(path[prefix.len() + 1..].to_vec(), entry.clone());
    }
    repo.write_tree_from_index(&index_from_map(repo, &subtree)?, true)
}

fn resolve_dataref(repo: &Repository, state: &ImportState, raw: &[u8]) -> Result<ObjectId> {
    let text = std::str::from_utf8(raw).map_err(|_| corrupt("invalid object reference"))?;
    if text.bytes().all(|byte| byte == b'0') && text.len() == repo.hash.size() * 2 {
        return Ok(ObjectId::null(repo.hash));
    }
    if let Some(number) = text.strip_prefix(':') {
        let digits = number.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && digits < number.len() {
            return Err(corrupt("space after mark"));
        }
        let mark = number
            .parse::<u64>()
            .map_err(|_| corrupt("invalid mark reference"))?;
        return state
            .marks
            .get(&mark)
            .copied()
            .ok_or_else(|| corrupt(format!("mark :{mark} not found")));
    }
    if text.starts_with("inline") {
        return Err(corrupt("invalid dataref"));
    }
    for length in [40, 64] {
        if text.len() > length && text.as_bytes()[..length].iter().all(u8::is_ascii_hexdigit) {
            return Err(corrupt("space after SHA1 (space after tree-ish)"));
        }
    }
    if let Some(oid) = resolve_current_ref(repo, state, text)? {
        return Ok(oid);
    }
    ori_core::revision::resolve(repo, text)
        .map_err(|_| corrupt(format!("object not found: {text}")))
}

fn resolve_current_ref(
    repo: &Repository,
    state: &ImportState,
    expression: &str,
) -> Result<Option<ObjectId>> {
    let mut candidates = state
        .branches
        .iter()
        .flat_map(|(name, oid)| {
            let short = name.strip_prefix("refs/heads/").unwrap_or(name);
            [(name.as_str(), *oid), (short, *oid)]
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
    for (name, oid) in candidates {
        if expression == name {
            return Ok(Some(oid.unwrap_or_else(|| ObjectId::null(repo.hash))));
        }
        if let Some(suffix) = expression.strip_prefix(name)
            && suffix.starts_with(['^', '~', '@'])
            && let Some(oid) = oid
        {
            let expression = format!("{}{suffix}", oid.to_hex());
            if let Ok(resolved) = ori_core::revision::resolve(repo, &expression) {
                return Ok(Some(resolved));
            }
        }
    }
    Ok(None)
}

fn parse_stream_identity(raw: &[u8], format: &str) -> Result<Identity> {
    let open = raw
        .iter()
        .position(|byte| *byte == b'<')
        .ok_or_else(|| corrupt("invalid identity"))?;
    let close = raw[open + 1..]
        .iter()
        .position(|byte| *byte == b'>')
        .map(|n| n + open + 1)
        .ok_or_else(|| corrupt("invalid identity"))?;
    if raw.get(close + 1) != Some(&b' ')
        || (open > 0 && raw[open - 1] != b' ')
        || raw[open + 1..close].contains(&b'<')
        || raw[open + 1..close].contains(&b'>')
    {
        return Err(corrupt("invalid identity"));
    }
    let name = raw[..open]
        .strip_suffix(b" ")
        .unwrap_or(&raw[..open])
        .to_vec();
    let email = raw[open + 1..close].to_vec();
    let date_text = std::str::from_utf8(
        raw.get(close + 2..)
            .ok_or_else(|| corrupt("invalid identity"))?,
    )
    .map_err(|_| corrupt("invalid date"))?;
    let date = if format == "now" {
        if date_text != "now" {
            return Err(corrupt("invalid date for date-format=now"));
        }
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let tz = std::env::var("TZ").unwrap_or_else(|_| "UTC".into());
        Date::new(timestamp, timezone_offset(&tz, timestamp))
    } else if format == "raw-permissive" {
        parse_raw_permissive(date_text)?
    } else if format == "raw" {
        parse_raw_strict(date_text)?
    } else if format == "rfc2822" {
        parse_fastimport_rfc2822(date_text)?
    } else {
        parse_with_tz(date_text, "UTC").map_err(|_| corrupt("invalid date"))?
    };
    Ok(Identity { name, email, date })
}

fn replace_commit_header(object: &mut Vec<u8>, header: &[u8], value: &[u8]) {
    let Some(start) = object
        .windows(header.len())
        .position(|window| window == header)
    else {
        return;
    };
    let end = object[start..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map(|offset| start + offset)
        .unwrap_or(object.len());
    let mut replacement = Vec::with_capacity(header.len() + value.len());
    replacement.extend_from_slice(header);
    replacement.extend_from_slice(value);
    object.splice(start..end, replacement);
}

fn parse_fastimport_rfc2822(text: &str) -> Result<Date> {
    if let Ok(date) = parse_with_tz(text, "UTC") {
        return Ok(date);
    }
    let fields = text.split_ascii_whitespace().collect::<Vec<_>>();
    if let [weekday, month, day, time, year, zone] = fields.as_slice() {
        let day = day.parse::<u32>().map_err(|_| corrupt("invalid date"))?;
        let normalized = format!("{weekday}, {day:02} {month} {year} {time} {zone}");
        return parse_with_tz(&normalized, "UTC").map_err(|_| corrupt("invalid date"));
    }
    Err(corrupt("invalid date"))
}

fn parse_raw_strict(text: &str) -> Result<Date> {
    let mut fields = text.split_ascii_whitespace();
    let epoch = fields
        .next()
        .and_then(|value| value.parse::<i64>().ok())
        .ok_or_else(|| corrupt("invalid date"))?;
    let zone = fields.next().ok_or_else(|| corrupt("invalid date"))?;
    if fields.next().is_some()
        || zone.len() != 5
        || !matches!(zone.as_bytes()[0], b'+' | b'-')
        || !zone.as_bytes()[1..].iter().all(u8::is_ascii_digit)
    {
        return Err(corrupt("invalid date"));
    }
    let hours = zone[1..3]
        .parse::<i32>()
        .map_err(|_| corrupt("invalid date"))?;
    let minutes = zone[3..5]
        .parse::<i32>()
        .map_err(|_| corrupt("invalid date"))?;
    if hours > 23 || minutes > 59 {
        return Err(corrupt("invalid date"));
    }
    let sign = if zone.starts_with('-') { -1 } else { 1 };
    Ok(Date::new(epoch, sign * (hours * 60 + minutes)))
}

fn parse_raw_permissive(text: &str) -> Result<Date> {
    let mut fields = text.split_ascii_whitespace();
    let epoch = fields
        .next()
        .and_then(|v| v.parse::<i64>().ok())
        .ok_or_else(|| corrupt("invalid date"))?;
    let zone = fields.next().ok_or_else(|| corrupt("invalid date"))?;
    if fields.next().is_some()
        || !matches!(zone.len(), 5 | 7)
        || !zone.as_bytes()[1..].iter().all(u8::is_ascii_digit)
    {
        return Err(corrupt("invalid date"));
    }
    let n = zone[1..]
        .parse::<i32>()
        .map_err(|_| corrupt("invalid date"))?;
    let offset = (n / 100 * 60 + n % 100) * if zone.starts_with('-') { -1 } else { 1 };
    Ok(Date::new(epoch, offset))
}

fn parse_mark(raw: &[u8]) -> Result<u64> {
    let text = std::str::from_utf8(raw).map_err(|_| corrupt("invalid mark"))?;
    let number = text
        .strip_prefix(':')
        .ok_or_else(|| corrupt("invalid mark"))?
        .parse::<u64>()
        .map_err(|_| corrupt("invalid mark"))?;
    if number == 0 {
        return Err(corrupt("mark :0 cannot be used"));
    }
    Ok(number)
}

fn parse_mode(raw: &[u8]) -> Result<u32> {
    let text = std::str::from_utf8(raw).map_err(|_| corrupt("Corrupt mode"))?;
    let mode =
        u32::from_str_radix(text, 8).map_err(|_| corrupt(format!("Corrupt mode: {text}")))?;
    if matches!(mode, 0o644 | 0o100644) {
        Ok(0o100644)
    } else if matches!(mode, 0o755 | 0o100755) {
        Ok(0o100755)
    } else if mode == 0o120000 || mode == 0o160000 || mode == 0o040000 {
        Ok(mode)
    } else {
        Err(corrupt(format!("Corrupt mode: {text}")))
    }
}

fn decode_path(raw: &[u8], field: &str) -> Result<Vec<u8>> {
    if !raw.starts_with(b"\"") {
        return Ok(raw.to_vec());
    }
    if raw.len() < 2 || raw.last() != Some(&b'\"') {
        return Err(corrupt(
            if raw.get(1..).is_some_and(|rest| rest.contains(&b'\"')) {
                format!("garbage after {field}")
            } else {
                format!("invalid {field}")
            },
        ));
    }
    let mut out = Vec::new();
    let mut i = 1;
    while i + 1 < raw.len() {
        if raw[i] != b'\\' {
            out.push(raw[i]);
            i += 1;
            continue;
        }
        i += 1;
        let ch = *raw
            .get(i)
            .ok_or_else(|| corrupt(format!("invalid {field}")))?;
        i += 1;
        match ch {
            b'a' => out.push(7),
            b'b' => out.push(8),
            b'f' => out.push(12),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'v' => out.push(11),
            b'\\' | b'\"' => out.push(ch),
            b'0'..=b'7' => {
                let mut value = u16::from(ch - b'0');
                for _ in 0..2 {
                    if i < raw.len() - 1 && (b'0'..=b'7').contains(&raw[i]) {
                        value = value * 8 + u16::from(raw[i] - b'0');
                        i += 1;
                    }
                }
                if value > 255 {
                    return Err(corrupt(format!("invalid {field}")));
                }
                out.push(value as u8);
            }
            _ => return Err(corrupt(format!("invalid {field}"))),
        }
    }
    Ok(out)
}

fn validate_path(path: &[u8]) -> Result<()> {
    if path.is_empty() {
        return Err(corrupt("invalid path"));
    }
    validate_path_allow_root_named(path, "path")
}

fn validate_path_allow_root(path: &[u8]) -> Result<()> {
    validate_path_allow_root_named(path, "path")
}

fn validate_path_allow_root_named(path: &[u8], field: &str) -> Result<()> {
    if path.is_empty() {
        return Ok(());
    }
    if path.contains(&0) {
        return Err(corrupt(format!("NUL in {field}")));
    }
    if path.starts_with(b"/")
        || path.ends_with(b"/")
        || path.split(|b| *b == b'/').any(|part| {
            part.is_empty() || part == b"." || part == b".." || part.eq_ignore_ascii_case(b".git")
        })
    {
        return Err(corrupt(format!("invalid {field}")));
    }
    Ok(())
}

fn split_two_paths(raw: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let (left, right) = if raw.starts_with(b"\"") {
        let mut escaped = false;
        let end = raw
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(i, b)| {
                if escaped {
                    escaped = false;
                    None
                } else if *b == b'\\' {
                    escaped = true;
                    None
                } else if *b == b'\"' {
                    Some(i)
                } else {
                    None
                }
            })
            .ok_or_else(|| corrupt("invalid source"))?;
        let rest = raw
            .get(end + 1..)
            .and_then(|v| v.strip_prefix(b" "))
            .ok_or_else(|| corrupt("missing space after source"))?;
        (&raw[..=end], rest)
    } else {
        let (a, b) = split_first_space(raw).ok_or_else(|| corrupt("missing space after source"))?;
        (a, b)
    };
    Ok((decode_path(left, "source")?, decode_path(right, "dest")?))
}

fn split_first_space(raw: &[u8]) -> Option<(&[u8], &[u8])> {
    let index = raw.iter().position(|byte| *byte == b' ')?;
    Some((&raw[..index], &raw[index + 1..]))
}

fn remove_path(tree: &mut BTreeMap<Vec<u8>, FileEntry>, path: &[u8]) {
    tree.retain(|key, _| key.as_slice() != path && !is_child_path(key, path));
}

fn remove_ancestors(tree: &mut BTreeMap<Vec<u8>, FileEntry>, path: &[u8]) {
    for (index, byte) in path.iter().enumerate() {
        if *byte == b'/' {
            tree.remove(&path[..index]);
        }
    }
}

fn is_child_path(path: &[u8], parent: &[u8]) -> bool {
    if parent.is_empty() {
        return !path.is_empty();
    }
    path.len() > parent.len() && path.starts_with(parent) && path[parent.len()] == b'/'
}

fn load_submodule_rewrites(
    from_values: Vec<&std::ffi::OsStr>,
    to_values: Vec<&std::ffi::OsStr>,
) -> Result<BTreeMap<ObjectId, ObjectId>> {
    let from = parse_rewrite_options(from_values, "rewrite-submodules-from")?;
    let to = parse_rewrite_options(to_values, "rewrite-submodules-to")?;
    if from.keys().collect::<BTreeSet<_>>() != to.keys().collect::<BTreeSet<_>>() {
        return Err(usage(
            "rewrite-submodules-from and rewrite-submodules-to must be paired",
        ));
    }
    let mut rewrites = BTreeMap::new();
    for (name, from_path) in from {
        let from_marks = read_rewrite_marks(&from_path)?;
        let to_marks = read_rewrite_marks(&to[&name])?;
        for (mark, old_oid) in from_marks {
            if let Some(new_oid) = to_marks.get(&mark) {
                rewrites.insert(old_oid, *new_oid);
            }
        }
    }
    Ok(rewrites)
}

fn parse_rewrite_options(
    values: Vec<&std::ffi::OsStr>,
    option: &str,
) -> Result<BTreeMap<String, PathBuf>> {
    let mut entries = BTreeMap::new();
    for value in values {
        let value = value
            .to_str()
            .ok_or_else(|| usage(format!("invalid {option} value")))?;
        let (name, path) = value
            .split_once(':')
            .filter(|(name, path)| !name.is_empty() && !path.is_empty())
            .ok_or_else(|| usage(format!("{option} must be <name>:<file>")))?;
        if entries
            .insert(name.to_owned(), PathBuf::from(path))
            .is_some()
        {
            return Err(usage(format!("duplicate submodule rewrite name: {name}")));
        }
    }
    Ok(entries)
}

fn read_rewrite_marks(path: &Path) -> Result<BTreeMap<u64, ObjectId>> {
    let content =
        fs::read(path).map_err(|error| Error::fatal(format!("{}: {error}", path.display())))?;
    let mut marks = BTreeMap::new();
    for line in content
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let (mark, raw_oid) =
            split_first_space(line).ok_or_else(|| corrupt("invalid marks file"))?;
        let mark = parse_mark(mark)?;
        let raw_oid = std::str::from_utf8(raw_oid).map_err(|_| corrupt("invalid marks file"))?;
        let object_hash = match raw_oid.len() {
            40 => ori_core::hash::HashKind::Sha1,
            64 => ori_core::hash::HashKind::Sha256,
            _ => return Err(corrupt("invalid marks file object id")),
        };
        let oid = ObjectId::from_hex(object_hash, raw_oid)
            .map_err(|_| corrupt("invalid marks file object id"))?;
        marks.insert(mark, oid);
    }
    Ok(marks)
}

fn marks_path(repo: &Repository, raw: &std::ffi::OsStr, relative: bool) -> Result<PathBuf> {
    let path = PathBuf::from(raw);
    if !relative || path.is_absolute() {
        return Ok(path);
    }
    Ok(repo.git_dir.join("info/fast-import").join(path))
}

fn merge_stream_marks(repo: &Repository, path: &Path, state: &mut ImportState) -> Result<()> {
    let mut imported = BTreeMap::new();
    load_marks(repo, path, &mut imported)?;
    for (mark, oid) in imported {
        if !state.commandline_marks.contains(&mark) {
            state.marks.insert(mark, oid);
        }
    }
    Ok(())
}

fn load_marks(repo: &Repository, path: &Path, marks: &mut BTreeMap<u64, ObjectId>) -> Result<()> {
    let content =
        fs::read(path).map_err(|error| Error::fatal(format!("{}: {error}", path.display())))?;
    for line in content
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let (mark, oid) = split_first_space(line).ok_or_else(|| corrupt("invalid marks file"))?;
        let mark = parse_mark(mark)?;
        let oid = std::str::from_utf8(oid).map_err(|_| corrupt("invalid marks file"))?;
        let kind = if oid.len() == 64 {
            ori_core::hash::HashKind::Sha256
        } else {
            ori_core::hash::HashKind::Sha1
        };
        let oid =
            ObjectId::from_hex(kind, oid).map_err(|_| corrupt("invalid marks file object id"))?;
        repo.read_object(&oid)
            .map_err(|_| corrupt(format!("object {oid} not found in marks file")))?;
        marks.insert(mark, oid);
    }
    Ok(())
}

fn export_marks(
    repo: &Repository,
    state: &ImportState,
    paths: Vec<&std::ffi::OsStr>,
) -> Result<()> {
    let mut output = Vec::new();
    for (mark, oid) in &state.marks {
        output.extend_from_slice(format!(":{mark} {oid}\n").as_bytes());
    }
    let mut all = paths
        .into_iter()
        .map(|raw| marks_path(repo, raw, state.relative_marks))
        .collect::<Result<Vec<_>>>()?;
    if all.is_empty()
        && let Some(path) = &state.marks_dir
    {
        all.push(path.clone());
    }
    all.sort();
    all.dedup();
    for path in all {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        ori_core::config::write_lockfile(&path, &output)?;
    }
    Ok(())
}

fn finalize_refs(repo: &Repository, state: &mut ImportState) -> Result<Vec<RefChange>> {
    let mut changes = Vec::new();
    for (name, new) in &state.branches {
        if let (Some(new_oid), Ok(old_oid)) = (new, repo.resolve_ref(name))
            && !state.force
            && !name.starts_with("refs/tags/")
        {
            let ancestors = ori_core::revision::reachable_commits(repo, &[*new_oid], false)?;
            if !ancestors.contains_key(&old_oid) {
                eprintln!(
                    "warning: Not updating {name} (new tip {new_oid} does not contain {old_oid})"
                );
                state.non_fast_forward_skipped = true;
                continue;
            }
        }
        let change = RefChange {
            name: name.clone(),
            new_value: new.map(RefValue::Oid),
            expected: ExpectedValue::Any,
            verify_only: false,
            no_deref: false,
            create_reflog: false,
        };
        changes.push(change);
    }
    Ok(changes)
}

fn checkpoint(
    repo: &Repository,
    before: &mut BTreeSet<ObjectId>,
    state: &mut ImportState,
    marks_paths: Vec<&std::ffi::OsStr>,
) -> Result<()> {
    let changes = finalize_refs(repo, state)?;
    if !changes.is_empty() {
        repo.apply_ref_transaction(&changes, Some("fast-import"))?;
    }
    export_marks(repo, state, marks_paths)?;
    write_import_pack(repo, before, state)?;
    *before = repo.all_object_ids()?;
    Ok(())
}

fn write_import_pack(
    repo: &Repository,
    before: &BTreeSet<ObjectId>,
    state: &ImportState,
) -> Result<()> {
    let new_ids = repo
        .all_object_ids()?
        .difference(before)
        .copied()
        .collect::<Vec<_>>();
    if new_ids.is_empty() {
        return Ok(());
    }
    let objects = new_ids
        .iter()
        .map(|oid| {
            let object = repo.read_object(oid)?;
            Ok(PackInputObject::new(object.kind, object.data))
        })
        .collect::<Result<Vec<_>>>()?;
    let options = PackWriteOptions {
        depth: state.pack_depth,
        ..PackWriteOptions::default()
    };
    let bytes = PackWriter::new(repo.hash, options).write(&objects)?.bytes;
    let parsed = super::pack_support::parse_pack(repo, &bytes)?;
    let base = repo
        .objects_dir()
        .join("pack")
        .join(format!("pack-{}", parsed.checksum));
    super::pack_support::write_pack_pair(repo, &base, &bytes)?;
    write_pack_edges(repo, state, &base, &new_ids)?;
    for oid in new_ids {
        let hex = oid.to_hex();
        let path = repo.objects_dir().join(&hex[..2]).join(&hex[2..]);
        let _ = fs::remove_file(path);
    }
    Ok(())
}

fn write_pack_edges(
    repo: &Repository,
    state: &ImportState,
    base: &Path,
    new_ids: &[ObjectId],
) -> Result<()> {
    let Some(path) = &state.export_pack_edges else {
        return Ok(());
    };
    let packed = new_ids.iter().copied().collect::<BTreeSet<_>>();
    let mut boundaries = BTreeSet::new();
    for oid in new_ids {
        let object = repo.read_object(oid)?;
        if object.kind == ObjectKind::Commit {
            let commit = Commit::parse(&object.data, repo.hash)?;
            if commit.parents.iter().any(|parent| !packed.contains(parent)) {
                boundaries.insert(*oid);
            }
        }
    }
    if boundaries.is_empty() {
        return Ok(());
    }
    let pack = base.with_extension("pack");
    let cwd = std::env::current_dir()?;
    let pack = pack.strip_prefix(&cwd).unwrap_or(&pack);
    let mut output = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    for boundary in boundaries {
        writeln!(output, "{}: {boundary}", pack.display())?;
    }
    Ok(())
}

fn corrupt(message: impl Into<String>) -> Error {
    Error::fatal(message)
}
fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!("error: {}\n{USAGE}", message.into()))
}
