use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use ori_core::object::ObjectKind;
use ori_core::object::typed::{Commit, Tag};
use ori_core::pathspec::{GlobalPathspecFlags, Pathspec};
use ori_core::repo::Repository;
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str =
    "usage: git fast-export [<options>] [<revision-range>] [[--] <path>...]";
const HELP: &str = "usage: git fast-export [<options>] [<revision-range>] [[--] <path>...]\n\n    --[no-]progress <n>   show progress after <n> objects\n    --[no-]signed-tags <mode>\n                          select handling of signed tags\n    --[no-]signed-commits <mode>\n                          select handling of signed commits\n    --[no-]tag-of-filtered-object <mode>\n                          select handling of tags that tag filtered objects\n    --[no-]reencode <mode>\n                          select handling of commit messages in an alternate encoding\n    --[no-]export-marks <file>\n                          dump marks to this file\n    --[no-]import-marks <file>\n                          import marks from this file\n    --[no-]import-marks-if-exists <file>\n                          import marks from this file if it exists\n    --[no-]fake-missing-tagger\n                          fake a tagger when tags lack one\n    --[no-]full-tree      output full tree for each commit\n    --[no-]use-done-feature\n                          use the done feature to terminate the stream\n    --no-data             skip output of blob data\n    --data                opposite of --no-data\n    --[no-]refspec <refspec>\n                          apply refspec to exported refs\n    --[no-]anonymize      anonymize output\n    --anonymize-map <from:to>\n                          convert <from> to <to> in anonymized output\n    --[no-]reference-excluded-parents\n                          reference parents which are not in fast-export stream by object id\n    --[no-]show-original-ids\n                          show original object ids of blobs/commits\n    --[no-]mark-tags      label tags with mark ids\n\n";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help"),
    Opt::boolean(None, "all", false, "export all refs"),
    Opt::boolean(None, "branches", false, "export branches"),
    Opt::boolean(None, "tags", false, "export tags"),
    Opt::boolean(None, "remotes", false, "export remote-tracking refs"),
    Opt::boolean(None, "first-parent", false, "follow only the first parent"),
    Opt::boolean(
        None,
        "full-tree",
        false,
        "export complete trees for every commit",
    ),
    Opt::boolean(None, "no-data", false, "omit blob contents"),
    Opt::boolean(None, "show-original-ids", false, "show original object ids"),
    Opt::boolean(
        None,
        "reference-excluded-parents",
        false,
        "keep references to excluded parents",
    ),
    Opt::boolean(
        None,
        "mark-tags",
        false,
        "mark tags as well as commits and blobs",
    ),
    Opt::boolean(
        None,
        "fake-missing-tagger",
        false,
        "supply a tagger for old tags",
    ),
    Opt::boolean(None, "use-done-feature", false, "include the done feature"),
    Opt::boolean(None, "anonymize", false, "anonymize repository data"),
    Opt::string_list(
        None,
        "anonymize-map",
        "from:to",
        false,
        "map anonymized values",
    ),
    Opt::string(
        None,
        "signed-commits",
        "mode",
        false,
        "handling of signed commits",
    ),
    Opt::string_list(None, "import-marks", "file", false, "read marks from file"),
    Opt::string_list(
        None,
        "import-marks-if-exists",
        "file",
        false,
        "read marks from file if it exists",
    ),
    Opt::string_list(None, "export-marks", "file", false, "write marks to file"),
    Opt::string_list(None, "refspec", "spec", false, "rewrite exported refs"),
    Opt::string(
        None,
        "signed-tags",
        "mode",
        false,
        "handling of signed tags",
    ),
    Opt::string(
        None,
        "tag-of-filtered-object",
        "mode",
        false,
        "handling of filtered tags",
    ),
    Opt::string(
        None,
        "reencode",
        "mode",
        false,
        "handling of commit encodings",
    ),
    Opt::string(
        None,
        "progress",
        "n",
        false,
        "emit progress every n objects",
    ),
    Opt::boolean(Some('M'), "detect-renames", false, "detect renames"),
    Opt::boolean(Some('C'), "detect-copies", false, "detect copies"),
];

