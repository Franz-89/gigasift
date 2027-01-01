use gigasift_core::tree::NodeId;

/// One bit per node. Ids past the end are never in the set.
pub(crate) struct Bits(Vec<u64>);

impl Bits {
    pub(crate) fn new(len: usize) -> Self {
        Self(vec![0; len.div_ceil(64)])
    }

    /// Returns whether the node was not there already.
    pub(crate) fn insert(&mut self, id: NodeId) -> bool {
        let (word, bit) = position(id);
        let Some(word) = self.0.get_mut(word) else {
            return false;
        };
        let added = *word & bit == 0;
        *word |= bit;
        added
    }

    pub(crate) fn contains(&self, id: NodeId) -> bool {
        let (word, bit) = position(id);
        self.0.get(word).is_some_and(|word| word & bit != 0)
    }
}

fn position(id: NodeId) -> (usize, u64) {
    ((id.0 / 64) as usize, 1 << (id.0 % 64))
}
