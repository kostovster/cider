use std::time::Duration;

const MIN_SECS: u32 = 1;
const MAX_SECS: u32 = 25;

/// An indexer's own request timeout: whole seconds in `1..=25`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IndexerTimeout(u32);

impl IndexerTimeout {
    /// The longest timeout an indexer may have.
    pub const MAX: Self = Self(MAX_SECS);

    /// # Errors
    /// [`IndexerTimeoutError`] for a value outside `1..=25`.
    pub const fn new(secs: u32) -> Result<Self, IndexerTimeoutError> {
        if secs < MIN_SECS {
            Err(IndexerTimeoutError::TooShort)
        } else if MAX_SECS < secs {
            Err(IndexerTimeoutError::TooLong(secs))
        } else {
            Ok(Self(secs))
        }
    }

    #[must_use]
    pub const fn secs(self) -> u32 {
        self.0
    }

    #[must_use]
    pub fn duration(self) -> Duration {
        Duration::from_secs(u64::from(self.0))
    }
}

/// Why a number of seconds is no [`IndexerTimeout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum IndexerTimeoutError {
    /// Zero seconds.
    #[error("timeout_secs must be at least 1 second")]
    TooShort,
    /// More than [`IndexerTimeout::MAX`].
    #[error("timeout_secs must be at most {MAX_SECS} seconds; got {0}")]
    TooLong(u32),
}

#[cfg(test)]
mod test {
    use std::time::Duration;

    use super::{IndexerTimeout, IndexerTimeoutError};

    #[test]
    fn a_timeout_is_one_to_twenty_five_whole_seconds() {
        assert_eq!(
            (
                Ok(1),
                Ok(25),
                Err(IndexerTimeoutError::TooShort),
                Err(IndexerTimeoutError::TooLong(26)),
            ),
            (
                IndexerTimeout::new(1).map(IndexerTimeout::secs),
                IndexerTimeout::new(25).map(IndexerTimeout::secs),
                IndexerTimeout::new(0).map(IndexerTimeout::secs),
                IndexerTimeout::new(26).map(IndexerTimeout::secs),
            ),
        );
    }

    #[test]
    fn a_refused_timeout_reads_as_the_api_s_400_texts() {
        assert_eq!(
            [
                "timeout_secs must be at least 1 second",
                "timeout_secs must be at most 25 seconds; got 26",
            ],
            [
                IndexerTimeoutError::TooShort.to_string(),
                IndexerTimeoutError::TooLong(26).to_string(),
            ],
        );
    }

    #[test]
    fn the_longest_timeout_is_twenty_five_seconds() {
        assert_eq!(
            (25, Duration::from_secs(25)),
            (IndexerTimeout::MAX.secs(), IndexerTimeout::MAX.duration()),
        );
    }
}
