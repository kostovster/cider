//! The `/ws` socket: who may open it, and what it is sent.
//!
//! ## Auth
//!
//! Browsers cannot set an `Authorization` header on a `WebSocket`, and a query
//! parameter would leak the key into access logs, browser history, and the
//! `Referer` header. A browser rides its `cider_session` cookie; an api key is
//! instead carried in the `Sec-WebSocket-Protocol` request header: a client
//! connects as `new WebSocket(url, ["cider.v1", "<api-key>"])`, which sends
//! `Sec-WebSocket-Protocol: cider.v1, <api-key>`. On success the server
//! negotiates ONLY the `cider.v1` marker back (the key is never echoed). A
//! handshake whose cookie and key both name no live account fails closed with
//! `401`. The key never appears in a URL.
//!
//! An open socket re-checks its credential every `CREDENTIAL_RECHECK_INTERVAL`
//! through the same lookups, and closes with `1008` (policy) once it no longer
//! admits an admin, or `1011` (internal error) when the recheck itself fails.

use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade, close_code};
use axum::http::HeaderMap;
use axum::http::header::SEC_WEBSOCKET_PROTOCOL;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use cider_common::error::CiderError;
use cider_storage::Storage;
use tokio::sync::broadcast;

use crate::auth::{self, Credential, Resolved};
use crate::state::ApiKeyVerifier;

use super::{EventHub, ServerEvent, joining_frames};

// The server negotiates this back so the handshake completes; the key, the other offered subprotocol value, is never echoed.
const WS_SUBPROTOCOL: &str = "cider.v1";

// While something downloads the queue poll pushes a frame every two seconds; rechecking per frame would cost each socket two indexed reads that often, while 30 s bounds the exposure at a fifteenth of the load.
const CREDENTIAL_RECHECK_INTERVAL: Duration = Duration::from_secs(30);

// A client sends only control frames (close, ping, pong — at most 125 payload bytes each), so anything larger ends the socket instead of being buffered.
const MAX_CLIENT_MESSAGE_BYTES: usize = 1024;

// Every client ping is answered, so without a cap a client that pings and never reads grows this buffer without bound.
// A whole event must fit, so the cap sits far above the largest queue snapshot.
const MAX_WRITE_BUFFER_BYTES: usize = 16 * 1024 * 1024;

fn extract_subprotocol_key(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(SEC_WEBSOCKET_PROTOCOL)?.to_str().ok()?;
    raw.split(',')
        .map(str::trim)
        .filter(|token| !token.is_empty() && *token != WS_SUBPROTOCOL)
        .map(str::to_owned)
        .next()
}

/// `GET /ws` — authenticate, then upgrade to a WebSocket that streams
/// [`ServerEvent`]s.
///
/// Auth runs before the upgrade on a `cider_session` cookie (browser), read
/// first, or an api key in the `Sec-WebSocket-Protocol` header (automation); a
/// cookie naming no account falls through to the key. The feed is admin data:
/// a credential naming a non-admin is `403`, none naming an account `401`, and
/// neither upgrades.
pub async fn ws_handler(
    upgrade: WebSocketUpgrade,
    State(verifier): State<ApiKeyVerifier>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    headers: HeaderMap,
) -> Response {
    let credentials = Credential::session(&headers)
        .into_iter()
        .chain(extract_subprotocol_key(&headers).map(Credential::ApiKey));
    match auth::resolve_first(&storage, &verifier, credentials).await {
        Ok(Some(Resolved {
            credential,
            principal,
        })) if principal.is_admin() => {
            let recheck = Recheck {
                credential,
                storage,
                verifier,
            };
            upgrade
                .max_frame_size(MAX_CLIENT_MESSAGE_BYTES)
                .max_message_size(MAX_CLIENT_MESSAGE_BYTES)
                .max_write_buffer_size(MAX_WRITE_BUFFER_BYTES)
                .protocols([WS_SUBPROTOCOL])
                .on_upgrade(move |socket| serve_socket(socket, hub, recheck))
        }
        Ok(Some(_)) => CiderError::Forbidden.into_response(),
        Ok(None) => CiderError::Unauthorized.into_response(),
        Err(err) => err.into_response(),
    }
}

struct Recheck {
    credential: Credential,
    storage: Storage,
    verifier: ApiKeyVerifier,
}

