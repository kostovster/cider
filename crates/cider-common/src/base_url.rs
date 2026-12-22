use thiserror::Error;
use url::{ParseError, Url};

const HTTP_SCHEMES: [&str; 2] = ["http", "https"];

/// An `http` or `https` URL that request paths are appended to, keeping its
/// own path (a reverse proxy's sub-path).
#[derive(Clone, Debug)]
pub struct BaseUrl(Url);

impl BaseUrl {
    /// `url` as a base URL.
    ///
    /// # Errors
    /// [`NotHttp`] naming the scheme when it is neither `http` nor `https`.
    pub fn new(url: Url) -> Result<Self, NotHttp> {
        if HTTP_SCHEMES.contains(&url.scheme()) {
            Ok(Self(url))
        } else {
            Err(NotHttp {
                scheme: url.scheme().to_owned(),
            })
        }
    }

    /// `raw` parsed as a base URL.
    ///
    /// # Errors
    /// [`BaseUrlError::Parse`] when `raw` is no URL, [`BaseUrlError::NotHttp`]
    /// when its scheme is neither `http` nor `https`.
    pub fn parse(raw: &str) -> Result<Self, BaseUrlError> {
        Url::parse(raw)
            .map_err(BaseUrlError::Parse)
            .and_then(|url| Self::new(url).map_err(BaseUrlError::from))
    }

    /// The base with each of `segments` appended as one encoded path segment,
    /// never leaving an empty segment between the base's path and them.
    pub fn endpoint(&self, segments: &[&str]) -> Url {
        let mut url = self.0.clone();
        {
            let Ok(mut path) = url.path_segments_mut() else {
                unreachable!("invariant: an http(s) url is always a base");
            };
            path.pop_if_empty().extend(segments);
        }
        url
    }

    /// Whether both lead to one service, however each is written: the path's
    /// trailing slashes, the host's case and a written default port aside. Two
    /// names of one machine are two addresses.
    pub fn is_same_address(&self, other: &Self) -> bool {
        let parts = |base: &Self| {
            let url = &base.0;
            (
                url.scheme().to_owned(),
                url.host_str()
                    .map(|host| host.trim_end_matches('.').to_owned()),
                url.port_or_known_default(),
                url.path().trim_end_matches('/').to_owned(),
                url.query().map(str::to_owned),
            )
        };
        parts(self) == parts(other)
    }

    /// The base URL as written.
    pub const fn as_url(&self) -> &Url {
        &self.0
    }

    pub fn host(&self) -> &str {
        let Some(host) = self.0.host_str() else {
            unreachable!("invariant: an http(s) url always has a host");
        };
        host
    }
}

/// A URL whose scheme is neither `http` nor `https`.
#[derive(Debug, Error)]
#[error("unsupported URL scheme `{scheme}`")]
pub struct NotHttp {
    scheme: String,
}

impl NotHttp {
    pub fn scheme(&self) -> &str {
        &self.scheme
    }
}

/// Why a string is no [`BaseUrl`].
#[derive(Debug, Error)]
pub enum BaseUrlError {
    /// The string does not parse as a URL.
    #[error("{0}")]
    Parse(#[source] ParseError),
    #[error(transparent)]
    NotHttp(#[from] NotHttp),
}

#[cfg(test)]
mod test {
    use std::error::Error as _;

    use url::Url;

    use super::{BaseUrl, BaseUrlError};

    #[test]
    fn endpoint_appends_segments_to_a_base_with_or_without_a_path() -> Result<(), BaseUrlError> {
        let cases = [
            ("http://h:1", "http://h:1/a/b"),
            ("http://h:1/", "http://h:1/a/b"),
            ("http://h/plex", "http://h/plex/a/b"),
            ("http://h/plex/", "http://h/plex/a/b"),
        ];
        for (base, expected) in cases {
            assert_eq!(
                expected,
                BaseUrl::parse(base)?.endpoint(&["a", "b"]).as_str(),
                "base {base}"
            );
        }
        Ok(())
    }

    #[test]
    fn endpoint_encodes_a_slash_space_or_percent_into_one_segment() -> Result<(), BaseUrlError> {
        assert_eq!(
            "https://h/api/a%2Fb%20c%25d",
            BaseUrl::parse("https://h/api")?
                .endpoint(&["a/b c%d"])
                .as_str()
        );
        Ok(())
    }

    #[test]
    fn endpoint_keeps_the_base_query() -> Result<(), BaseUrlError> {
        assert_eq!(
            "http://h/x/a?k=v",
            BaseUrl::parse("http://h/x/?k=v")?.endpoint(&["a"]).as_str()
        );
        Ok(())
    }

    #[test]
    fn new_refuses_a_scheme_other_than_http_naming_it() -> Result<(), url::ParseError> {
        for (url, scheme) in [
            ("ftp://h/files", "ftp"),
            ("mailto:jellyfin@example.com", "mailto"),
        ] {
            let refused = BaseUrl::new(Url::parse(url)?).err();
            assert_eq!(
                Some(scheme),
                refused.as_ref().map(super::NotHttp::scheme),
                "{url} is refused as not http, naming {scheme}: {refused:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn parse_refuses_a_malformed_string_with_its_parse_error_as_source() {
        let refused = BaseUrl::parse("not a url").err();
        let source = refused
            .as_ref()
            .and_then(|err| err.source())
            .map(ToString::to_string);
        assert!(
            matches!(&refused, Some(BaseUrlError::Parse(_)))
                && source == Some(url::ParseError::RelativeUrlWithoutBase.to_string()),
            "a malformed string is a Parse error whose source is the ParseError: {refused:?}"
        );
    }

    #[test]
    fn one_address_is_told_however_it_is_written() -> Result<(), BaseUrlError> {
        for (a, b, same) in [
            ("http://h:5030", "http://h:5030", true),
            ("http://h:5030", "http://h:5030/", true),
            ("http://h/slskd", "http://h/slskd//", true),
            ("http://SLSKD.lan:5030", "HTTP://slskd.LAN:5030/", true),
            ("http://slskd.lan.:5030", "http://slskd.lan:5030", true),
            ("http://h", "http://h:80/", true),
            ("https://h:443/", "https://h", true),
            ("http://h:5030", "http://h:5031", false),
            ("http://h", "https://h", false),
            ("http://h:443", "https://h:443", false),
            ("http://h/a", "http://h/b", false),
            ("http://h/a", "http://h/A", false),
            ("http://localhost:5030", "http://127.0.0.1:5030", false),
        ] {
            let (left, right) = (BaseUrl::parse(a)?, BaseUrl::parse(b)?);
            assert_eq!(
                (same, same),
                (left.is_same_address(&right), right.is_same_address(&left)),
                "{a} and {b}"
            );
        }
        Ok(())
    }

    #[test]
    fn host_answers_the_host() -> Result<(), BaseUrlError> {
        assert_eq!(
            "media.lan",
            BaseUrl::parse("https://media.lan:8096/jf")?.host()
        );
        Ok(())
    }
}
