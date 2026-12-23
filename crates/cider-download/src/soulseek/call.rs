//! The calls cider makes to slskd, and the words each one's failure is told in.

use std::collections::BTreeSet;

use cider_common::redact;
use cider_http::error::{self, HttpError};
use reqwest::{RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;

use crate::client::{CopyFault, DownloadError, WrongService};

// slskd's error body is not echoed: it describes the peer, and no peer-derived text reaches a caller.
pub(super) const PEER_SILENT: &str = "the soulseek peer did not answer the folder listing";
const ENQUEUE_ERROR_PREFIX: &str = "Error: ";
const LOGGED_FAILURE_MESSAGES: usize = 3;
// A failed enqueue's reason uses cider's own words: slskd's text can repeat
// what a peer wrote.
const FAILED_TO_ENQUEUE: &str = "failed to enqueue";
const REFUSED_OTHERWISE: &str = "refused for another reason";
const CLIENT_ERROR: &str = "a client error";
const SERVER_ERROR: &str = "a server error";
const OTHER_STATUS: &str = "an unexpected status";
const LISTING_CALL: &str = "the folder listing";
const BATCH_CALL: &str = "the batch";
const DELETE_CALL: &str = "the transfer delete";
const DOWNLOADS_CALL: &str = "the transfer listing";
const EVENTS_CALL: &str = "the event listing";
const APPLICATION_CALL: &str = "the health check";
const RECONNECT_CALL: &str = "the reconnect";
const FILE: &str = "file";
const FILES: &str = "files";

// slskd's answer to a failed call, and serde's message on one that does not
// decode, can repeat what a peer wrote (an offline peer's 404 names it), so
// they reach only the DEBUG log and the error carries the call, the status and
// cider's own words.
#[derive(Debug, Clone, Copy)]
pub(super) enum SlskdCall {
    Listing,
    Batch { files: usize },
    TransferDelete,
    Downloads,
    Events,
    Application,
    Reconnect,
}

impl SlskdCall {
    pub(super) async fn answer<T>(self, request: RequestBuilder) -> Result<T, DownloadError>
    where
        T: DeserializeOwned,
    {
        let response = error::send_ok(request)
            .await
            .map_err(|err| self.status_error(err))?;
        let body = error::read_body_capped(response)
            .await
            .map_err(DownloadError::of_http)?;
        self.decode(&body)
    }

    pub(super) fn status_error(self, err: HttpError) -> DownloadError {
        match err {
            HttpError::Upstream { status, body, .. } => {
                tracing::debug!(
                    call = ?self,
                    %status,
                    answer = %redact::log_excerpt(&body),
                    "slskd did not take a Soulseek call"
                );
                self.status_failure(status)
            }
            other => DownloadError::of_http(other),
        }
    }

    fn status_failure(self, status: StatusCode) -> DownloadError {
        let reason = || {
            self.reason(&format!(
                "slskd answered {} with {} ({status})",
                self.noun(),
                status_class(status)
            ))
        };
        match status {
            // slskd answers a listing of a peer it could not reach with a 5xx,
            // so that is the peer's failure, not slskd's.
            _ if matches!(self, Self::Listing) && status.is_server_error() => {
                DownloadError::CopyRefused {
                    reason: PEER_SILENT.to_owned(),
                    fault: CopyFault::Peer,
                }
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                DownloadError::AuthFailed { reason: reason() }
            }
            // Every slskd has the health check's page.
            StatusCode::NOT_FOUND if matches!(self, Self::Application) => WrongService.into(),
            _ if status.is_client_error() => DownloadError::Rejected { reason: reason() },
            // The body field carries cider's words, never slskd's answer.
            _ => DownloadError::Unreachable {
                source: HttpError::Upstream {
                    status,
                    body: reason(),
                    retry_after: None,
                    challenged: false,
                },
            },
        }
    }

    pub(super) fn decode<T>(self, body: &[u8]) -> Result<T, DownloadError>
    where
        T: DeserializeOwned,
    {
        serde_json::from_slice(body).map_err(|err| {
            tracing::debug!(
                call = ?self,
                error = %redact::log_excerpt(&err.to_string()),
                "slskd's answer to a Soulseek call did not decode"
            );
            DownloadError::Other {
                source: self.undecodable(err.line(), err.column()).into(),
            }
        })
    }

    const fn noun(self) -> &'static str {
        match self {
            Self::Listing => LISTING_CALL,
            Self::Batch { .. } => BATCH_CALL,
            Self::TransferDelete => DELETE_CALL,
            Self::Downloads => DOWNLOADS_CALL,
            Self::Events => EVENTS_CALL,
            Self::Application => APPLICATION_CALL,
            Self::Reconnect => RECONNECT_CALL,
        }
    }

    fn undecodable(self, line: usize, column: usize) -> String {
        match self {
            // slskd took the batch, and its transfers stay queued: their ids
            // are in the answer that did not decode.
            Self::Batch { .. } => format!(
                "slskd took {BATCH_CALL} but its answer did not decode (line {line}, column {column})"
            ),
            Self::Listing
            | Self::TransferDelete
            | Self::Downloads
            | Self::Events
            | Self::Application
            | Self::Reconnect => format!(
                "slskd's answer to {} did not decode (line {line}, column {column})",
                self.noun()
            ),
        }
    }

    fn reason(self, failure: &str) -> String {
        match self {
            Self::Batch { files } => format!("none of {} queued: {failure}", counted_files(files)),
            Self::Listing
            | Self::TransferDelete
            | Self::Downloads
            | Self::Events
            | Self::Application
            | Self::Reconnect => failure.to_owned(),
        }
    }
}

