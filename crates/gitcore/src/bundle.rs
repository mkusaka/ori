//! Files with a pack and the references that point into it. Ported from bundle.c.

use crate::alloc::{CommitRef, ObjectRef};
use crate::commit::SAVE_COMMIT_BUFFER;
use crate::connected::{CheckConnectedOptions, check_connected};
use crate::ctype::isspace;
use crate::environment::get_log_output_encoding;
use crate::hash::{HashAlgo, ObjectId};
use crate::hex::parse_oid_hex;
use crate::list_objects::{ShowObjects, traverse_commit_list};
use crate::list_objects_filter_options::{ListObjectsFilterChoice, ListObjectsFilterOptions};
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::object::{ObjectArray, ObjectType, add_object_array};
use crate::odb::{GeneratePackOptions, PackProgress};
use crate::parse::strtoumax;
use crate::pretty::{CmitFmt, PrettyPrintContext, pretty_print_commit};
use crate::refs::{REF_ISSYMREF, RESOLVE_REF_READING, get_main_ref_store, repo_dwim_ref};
use crate::repository::Repository;
use crate::revision::{BOUNDARY, NO_AGE, RevInfo, SHOWN, UNINTERESTING, setup_revisions};
use crate::run_command::{ChildProcess, run_command};
use crate::strbuf::{self, getwholeline_fd, until_nul};
use crate::usage::b;
use crate::wrapper::{close, open};
use crate::write_or_die::write_or_die;
use std::collections::HashSet;
use std::sync::atomic::Ordering::Relaxed;

/// `struct bundle_header`
pub struct BundleHeader {
    pub version: u32,
    /// Object names with the subjects of the commits.
    pub prerequisites: Vec<(Vec<u8>, ObjectId)>,
    pub references: Vec<(Vec<u8>, ObjectId)>,
    pub hash_algo: HashAlgo,
    pub filter: ListObjectsFilterOptions,
}

const V2_BUNDLE_SIGNATURE: &[u8] = b"# v2 git bundle\n";
const V3_BUNDLE_SIGNATURE: &[u8] = b"# v3 git bundle\n";

fn parse_capability(header: &mut BundleHeader, capability: &[u8]) -> i32 {
    if let Some(arg) = capability.strip_prefix(b"object-format=") {
        let Some(algo) = HashAlgo::by_name(arg) else {
            return error!("unrecognized bundle hash algorithm: {}", b(arg));
        };
        header.hash_algo = algo;
        return 0;
    }
    if let Some(arg) = capability.strip_prefix(b"filter=") {
        header.filter.parse(arg);
        return 0;
    }
    error!("unknown capability '{}'", b(capability))
}

/// Reads the header, and leaves `fd` at the pack. Returns `None` on error, after
/// closing `fd`. Without a path, that is not reported.
pub fn read_bundle_header_fd(fd: i32, report_path: Option<&[u8]>) -> Option<BundleHeader> {
    // The bundle header begins with the signature
    let mut buf = Vec::new();
    getwholeline_fd(&mut buf, fd, b'\n');
    let version = match &buf[..] {
        V2_BUNDLE_SIGNATURE => 2,
        V3_BUNDLE_SIGNATURE => 3,
        _ => {
            if let Some(path) = report_path {
                error!("'{}' does not look like a v2 or v3 bundle file", b(path));
            }
            close(fd);
            return None;
        }
    };
    // The default hash format for bundles is SHA1, unless told otherwise
    // by an "object-format=" capability, which is being handled in
    // `parse_capability()`.
    let mut header = BundleHeader {
        version,
        prerequisites: Vec::new(),
        references: Vec::new(),
        hash_algo: HashAlgo::Sha1,
        filter: ListObjectsFilterOptions::default(),
    };

    // The bundle header ends with an empty line
    while getwholeline_fd(&mut buf, fd, b'\n') && buf[0] != b'\n' {
        strbuf::rtrim(&mut buf);
        let line = until_nul(&buf);
        if let Some(capability) = line.strip_prefix(b"@")
            && version == 3
        {
            if parse_capability(&mut header, capability) != 0 {
                close(fd);
                return None;
            }
            continue;
        }

        // Tip lines have object name, SP, and refname.
        // Prerequisites have object name that is optionally
        // followed by SP and subject line.
        let prereq = line.strip_prefix(b"-");
        let line = prereq.unwrap_or(line);
        match parse_oid_hex(line, header.hash_algo) {
            Some((oid, rest)) if prereq.is_some() && rest.first().is_none_or(|&c| isspace(c)) => {
                header.prerequisites.push((Vec::new(), oid));
            }
            Some((oid, [c, name @ ..])) if prereq.is_none() && isspace(*c) => {
                header.references.push((name.to_vec(), oid));
            }
            _ => {
                if report_path.is_some() {
                    let sign = if prereq.is_some() { "-" } else { "" };
                    error!("unrecognized header: {}{} ({})", sign, b(line), buf.len() - sign.len());
                }
                close(fd);
                return None;
            }
        }
    }
    Some(header)
}

