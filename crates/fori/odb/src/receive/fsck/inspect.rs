use super::{Fsck, Level, Report, Special, commit, tag, tree};
use crate::ObjectStore;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use std::collections::BTreeSet;
use std::path::Path;

/// One local fsck pass. Blobs named by special tree entries can occur
/// before or after their trees; check those once, after the walk.
pub struct Inspection<H: HashKind> {
    policy: Fsck,
    files: BTreeSet<(Id<H>, Special)>,
}

impl Fsck {
    pub fn inspection<H: HashKind>(mut self, strict: bool) -> Inspection<H> {
        if !strict {
            self.allow_legacy_mode = true;
            // WARN entries from Git fsck.h:FOREACH_FSCK_MSG_ID. In strict
            // mode the existing index-pack policy promotes them to errors.
            for name in [
                "emptyname",
                "fullpathname",
                "hasdot",
                "hasdotdot",
                "hasdotgit",
                "largepathname",
                "nullsha1",
                "nulincommit",
                "zeropaddedfilemode",
            ] {
                self.levels.entry(name.to_owned()).or_insert(Level::Warn);
            }
        }
        Inspection { policy: self, files: BTreeSet::new() }
    }
}

// Git fsck.c: tree, ident and tag messages; fsck.h: canonical message IDs.
pub(super) fn description(key: &str) -> &str {
    match key {
        "zeropaddedfilemode" => "zeroPaddedFilemode: contains zero-padded file modes",
        "badfilemode" => "badFilemode: contains bad file modes",
        "nullsha1" => "nullSha1: contains entries pointing to null sha1",
        "fullpathname" => "fullPathname: contains full pathnames",
        "emptyname" => "emptyName: contains empty pathname",
        "hasdot" => "hasDot: contains '.'",
        "hasdotdot" => "hasDotdot: contains '..'",
        "hasdotgit" => "hasDotgit: contains '.git'",
        "largepathname" => "largePathname: contains excessively large pathname",
        "gitattributeslinelength" => "gitattributesLineLength: .gitattributes has too long lines to parse",
        "gitattributeslarge" => "gitattributesLarge: .gitattributes too large to parse",
        "gitmoduleslarge" => "gitmodulesLarge: .gitmodules too large to parse",
        "gitmodulessymlink" => "gitmodulesSymlink: .gitmodules is a symbolic link",
        "gitattributessymlink" => "gitattributesSymlink: .gitattributes is a symlink",
        "gitignoresymlink" => "gitignoreSymlink: .gitignore is a symlink",
        "mailmapsymlink" => "mailmapSymlink: .mailmap is a symlink",
        "duplicateentries" => "duplicateEntries: contains duplicate file entries",
        "treenotsorted" => "treeNotSorted: not properly sorted",
        "missingemail" => "missingEmail: invalid author/committer line - missing email",
        "badname" => "badName: invalid author/committer line - bad name",
        "missingnamebeforeemail" => {
            "missingNameBeforeEmail: invalid author/committer line - missing space before email"
        }
        "missingspacebeforeemail" => {
            "missingSpaceBeforeEmail: invalid author/committer line - missing space before email"
        }
        "missingspacebeforedate" => "missingSpaceBeforeDate: invalid author/committer line - missing space before date",
        "bademail" => "badEmail: invalid author/committer line - bad email",
        "baddate" => "badDate: invalid author/committer line - bad date",
        "baddateoverflow" => "badDateOverflow: invalid author/committer line - date causes integer overflow",
        "badtimezone" => "badTimezone: invalid author/committer line - bad time zone",
        "zeropaddeddate" => "zeroPaddedDate: invalid author/committer line - zero-padded date",
        "missingtree" => "missingTree: invalid format - expected 'tree' line",
        "badtreesha1" => "badTreeSha1: invalid 'tree' line format - bad sha1",
        "badparentsha1" => "badParentSha1: invalid 'parent' line format - bad sha1",
        "missingauthor" => "missingAuthor: invalid format - expected 'author' line",
        "multipleauthors" => "multipleAuthors: invalid format - multiple 'author' lines",
        "missingcommitter" => "missingCommitter: invalid format - expected 'committer' line",
        "nulincommit" => "nulInCommit: NUL byte in the commit object body",
        "missingobject" => "missingObject: invalid format - expected 'object' line",
        "badobjectsha1" => "badObjectSha1: invalid 'object' line format - bad sha1",
        "missingtypeentry" => "missingTypeEntry: invalid format - expected 'type' line",
        "badtype" => "badType: invalid 'type' value",
        "missingtagentry" => "missingTagEntry: invalid format - expected 'tag' line",
        "badtagname" => "badTagName: invalid 'tag' name: wrong name format",
        "missingtaggerentry" => "missingTaggerEntry: invalid format - expected 'tagger' line",
        "extraheaderentry" => "extraHeaderEntry: invalid format - extra header(s) after 'tagger'",
        "invalid incoming pack" => "badTree: cannot be parsed as a tree",
        _ => key,
    }
}