impl Recheck {
    // A failed lookup closes the socket too: a credential that cannot be
    // checked is not trusted to keep streaming.
    async fn close_frame(&self) -> Option<CloseFrame> {
        match auth::resolve(&self.storage, &self.verifier, &self.credential).await {
            Ok(Some(principal)) if principal.is_admin() => None,
            Ok(_) => Some(CloseFrame {
                code: close_code::POLICY,
                reason: Utf8Bytes::from_static("credential no longer valid"),
            }),
            Err(err) => {
                tracing::warn!(error = %err, "ws credential recheck failed; closing socket");
                Some(CloseFrame {
                    code: close_code::ERROR,
                    reason: Utf8Bytes::from_static("credential recheck failed"),
                })
            }
        }
    }
}

async fn serve_socket(mut socket: WebSocket, hub: EventHub, recheck: Recheck) {
    let mut receiver = hub.subscribe();
    let mut recheck_due = tokio::time::interval_at(
        tokio::time::Instant::now() + CREDENTIAL_RECHECK_INTERVAL,
        CREDENTIAL_RECHECK_INTERVAL,
    );
    recheck_due.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    if send_events(&mut socket, joining_frames(&hub))
        .await
        .is_err()
    {
        return;
    }
    loop {
        // Biased so a due recheck runs before any further frame goes out.
        let next_event = tokio::select! {
            biased;
            _ = recheck_due.tick() => {
                if let Some(frame) = recheck.close_frame().await {
                    let _ = socket.send(Message::Close(Some(frame))).await;
                    return;
                }
                // Hours may pass with no event, and a proxy closes a socket nothing is sent on
                // (nginx after 60 s by default).
                if socket.send(Message::Ping(Bytes::new())).await.is_err() {
                    return;
                }
                continue;
            }
            // A close is read like any other frame: the next read sends the
            // reply, then reports the socket ended.
            frame = socket.recv() => match frame {
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => return,
            },
            next_event = receiver.recv() => next_event,
        };
        let due = match next_event {
            Ok(event) => vec![event],
            // The client fell behind the channel's capacity and the oldest
            // events are gone. The newest queue may be among them, and no other
            // comes until the downloads change, so it is sent here; the events
            // still kept follow it.
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                tracing::debug!(skipped, "ws client lagged; sending the current state");
                joining_frames(&hub)
            }
            Err(broadcast::error::RecvError::Closed) => return,
        };
        if send_events(&mut socket, due).await.is_err() {
            return;
        }
    }
}

async fn send_events(socket: &mut WebSocket, events: Vec<ServerEvent>) -> Result<(), ()> {
    for event in events {
        send_event(socket, &event).await?;
    }
    Ok(())
}

async fn send_event(socket: &mut WebSocket, event: &ServerEvent) -> Result<(), ()> {
    let payload = match serde_json::to_string(event) {
        Ok(json) => json,
        Err(err) => {
            tracing::error!(error = %err, "failed to serialize ws event");
            return Err(());
        }
    };
    socket
        .send(Message::Text(payload.into()))
        .await
        .map_err(|_| ())
}

#[cfg(test)]
mod test {
    use axum::http::HeaderMap;
    use axum::http::header::SEC_WEBSOCKET_PROTOCOL;

    use super::extract_subprotocol_key;

    fn headers_with_protocol(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            SEC_WEBSOCKET_PROTOCOL,
            value.parse().expect("valid header value"),
        );
        headers
    }

    #[test]
    fn extracts_api_key_from_subprotocol_after_marker() {
        let headers = headers_with_protocol("cider.v1, ck_the-key");
        assert_eq!(
            Some("ck_the-key".to_owned()),
            extract_subprotocol_key(&headers)
        );
    }

    #[test]
    fn extracts_api_key_when_marker_follows_key() {
        let headers = headers_with_protocol("ck_the-key, cider.v1");
        assert_eq!(
            Some("ck_the-key".to_owned()),
            extract_subprotocol_key(&headers)
        );
    }

    #[test]
    fn marker_only_yields_no_key() {
        let headers = headers_with_protocol("cider.v1");
        assert_eq!(None, extract_subprotocol_key(&headers));
    }

    #[test]
    fn missing_header_yields_no_key() {
        assert_eq!(None, extract_subprotocol_key(&HeaderMap::new()));
    }
}