/// Returns the descriptor, which is at the pack, and the header.
pub fn read_bundle_header(path: &[u8]) -> Option<(i32, BundleHeader)> {
    let fd = open(path, libc::O_RDONLY, 0);
    if fd < 0 {
        error!("could not open '{}'", b(path));
        return None;
    }
    read_bundle_header_fd(fd, Some(path)).map(|header| (fd, header))
}

/// Does not report why a file is not a bundle.
pub fn is_bundle(path: &[u8]) -> bool {
    let fd = open(path, libc::O_RDONLY, 0);
    let is_bundle = fd >= 0 && read_bundle_header_fd(fd, None).is_some();
    if is_bundle {
        close(fd);
    }
    is_bundle
}

/// Lists all if there are no names.
fn list_refs(refs: &[(Vec<u8>, ObjectId)], names: &[Vec<u8>]) {
    for (name, oid) in refs {
        if names.is_empty() || names.contains(name) {
            printf!("{} {}\n", oid, b(name));
        }
    }
}

pub const VERIFY_BUNDLE_VERBOSE: u32 = 1 << 0;
pub const VERIFY_BUNDLE_QUIET: u32 = 1 << 1;
pub const VERIFY_BUNDLE_FSCK: u32 = 1 << 2;

pub fn verify_bundle(r: &'static Repository, header: &BundleHeader, flags: u32) -> i32 {
    // Do fast check, then if any prereqs are missing then go line by line
    // to be verbose about the errors
    let mut ret = 0;
    for (name, oid) in &header.prerequisites {
        if r.parse_object(oid).is_some() {
            continue;
        }
        ret += 1;
        if flags & VERIFY_BUNDLE_QUIET != 0 {
            continue;
        }
        if ret == 1 {
            error!("Repository lacks these prerequisite commits:");
        }
        error!("{} {}", oid, b(name));
    }
    if ret != 0 {
        return ret;
    }

    let mut iter = header.prerequisites.iter().map(|(_, oid)| *oid);
    let ret = check_connected(r, &mut || iter.next(), &CheckConnectedOptions { quiet: true, ..Default::default() });
    if ret != 0 {
        error!(
            "some prerequisite commits exist in the object store, but are not connected to the repository's history"
        );
    }

    // TODO: preserve this verbose language.
    if flags & VERIFY_BUNDLE_VERBOSE != 0 {
        let n = header.references.len();
        printf!("{}\n", trn!(n as u64, "The bundle contains this ref:", "The bundle contains these {} refs:", n));
        list_refs(&header.references, &[]);

        match header.prerequisites.len() {
            0 => printf!("{}\n", tr!("The bundle records a complete history.")),
            n => {
                printf!(
                    "{}\n",
                    trn!(n as u64, "The bundle requires this ref:", "The bundle requires these {} refs:", n)
                );
            }
        }
        list_refs(&header.prerequisites, &[]);

        printf!("{}\n", tr!("The bundle uses this hash algorithm: {}", header.hash_algo.name()));
        if header.filter.choice != ListObjectsFilterChoice::Disabled {
            printf!("{}\n", tr!("The bundle uses this filter: {}", b(header.filter.spec())));
        }
    }
    ret
}