pub(super) fn special_description(key: &str) -> &str {
    match key {
        "gitmodulesparse" => "gitmodulesParse: could not parse gitmodules blob",
        "gitmodulesblob" => "gitmodulesBlob: non-blob found at .gitmodules",
        "gitattributesblob" => "gitattributesBlob: non-blob found at .gitattributes",
        _ => description(key),
    }
}

impl<H: HashKind> Inspection<H> {
    pub fn diagnostic(error: &Error, bytes: &[u8]) -> String {
        match error.reason() {
            fori_core::Reason::Corrupt(key) if key == "nulInHeader" => {
                let offset = memchr::memchr(0, bytes).unwrap_or(bytes.len());
                format!("nulInHeader: unterminated header: NUL at offset {offset}")
            }
            fori_core::Reason::Corrupt(key) => special_description(key).to_owned(),
            _ => error.to_string(),
        }
    }

    /// Check this specific file even when a packed copy shadows it.
    pub fn loose(path: &Path, id: &Id<H>, output: &mut impl std::io::Write) -> Result<ObjectKind> {
        crate::loose::read(path, id, Some(output)).map(|(kind, _)| kind)
    }

    pub fn check(
        &mut self,
        id: &Id<H>,
        kind: ObjectKind,
        bytes: &[u8],
        link: impl FnMut(Id<H>, ObjectKind) -> Result<()>,
    ) -> Result<()> {
        let silent = Fsck { suppress: true, ..Default::default() };
        let policy = if self.policy.skipped(id) { &silent } else { &self.policy };
        // mktag validates input before an object exists, so its warnings
        // identify the input rather than a synthetic all-zero object ID.
        let policy = &Report {
            policy,
            object: (!id.is_null() || kind == ObjectKind::Tag).then_some((id, kind)),
            received: false,
        };
        match kind {
            ObjectKind::Commit => commit(bytes, policy, link),
            ObjectKind::Tree => tree(
                bytes,
                policy,
                |id, file| {
                    self.files.insert((id, file));
                },
                link,
            ),
            ObjectKind::Tag => tag(bytes, policy, link),
            ObjectKind::Blob => Ok(()),
        }
    }

    pub fn finish(self, store: &ObjectStore<H>) -> Result<()> {
        self.finish_with(store, |_, err| Err(err))
    }

    /// A bad special file must not prevent fsck from checking the others.
    pub fn finish_with(
        mut self,
        store: &ObjectStore<H>,
        mut report: impl FnMut(Id<H>, Error) -> Result<()>,
    ) -> Result<()> {
        let mut data = Vec::new();
        let mut reader = store.reader();
        for (id, special) in self.files {
            if self.policy.skipped(&id) {
                continue;
            }
            let result = (|| {
                let (kind, size) = reader.header(&id)?;
                if kind != ObjectKind::Blob {
                    let check = Report { policy: &self.policy, object: Some((&id, kind)), received: false };
                    return check.issue(match special {
                        Special::Modules => "gitmodulesblob",
                        Special::Attributes => "gitattributesblob",
                    });
                }
                // Do not allocate an over-limit attribute file just to reject it.
                if special == Special::Attributes && size > 100 * 1024 * 1024 {
                    let check = Report { policy: &self.policy, object: Some((&id, kind)), received: false };
                    return check.issue("gitattributeslarge");
                }
                if reader.read(&id, &mut data)? != kind {
                    return Err(Error::corrupt("special file changed type"));
                }
                self.policy.inspected_blob = Some(id.to_string());
                special.check(&self.policy, &data)
            })();
            if let Err(err) = result {
                report(id, err)?;
            }
        }
        Ok(())
    }
}
