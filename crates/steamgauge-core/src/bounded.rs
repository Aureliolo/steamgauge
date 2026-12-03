//! Keeping the best few rows of a corpus without holding it, so memory does not grow with it.
//! Pruning on a doubling threshold costs an occasional sort of twice the limit, and the result
//! equals sorting the corpus and taking the front, which the tests assert.

/// Hashing rather than shuffling, so the choice depends only on the row: a corpus that gains
/// reviews does not renumber those already drawn. The purpose keeps two draws over one corpus
/// from being the same draw.
#[must_use]
pub(crate) fn rank(seed: u64, purpose: &str, id: &str) -> [u8; 32] {
    use sha2::{Digest as _, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(seed.to_le_bytes());
    hasher.update(purpose.as_bytes());
    hasher.update(id.as_bytes());
    hasher.finalize().into()
}

/// Smallest rather than largest because every caller ranks by a hash, where either is arbitrary
/// but fixed. A caller wanting the largest can offer a reversed key.
pub(crate) struct Smallest<K: Ord, T> {
    limit: usize,
    kept: Vec<(K, T)>,
}

impl<K: Ord, T> Smallest<K, T> {
    pub(crate) const fn new(limit: usize) -> Self {
        Self {
            limit,
            kept: Vec::new(),
        }
    }

    pub(crate) fn offer(&mut self, key: K, value: T) {
        if self.limit == 0 {
            return;
        }
        self.kept.push((key, value));
        if self.kept.len() >= self.limit.saturating_mul(2) {
            self.prune();
        }
    }

    fn prune(&mut self) {
        // Stable, so two rows with equal keys keep the order the corpus offered them in and
        // a re-run of the same pass draws the same rows.
        self.kept.sort_by(|(left, _), (right, _)| left.cmp(right));
        self.kept.truncate(self.limit);
    }

    pub(crate) fn take(self) -> Vec<T> {
        self.take_with_keys()
            .into_iter()
            .map(|(_, value)| value)
            .collect()
    }

    /// The kept items with their keys, to order against items from another pass.
    pub(crate) fn take_with_keys(mut self) -> Vec<(K, T)> {
        self.prune();
        self.kept
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeping_as_it_goes_picks_what_sorting_everything_would_have_picked() {
        let keys: Vec<u32> = (0..1000)
            .map(|n: u32| n.wrapping_mul(2_654_435_761))
            .collect();

        let mut bounded = Smallest::new(7);
        for (index, key) in keys.iter().enumerate() {
            bounded.offer(*key, index);
        }

        let mut sorted: Vec<(u32, usize)> = keys.iter().copied().zip(0..).collect();
        sorted.sort_unstable();
        let expected: Vec<usize> = sorted.into_iter().take(7).map(|(_, index)| index).collect();

        assert_eq!(bounded.take(), expected);
    }

    #[test]
    fn a_limit_of_none_keeps_nothing_rather_than_everything() {
        let mut bounded = Smallest::new(0);
        for index in 0..100_u32 {
            bounded.offer(index, index);
        }
        assert_eq!(bounded.take(), <[u32; 0]>::default());
    }

    #[test]
    fn a_rank_changes_with_the_seed_the_purpose_and_the_row() {
        let first = rank(1, "quotes", "review 1");
        assert_ne!(first, rank(2, "quotes", "review 1"));
        assert_ne!(first, rank(1, "draw", "review 1"));
        assert_ne!(first, rank(1, "quotes", "review 2"));
        assert_eq!(first, rank(1, "quotes", "review 1"));
    }

    #[test]
    fn fewer_rows_than_the_limit_come_back_in_key_order() {
        let mut bounded = Smallest::new(10);
        for key in [5_u32, 1, 9] {
            bounded.offer(key, key);
        }
        assert_eq!(bounded.take(), vec![1, 5, 9]);
    }
}