/// Lists all references if there are no names.
pub fn list_bundle_refs(header: &BundleHeader, names: &[Vec<u8>]) {
    list_refs(&header.references, names);
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

fn is_tag_in_date_range(revs: &RevInfo, tag: ObjectRef) -> bool {
    if revs.max_age == NO_AGE && revs.min_age == NO_AGE {
        return true;
    }
    let Some((_, buf)) = revs.repo.objects().read_object(&tag.oid) else { return true };
    let Some(start) = find(&buf, b"\ntagger ") else { return true };
    let line = buf[start + 1..].split(|&c| c == b'\n').next().unwrap_or_default();
    let Some(end) = line.iter().position(|&c| c == b'>') else { return true };
    let date = strtoumax(&line[end + 1..], 10).0;
    (revs.max_age == NO_AGE || revs.max_age < date) && (revs.min_age == NO_AGE || revs.min_age > date)
}

/// Writes the pack data to `bundle_fd`.
fn write_pack_data(bundle_fd: i32, revs: &RevInfo, pending: &ObjectArray, progress: bool) -> i32 {
    let mut opts = GeneratePackOptions { thin: true, ofs_delta: true, ..Default::default() };
    if progress {
        opts.progress = PackProgress::Verbose;
    }
    if revs.filter.choice != ListObjectsFilterChoice::Disabled {
        opts.filter_spec = Some(revs.filter.spec().to_vec());
    }

    // The pack generator will consume our descriptor if it's >1.
    // Duplicate it to avoid surprising the caller.
    opts.pack_fd = bundle_fd;
    if opts.pack_fd > 1 {
        // SAFETY: only duplicates a descriptor.
        opts.pack_fd = unsafe { libc::dup(bundle_fd) };
        if opts.pack_fd < 0 {
            return error_errno!("unable to dup bundle descriptor");
        }
    }

    for entry in pending {
        let list = if entry.item.has(UNINTERESTING) { &mut opts.haves } else { &mut opts.wants };
        list.append(entry.item.oid);
    }

    let Some(generator) = revs.repo.objects().generate_pack(&opts) else {
        return error!("Could not spawn pack-objects");
    };
    if generator.finish() != 0 {
        return error!("pack-objects died");
    }
    0
}

/// Writes out bundle refs based on the tips already parsed into `pending`, some
/// of which may be marked as uninteresting. Returns the number of refs written.
fn write_bundle_refs(bundle_fd: i32, revs: &RevInfo, pending: &ObjectArray) -> usize {
    let mut objects = HashSet::new();
    for entry in pending {
        if entry.item.has(UNINTERESTING) {
            continue;
        }
        let name = entry.name.as_deref().unwrap_or_default();
        let (1, Some((_, ref_))) = repo_dwim_ref(revs.repo, name, false) else { continue };
        let resolved = get_main_ref_store(revs.repo).resolve_ref_unsafe(name, RESOLVE_REF_READING);
        let is_symref = resolved.is_ok_and(|resolved| resolved.flags & REF_ISSYMREF != 0);
        let display_ref = if is_symref { name.to_vec() } else { ref_ };
        if objects.contains(&display_ref) {
            continue;
        }

        if entry.item.type_() == ObjectType::Tag && !is_tag_in_date_range(revs, entry.item) {
            entry.item.set_flags(UNINTERESTING);
            continue;
        }

        // Make sure the refs we wrote out is correct; --max-count and
        // other limiting options could have prevented all the tips
        // from getting output.
        //
        // Non commit objects such as tags and blobs do not have
        // this issue as they are not affected by those extra
        // constraints.
        if !entry.item.has(SHOWN) && entry.item.type_() == ObjectType::Commit {
            warning!("ref '{}' is excluded by the rev-list options", b(name));
            continue;
        }

        write_or_die(bundle_fd, entry.item.oid.to_string().as_bytes());
        write_or_die(bundle_fd, b" ");
        write_or_die(bundle_fd, &display_ref);
        write_or_die(bundle_fd, b"\n");
        objects.insert(display_ref);
    }

    // end header
    write_or_die(bundle_fd, b"\n");
    objects.len()
}

/// Writes the boundary commits, and makes them uninteresting tips.
struct BundlePrerequisites<'a> {
    pending: &'a mut ObjectArray,
    fd: i32,
}

impl ShowObjects for BundlePrerequisites<'_> {
    fn show_commit(&mut self, _: &mut RevInfo, commit: CommitRef) {
        if !commit.object.has(BOUNDARY) {
            return;
        }
        write_or_die(self.fd, &xstrfmt!("-{} ", commit.object.oid));

        let mut ctx = PrettyPrintContext {
            fmt: CmitFmt::Oneline,
            output_encoding: Some(get_log_output_encoding()),
            ..Default::default()
        };
        let mut buf = Vec::new();
        pretty_print_commit(&mut ctx, commit, &mut buf);
        strbuf::trim(&mut buf);

        commit.object.set_flags(UNINTERESTING);
        add_object_array(commit.obj(), Some(&buf), self.pending);
        buf.push(b'\n');
        write_or_die(self.fd, &buf);
    }

    fn show_object(&mut self, _: &mut RevInfo, _: ObjectRef, _: &[u8]) {}
}

