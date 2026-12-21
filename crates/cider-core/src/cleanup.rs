// The quorum never falls below what the retired `required_watchers` column
// defaulted to, two (or every account, with fewer): loosening an irreversible
// deletion guard without the operator asking is the one direction it must not move.
const RETIRED_DEFAULT_QUORUM: u64 = 2;

const RULE_AT_LEAST_HALF: &str = "half";
const RULE_ANY_TWO: &str = "any_two";

/// How many of the ticked accounts must have watched an item before cleanup
/// deletes it, as the operator chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchQuorumRule {
    /// Half of them rounded up, never fewer than two unless only one is ticked.
    AtLeastHalf,
    /// Any two of them, or the one when only one is ticked.
    AnyTwo,
}

impl WatchQuorumRule {
    const ALL: [Self; 2] = [Self::AtLeastHalf, Self::AnyTwo];

    /// The string stored in `cleanup_settings.watch_quorum_rule`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AtLeastHalf => RULE_AT_LEAST_HALF,
            Self::AnyTwo => RULE_ANY_TWO,
        }
    }

    /// The rule `value` names exactly, or [`None`] for any other string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|rule| rule.as_str() == value)
    }

    /// How many of `included` ticked accounts must have watched an item; at
    /// least one.
    #[must_use]
    pub fn quorum(self, included: usize) -> u64 {
        let Ok(included) = u64::try_from(included) else {
            unreachable!("invariant: a usize fits in a u64 on every target cider builds for");
        };
        let floor = included.min(RETIRED_DEFAULT_QUORUM);
        match self {
            Self::AtLeastHalf => included.div_ceil(2).max(floor),
            Self::AnyTwo => floor,
        }
        .max(1)
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use super::WatchQuorumRule;

    #[test]
    fn at_least_half_never_falls_below_the_retired_stored_default() {
        assert_eq!(
            vec![1, 1, 2, 2, 2, 3, 3, 4],
            (0..8)
                .map(|accounts| WatchQuorumRule::AtLeastHalf.quorum(accounts))
                .collect::<Vec<_>>(),
            "0..=7 accounts map to max(ceil(n/2), min(n, 2))",
        );
        for accounts in 0..64_usize {
            let stored_default = u64::try_from(accounts.min(2)).expect("fits");
            assert!(
                stored_default <= WatchQuorumRule::AtLeastHalf.quorum(accounts),
                "{accounts} accounts derived a looser quorum than the stored default",
            );
        }
    }

    #[test]
    fn any_two_is_two_of_any_number_of_accounts_and_the_one_of_one() {
        assert_eq!(
            vec![1, 1, 2, 2, 2, 2, 2, 2],
            (0..8)
                .map(|accounts| WatchQuorumRule::AnyTwo.quorum(accounts))
                .collect::<Vec<_>>(),
            "0..=7 accounts map to max(min(n, 2), 1)",
        );
    }

    #[test]
    fn any_two_never_rises_above_at_least_half_nor_falls_below_the_retired_floor() {
        for accounts in 0..64_usize {
            let floor = u64::try_from(accounts.min(2)).expect("fits");
            let any_two = WatchQuorumRule::AnyTwo.quorum(accounts);
            assert!(
                floor <= any_two && any_two <= WatchQuorumRule::AtLeastHalf.quorum(accounts),
                "{accounts} accounts: any two ({any_two}) must lie between min(n, 2) and at \
                 least half",
            );
        }
    }

    #[test]
    fn each_rule_parses_back_from_its_string_and_no_other_string_names_one() {
        assert_eq!(
            vec![
                ("half", Some(WatchQuorumRule::AtLeastHalf)),
                ("any_two", Some(WatchQuorumRule::AnyTwo)),
            ],
            [WatchQuorumRule::AtLeastHalf, WatchQuorumRule::AnyTwo]
                .into_iter()
                .map(|rule| (rule.as_str(), WatchQuorumRule::parse(rule.as_str())))
                .collect::<Vec<_>>(),
            "each rule parses back from the string it stores",
        );
        assert_eq!(
            vec![None, None, None],
            ["Half", "three", ""]
                .into_iter()
                .map(WatchQuorumRule::parse)
                .collect::<Vec<_>>(),
            "only the exact stored strings name a rule",
        );
    }
}
