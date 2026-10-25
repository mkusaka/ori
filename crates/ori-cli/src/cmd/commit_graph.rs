use std::collections::BTreeMap;
use std::fs;

use ori_core::config::write_lockfile;
use ori_core::object::typed::Commit;
use ori_core::repo::Repository;
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git commit-graph [--object-dir=<dir>] <write|verify>";
const HELP: &str = "usage: git commit-graph verify [--object-dir <dir>] [--shallow] [--[no-]progress]\n   or: git commit-graph write [--object-dir <dir>] [--append]\n                              [--split[=<strategy>]] [--reachable | --stdin-packs | --stdin-commits]\n                              [--changed-paths] [--[no-]max-new-filters <n>] [--[no-]progress]\n                              <split-options>\n\n    --[no-]object-dir <dir>\n                          the object directory to store the graph\n\n";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::string(
        None,
        "object-dir",
        "dir",
        false,
        "use this object directory",
    ),
    Opt::boolean(
        None,
        "reachable",
        false,
        "write commits reachable from refs",
    ),
    Opt::boolean(
        None,
        "stdin-commits",
        false,
        "read commit ids from standard input",
    ),
    Opt::optional(
        None,
        "split",
        "strategy",
        false,
        "write a split commit graph",
    ),
    Opt::boolean(None, "append", false, "append to the existing graph"),
    Opt::boolean(None, "progress", true, "show progress"),
    Opt::boolean(Some('h'), "help", false, "show the help"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::Output(0, HELP.to_owned()));
    }
    let repo = Repository::discover()?;
    let directory = parsed
        .value("object-dir")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| repo.objects_dir());
    let command = parsed
        .arguments
        .first()
        .and_then(|value| value.to_str())
        .ok_or_else(|| Error::Usage(format!("{USAGE}\n")))?;
    if parsed.arguments.len() > 1 {
        return Err(Error::Usage(format!("{USAGE}\n")));
    }
    if parsed.boolean("progress") == Some(true) {
        eprintln!("Computing commit graph generation numbers");
    }
    let path = directory.join("info/commit-graph");
    match command {
        "write" => {
            let split = parsed
                .options
                .iter()
                .rev()
                .find(|option| option.name == "split" && !option.negated);
            let split_strategy = split
                .and_then(|option| option.value.as_deref())
                .map(|value| value.to_string_lossy());
            if parsed.is_set("append") {
                return Err(Error::fatal("append commit-graph writing is not supported"));
            }
            let commits = if parsed.is_set("stdin-commits") {
                use std::io::Read;
                let mut input = Vec::new();
                std::io::stdin()
                    .read_to_end(&mut input)
                    .map_err(|error| error.to_string())?;
                let mut roots = Vec::new();
                for line in input
                    .split(|byte| *byte == b'\n')
                    .filter(|line| !line.is_empty())
                {
                    let text =
                        std::str::from_utf8(line).map_err(|_| Error::fatal("invalid object id"))?;
                    let oid = ObjectId::from_hex(repo.hash, text)
                        .map_err(|_| Error::fatal("invalid object id"))?;
                    if repo
                        .read_object(&oid)
                        .is_ok_and(|object| object.kind == ori_core::object::ObjectKind::Commit)
                    {
                        roots.push(oid);
                    }
                }
                ori_core::revision::reachable_commits(&repo, &roots, false)?
            } else {
                let roots = repo.enumerate_refs()?.into_values().collect::<Vec<_>>();
                ori_core::revision::reachable_commits(&repo, &roots, false)?
            };
            if split.is_some() && split_strategy.as_deref() != Some("replace") {
                write_split_incremental(&directory, &path, &commits, repo.hash)?;
            } else {
                let graph = encode_graph(&commits, repo.hash, &BTreeMap::new(), 0)?;
                if split.is_some() {
                    write_split_replace(&directory, &path, &graph, repo.hash)?;
                } else {
                    write_lockfile(&path, &graph)?;
                }
            }
        }
        "verify" => {
            if path.is_file() {
                let bytes = fs::read(&path).map_err(|error| error.to_string())?;
                verify_graph(&bytes, repo.hash)?;
            } else {
                verify_split_graph(&directory, repo.hash)?;
            }
        }
        _ => {
            return Err(Error::Usage(format!(
                "error: unknown subcommand: `{command}'\n{USAGE}"
            )));
        }
    }
    Ok(())
}

