//! Session-only history for files opened successfully from a fence. Never reads access
//! timestamps or remembers names/paths; only the models' temporary IDs are retained.

use std::collections::VecDeque;

const MAX_TOTAL: usize = 512;
pub(super) const MENU_LIMIT: usize = 12;

pub(super) struct RecentItems<F, I>(VecDeque<(F, I)>);

impl<F, I> Default for RecentItems<F, I> {
    fn default() -> Self {
        Self(VecDeque::new())
    }
}

impl<F: Copy + Eq, I: Copy + Eq> RecentItems<F, I> {
    pub(super) fn opened(&mut self, fence: F, item: I) {
        self.0.retain(|pair| *pair != (fence, item));
        self.0.push_front((fence, item));
        self.0.truncate(MAX_TOTAL);
    }

    pub(super) fn in_fence(&self, fence: F) -> impl Iterator<Item = I> + '_ {
        self.0
            .iter()
            .filter(move |(from, _)| *from == fence)
            .map(|(_, item)| *item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_is_per_fence_and_newest_first() {
        let mut history = RecentItems::default();
        for (fence, item) in [(1, 10), (1, 20), (2, 10), (2, 30), (1, 10)] {
            history.opened(fence, item);
        }
        assert_eq!(history.in_fence(1).collect::<Vec<_>>(), [10, 20]);
        assert_eq!(history.in_fence(2).collect::<Vec<_>>(), [30, 10]);
        assert_eq!(history.in_fence(3).count(), 0);
    }

    #[test]
    fn history_is_bounded_and_does_not_duplicate_entries() {
        let mut history = RecentItems::default();
        for item in 0..MAX_TOTAL + 7 {
            history.opened(1, item);
        }
        history.opened(1, 8);
        let items = history.in_fence(1).collect::<Vec<_>>();
        assert_eq!(items.len(), MAX_TOTAL);
        assert_eq!(items[0], 8);
        assert_eq!(items.iter().filter(|&&item| item == 8).count(), 1);
        assert!(!items.contains(&6));
    }
}