struct Exporter<'a> {
    repo: &'a Repository,
    output: Vec<u8>,
    marks: BTreeMap<ObjectId, u64>,
    blobs: BTreeMap<ObjectId, u64>,
    saved_marks: BTreeMap<u64, ObjectId>,
    emitted_commits: BTreeSet<ObjectId>,
    next_mark: u64,
    no_data: bool,
    original_ids: bool,
    full_tree: bool,
    reference_excluded: bool,
    mark_tags: bool,
    signed_tags: String,
    reencode: String,
    fake_missing_tagger: bool,
    tag_of_filtered_object: String,
    pathspec: Option<Pathspec>,
    detect_renames: bool,
    detect_copies: bool,
}

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::Output(0, HELP.to_owned()));
    }
    if parsed.is_set("anonymize") {
        return Err(Error::fatal(
            "fast-export: --anonymize is not supported by ori",
        ));
    }
    let repo = Repository::discover()?;
    let mut saved = BTreeMap::new();
    for file in parsed.values("import-marks") {
        load_marks(Path::new(file), &mut saved)?;
    }
    for file in parsed.values("import-marks-if-exists") {
        let path = Path::new(file);
        if path.exists() {
            load_marks(path, &mut saved)?;
        }
    }
    let next_mark = saved
        .keys()
        .next_back()
        .copied()
        .unwrap_or(0)
        .saturating_add(1);
    let mut exp = Exporter {
        repo: &repo,
        output: Vec::new(),
        marks: saved.iter().map(|(mark, oid)| (*oid, *mark)).collect(),
        blobs: BTreeMap::new(),
        saved_marks: saved,
        emitted_commits: BTreeSet::new(),
        next_mark,
        no_data: parsed.is_set("no-data"),
        original_ids: parsed.is_set("show-original-ids"),
        full_tree: parsed.is_set("full-tree"),
        reference_excluded: parsed.is_set("reference-excluded-parents"),
        mark_tags: parsed.is_set("mark-tags"),
        signed_tags: parsed
            .value("signed-tags")
            .and_then(|v| v.to_str())
            .unwrap_or("abort")
            .to_owned(),
        reencode: parsed
            .value("reencode")
            .and_then(|v| v.to_str())
            .unwrap_or("abort")
            .to_owned(),
        fake_missing_tagger: parsed.is_set("fake-missing-tagger"),
        tag_of_filtered_object: parsed
            .value("tag-of-filtered-object")
            .and_then(|v| v.to_str())
            .unwrap_or("abort")
            .to_owned(),
        pathspec: None,
        detect_renames: parsed.is_set("detect-renames"),
        detect_copies: parsed.is_set("detect-copies"),
    };
    if parsed.is_set("use-done-feature") {
        exp.output.extend_from_slice(b"feature done\n\n");
    }
    let (revision_args, path_args) = split_revision_and_path_arguments(&parsed.arguments);
    let first_parent =
        parsed.is_set("first-parent") || parsed.arguments.iter().any(|arg| arg == "--first-parent");
    exp.pathspec = parse_pathspec(&repo, path_args)?;
    let mut refs = if parsed.is_set("all") {
        repo.enumerate_refs()?.into_iter().collect::<Vec<_>>()
    } else if parsed.is_set("branches") || parsed.is_set("tags") || parsed.is_set("remotes") {
        repo.enumerate_refs()?
            .into_iter()
            .filter(|(name, _)| {
                (parsed.is_set("branches") && name.starts_with("refs/heads/"))
                    || (parsed.is_set("tags") && name.starts_with("refs/tags/"))
                    || (parsed.is_set("remotes") && name.starts_with("refs/remotes/"))
            })
            .collect::<Vec<_>>()
    } else {
        refs_from_arguments(&repo, &revision_args)?
    };
    for (name, _) in &mut refs {
        *name = rewrite_refspec(name, parsed.values("refspec"));
    }
    let deleted_refs = parsed
        .values("refspec")
        .into_iter()
        .filter_map(|spec| spec.to_str())
        .filter_map(|spec| spec.strip_prefix('+').unwrap_or(spec).split_once(':'))
        .filter(|(source, _)| source.is_empty())
        .map(|(_, destination)| destination.to_owned())
        .collect::<BTreeSet<_>>();
    for name in &deleted_refs {
        exp.output.extend_from_slice(
            format!("reset {name}\nfrom {}\n\n", ObjectId::null(repo.hash)).as_bytes(),
        );
    }
    if refs.is_empty() && deleted_refs.is_empty() {
        return Err(Error::fatal("fast-export: no refs specified"));
    }
    let mut starts = Vec::new();
    let mut ref_tips = Vec::new();
    for (name, oid) in &refs {
        let object = repo.read_object(oid)?;
        let tip = if object.kind == ObjectKind::Tag {
            peel_commit(&repo, *oid)?
        } else if object.kind == ObjectKind::Commit {
            Some(*oid)
        } else {
            None
        };
        if let Some(tip) = tip {
            starts.push(tip);
            ref_tips.push((name.clone(), *oid, tip));
        }
    }
    let all_reachable = ori_core::revision::reachable_commits(&repo, &starts, false)?;
    let mut included =
        selected_commits(&repo, &revision_args, parsed.is_set("all"), &all_reachable)?;
    if first_parent {
        let mut first_parent_included = BTreeSet::new();
        for (_, _, tip) in &ref_tips {
            let mut current = Some(*tip);
            while let Some(oid) = current {
                if !included.contains(&oid) || !first_parent_included.insert(oid) {
                    break;
                }
                current = ori_core::revision::read_commit(&repo, oid)?
                    .parents
                    .first()
                    .copied();
            }
        }
        included = first_parent_included;
    }
    if let Some(pathspec) = &exp.pathspec {
        let mut path_included = BTreeSet::new();
        for oid in &included {
            let commit = ori_core::revision::read_commit(&repo, *oid)?;
            if commit_touches_pathspec(&repo, *oid, &commit, pathspec)? {
                path_included.insert(*oid);
            }
        }
        included = path_included;
    }
    let mut order = Vec::new();
    let mut seen = BTreeSet::new();
    for (_, _, tip) in &ref_tips {
        visit_commit(&repo, *tip, &included, first_parent, &mut seen, &mut order)?;
    }
    for oid in &included {
        visit_commit(&repo, *oid, &included, first_parent, &mut seen, &mut order)?;
    }
    let mut owner = HashMap::<ObjectId, String>::new();
    let has_branch_ref = ref_tips
        .iter()
        .any(|(name, _, _)| !name.starts_with("refs/tags/"));
    for (name, _, tip) in &ref_tips {
        if !name.starts_with("refs/tags/") || (!has_branch_ref && exp.pathspec.is_some()) {
            assign_ref(&repo, *tip, name, &included, first_parent, &mut owner)?;
        }
    }
    let fallback_ref = if !has_branch_ref && exp.pathspec.is_some() {
        ref_tips
            .first()
            .map(|(name, _, _)| name.clone())
            .unwrap_or_else(|| "refs/heads/fast-export".into())
    } else {
        "refs/heads/fast-export".into()
    };
    let mut reset_refs = BTreeSet::new();
    if exp.pathspec.is_some() && !included.is_empty() {
        for (name, oid) in &refs {
            if let Some(tip) = peel_commit(&repo, *oid)?
                && !included.contains(&tip)
            {
                reset_refs.insert(name.clone());
            }
        }
    }
    let mut emitted_resets = BTreeSet::new();
    for oid in &order {
        let commit = ori_core::revision::read_commit(&repo, *oid)?;
        let name = owner
            .get(oid)
            .cloned()
            .unwrap_or_else(|| fallback_ref.clone());
        let reset_before = reset_refs.contains(&name) && emitted_resets.insert(name.clone());
        exp.emit_commit(*oid, commit, name, &included, reset_before)?;
    }
    for name in reset_refs.difference(&emitted_resets) {
        exp.output
            .extend_from_slice(format!("reset {name}\n\n").as_bytes());
    }
    let mut exported_refs = BTreeSet::new();
    for (name, oid) in &refs {
        if name.starts_with("refs/tags/") {
            exp.emit_tag(name, *oid, &included, false)?;
        } else if !exported_refs.contains(name) {
            if !reset_refs.contains(name) && !exp.emitted_commits.contains(oid) {
                if let Some(mark) = exp.marks.get(oid) {
                    exp.output
                        .extend_from_slice(format!("reset {name}\nfrom :{mark}\n\n").as_bytes());
                } else {
                    exp.output.extend_from_slice(
                        format!("reset {name}\nfrom {}\n\n", ObjectId::null(repo.hash)).as_bytes(),
                    );
                }
            }
            exported_refs.insert(name.clone());
        }
    }
    if parsed.is_set("use-done-feature") {
        exp.output.extend_from_slice(b"done\n");
    }
    io::stdout().write_all(&exp.output)?;
    io::stdout().flush()?;
    let mut marks = exp.saved_marks;
    for (oid, mark) in exp.marks {
        if exp.repo.read_object(&oid).is_ok_and(|object| {
            object.kind == ObjectKind::Commit || (exp.mark_tags && object.kind == ObjectKind::Tag)
        }) {
            marks.insert(mark, oid);
        }
    }
    if !parsed.values("export-marks").is_empty() {
        let data = marks
            .iter()
            .map(|(mark, oid)| format!(":{mark} {oid}\n"))
            .collect::<String>();
        for file in parsed.values("export-marks") {
            ori_core::config::write_lockfile(Path::new(file), data.as_bytes())?;
        }
    }
    Ok(())
}