/// Bundles what the arguments for git-rev-list select, which start with an
/// ignored one. Without a version, the oldest one that is sufficient is used.
pub fn create_bundle(
    r: &'static Repository,
    path: &[u8],
    args: Vec<Vec<u8>>,
    version: Option<i32>,
    progress: bool,
) -> i32 {
    // init revs to list objects for pack-objects later
    SAVE_COMMIT_BUFFER.store(false, Relaxed);
    let mut revs = RevInfo::new(r, None);

    // Pre-initialize the '--objects' flag so we can parse a
    // --filter option successfully.
    revs.tree_objects = true;
    revs.blob_objects = true;

    let args = setup_revisions(args, &mut revs, None);
    let has_filter = revs.filter.choice != ListObjectsFilterChoice::Disabled;

    // Reasons to require version 3:
    //
    // 1. @object-format is required because our hash algorithm is not
    //    SHA1.
    // 2. @filter is required because we parsed an object filter.
    let min_version = if r.hash_algo() != HashAlgo::Sha1 || has_filter { 3 } else { 2 };

    if let Some(arg) = args.get(1) {
        return error!("unrecognized argument: {}", b(arg));
    }

    let mut lock = LockFile::new();
    let bundle_to_stdout = path == b"-";
    let bundle_fd = if bundle_to_stdout { 1 } else { lock.hold(r, path, LOCK_DIE_ON_ERROR) };

    let version = version.unwrap_or(min_version);
    if !(2..=3).contains(&version) {
        die!("unsupported bundle version {}", version);
    } else if version < min_version {
        die!("cannot write bundle version {} with algorithm {}", version, r.hash_algo().name());
    } else if version == 2 {
        write_or_die(bundle_fd, V2_BUNDLE_SIGNATURE);
    } else {
        write_or_die(bundle_fd, V3_BUNDLE_SIGNATURE);
        for part in ["@object-format=", r.hash_algo().name(), "\n"] {
            write_or_die(bundle_fd, part.as_bytes());
        }
        if has_filter {
            for part in [b"@filter=", revs.filter.expand_spec(), b"\n"] {
                write_or_die(bundle_fd, part);
            }
        }
    }

    // save revs.pending for later use
    let mut pending = revs.pending.clone();

    // write prerequisites
    revs.boundary = 1;
    if !revs.prepare_walk() {
        die!(raw "revision walk setup failed");
    }

    // Remove any object walking here. We only care about commits and
    // tags here. The saved list has the right instances of these values.
    revs.blob_objects = false;
    revs.tree_objects = false;
    traverse_commit_list(&mut revs, &mut BundlePrerequisites { pending: &mut pending, fd: bundle_fd });

    // write bundle refs
    if write_bundle_refs(bundle_fd, &revs, &pending) == 0 {
        die!("Refusing to create empty bundle.");
    }

    // write pack
    if write_pack_data(bundle_fd, &revs, &pending, progress) != 0 {
        lock.rollback();
        return -1;
    }

    if !bundle_to_stdout && !lock.commit() {
        die_errno!("cannot create '{}'", b(path));
    }
    0
}

/// Unpacks the bundle after reading the header with [`read_bundle_header`], by
/// passing `bundle_fd`, which is closed, to "git index-pack --stdin --fix-thin".
///
/// Before that, calls [`verify_bundle`] with `flags`. `fsck_msg_types` may
/// contain a fsck message severity configuration, which is directly appended to
/// the '--fsck-objects' option and therefore must be prefixed with '='. (E.g.
/// "=missingEmail=ignore,gitmodulesUrl=ignore")
pub fn unbundle(
    r: &'static Repository,
    header: &BundleHeader,
    bundle_fd: i32,
    extra_index_pack_args: &[Vec<u8>],
    flags: u32,
    fsck_msg_types: &[u8],
) -> i32 {
    if verify_bundle(r, header, flags) != 0 {
        close(bundle_fd);
        return -1;
    }

    let mut ip = ChildProcess::new();
    ip.args(["index-pack", "--fix-thin", "--stdin"]);

    // If there is a filter, then we need to create the promisor pack.
    if header.filter.choice != ListObjectsFilterChoice::Disabled {
        ip.arg("--promisor=from-bundle");
    }

    if flags & VERIFY_BUNDLE_FSCK != 0 {
        ip.arg([b"--fsck-objects", fsck_msg_types].concat());
    }

    ip.args(extra_index_pack_args);
    ip.in_ = bundle_fd;
    ip.no_stdout = true;
    ip.git_cmd = true;
    if run_command(&mut ip) != 0 {
        return error!("index-pack died");
    }
    0
}
