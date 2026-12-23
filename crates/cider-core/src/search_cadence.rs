use jiff::{SignedDuration, Timestamp};

/// 24 hours: an absolute day, not a calendar day.
pub const DAY: SignedDuration = SignedDuration::from_hours(24);

const DAILY_AFTER: SignedDuration = SignedDuration::from_hours(24 * 30);

/// Which interval an item is searched again on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchTier {
    /// The base interval: the item has been missing for less than 30 days.
    Regular,
    /// Once a day: the item has been missing for 30 days or more, or is
    /// sought for a better copy.
    Daily,
}

/// When the automatic search next searches an item, and on which tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NextSearch {
    /// The earliest instant the item is due.
    pub at: Timestamp,
    /// The tier that instant comes from.
    pub tier: SearchTier,
}

/// How long a search owed at once stays owed, and over how long
/// [`MAX_RETRIES_AT_ONCE`] counts.
pub const RETRY_WINDOW: SignedDuration = DAY;

/// How many searches at once an item is owed within [`RETRY_WINDOW`].
pub const MAX_RETRIES_AT_ONCE: u32 = 7;

/// The search at once an item's newest dead Usenet post asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryAtOnce {
    /// When the download of the dead post ended.
    pub asked_at: Timestamp,
    /// When the automatic search last searched the item; `None` when it never
    /// did.
    pub last_search_at: Option<Timestamp>,
}

impl RetryAtOnce {
    /// Whether the item is still owed that search as of `now`: not once a
    /// search ran after it was asked for, nor once [`RETRY_WINDOW`] has passed.
    #[must_use]
    pub fn is_owed(self, now: Timestamp) -> bool {
        // A stamp in the second the download ended is the search that grabbed it.
        now.duration_since(self.asked_at) < RETRY_WINDOW
            && self.last_search_at.is_none_or(|last| last <= self.asked_at)
    }
}

/// Why the automatic search visits a movie, series or artist, or searches for
/// items of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchTurn {
    /// A re-search interval has passed.
    Scheduled,
    /// Only a search owed at once asks for it.
    OutOfTurn,
}

/// What the automatic search looks for in an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sought {
    /// A file, for an item holding none and missing since `since`.
    Missing { since: Timestamp },
    /// A copy better than the file the item holds.
    BetterCopy,
}

/// One item as the cadence reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchedItem {
    /// When the automatic search last searched the item; `None` when it never
    /// did.
    pub last_search_at: Option<Timestamp>,
    /// What the search looks for in the item.
    pub sought: Sought,
    /// Whether the item is owed a search at once, whatever its tier.
    pub owes_retry: bool,
}

/// When an item became missing: the later of when it came out and when it
/// joined the library; the day it was added when its release date is unknown.
#[must_use]
pub fn missing_since(came_out: Option<Timestamp>, added_at: Timestamp) -> Timestamp {
    came_out.map_or(added_at, |came_out| came_out.max(added_at))
}

/// The re-search cadence over a base interval.
///
/// A missing item is searched every `base` until it has been missing for 30
/// days, then once a day (or every `base`, when longer); an item sought for a
/// better copy is searched on that daily gap from its first search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchCadence {
    base: SignedDuration,
}

impl SearchCadence {
    #[must_use]
    pub const fn new(base: SignedDuration) -> Self {
        Self { base }
    }

    #[must_use]
    pub const fn base(self) -> SignedDuration {
        self.base
    }

    /// When `item` is next searched, as of `now`: no later than `now` when it
    /// was never searched or is owed a search at once. The tier is daily for
    /// an item sought for a better copy, and for a missing one once the base
    /// interval's next search falls 30 days or more after it went missing. An
    /// instant past [`Timestamp::MAX`] counts as later than every instant.
    #[must_use]
    pub fn next_search(self, item: SearchedItem, now: Timestamp) -> NextSearch {
        let scheduled = self.scheduled(item, now);
        if item.owes_retry {
            NextSearch {
                at: scheduled.at.min(now),
                ..scheduled
            }
        } else {
            scheduled
        }
    }

    fn scheduled(self, item: SearchedItem, now: Timestamp) -> NextSearch {
        let next_after = |gap| {
            item.last_search_at
                .map_or(now, |last| last.checked_add(gap).unwrap_or(Timestamp::MAX))
        };
        let daily = || NextSearch {
            at: next_after(self.base.max(DAY)),
            tier: SearchTier::Daily,
        };
        match item.sought {
            Sought::Missing { since } => {
                let regular = next_after(self.base);
                let daily_from = since.checked_add(DAILY_AFTER).ok();
                if daily_from.is_none_or(|daily_from| regular < daily_from) {
                    NextSearch {
                        at: regular,
                        tier: SearchTier::Regular,
                    }
                } else {
                    daily()
                }
            }
            Sought::BetterCopy => daily(),
        }
    }

    /// Why the automatic search takes up `items`, which one search covers
    /// together, on `visit` as of `now`: scheduled when the visit is and the
    /// interval of any of them has passed, else out of turn when every one of
    /// them is owed a search at once, else `None`.
    #[must_use]
    pub fn takes_up(
        self,
        items: &[SearchedItem],
        visit: SearchTurn,
        now: Timestamp,
    ) -> Option<SearchTurn> {
        let interval_passed = || {
            items
                .iter()
                .any(|item| self.scheduled(*item, now).at <= now)
        };
        // One owed item alone takes up no wider search: it would stamp the
        // others, which would then wait out an interval they had not reached.
        let all_owed = || !items.is_empty() && items.iter().all(|item| item.owes_retry);
        if visit == SearchTurn::Scheduled && interval_passed() {
            Some(SearchTurn::Scheduled)
        } else {
            all_owed().then_some(SearchTurn::OutOfTurn)
        }
    }
}

#[cfg(test)]
mod tests;