impl Exporter<'_> {
    fn new_mark(&mut self, oid: ObjectId) -> u64 {
        if let Some(mark) = self.marks.get(&oid) {
            return *mark;
        }
        let mark = self.next_mark;
        self.next_mark = self.next_mark.saturating_add(1);
        self.marks.insert(oid, mark);
        mark
    }

    fn reference(&self, oid: ObjectId) -> String {
        self.marks
            .get(&oid)
            .map(|mark| format!(":{mark}"))
            .unwrap_or_else(|| oid.to_hex())
    }

    fn emit_commit(
        &mut self,
        oid: ObjectId,
        commit: Commit,
        refname: String,
        included: &BTreeSet<ObjectId>,
        reset_before: bool,
    ) -> Result<()> {
        if self.saved_marks.values().any(|marked| *marked == oid) {
            return Ok(());
        }
        let encoding_header = commit
            .extra_headers
            .iter()
            .find(|header| header.starts_with(b"encoding "));
        if encoding_header.is_some() {
            if self.reencode == "abort" {
                return Err(Error::fatal(
                    "fast-export: cannot reencode commit with non-UTF-8 encoding",
                ));
            }
            if !matches!(self.reencode.as_str(), "yes" | "no") {
                return Err(Error::fatal("invalid reencode mode"));
            }
        }
        let mut files = self
            .repo
            .read_tree_entries(&oid.to_hex())?
            .into_iter()
            .map(|entry| (entry.path, (entry.mode, entry.oid)))
            .collect::<BTreeMap<_, _>>();
        let mut parent_files = if let Some(parent) = commit.parents.first() {
            self.repo
                .read_tree_entries(&parent.to_hex())
                .unwrap_or_default()
                .into_iter()
                .map(|entry| (entry.path, (entry.mode, entry.oid)))
                .collect::<BTreeMap<_, _>>()
        } else {
            BTreeMap::new()
        };
        if let Some(pathspec) = &self.pathspec {
            files.retain(|path, _| pathspec.match_path(path, None).is_some());
            parent_files.retain(|path, _| pathspec.match_path(path, None).is_some());
        }
        let reemit_all = self.pathspec.is_some()
            && commit
                .parents
                .first()
                .is_some_and(|parent| self.saved_marks.values().any(|marked| marked == parent));
        let full = self.full_tree
            || (commit.parents.first().is_some_and(|parent| {
                !included.contains(parent) && !self.marks.contains_key(parent)
            }) && !self.reference_excluded);
        if !self.no_data {
            for (path, (mode, blob)) in &files {
                if (full || reemit_all || parent_files.get(path) != Some(&(*mode, *blob)))
                    && *mode != 0o160000
                    && self.repo.read_object(blob)?.kind == ObjectKind::Blob
                {
                    self.emit_blob(*blob)?;
                }
            }
        }
        let reset_existing_root = commit.parents.is_empty()
            && !refname.starts_with("refs/tags/")
            && self.repo.resolve_ref(&refname).is_ok();
        if reset_existing_root {
            self.output.extend_from_slice(
                format!(
                    "reset {refname}\nfrom {}\n\n",
                    ObjectId::null(self.repo.hash)
                )
                .as_bytes(),
            );
        } else if reset_before {
            self.output
                .extend_from_slice(format!("reset {refname}\n").as_bytes());
        }
        let mark = self.new_mark(oid);
        self.emitted_commits.insert(oid);
        self.output
            .extend_from_slice(format!("commit {refname}\nmark :{mark}\n").as_bytes());
        if self.original_ids {
            self.output
                .extend_from_slice(format!("original-oid {oid}\n").as_bytes());
        }
        if commit.author != commit.committer {
            self.output.extend_from_slice(b"author ");
            self.output.extend_from_slice(&commit.author.to_bytes());
            self.output.push(b'\n');
        }
        self.output.extend_from_slice(b"committer ");
        self.output.extend_from_slice(&commit.committer.to_bytes());
        self.output.push(b'\n');
        let reencoded_message = if self.reencode == "yes" {
            encoding_header.and_then(|header| {
                std::str::from_utf8(header.strip_prefix(b"encoding ")?)
                    .ok()
                    .and_then(|encoding| reencode_message(&commit.message, encoding))
            })
        } else {
            None
        };
        for header in &commit.extra_headers {
            if header.starts_with(b"encoding ") && reencoded_message.is_some() {
                continue;
            }
            if header.starts_with(b"gpgsig") {
                continue;
            }
            self.output.extend_from_slice(header);
            self.output.push(b'\n');
        }
        let message = reencoded_message.as_deref().unwrap_or(&commit.message);
        self.output
            .extend_from_slice(format!("data {}\n", message.len()).as_bytes());
        self.output.extend_from_slice(message);
        if !message.ends_with(b"\n") {
            self.output.push(b'\n');
        }
        if let Some(parent) = commit.parents.first()
            && (included.contains(parent)
                || self.marks.contains_key(parent)
                || self.reference_excluded)
        {
            self.output
                .extend_from_slice(format!("from {}\n", self.reference(*parent)).as_bytes());
        }
        for parent in commit.parents.iter().skip(1) {
            if included.contains(parent)
                || self.marks.contains_key(parent)
                || self.reference_excluded
            {
                self.output
                    .extend_from_slice(format!("merge {}\n", self.reference(*parent)).as_bytes());
            }
        }
        if full {
            self.output.extend_from_slice(b"deleteall\n");
            for (path, (mode, blob)) in &files {
                self.emit_modify(*mode, *blob, path)?;
            }
        } else {
            let mut removed = parent_files
                .keys()
                .filter(|path| !files.contains_key(*path))
                .cloned()
                .collect::<BTreeSet<_>>();
            let mut changed = files
                .iter()
                .filter(|(path, value)| reemit_all || parent_files.get(*path) != Some(*value))
                .map(|(path, value)| (path.clone(), *value))
                .collect::<Vec<_>>();
            if self.detect_renames {
                let mut renamed_sources = Vec::new();
                for source in &removed {
                    let Some((destination, _)) = changed
                        .iter()
                        .find(|(_, value)| parent_files.get(source) == Some(value))
                    else {
                        continue;
                    };
                    self.output.extend_from_slice(b"R ");
                    self.output.extend_from_slice(&quote_path(source));
                    self.output.push(b' ');
                    self.output.extend_from_slice(&quote_path(destination));
                    self.output.push(b'\n');
                    renamed_sources.push(source.clone());
                    let destination = destination.clone();
                    changed.retain(|(path, _)| *path != destination);
                }
                for source in renamed_sources {
                    removed.remove(&source);
                }
            }
            if self.detect_copies {
                let mut copied_destinations = Vec::new();
                for (destination, value) in &changed {
                    if let Some((source, _)) = parent_files.iter().find(|(source, source_value)| {
                        *source != destination && *source_value == value
                    }) {
                        self.output.extend_from_slice(b"C ");
                        self.output.extend_from_slice(&quote_path(source));
                        self.output.push(b' ');
                        self.output.extend_from_slice(&quote_path(destination));
                        self.output.push(b'\n');
                        copied_destinations.push(destination.clone());
                    }
                }
                changed.retain(|(path, _)| !copied_destinations.contains(path));
            }
            for path in removed {
                self.output.extend_from_slice(b"D ");
                self.output.extend_from_slice(&quote_path(&path));
                self.output.push(b'\n');
            }
            for (path, (mode, blob)) in changed {
                self.emit_modify(mode, blob, &path)?;
            }
        }
        self.output.push(b'\n');
        Ok(())
    }

    fn emit_blob(&mut self, oid: ObjectId) -> Result<()> {
        if self.blobs.contains_key(&oid) {
            return Ok(());
        }
        let object = self.repo.read_object(&oid)?;
        let mark = self.new_mark(oid);
        self.blobs.insert(oid, mark);
        self.output
            .extend_from_slice(format!("blob\nmark :{mark}\n").as_bytes());
        if self.original_ids {
            self.output
                .extend_from_slice(format!("original-oid {oid}\n").as_bytes());
        }
        self.output
            .extend_from_slice(format!("data {}\n", object.data.len()).as_bytes());
        self.output.extend_from_slice(&object.data);
        self.output.push(b'\n');
        Ok(())
    }

    fn emit_modify(&mut self, mode: u32, oid: ObjectId, path: &[u8]) -> Result<()> {
        self.output
            .extend_from_slice(format!("M {:o} ", mode).as_bytes());
        if mode == 0o160000 {
            self.output.extend_from_slice(oid.to_hex().as_bytes());
        } else {
            let object = self.repo.read_object(&oid)?;
            if object.kind == ObjectKind::Blob {
                if self.no_data {
                    self.output.extend_from_slice(oid.to_hex().as_bytes());
                } else {
                    let mark = self
                        .blobs
                        .get(&oid)
                        .ok_or_else(|| Error::fatal("missing exported blob mark"))?;
                    self.output.extend_from_slice(format!(":{mark}").as_bytes());
                }
            } else {
                self.output.extend_from_slice(oid.to_hex().as_bytes());
            }
        }
        self.output.push(b' ');
        self.output.extend_from_slice(&quote_path(path));
        self.output.push(b'\n');
        Ok(())
    }

    fn emit_tag(
        &mut self,
        refname: &str,
        oid: ObjectId,
        included: &BTreeSet<ObjectId>,
        nested: bool,
    ) -> Result<()> {
        let object = self.repo.read_object(&oid)?;
        if object.kind != ObjectKind::Tag {
            if object.kind == ObjectKind::Tree {
                return Ok(());
            }
            if object.kind == ObjectKind::Blob && !self.no_data {
                self.emit_blob(oid)?;
            }
            let target = self.reference(oid);
            self.output
                .extend_from_slice(format!("reset {refname}\nfrom {target}\n\n").as_bytes());
            return Ok(());
        }
        let tag = parse_export_tag(&object.data, self.repo.hash)?;
        let nested_tag = self
            .repo
            .read_object(&tag.object)
            .is_ok_and(|target| target.kind == ObjectKind::Tag);
        if let Ok(target) = self.repo.read_object(&tag.object) {
            if target.kind == ObjectKind::Tree {
                return Ok(());
            }
            if target.kind == ObjectKind::Blob && !self.no_data {
                self.emit_blob(tag.object)?;
            } else if nested_tag && self.mark_tags {
                self.emit_tag(refname, tag.object, included, true)?;
            }
        }
        let target_is_filtered = self.repo.read_object(&tag.object).is_ok_and(|target| {
            target.kind == ObjectKind::Commit && !included.contains(&tag.object)
        });
        if target_is_filtered {
            match self.tag_of_filtered_object.as_str() {
                "drop" => return Ok(()),
                "rewrite" => {}
                "abort" => {
                    return Err(Error::fatal(
                        "fast-export: encountered tag of filtered object",
                    ));
                }
                _ => return Err(Error::fatal("invalid tag-of-filtered-object mode")),
            }
        }
        let tag_target = if nested {
            ObjectId::null(self.repo.hash)
        } else if target_is_filtered && self.tag_of_filtered_object == "rewrite" {
            nearest_included_ancestor(self.repo, tag.object, included)?.unwrap_or_else(|| {
                if self.pathspec.is_some() {
                    ObjectId::null(self.repo.hash)
                } else {
                    tag.object
                }
            })
        } else {
            tag.object
        };
        const SIGNATURE: &[u8] = b"-----BEGIN PGP SIGNATURE-----";
        let signature_start = tag
            .message
            .windows(SIGNATURE.len())
            .position(|window| window == SIGNATURE);
        let signed = signature_start.is_some();
        if !matches!(
            self.signed_tags.as_str(),
            "abort" | "strip" | "warn-strip" | "verbatim" | "warn-verbatim" | "warn"
        ) {
            return Err(Error::fatal("invalid signed-tags mode"));
        }
        if signed && self.signed_tags == "abort" {
            return Err(Error::fatal("fast-export: encountered signed tag"));
        }
        if signed && (self.signed_tags.starts_with("warn-") || self.signed_tags == "warn") {
            eprintln!("warning: signed tag {} will be exported", refname);
        }
        let mut message = tag.message;
        if signed && matches!(self.signed_tags.as_str(), "strip" | "warn-strip") {
            let start = signature_start.unwrap_or(message.len());
            message.truncate(start);
        }
        let name = refname.strip_prefix("refs/tags/").unwrap_or(refname);
        self.output
            .extend_from_slice(format!("tag {name}\n").as_bytes());
        if self.mark_tags {
            let mark = self.new_mark(oid);
            self.output
                .extend_from_slice(format!("mark :{mark}\n").as_bytes());
        }
        self.output
            .extend_from_slice(format!("from {}\n", self.reference(tag_target)).as_bytes());
        if let Some(tagger) = tag.tagger {
            self.output.extend_from_slice(b"tagger ");
            self.output.extend_from_slice(&tagger.to_bytes());
            self.output.push(b'\n');
        } else if self.fake_missing_tagger {
            self.output
                .extend_from_slice(b"tagger Unspecified Tagger <unspecified-tagger> 0 +0000\n");
        }
        self.output
            .extend_from_slice(format!("data {}\n", message.len()).as_bytes());
        self.output.extend_from_slice(&message);
        self.output.push(b'\n');
        Ok(())
    }
}

