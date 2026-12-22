//! Where a download client answers, and the operator's sentences for its failures.

use cider_common::egress::AddressClass;
use cider_common::redact::redact_url_for_display;
use cider_core::DownloadClientKind;
use cider_http::Error as HttpError;
use url::{Position, Url};

use crate::client::{DownloadError, WrongService};

// Said only after a failure, and as a possibility: with a shared network the
// address is right.
const DOCKER_HINT: &str = " If cider runs in Docker, use the server's network address.";

/// The program expected at a download client's address, and that address: its
/// host and port, never the rest of its URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientEndpoint {
    kind: DownloadClientKind,
    address: String,
    loopback: bool,
}

impl ClientEndpoint {
    /// The endpoint of a `kind` client at `url`.
    #[must_use]
    pub fn new(kind: DownloadClientKind, url: &Url) -> Self {
        Self {
            kind,
            address: url[Position::BeforeHost..Position::AfterPort].to_owned(),
            loopback: url.host().and_then(|host| AddressClass::of_host(&host))
                == Some(AddressClass::Loopback),
        }
    }

    /// The endpoint of a `kind` client at a stored address, whether or not it
    /// reads as a URL.
    #[must_use]
    pub fn stored(kind: DownloadClientKind, url: &str) -> Self {
        Url::parse(url).map_or_else(
            |_err| Self {
                kind,
                address: redact_url_for_display(url),
                loopback: false,
            },
            |url| Self::new(kind, &url),
        )
    }

    /// Why the client there failed, in the operator's words.
    #[must_use]
    pub fn failure(&self, err: &DownloadError) -> String {
        match err {
            silence if silence.is_silence() => self.no_answer(),
            DownloadError::Unreachable {
                source: HttpError::Upstream { status, .. },
            } if status.is_server_error() => {
                format!(
                    "{} answered with an error ({}).",
                    self.address,
                    status.as_u16()
                )
            }
            DownloadError::Unreachable {
                source: HttpError::EgressRefused(refused),
            } => redact_url_for_display(&refused.to_string()),
            DownloadError::AuthFailed { reason } => redact_url_for_display(reason),
            DownloadError::Other { source } if source.is::<WrongService>() => {
                format!(
                    "{} answers, but it is not {}.{}",
                    self.address,
                    self.kind.product_name(),
                    self.hint()
                )
            }
            other => redact_url_for_display(&other.to_string()),
        }
    }

    /// The sentence for a client there that gave no answer.
    #[must_use]
    pub fn no_answer(&self) -> String {
        format!(
            "No answer from {}. Is {} running there?{}",
            self.address,
            self.kind.product_name(),
            self.hint()
        )
    }

    const fn hint(&self) -> &'static str {
        if self.loopback { DOCKER_HINT } else { "" }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used)]

    use cider_core::DownloadClientKind;
    use cider_http::Error as HttpError;

    use super::ClientEndpoint;
    use crate::client::{DownloadError, WrongService};

    fn upstream(status: u16) -> DownloadError {
        DownloadError::Unreachable {
            source: HttpError::Upstream {
                status: status.try_into().expect("an HTTP status"),
                body: String::new(),
                retry_after: None,
                challenged: false,
            },
        }
    }

    #[test]
    fn a_failed_client_is_named_by_its_address_and_program_in_one_sentence() {
        const HOME: &str = "http://admin:secret@192.168.1.20:8080/base?apikey=k";
        let refused = |reason: &str| DownloadError::AuthFailed {
            reason: reason.to_owned(),
        };
        let connect = || DownloadError::Unreachable {
            source: HttpError::Connect("tcp connect error".to_owned()),
        };
        for (kind, url, err, expected) in [
            (
                DownloadClientKind::Qbittorrent,
                HOME,
                connect(),
                "No answer from 192.168.1.20:8080. Is qBittorrent running there?",
            ),
            (
                DownloadClientKind::Soulseek,
                "https://slskd.example/",
                DownloadError::Unreachable {
                    source: HttpError::Timeout,
                },
                "No answer from slskd.example. Is slskd running there?",
            ),
            (
                DownloadClientKind::Nzbget,
                HOME,
                DownloadError::NoAnswer {
                    endpoint: ClientEndpoint::stored(DownloadClientKind::Nzbget, HOME),
                    source: None,
                },
                "No answer from 192.168.1.20:8080. Is NZBGet running there?",
            ),
            (
                DownloadClientKind::Sabnzbd,
                "http://localhost:8080",
                connect(),
                "No answer from localhost:8080. Is SABnzbd running there? If cider runs in \
                 Docker, use the server's network address.",
            ),
            (
                DownloadClientKind::Nzbget,
                "http://[::1]:6789",
                WrongService.into(),
                "[::1]:6789 answers, but it is not NZBGet. If cider runs in Docker, use the \
                 server's network address.",
            ),
            (
                DownloadClientKind::Qbittorrent,
                HOME,
                WrongService.into(),
                "192.168.1.20:8080 answers, but it is not qBittorrent.",
            ),
            (
                DownloadClientKind::Qbittorrent,
                "http://127.0.0.1:8080",
                upstream(502),
                "127.0.0.1:8080 answered with an error (502).",
            ),
            (
                DownloadClientKind::Nzbget,
                HOME,
                refused("NZBGet rejected the username or password."),
                "NZBGet rejected the username or password.",
            ),
            (
                DownloadClientKind::Qbittorrent,
                HOME,
                DownloadError::Rejected {
                    reason: "too old".to_owned(),
                },
                "download client rejected request: too old",
            ),
        ] {
            assert_eq!(
                expected,
                ClientEndpoint::stored(kind, url).failure(&err),
                "{kind:?} at {url} says what {err:?} means to the operator"
            );
        }
    }
}
