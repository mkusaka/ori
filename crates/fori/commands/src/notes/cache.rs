//! Text conversion caches are parentless notes commits. The command string
//! is their validity token. Keep misses private until diff preflight and
//! rendering have succeeded, then publish with an expected old tip.
use super::{Notes, tree};
use crate::{Context, effects::refs, output_error};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_history::Commit;
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName, Target};
use std::{cell::RefCell, io::Write};

pub(crate) trait Cache {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>>;
    fn insert(&self, key: &[u8], data: &[u8]);
    fn publish(&self, ctx: &Context<'_>) -> Result<()>;
}
struct Table<H: HashKind> {
    objects: ObjectStore<H>,
    name: Vec<u8>,
    program: Vec<u8>,
    previous: Option<Id<H>>,
    notes: Notes<H>,
    pending: RefCell<Vec<(Id<H>, Vec<u8>)>>,
}

pub(crate) fn open(ctx: &Context<'_>, driver: &[u8], program: &[u8]) -> Result<Box<dyn Cache>> {
    let name = [b"refs/notes/textconv/".as_slice(), driver].concat();
    match ctx.repo.layout.format {
        Format::Sha1 => load::<Sha1>(ctx, name, program),
        Format::Sha256 => load::<Sha256>(ctx, name, program),
    }
}
fn load<H: HashKind>(ctx: &Context<'_>, name: Vec<u8>, program: &[u8]) -> Result<Box<dyn Cache>> {
    let refs = refs::store::<H>(ctx)?;
    let objects = ctx.objects::<H>()?;
    let previous = match refs.read(RefName::new(&name)?)? {
        Some(Target::Direct(id, _)) => Some(id),
        None => None,
        _ => return Err(Error::unsupported("symbolic textconv cache")),
    };
    let mut notes = Notes::new();
    if let Some(id) = previous {
        let mut buf = Vec::new();
        if objects.read(&id, &mut buf)? == ObjectKind::Commit
            && Commit::<H>::parse(&buf)?.message().trim_ascii() == program
        {
            notes = tree::load(&objects, Some(id))?;
        }
    }
    refs::log_policy(ctx)?;
    Ok(Box::new(Table { objects, name, program: program.to_vec(), previous, notes, pending: RefCell::default() }))
}
impl<H: HashKind> Cache for Table<H> {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let Some(key) = Id::from_hex(key) else { return Ok(None) };
        if let Some(blob) = self.notes.get(&key) {
            let mut data = Vec::new();
            if self.objects.read(blob, &mut data)? == ObjectKind::Blob {
                return Ok(Some(data));
            }
        }
        Ok(self.pending.borrow().iter().find(|(id, _)| *id == key).map(|(_, data)| data.clone()))
    }
    fn insert(&self, key: &[u8], data: &[u8]) {
        if let Some(key) = Id::from_hex(key) {
            self.pending.borrow_mut().push((key, data.to_vec()));
        }
    }
    fn publish(&self, ctx: &Context<'_>) -> Result<()> {
        let pending = self.pending.take();
        if pending.is_empty() {
            return Ok(());
        }
        let refs = refs::store::<H>(ctx)?;
        let name = RefName::new(&self.name)?;
        let author = ctx.repo.config.author()?;
        let committer = ctx.repo.config.committer()?;
        let mut notes = self.notes.clone();
        let mut previous = self.previous;
        for (key, data) in pending {
            let id = self.objects.write(ObjectKind::Blob, &data)?;
            notes.insert(key, id);
            let tree = tree::write(&self.objects, notes.clone())?;
            let mut raw = Vec::new();
            writeln!(raw, "tree {tree}").map_err(output_error)?;
            for part in [b"author ".as_slice(), &author, b"\ncommitter ", &committer, b"\n\n", &self.program] {
                raw.extend_from_slice(part);
            }
            let tip = self.objects.write(ObjectKind::Commit, &raw)?;
            let edit = Edit {
                name,
                expected: previous.map_or(Expected::Missing, Expected::Id),
                change: Change::Set(tip),
                follow: Follow::NoDeref,
                message: b"update notes cache",
            };
            refs::publish_as(ctx, &*refs, &[edit], &committer)?;
            previous = Some(tip);
        }
        Ok(())
    }
}