fn reencode_message(message: &[u8], encoding: &str) -> Option<Vec<u8>> {
    if encoding.eq_ignore_ascii_case("utf-8") || encoding.eq_ignore_ascii_case("utf8") {
        return std::str::from_utf8(message).ok().map(|_| message.to_vec());
    }
    if !encoding.eq_ignore_ascii_case("iso-8859-7") {
        return None;
    }
    let mut encoded = String::with_capacity(message.len());
    for &byte in message {
        let character = match byte {
            0x00..=0x9f => char::from(byte),
            0xa0 => '\u{00a0}',
            0xa1 => '\u{2018}',
            0xa2 => '\u{2019}',
            0xa3 => '\u{00a3}',
            0xa4 => '\u{20ac}',
            0xa5 => '\u{20af}',
            0xa6 => '\u{00a6}',
            0xa7 => '\u{00a7}',
            0xa8 => '\u{00a8}',
            0xa9 => '\u{00a9}',
            0xaa => '\u{037a}',
            0xab => '\u{00ab}',
            0xac => '\u{00ac}',
            0xad => '\u{00ad}',
            0xae => return None,
            0xaf => '\u{2015}',
            0xb0 => '\u{00b0}',
            0xb1 => '\u{00b1}',
            0xb2 => '\u{00b2}',
            0xb3 => '\u{00b3}',
            0xb4 => '\u{0384}',
            0xb5 => '\u{0385}',
            0xb6 => '\u{0386}',
            0xb7 => '\u{00b7}',
            0xb8 => '\u{0388}',
            0xb9 => '\u{0389}',
            0xba => '\u{038a}',
            0xbb => '\u{00bb}',
            0xbc => '\u{038c}',
            0xbd => '\u{00bd}',
            0xbe => '\u{038e}',
            0xbf => '\u{038f}',
            0xc0 => '\u{0390}',
            0xc1..=0xcf => char::from_u32(0x0391 + u32::from(byte - 0xc1))?,
            0xd0..=0xd1 => char::from_u32(0x03a0 + u32::from(byte - 0xd0))?,
            0xd2 => return None,
            0xd3..=0xdb => char::from_u32(0x03a3 + u32::from(byte - 0xd3))?,
            0xdc..=0xdf => char::from_u32(0x03ac + u32::from(byte - 0xdc))?,
            0xe0 => '\u{03b0}',
            0xe1..=0xef => char::from_u32(0x03b1 + u32::from(byte - 0xe1))?,
            0xf0..=0xf1 => char::from_u32(0x03c0 + u32::from(byte - 0xf0))?,
            0xf2 => '\u{03c2}',
            0xf3..=0xfe => char::from_u32(0x03c3 + u32::from(byte - 0xf3))?,
            0xff => return None,
        };
        encoded.push(character);
    }
    Some(encoded.into_bytes())
}