// A timeout on an established connection is slskd still waiting on the peer, so it is the peer's failure, not slskd's; a refused connection or a connect timeout is slskd itself.
pub(super) fn map_listing_send_error(err: reqwest::Error) -> DownloadError {
    // The connect phase is bounded by the client's connect timeout, far inside `LISTING_TIMEOUT`, so the request timeout can only fire once connected.
    if err.is_timeout() && !err.is_connect() {
        tracing::debug!("slskd's folder listing timed out on an established connection");
        DownloadError::CopyRefused {
            reason: PEER_SILENT.to_owned(),
            fault: CopyFault::Peer,
        }
    } else {
        DownloadError::of_http(HttpError::from(err))
    }
}

// Counted by kind in a fixed vocabulary: slskd's messages can repeat text a
// peer chose, so they reach only the DEBUG log, never the reason a grab stores
// and shows.
pub(super) fn not_queued(refused: &[&str], files: usize) -> DownloadError {
    let messages: BTreeSet<String> = refused
        .iter()
        .map(|message| redact::log_excerpt(message))
        .collect();
    tracing::debug!(
        messages = ?messages.iter().take(LOGGED_FAILURE_MESSAGES).collect::<Vec<_>>(),
        "slskd did not queue some files of a Soulseek folder"
    );
    let (errors, others): (Vec<&&str>, Vec<&&str>) = refused
        .iter()
        .partition(|message| message.starts_with(ENQUEUE_ERROR_PREFIX));
    let kinds: Vec<String> = [
        (errors.len(), FAILED_TO_ENQUEUE),
        (others.len(), REFUSED_OTHERWISE),
    ]
    .into_iter()
    .filter(|(count, _kind)| 0 < *count)
    .map(|(count, kind)| format!("{count} {kind}"))
    .collect();
    DownloadError::CopyRefused {
        fault: CopyFault::Peer,
        reason: format!(
            "none of {} queued: slskd refused {} ({})",
            counted_files(files),
            refused.len(),
            kinds.join(", ")
        ),
    }
}

fn status_class(status: StatusCode) -> &'static str {
    if status.is_client_error() {
        CLIENT_ERROR
    } else if status.is_server_error() {
        SERVER_ERROR
    } else {
        OTHER_STATUS
    }
}

fn counted_files(count: usize) -> String {
    format!("{count} {}", if count == 1 { FILE } else { FILES })
}
