//! Collapse an ordered list of best common ancestors. The graph owner
//! supplies reachability, including the parents of a virtual commit; no
//! synthetic commit or intermediate index is published.
use super::{Attributes, DriverInput, Merged, Objects, Options, Plan, Submodule, trees};
use crate::{ReadTrees, text::merge::Outcome};
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};

#[derive(Clone, Debug)]
pub struct Base<H: HashKind> {
    pub commit: Id<H>,
    pub tree: Id<H>,
    /// Unique abbreviation selected by the repository for this commit.
    pub label: Vec<u8>,
}

/// `bases` and results of `common` are in merge order (oldest first).
/// `common(left, right)` finds best common ancestors between a virtual
/// commit with the listed parents and a real commit. With one parent,
/// that parent is the actual left commit.
pub fn recursive<H: HashKind>(
    store: &impl Objects<H>,
    heads: [Id<H>; 2],
    bases: &[Base<H>],
    options: &Options<'_>,
    common: impl Fn(&[Id<H>], Id<H>) -> Result<Vec<Base<H>>>,
) -> Result<Merged<H>> {
    let mut layer = Layer { store, objects: Plan::default(), depth: 0 };
    let mut result = layer.integrate(heads, bases, options, &common)?;
    result.plan.trees.append(&mut layer.objects.trees);
    result.plan.blobs.append(&mut layer.objects.blobs);
    Ok(result)
}

pub(super) struct Layer<'a, H: HashKind, S> {
    pub(super) store: &'a S,
    pub(super) objects: Plan<H>,
    pub(super) depth: u8,
}
impl<H: HashKind, S: Objects<H>> Layer<'_, H, S> {
    fn integrate(
        &mut self,
        heads: [Id<H>; 2],
        bases: &[Base<H>],
        options: &Options<'_>,
        common: &impl Fn(&[Id<H>], Id<H>) -> Result<Vec<Base<H>>>,
    ) -> Result<Merged<H>> {
        if self.depth >= 64 {
            return Err(Error::unsupported("recursive merge base depth exceeds 64"));
        }
        let mut synthetic = false;
        let (ancestor, label): (_, &[u8]) = match bases {
            [] => {
                let empty = hash_object(ObjectKind::Tree, b"")?;
                if let std::collections::btree_map::Entry::Vacant(entry) = self.objects.trees.entry(empty) {
                    entry.insert(Vec::new());
                    synthetic = true;
                }
                (empty, b"empty tree")
            }
            [base] => (base.tree, &base.label),
            [first, rest @ ..] => {
                let mut left = first.tree;
                let mut parents = vec![first.commit];
                for right in rest {
                    let earlier = common(&parents, right.commit)?;
                    self.depth += 1;
                    let mut virtual_tree = self.integrate([left, right.tree], &earlier, options, common)?;
                    self.depth -= 1;
                    self.objects.trees.append(&mut virtual_tree.plan.trees);
                    self.objects.blobs.append(&mut virtual_tree.plan.blobs);
                    left = virtual_tree.root;
                    parents.push(right.commit);
                }
                (left, b"merged common ancestors")
            }
        };
        let labels = if self.depth == 0 {
            [label, options.labels[1], options.labels[2]]
        } else {
            [label, b"Temporary merge branch 1", b"Temporary merge branch 2"]
        };
        let result = trees(self, [ancestor, heads[0], heads[1]], &Options { labels, ..*options });
        // An unrelated merge reads a virtual empty base. Only actual
        // results belong in the publication plan, not that input.
        if synthetic {
            self.objects.trees.remove(&ancestor);
        }
        result
    }
}
impl<H: HashKind, S: Objects<H>> ReadTrees<H> for Layer<'_, H, S> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if let Some(bytes) = self.objects.trees.get(&id) {
            out.extend_from_slice(bytes);
            Ok(())
        } else {
            self.store.read_tree(id, out)
        }
    }
}
impl<H: HashKind, S: Objects<H>> Objects<H> for Layer<'_, H, S> {
    fn read_blob(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if let Some(bytes) = self.objects.blobs.get(&id) {
            out.extend_from_slice(bytes);
            Ok(())
        } else {
            self.store.read_blob(id, out)
        }
    }
    fn attributes(&self, path: &[u8], virtual_base: bool) -> Result<Attributes<'_>> {
        self.store.attributes(path, virtual_base)
    }
    fn custom(&self, name: &[u8], input: DriverInput<'_>) -> Result<Outcome> {
        self.store.custom(name, input)
    }
    fn renormalize(&self, path: &[u8], data: &mut Vec<u8>) -> Result<()> {
        self.store.renormalize(path, data)
    }
    fn submodule(&self, path: &[u8]) -> Result<Option<&dyn Submodule<H>>> {
        self.store.submodule(path)
    }
    fn virtual_depth(&self) -> u8 {
        self.depth
    }
}