fn split_revision_and_path_arguments(
    args: &[std::ffi::OsString],
) -> (Vec<std::ffi::OsString>, &[std::ffi::OsString]) {
    let (revisions, paths) = match args.iter().position(|arg| arg == "--") {
        Some(index) => (&args[..index], &args[index + 1..]),
        None => (args, &args[0..0]),
    };
    (
        revisions
            .iter()
            .filter(|arg| {
                !matches!(
                    arg.to_string_lossy().as_ref(),
                    "--end-of-options" | "--first-parent" | "--reverse"
                )
            })
            .cloned()
            .collect(),
        paths,
    )
}

fn parse_pathspec(repo: &Repository, args: &[std::ffi::OsString]) -> Result<Option<Pathspec>> {
    if args.is_empty() {
        return Ok(None);
    }
    let items = args
        .iter()
        .map(|arg| arg.to_string_lossy().as_bytes().to_vec())
        .collect::<Vec<_>>();
    let root = repo.worktree.as_ref().unwrap_or(&repo.git_dir);
    let root_bytes = root.to_string_lossy();
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    let prefix = repo
        .worktree
        .as_ref()
        .and_then(|worktree| cwd.strip_prefix(worktree).ok())
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    let prefix = prefix.trim_matches('/').as_bytes();
    let pathspec = Pathspec::parse(
        &items,
        prefix,
        root_bytes.as_bytes(),
        GlobalPathspecFlags {
            literal: std::env::var_os("GIT_LITERAL_PATHSPECS").is_some(),
            glob: std::env::var_os("GIT_GLOB_PATHSPECS").is_some(),
            noglob: std::env::var_os("GIT_NOGLOB_PATHSPECS").is_some(),
            icase: std::env::var_os("GIT_ICASE_PATHSPECS").is_some(),
        },
    )?;
    Ok(Some(pathspec))
}

