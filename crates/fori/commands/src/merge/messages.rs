use fori_core::{Error, HashKind, Result};
use fori_diff::merge::{Kind, Plan};
use std::io::Write;

// Git sequencer.c:append_conflicts_hint. A path can span multiple comment lines.
pub(crate) fn conflicts<H: HashKind>(text: &mut Vec<u8>, plan: &Plan<H>, prefix: &[u8], scissors: bool) {
    text.push(b'\n');
    if scissors {
        crate::commit::append_cut(text, prefix);
        text.extend_from_slice(prefix);
        text.push(b'\n');
    }
    text.extend_from_slice(prefix);
    text.extend_from_slice(b" Conflicts:\n");
    for path in plan.conflicts.keys() {
        for (i, line) in path.split(|&b| b == b'\n').enumerate() {
            text.extend_from_slice(prefix);
            if i == 0 {
                text.push(b'\t');
            } else if !line.is_empty() && !line.starts_with(b"\t") {
                text.push(b' ');
            }
            text.extend_from_slice(line);
            text.push(b'\n');
        }
    }
}

// Advice text from Git merge-ort.c:print_submodule_conflict_suggestion.
pub(crate) fn submodule_advice<H: HashKind>(plan: &Plan<H>, config: &fori_repo::Config) -> Result<()> {
    let mut paths = plan
        .messages
        .iter()
        .filter(|m| {
            matches!(
                m.kind,
                Kind::SubmoduleNotInitialized
                    | Kind::SubmoduleMissingHistory
                    | Kind::SubmoduleNoBase
                    | Kind::SubmoduleRewind
                    | Kind::SubmoduleConflict
                    | Kind::SubmoduleResolution
            )
        })
        .filter_map(|m| m.paths.first().map(|path| (path, m.kind)))
        .peekable();
    if paths.peek().is_none() || !config.boolean("advice.submodulemergeconflict", true)? {
        return Ok(());
    }
    let mut text=b"hint: Recursive merging with submodules currently only supports trivial cases.\nhint: Please manually handle the merging of each conflicted submodule.\nhint: This can be accomplished with the following steps:\n".to_vec();
    for (path, kind) in paths.clone() {
        if !matches!(kind, Kind::SubmoduleNotInitialized | Kind::SubmoduleMissingHistory)
            && let Some([_, _, Some(theirs)]) = plan.conflicts.get(path)
        {
            text.extend_from_slice(b"hint:  - go to submodule (");
            text.extend_from_slice(path);
            text.extend_from_slice(b"), and either merge commit ");
            text.extend(theirs.id.hex().as_bytes().iter().take(7));
            text.extend_from_slice(b"\nhint:    or update to an existing commit which has merged those changes\n");
        }
    }
    text.extend_from_slice(b"hint:  - come back to superproject and run:\nhint:\nhint:       git add");
    for (path, _) in paths {
        text.push(b' ');
        text.extend_from_slice(path);
    }
    text.extend_from_slice(b"\nhint:\nhint:    to record the above merge or update\nhint:  - resolve any other conflicts in the superproject\nhint:  - commit the resulting index in the superproject\nhint:\n");
    if config.get("advice.submodulemergeconflict").is_none() {
        text.extend_from_slice(
            b"hint: Disable this message with \"git config set --global advice.submoduleMergeConflict false\"\n",
        );
    }
    std::io::stderr().write_all(&text).map_err(|e| Error::io("write", "stderr", e))
}

// Message vocabulary and punctuation from Git merge-ort.c.
pub(crate) fn display<H: HashKind>(out: &mut Vec<u8>, plan: &Plan<H>, names: [&[u8]; 2], nul: bool) -> Result<()> {
    display_with_children(out, plan, names, nul, None)
}

