const HEALTHY: &str = "healthy";
const UNHEALTHY: &str = "unhealthy";

/// A connection's health verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Health {
    /// The connection answered as it should.
    Healthy,
    /// The connection was reached but failed.
    Unhealthy,
}

impl Health {
    const ALL: [Self; 2] = [Self::Healthy, Self::Unhealthy];

    /// The stored and wire string for this verdict.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => HEALTHY,
            Self::Unhealthy => UNHEALTHY,
        }
    }

    /// The verdict `value` names exactly, or [`None`] for any other string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|health| health.as_str() == value)
    }
}

#[cfg(test)]
mod test {
    use super::Health;

    #[test]
    fn each_verdict_parses_back_from_its_string() {
        assert_eq!(
            vec![
                ("healthy", Some(Health::Healthy)),
                ("unhealthy", Some(Health::Unhealthy)),
            ],
            [Health::Healthy, Health::Unhealthy]
                .into_iter()
                .map(|health| (health.as_str(), Health::parse(health.as_str())))
                .collect::<Vec<_>>(),
            "each verdict parses back from the string it stores",
        );
    }

    #[test]
    fn a_string_naming_no_verdict_exactly_parses_to_none() {
        assert_eq!(
            vec![None, None, None, None],
            ["Healthy", "rate_limited", "unsupported", ""]
                .into_iter()
                .map(Health::parse)
                .collect::<Vec<_>>(),
            "only the exact stored strings name a verdict",
        );
    }
}