fn commit_touches_pathspec(
    repo: &Repository,
    oid: ObjectId,
    commit: &Commit,
    pathspec: &Pathspec,
) -> Result<bool> {
    let current = tree_entries_map(repo, oid)?;
    let parent = if let Some(parent) = commit.parents.first() {
        tree_entries_map(repo, *parent)?
    } else {
        BTreeMap::new()
    };
    Ok(current.keys().chain(parent.keys()).any(|path| {
        current.get(path) != parent.get(path) && pathspec.match_path(path, None).is_some()
    }))
}

fn tree_entries_map(
    repo: &Repository,
    oid: ObjectId,
) -> Result<BTreeMap<Vec<u8>, (u32, ObjectId)>> {
    Ok(repo
        .read_tree_entries(&oid.to_hex())?
        .into_iter()
        .map(|entry| (entry.path, (entry.mode, entry.oid)))
        .collect())
}

fn nearest_included_ancestor(
    repo: &Repository,
    start: ObjectId,
    included: &BTreeSet<ObjectId>,
) -> Result<Option<ObjectId>> {
    let mut pending = vec![start];
    let mut seen = BTreeSet::new();
    while let Some(oid) = pending.pop() {
        if !seen.insert(oid) {
            continue;
        }
        let commit = ori_core::revision::read_commit(repo, oid)?;
        for parent in commit.parents.iter().rev() {
            if included.contains(parent) {
                return Ok(Some(*parent));
            }
            pending.push(*parent);
        }
    }
    Ok(None)
}