fn write_split_replace(
    objects_dir: &std::path::Path,
    base_graph: &std::path::Path,
    graph: &[u8],
    hash: ori_core::hash::HashKind,
) -> Result<()> {
    let checksum_start = graph.len().saturating_sub(hash.size());
    let checksum = ObjectId::from_bytes(hash, &graph[checksum_start..])?.to_hex();
    let graph_dir = objects_dir.join("info/commit-graphs");
    fs::create_dir_all(&graph_dir).map_err(|error| error.to_string())?;
    write_lockfile(&graph_dir.join(format!("graph-{checksum}.graph")), graph)?;
    write_lockfile(
        &graph_dir.join("commit-graph-chain"),
        format!("{checksum}\n").as_bytes(),
    )?;
    if base_graph.exists() {
        fs::remove_file(base_graph).map_err(|error| error.to_string())?;
    }
    for entry in fs::read_dir(&graph_dir).map_err(|error| error.to_string())? {
        let path = entry.map_err(|error| error.to_string())?.path();
        if path.file_name().is_some_and(|name| {
            name.to_string_lossy().starts_with("graph-")
                && name.to_string_lossy().ends_with(".graph")
                && name.to_string_lossy() != format!("graph-{checksum}.graph")
        }) {
            fs::remove_file(path).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn write_split_incremental(
    objects_dir: &std::path::Path,
    base_graph: &std::path::Path,
    commits: &BTreeMap<ObjectId, Commit>,
    hash: ori_core::hash::HashKind,
) -> Result<()> {
    let graph_dir = objects_dir.join("info/commit-graphs");
    fs::create_dir_all(&graph_dir).map_err(|error| error.to_string())?;
    let chain_path = graph_dir.join("commit-graph-chain");
    let mut chain = if chain_path.is_file() {
        fs::read_to_string(&chain_path)
            .map_err(|error| error.to_string())?
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let mut base_positions = BTreeMap::new();
    for entry in &chain {
        let oid = ObjectId::from_hex(hash, entry)
            .map_err(|_| Error::fatal("invalid commit-graph chain"))?;
        let bytes = fs::read(graph_dir.join(format!("graph-{oid}.graph")))
            .map_err(|error| error.to_string())?;
        for commit in graph_commit_ids(&bytes, hash)? {
            let position = u32::try_from(base_positions.len())
                .map_err(|_| Error::fatal("commit graph has too many commits"))?;
            base_positions.insert(commit, position);
        }
    }
    let new_commits = commits
        .iter()
        .filter(|(oid, _)| !base_positions.contains_key(oid))
        .map(|(oid, commit)| (*oid, commit.clone()))
        .collect::<BTreeMap<_, _>>();
    if new_commits.is_empty() {
        return Ok(());
    }
    let layer_count =
        u8::try_from(chain.len()).map_err(|_| Error::fatal("commit-graph chain is too long"))?;
    let graph = encode_graph(&new_commits, hash, &base_positions, layer_count)?;
    let checksum_start = graph.len().saturating_sub(hash.size());
    let checksum = ObjectId::from_bytes(hash, &graph[checksum_start..])?.to_hex();
    write_lockfile(&graph_dir.join(format!("graph-{checksum}.graph")), &graph)?;
    chain.push(checksum);
    write_lockfile(&chain_path, format!("{}\n", chain.join("\n")).as_bytes())?;
    if base_graph.exists() {
        fs::remove_file(base_graph).map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn graph_commit_ids(bytes: &[u8], hash: ori_core::hash::HashKind) -> Result<Vec<ObjectId>> {
    verify_graph(bytes, hash)?;
    let count = usize::from(bytes[6]);
    let trailer = bytes.len() - hash.size();
    for index in 0..count {
        let start = 8 + index * 12;
        let id: [u8; 4] = bytes[start..start + 4].try_into().unwrap();
        let offset = u64::from_be_bytes(bytes[start + 4..start + 12].try_into().unwrap()) as usize;
        let next_offset = if index + 1 == count {
            trailer
        } else {
            u64::from_be_bytes(bytes[start + 16..start + 24].try_into().unwrap()) as usize
        };
        if &id == b"OIDL" {
            let data = &bytes[offset..next_offset];
            if !data.len().is_multiple_of(hash.size()) {
                return Err(Error::fatal("invalid OIDL chunk length"));
            }
            return data
                .chunks_exact(hash.size())
                .map(|oid| ObjectId::from_bytes(hash, oid))
                .collect::<Result<Vec<_>>>();
        }
    }
    Err(Error::fatal("missing OIDL chunk"))
}

fn verify_split_graph(objects_dir: &std::path::Path, hash: ori_core::hash::HashKind) -> Result<()> {
    let graph_dir = objects_dir.join("info/commit-graphs");
    let chain = fs::read_to_string(graph_dir.join("commit-graph-chain"))
        .map_err(|error| error.to_string())?;
    let entries = chain.lines().collect::<Vec<_>>();
    if entries.is_empty() {
        return Err(Error::fatal("invalid commit-graph chain"));
    }
    for entry in entries {
        let oid = ObjectId::from_hex(hash, entry)
            .map_err(|_| Error::fatal("invalid commit-graph chain"))?;
        let path = graph_dir.join(format!("graph-{oid}.graph"));
        let bytes = fs::read(path).map_err(|error| error.to_string())?;
        verify_graph(&bytes, hash)?;
        let trailer = &bytes[bytes.len() - hash.size()..];
        if trailer != oid.as_bytes() {
            return Err(Error::fatal("commit-graph chain checksum mismatch"));
        }
    }
    Ok(())
}

fn encode_graph(
    commits: &BTreeMap<ObjectId, Commit>,
    hash: ori_core::hash::HashKind,
    base_positions: &BTreeMap<ObjectId, u32>,
    base_graph_count: u8,
) -> Result<Vec<u8>> {
    let ids = commits.keys().copied().collect::<Vec<_>>();
    let base_count = u32::try_from(base_positions.len())
        .map_err(|_| Error::fatal("commit graph has too many commits"))?;
    let positions = ids
        .iter()
        .enumerate()
        .map(|(index, oid)| (*oid, base_count + index as u32))
        .collect::<BTreeMap<_, _>>();
    let mut generations = BTreeMap::new();
    let mut corrected_dates = BTreeMap::new();
    fn generation(
        oid: ObjectId,
        commits: &BTreeMap<ObjectId, Commit>,
        memo: &mut BTreeMap<ObjectId, u32>,
    ) -> u32 {
        if let Some(value) = memo.get(&oid) {
            return *value;
        }
        let value = commits
            .get(&oid)
            .map(|commit| {
                commit
                    .parents
                    .iter()
                    .filter_map(|parent| {
                        commits
                            .contains_key(parent)
                            .then_some(generation(*parent, commits, memo))
                    })
                    .max()
                    .unwrap_or(0)
                    .saturating_add(1)
            })
            .unwrap_or(1);
        memo.insert(oid, value.min(0x3fff_ffff));
        value.min(0x3fff_ffff)
    }
    for oid in &ids {
        generation(*oid, commits, &mut generations);
    }
    fn corrected_date(
        oid: ObjectId,
        commits: &BTreeMap<ObjectId, Commit>,
        memo: &mut BTreeMap<ObjectId, u64>,
    ) -> u64 {
        if let Some(value) = memo.get(&oid) {
            return *value;
        }
        let value = commits
            .get(&oid)
            .map(|commit| {
                let own = commit.committer.date.timestamp.max(0) as u64;
                commit
                    .parents
                    .iter()
                    .filter(|parent| commits.contains_key(parent))
                    .map(|parent| corrected_date(*parent, commits, memo))
                    .max()
                    .unwrap_or(own)
                    .max(own)
            })
            .unwrap_or(0);
        memo.insert(oid, value);
        value
    }
    for oid in &ids {
        corrected_date(*oid, commits, &mut corrected_dates);
    }

    let mut fanout = [0_u32; 256];
    for oid in &ids {
        fanout[usize::from(oid.as_bytes()[0])] += 1;
    }
    let mut oidf = Vec::with_capacity(1024);
    let mut total = 0_u32;
    for count in fanout {
        total += count;
        oidf.extend_from_slice(&total.to_be_bytes());
    }
    let oidl = ids
        .iter()
        .flat_map(|oid| oid.as_bytes().iter().copied())
        .collect::<Vec<_>>();
    let mut cdat = Vec::with_capacity(ids.len() * (hash.size() + 16));
    let mut gda2 = Vec::with_capacity(ids.len() * 4);
    let mut edge = Vec::new();
    for oid in &ids {
        let commit = &commits[oid];
        cdat.extend_from_slice(commit.tree.as_bytes());
        let parents = commit
            .parents
            .iter()
            .map(|parent| {
                positions
                    .get(parent)
                    .or_else(|| base_positions.get(parent))
                    .copied()
                    .ok_or_else(|| Error::fatal("commit graph parent is missing"))
            })
            .collect::<Result<Vec<_>>>()?;
        let p1 = parents.first().copied().unwrap_or(0x7000_0000);
        let p2 = match parents.len() {
            0 | 1 => 0x7000_0000,
            2 => parents[1],
            _ => {
                let offset = u32::try_from(edge.len() / 4)
                    .map_err(|_| "commit graph edge list is too large")?;
                for (index, parent) in parents.iter().skip(1).enumerate() {
                    let value: u32 = if index + 2 == parents.len() {
                        *parent | 0x8000_0000
                    } else {
                        *parent
                    };
                    edge.extend_from_slice(&value.to_be_bytes());
                }
                offset | 0x8000_0000
            }
        };
        cdat.extend_from_slice(&p1.to_be_bytes());
        cdat.extend_from_slice(&p2.to_be_bytes());
        let timestamp = commit.committer.date.timestamp.max(0) as u64;
        let generation = generations[oid].min(0x3fff_ffff);
        let generation_time = (generation << 2) | ((timestamp >> 32) as u32 & 0x3);
        cdat.extend_from_slice(&generation_time.to_be_bytes());
        cdat.extend_from_slice(&(timestamp as u32).to_be_bytes());
        let corrected = corrected_dates[oid].saturating_sub(timestamp);
        let corrected =
            u32::try_from(corrected).map_err(|_| Error::fatal("corrected commit date overflow"))?;
        gda2.extend_from_slice(&corrected.to_be_bytes());
    }
    let mut chunks = vec![
        (*b"CDAT", cdat),
        (*b"GDA2", gda2),
        (*b"OIDF", oidf),
        (*b"OIDL", oidl),
    ];
    if !edge.is_empty() {
        chunks.push((*b"EDGE", edge));
    }
    chunks.sort_by_key(|chunk| chunk.0);
    let count = u8::try_from(chunks.len()).map_err(|_| "too many commit graph chunks")?;
    let mut output = Vec::new();
    output.extend_from_slice(b"CGPH");
    output.push(1);
    output.push(match hash {
        ori_core::hash::HashKind::Sha1 => 1,
        ori_core::hash::HashKind::Sha256 => 2,
    });
    output.push(count);
    output.push(base_graph_count);
    let lookup_end = 8 + (chunks.len() + 1) * 12;
    let mut offset = lookup_end;
    for (id, data) in &chunks {
        output.extend_from_slice(id);
        output.extend_from_slice(&(offset as u64).to_be_bytes());
        offset = offset
            .checked_add(data.len())
            .ok_or("commit graph size overflow")?;
    }
    output.extend_from_slice(&[0; 4]);
    output.extend_from_slice(&(offset as u64).to_be_bytes());
    for (_, data) in chunks {
        output.extend_from_slice(&data);
    }
    let checksum = hash.digest(&output);
    output.extend_from_slice(&checksum);
    Ok(output)
}

fn verify_graph(bytes: &[u8], hash: ori_core::hash::HashKind) -> Result<()> {
    if bytes.len() < 8 + 12 + hash.size() || &bytes[..4] != b"CGPH" || bytes[4] != 1 {
        return Err(Error::fatal("invalid commit-graph file"));
    }
    let expected_hash = match bytes[5] {
        1 => ori_core::hash::HashKind::Sha1,
        2 => ori_core::hash::HashKind::Sha256,
        _ => return Err(Error::fatal("invalid commit-graph hash version")),
    };
    if expected_hash != hash {
        return Err(Error::fatal("commit-graph hash version mismatch"));
    }
    let trailer = bytes.len() - hash.size();
    if hash.digest(&bytes[..trailer]) != bytes[trailer..] {
        return Err(Error::fatal("commit-graph checksum mismatch"));
    }
    let count = usize::from(bytes[6]);
    let table_end = 8_usize
        .checked_add((count + 1) * 12)
        .ok_or("commit graph chunk table overflow")?;
    if table_end > trailer {
        return Err(Error::fatal("truncated commit-graph chunk table"));
    }
    let mut chunks = BTreeMap::new();
    for index in 0..count {
        let start = 8 + index * 12;
        let id: [u8; 4] = bytes[start..start + 4].try_into().unwrap();
        let offset = u64::from_be_bytes(bytes[start + 4..start + 12].try_into().unwrap()) as usize;
        let next_offset = if index + 1 == count {
            trailer
        } else {
            u64::from_be_bytes(bytes[start + 16..start + 24].try_into().unwrap()) as usize
        };
        if offset < table_end || offset > next_offset || next_offset > trailer {
            return Err(Error::fatal("invalid commit-graph chunk offset"));
        }
        chunks.insert(id, &bytes[offset..next_offset]);
    }
    let oidf = chunks.get(b"OIDF").ok_or("missing OIDF chunk")?;
    let oidl = chunks.get(b"OIDL").ok_or("missing OIDL chunk")?;
    let cdat = chunks.get(b"CDAT").ok_or("missing CDAT chunk")?;
    if oidf.len() != 1024 || oidl.len() % hash.size() != 0 {
        return Err(Error::fatal("invalid commit-graph chunk length"));
    }
    let count = oidl.len() / hash.size();
    if cdat.len()
        != count
            .checked_mul(hash.size() + 16)
            .ok_or("commit graph data length overflow")?
    {
        return Err(Error::fatal("invalid CDAT chunk length"));
    }
    Ok(())
}
