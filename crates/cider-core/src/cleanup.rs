// The quorum never falls below what the retired `required_watchers` column
// defaulted to, two (or every account, with fewer): loosening an irreversible
// deletion guard without the operator asking is the one direction it must not move.
const RETIRED_DEFAULT_QUORUM: u64 = 2;

/// How many of `included` ticked accounts must have watched an item before
/// cleanup deletes it: half of them rounded up, never fewer than two unless
/// only one is ticked, and at least one.
#[must_use]
pub fn watch_quorum(included: usize) -> u64 {
    let Ok(included) = u64::try_from(included) else {
        unreachable!("invariant: a usize fits in a u64 on every target cider builds for");
    };
    included
        .div_ceil(2)
        .max(included.min(RETIRED_DEFAULT_QUORUM))
        .max(1)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use super::watch_quorum;

    #[test]
    fn watch_quorum_never_falls_below_the_retired_stored_default() {
        assert_eq!(
            vec![1, 1, 2, 2, 2, 3, 3, 4],
            (0..8).map(watch_quorum).collect::<Vec<_>>(),
            "0..=7 accounts map to max(ceil(n/2), min(n, 2))",
        );
        for accounts in 0..64_usize {
            let stored_default = u64::try_from(accounts.min(2)).expect("fits");
            assert!(
                stored_default <= watch_quorum(accounts),
                "{accounts} accounts derived a looser quorum than the stored default",
            );
        }
    }
}