fn refs_from_arguments(
    repo: &Repository,
    args: &[std::ffi::OsString],
) -> Result<Vec<(String, ObjectId)>> {
    let refs = repo.enumerate_refs()?;
    if args.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for arg in args {
        let text = arg.to_string_lossy();
        if text.starts_with('^') {
            continue;
        }
        let revision = if let Some((_, right)) = text.split_once("...") {
            right
        } else if let Some((_, right)) = text.split_once("..") {
            right
        } else {
            text.as_ref()
        };
        let named_ref = if revision.starts_with('-') {
            let canonical_name = format!("refs/heads/{revision}");
            refs.iter()
                .find(|(name, _)| name.as_str() == canonical_name)
                .map(|(name, oid)| (name.clone(), *oid))
        } else {
            None
        };
        let oid = match named_ref.as_ref() {
            Some((_, oid)) => *oid,
            None => ori_core::revision::resolve(repo, revision)?,
        };
        let base = revision.split(['~', '^']).next().unwrap_or(revision);
        let preferred_name = if revision.starts_with("refs/") {
            Some(revision.to_owned())
        } else {
            [
                format!("refs/tags/{base}"),
                format!("refs/heads/{base}"),
                format!("refs/remotes/{base}"),
            ]
            .into_iter()
            .find(|candidate| refs.iter().any(|(name, _)| name == candidate))
        };
        let name = preferred_name
            .or_else(|| {
                refs.iter()
                    .find(|(_, id)| **id == oid)
                    .map(|(name, _)| name.clone())
            })
            .unwrap_or_else(|| {
                if revision.starts_with("refs/") {
                    revision.to_owned()
                } else {
                    format!("refs/heads/{base}")
                }
            });
        if !out.iter().any(|(n, _)| n == &name) {
            out.push((name, oid));
        }
    }
    Ok(out)
}

fn rewrite_refspec(name: &str, specs: Vec<&std::ffi::OsStr>) -> String {
    for spec in specs {
        let Some(spec) = spec.to_str() else { continue };
        let spec = spec.strip_prefix('+').unwrap_or(spec);
        let Some((source, destination)) = spec.split_once(':') else {
            continue;
        };
        if let Some((source_prefix, source_suffix)) = source.split_once('*') {
            if name.starts_with(source_prefix) && name.ends_with(source_suffix) {
                let middle = &name[source_prefix.len()..name.len() - source_suffix.len()];
                if let Some((destination_prefix, destination_suffix)) = destination.split_once('*')
                {
                    return format!("{destination_prefix}{middle}{destination_suffix}");
                }
            }
        } else if name == source {
            return destination.to_owned();
        }
    }
    name.to_owned()
}

fn selected_commits(
    repo: &Repository,
    args: &[std::ffi::OsString],
    all: bool,
    reachable: &BTreeMap<ObjectId, Commit>,
) -> Result<BTreeSet<ObjectId>> {
    if all {
        return Ok(reachable.keys().copied().collect());
    }
    let mut include = BTreeSet::new();
    let mut exclude = BTreeSet::new();
    for arg in args {
        let text = arg.to_string_lossy();
        if let Some((left, right)) = text.split_once("...") {
            let right = ori_core::revision::resolve(repo, right)?;
            let mut tips = peel_commit(repo, right)?.into_iter().collect::<Vec<_>>();
            include.extend(reachable_for_object(repo, right)?.into_keys());
            if !left.is_empty() {
                let left = ori_core::revision::resolve(repo, left)?;
                if let Some(left_commit) = peel_commit(repo, left)? {
                    tips.push(left_commit);
                }
                include.extend(reachable_for_object(repo, left)?.into_keys());
            }
            if tips.len() > 1 {
                for base in ori_core::revision::merge_bases(repo, &tips)? {
                    exclude.extend(
                        ori_core::revision::reachable_commits(repo, &[base], false)?.into_keys(),
                    );
                }
            }
        } else if let Some((left, right)) = text.split_once("..") {
            let right = ori_core::revision::resolve(repo, right)?;
            include.extend(reachable_for_object(repo, right)?.into_keys());
            if !left.is_empty() {
                let left = ori_core::revision::resolve(repo, left)?;
                exclude.extend(reachable_for_object(repo, left)?.into_keys());
            }
        } else if let Some(name) = text.strip_prefix('^') {
            let oid = ori_core::revision::resolve(repo, name)?;
            exclude.extend(reachable_for_object(repo, oid)?.into_keys());
        } else {
            let oid = ori_core::revision::resolve(repo, &text)?;
            include.extend(reachable_for_object(repo, oid)?.into_keys());
        }
    }
    if include.is_empty()
        && args
            .iter()
            .all(|arg| arg.to_string_lossy().starts_with('^'))
    {
        include.extend(reachable.keys().copied());
    }
    include.retain(|oid| !exclude.contains(oid));
    Ok(include)
}

fn reachable_for_object(repo: &Repository, oid: ObjectId) -> Result<BTreeMap<ObjectId, Commit>> {
    match peel_commit(repo, oid)? {
        Some(commit) => ori_core::revision::reachable_commits(repo, &[commit], false),
        None => Ok(BTreeMap::new()),
    }
}