pub(crate) fn display_with_children<H: HashKind>(
    out: &mut Vec<u8>,
    plan: &Plan<H>,
    [ours, theirs]: [&[u8]; 2],
    nul: bool,
    ctx: Option<&crate::Context<'_>>,
) -> Result<()> {
    crate::diff_tree::warn_rename_limit("merge.renamelimit", plan.needed_rename_limit);
    let children = ctx.map(super::children::Children::new);
    for msg in &plan.messages {
        let Some((path, rest)) = msg.paths.split_first() else { return Err(Error::invalid("empty merge message")) };
        let stages = plan.conflicts.get(path);
        let [present, missing] = if matches!(stages, Some([_, None, _])) { [theirs, ours] } else { [ours, theirs] };
        let kind = match msg.kind {
            Kind::AutoMerging => "Auto-merging",
            Kind::Binary => "CONFLICT (binary)",
            Kind::Contents => "CONFLICT (contents)",
            Kind::ModifyDelete => "CONFLICT (modify/delete)",
            Kind::RenameDelete { .. } => "CONFLICT (rename/delete)",
            Kind::RenameRename => "CONFLICT (rename/rename)",
            Kind::FileDirectory => "CONFLICT (file/directory)",
            Kind::DistinctModes => "CONFLICT (distinct modes)",
            Kind::DirectoryApplied => "Path updated due to directory rename",
            Kind::DirectorySuggested => "CONFLICT (directory rename suggested)",
            Kind::SubmoduleNotInitialized => "CONFLICT (submodule not initialized)",
            Kind::SubmoduleFastForward => "Fast forwarding submodule",
            Kind::SubmoduleMissingHistory => "CONFLICT (submodule history not available)",
            Kind::SubmoduleNoBase => "CONFLICT (submodule lacks merge base)",
            Kind::SubmoduleRewind => "CONFLICT (submodule may have rewinds)",
            Kind::SubmoduleConflict => "CONFLICT (submodule)",
            Kind::SubmoduleResolution => "CONFLICT (submodule with possible resolution)",
            _ => return Err(Error::unsupported("merge message kind")),
        };
        if nul {
            write!(out, "{}\0", msg.paths.len()).map_err(crate::output_error)?;
            for path in &msg.paths {
                out.extend_from_slice(path);
                out.push(0);
            }
            out.extend_from_slice(kind.as_bytes());
            out.push(0);
        }
        if let (Kind::DirectoryApplied | Kind::DirectorySuggested, [old]) = (msg.kind, rest) {
            let location = plan.locations.get(old).ok_or_else(|| Error::invalid("missing directory move origin"))?;
            let (side, other) = if location.ours { (ours, theirs) } else { (theirs, ours) };
            let applied = msg.kind == Kind::DirectoryApplied;
            out.extend_from_slice(if applied { b"Path updated: " } else { b"CONFLICT (file location): " });
            if let Some(original) = &location.renamed_from {
                out.extend_from_slice(original);
                out.extend_from_slice(b" renamed to ");
                out.extend_from_slice(old);
                out.extend_from_slice(b" in ");
                out.extend_from_slice(side);
                out.push(b',');
            } else {
                out.extend_from_slice(old);
                out.extend_from_slice(b" added in ");
                out.extend_from_slice(side);
            }
            out.extend_from_slice(b" inside a directory that was renamed in ");
            out.extend_from_slice(other);
            out.extend_from_slice(if applied {
                b"; moving it to "
            } else {
                b", suggesting it should perhaps be moved to "
            });
            out.extend_from_slice(path);
            out.extend_from_slice(b".\n");
            if nul {
                out.push(0);
            }
            continue;
        }
        let pieces: &[&[u8]] = match (msg.kind, rest) {
            (Kind::AutoMerging, _) => &[b"Auto-merging ", path],
            (Kind::Binary, _) => &[b"warning: Cannot merge binary files: ", path, b" (", ours, b" vs. ", theirs, b")"],
            (Kind::SubmoduleNotInitialized, _) => &[b"Failed to merge submodule ", path, b" (not checked out)"],
            (Kind::SubmoduleFastForward, _) => &[b"Note: Fast-forwarding submodule ", path],
            (Kind::SubmoduleMissingHistory, _) => &[b"Failed to merge submodule ", path, b" (commits not present)"],
            (Kind::SubmoduleNoBase, _) => &[b"Failed to merge submodule ", path, b" (no merge base)"],
            (Kind::SubmoduleRewind, _) => &[b"Failed to merge submodule ", path, b" (commits don't follow merge-base)"],
            (Kind::SubmoduleConflict | Kind::SubmoduleResolution, _) => &[b"Failed to merge submodule ", path],
            (Kind::Contents, _) => &[
                b"CONFLICT (",
                if stages.is_some_and(|s| s.iter().flatten().any(|item| item.mode == 0o160000)) {
                    b"submodule"
                } else if matches!(stages, Some([None, _, _])) {
                    b"add/add"
                } else {
                    b"content"
                },
                b"): Merge conflict in ",
                path,
            ],
            (Kind::ModifyDelete, _) => &[
                b"CONFLICT (modify/delete): ",
                path,
                b" deleted in ",
                missing,
                b" and modified in ",
                present,
                b".  Version ",
                present,
                b" of ",
                path,
                b" left in tree.",
            ],
            (Kind::RenameDelete { ours: left }, [source]) => &[
                b"CONFLICT (rename/delete): ",
                source,
                b" renamed to ",
                path,
                b" in ",
                if left { ours } else { theirs },
                b", but deleted in ",
                if left { theirs } else { ours },
                b".",
            ],
            (Kind::RenameRename, [a, b]) => &[
                b"CONFLICT (rename/rename): ",
                path,
                b" renamed to ",
                a,
                b" in ",
                ours,
                b" and to ",
                b,
                b" in ",
                theirs,
                b".",
            ],
            (Kind::FileDirectory, [source]) => &[
                b"CONFLICT (file/directory): directory in the way of ",
                source,
                b" from ",
                present,
                b"; moving it to ",
                path,
                b" instead.",
            ],
            (Kind::DistinctModes, _) => &[
                b"CONFLICT (distinct types): ",
                path,
                b" had different types on each side; renamed ",
                if rest.len() == 2 { b"both" } else { b"one" },
                b" of them so each can be recorded somewhere.",
            ],
            _ => return Err(Error::invalid("invalid merge message paths")),
        };
        for part in pieces {
            out.extend_from_slice(part);
        }
        if msg.kind == Kind::SubmoduleResolution {
            let Some([_, Some(a), Some(b)]) = stages else {
                return Err(Error::invalid("missing submodule conflict stages"));
            };
            children
                .as_ref()
                .ok_or_else(|| Error::unsupported("submodule resolution outside merge"))?
                .resolutions(path, a.id, b.id, out)?;
        }
        if msg.kind == Kind::SubmoduleFastForward {
            let target = plan.gitlink_forwards.get(path).ok_or_else(|| Error::invalid("missing gitlink target"))?;
            out.extend_from_slice(b" to ");
            out.extend_from_slice(target.hex().as_bytes());
        }
        out.push(b'\n');
        if nul {
            out.push(0);
        }
    }
    Ok(())
}
