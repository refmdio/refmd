//! Merkle tree hashes and inclusion proofs of RFC 9162, section 2.1, with
//! labeled hashes for leaves and interior nodes.

use std::collections::HashMap;

use crate::wire::label::{HashLabel, hash as hash_label};
use crate::wire::ops::hash;
use crate::wire::{Encode, Hash, Writer};

struct MerkleNode<'a> {
    left: &'a Hash,
    right: &'a Hash,
}

impl Encode for MerkleNode<'_> {
    fn encode(&self, writer: &mut Writer) {
        self.left.encode(writer);
        self.right.encode(writer);
    }
}

/// The labels of a tree's leaves and interior nodes.
#[derive(Clone, Copy)]
pub struct TreeLabels {
    pub leaf: HashLabel,
    pub node: HashLabel,
}

/// The labels of resource key batches.
pub const RESOURCE_KEY_TREE: TreeLabels = TreeLabels {
    leaf: hash_label::RESOURCE_KEY_LEAF,
    node: hash_label::RESOURCE_KEY_NODE,
};

impl TreeLabels {
    /// The hash of a leaf.
    pub fn leaf(&self, value: &impl Encode) -> Hash {
        hash(self.leaf, value)
    }

    fn node(&self, left: &Hash, right: &Hash) -> Hash {
        hash(self.node, &MerkleNode { left, right })
    }

    /// The Merkle tree hash of one or more leaf hashes.
    ///
    /// # Panics
    ///
    /// Panics if `leaves` is empty: batches have at least one item.
    pub fn root(&self, leaves: &[Hash]) -> Hash {
        assert!(!leaves.is_empty(), "a tree has at least one leaf");
        if leaves.len() == 1 {
            return leaves[0];
        }
        let split = split(leaves.len());
        self.node(&self.root(&leaves[..split]), &self.root(&leaves[split..]))
    }

    /// The inclusion proof of the leaf at `index`.
    ///
    /// # Panics
    ///
    /// Panics if `index` is not the index of a leaf.
    pub fn path(&self, leaves: &[Hash], index: usize) -> Vec<Hash> {
        assert!(index < leaves.len(), "index of a leaf");
        if leaves.len() == 1 {
            return Vec::new();
        }
        let split = split(leaves.len());
        let (mut path, sibling) = if index < split {
            (
                self.path(&leaves[..split], index),
                self.root(&leaves[split..]),
            )
        } else {
            (
                self.path(&leaves[split..], index - split),
                self.root(&leaves[..split]),
            )
        };
        path.push(sibling);
        path
    }

    /// The tree of `leaves` with the hash of every subtree computed once, from
    /// which the inclusion proof of any leaf is read in logarithmic time.
    ///
    /// # Panics
    ///
    /// Panics if `leaves` is empty.
    pub fn tree(&self, leaves: &[Hash]) -> Tree {
        assert!(!leaves.is_empty(), "a tree has at least one leaf");
        let mut subtrees = HashMap::with_capacity(2 * leaves.len());
        self.build(leaves, 0, &mut subtrees);
        Tree {
            size: leaves.len(),
            subtrees,
        }
    }

    fn build(
        &self,
        leaves: &[Hash],
        start: usize,
        subtrees: &mut HashMap<(usize, usize), Hash>,
    ) -> Hash {
        let hash = if leaves.len() == 1 {
            leaves[0]
        } else {
            let split = split(leaves.len());
            let left = self.build(&leaves[..split], start, subtrees);
            let right = self.build(&leaves[split..], start + split, subtrees);
            self.node(&left, &right)
        };
        subtrees.insert((start, leaves.len()), hash);
        hash
    }

    /// Verifies an inclusion proof (RFC 9162, section 2.1.3.2).
    pub fn verify(&self, leaf: &Hash, index: u64, size: u64, path: &[Hash], root: &Hash) -> bool {
        if index >= size {
            return false;
        }
        let (mut node, mut last) = (index, size - 1);
        let mut value = *leaf;
        for sibling in path {
            if last == 0 {
                return false;
            }
            if node & 1 == 1 || node == last {
                value = self.node(sibling, &value);
                if node & 1 == 0 {
                    while node & 1 == 0 && node != 0 {
                        node >>= 1;
                        last >>= 1;
                    }
                }
            } else {
                value = self.node(&value, sibling);
            }
            node >>= 1;
            last >>= 1;
        }
        last == 0 && value == *root
    }
}

/// A Merkle tree with the hash of every subtree, keyed by its first leaf and
/// its size.
pub struct Tree {
    size: usize,
    subtrees: HashMap<(usize, usize), Hash>,
}

impl Tree {
    /// The Merkle tree hash.
    pub fn root(&self) -> Hash {
        self.subtrees[&(0, self.size)]
    }

    /// The inclusion proof of the leaf at `index`, the same as
    /// [`TreeLabels::path`].
    ///
    /// # Panics
    ///
    /// Panics if `index` is not the index of a leaf.
    pub fn path(&self, index: usize) -> Vec<Hash> {
        assert!(index < self.size, "index of a leaf");
        let (mut start, mut size) = (0, self.size);
        let mut path = Vec::new();
        while size > 1 {
            let split = split(size);
            if index < start + split {
                path.push(self.subtrees[&(start + split, size - split)]);
                size = split;
            } else {
                path.push(self.subtrees[&(start, split)]);
                start += split;
                size -= split;
            }
        }
        path.reverse();
        path
    }
}

/// The largest power of two smaller than `size`, for `size` of at least 2.
fn split(size: usize) -> usize {
    let mut split = 1;
    while split * 2 < size {
        split *= 2;
    }
    split
}