fn visit_commit(
    repo: &Repository,
    oid: ObjectId,
    included: &BTreeSet<ObjectId>,
    first_parent: bool,
    seen: &mut BTreeSet<ObjectId>,
    order: &mut Vec<ObjectId>,
) -> Result<()> {
    if !included.contains(&oid) || !seen.insert(oid) {
        return Ok(());
    }
    let commit = ori_core::revision::read_commit(repo, oid)?;
    let parents = if first_parent {
        commit
            .parents
            .first()
            .copied()
            .into_iter()
            .collect::<Vec<_>>()
    } else {
        commit.parents
    };
    for parent in parents {
        visit_commit(repo, parent, included, first_parent, seen, order)?;
    }
    order.push(oid);
    Ok(())
}

fn assign_ref(
    repo: &Repository,
    oid: ObjectId,
    name: &str,
    included: &BTreeSet<ObjectId>,
    first_parent: bool,
    owners: &mut HashMap<ObjectId, String>,
) -> Result<()> {
    if !included.contains(&oid) || owners.contains_key(&oid) {
        return Ok(());
    }
    owners.insert(oid, name.to_owned());
    let commit = ori_core::revision::read_commit(repo, oid)?;
    let parents = if first_parent {
        commit
            .parents
            .first()
            .copied()
            .into_iter()
            .collect::<Vec<_>>()
    } else {
        commit.parents
    };
    for parent in parents {
        assign_ref(repo, parent, name, included, first_parent, owners)?;
    }
    Ok(())
}

fn peel_commit(repo: &Repository, mut oid: ObjectId) -> Result<Option<ObjectId>> {
    for _ in 0..32 {
        let object = repo.read_object(&oid)?;
        match object.kind {
            ObjectKind::Commit => return Ok(Some(oid)),
            ObjectKind::Tag => oid = parse_export_tag(&object.data, repo.hash)?.object,
            _ => return Ok(None),
        }
    }
    Err(Error::fatal("tag chain too deep"))
}

fn quote_path(path: &[u8]) -> Vec<u8> {
    if path
        .iter()
        .any(|b| *b <= b' ' || *b == b'"' || *b == b'\\' || *b >= 0x7f)
    {
        let mut out = vec![b'"'];
        for byte in path {
            match *byte {
                b'"' => out.extend_from_slice(b"\\\""),
                b'\\' => out.extend_from_slice(b"\\\\"),
                b'\n' => out.extend_from_slice(b"\\n"),
                b'\t' => out.extend_from_slice(b"\\t"),
                b'\r' => out.extend_from_slice(b"\\r"),
                0x20..=0x7e => out.push(*byte),
                other => out.extend_from_slice(format!("\\{:03o}", other).as_bytes()),
            }
        }
        out.push(b'"');
        out
    } else {
        path.to_vec()
    }
}

fn parse_export_tag(data: &[u8], hash: ori_core::hash::HashKind) -> Result<Tag> {
    if let Ok(tag) = Tag::parse(data, hash) {
        return Ok(tag);
    }
    let separator = data
        .windows(2)
        .position(|window| window == b"\n\n")
        .unwrap_or(data.len());
    let mut object = None;
    let mut target_type = None;
    let mut name = None;
    let mut tagger = None;
    let mut extra_headers = Vec::new();
    for line in data[..separator].split(|byte| *byte == b'\n') {
        if let Some(value) = line.strip_prefix(b"object ") {
            let value = std::str::from_utf8(value).map_err(|_| Error::fatal("malformed tag"))?;
            object = Some(ObjectId::from_hex(hash, value)?);
        } else if let Some(value) = line.strip_prefix(b"type ") {
            target_type = Some(ObjectKind::parse(value)?);
        } else if let Some(value) = line.strip_prefix(b"tag ") {
            name = Some(value.to_vec());
        } else if let Some(value) = line.strip_prefix(b"tagger ") {
            tagger = Some(ori_core::ident::parse_identity(value)?);
        } else {
            extra_headers.push(line.to_vec());
        }
    }
    Ok(Tag {
        object: object.ok_or_else(|| Error::fatal("malformed tag: missing object"))?,
        target_type: target_type.ok_or_else(|| Error::fatal("malformed tag: missing type"))?,
        name: name.ok_or_else(|| Error::fatal("malformed tag: missing tag name"))?,
        tagger,
        extra_headers,
        message: if separator < data.len() {
            data[separator + 2..].to_vec()
        } else {
            Vec::new()
        },
    })
}

fn load_marks(path: &Path, marks: &mut BTreeMap<u64, ObjectId>) -> Result<()> {
    let data = fs::read(path).map_err(|error| Error::fatal(error.to_string()))?;
    for line in data.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
        let split = line
            .iter()
            .position(|b| *b == b' ')
            .ok_or_else(|| Error::fatal("invalid marks file"))?;
        let (mark, oid) = (&line[..split], &line[split + 1..]);
        let number = std::str::from_utf8(mark)
            .ok()
            .and_then(|s| s.strip_prefix(':'))
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| Error::fatal("invalid marks file"))?;
        let oid = std::str::from_utf8(oid).map_err(|_| Error::fatal("invalid marks file"))?;
        let hash = if oid.len() == 64 {
            ori_core::hash::HashKind::Sha256
        } else {
            ori_core::hash::HashKind::Sha1
        };
        marks.insert(number, ObjectId::from_hex(hash, oid)?);
    }
    Ok(())
}
