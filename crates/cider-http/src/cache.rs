//! Whether a cache answered a response in its origin's place.

use reqwest::header::{AGE, HeaderMap};

const CLOUDFLARE_CACHE_STATUS: &str = "cf-cache-status";
const CLOUDFLARE_HIT: &str = "HIT";
const CLOUDFLARE_ORIGIN_ANSWERS: [&str; 4] = ["MISS", "EXPIRED", "BYPASS", "DYNAMIC"];

/// Whether a cache answered a response in its origin's place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheStatus {
    /// A cache answered.
    Hit,
    /// The origin answered.
    Miss,
}

impl CacheStatus {
    /// What a response's `headers` say: Cloudflare's `cf-cache-status` when it
    /// names a hit or an origin answer, else an `Age` above zero as a hit;
    /// `None` when neither says.
    #[must_use]
    pub fn of(headers: &HeaderMap) -> Option<Self> {
        cloudflare(headers).or_else(|| aged(headers))
    }
}

fn cloudflare(headers: &HeaderMap) -> Option<CacheStatus> {
    headers
        .get(CLOUDFLARE_CACHE_STATUS)
        .and_then(|value| value.to_str().ok())
        .and_then(|status| {
            if status.eq_ignore_ascii_case(CLOUDFLARE_HIT) {
                Some(CacheStatus::Hit)
            } else if CLOUDFLARE_ORIGIN_ANSWERS
                .iter()
                .any(|origin| status.eq_ignore_ascii_case(origin))
            {
                Some(CacheStatus::Miss)
            } else {
                None
            }
        })
}

fn aged(headers: &HeaderMap) -> Option<CacheStatus> {
    headers
        .get(AGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|age| age.trim().parse::<u64>().ok())
        .filter(|seconds| 0 < *seconds)
        .map(|_seconds| CacheStatus::Hit)
}

#[cfg(test)]
mod test {
    use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

    use super::CacheStatus;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(name, value)| {
                (
                    HeaderName::from_static(name),
                    HeaderValue::from_static(value),
                )
            })
            .collect()
    }

    #[test]
    fn cloudflare_names_whether_its_cache_answered() {
        assert_eq!(
            vec![
                Some(CacheStatus::Hit),
                Some(CacheStatus::Miss),
                Some(CacheStatus::Miss),
                Some(CacheStatus::Miss),
                Some(CacheStatus::Miss),
            ],
            ["HIT", "MISS", "EXPIRED", "BYPASS", "DYNAMIC"]
                .into_iter()
                .map(|status| {
                    CacheStatus::of(&headers(&[("cf-cache-status", status), ("age", "0")]))
                })
                .collect::<Vec<_>>(),
            "a HIT is the cache's answer; MISS, EXPIRED, BYPASS and DYNAMIC are the origin's",
        );
    }

    #[test]
    fn an_age_past_zero_is_a_cache_answer_when_cloudflare_says_nothing() {
        assert_eq!(
            (
                Some(CacheStatus::Hit),
                None,
                None,
                None,
                Some(CacheStatus::Miss)
            ),
            (
                CacheStatus::of(&headers(&[("age", "120")])),
                CacheStatus::of(&headers(&[("age", "0")])),
                CacheStatus::of(&headers(&[("age", "soon")])),
                CacheStatus::of(&HeaderMap::new()),
                CacheStatus::of(&headers(&[("cf-cache-status", "miss"), ("age", "90")])),
            ),
            "an Age above zero reads as a cache answer, none or zero or an unreadable one says \
             nothing, and Cloudflare's own status wins whatever its case",
        );
    }

    #[test]
    fn an_unknown_cloudflare_status_falls_back_to_the_age() {
        assert_eq!(
            (Some(CacheStatus::Hit), None),
            (
                CacheStatus::of(&headers(&[
                    ("cf-cache-status", "REVALIDATED"),
                    ("age", "5")
                ])),
                CacheStatus::of(&headers(&[("cf-cache-status", "REVALIDATED")])),
            ),
            "a status cider does not know is read past, to the Age",
        );
    }
}
