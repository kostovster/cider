//! Reads a release's link, tells whose it is and fetches the `.torrent` or
//! `.nzb` it names.

use std::fmt;

use bytes::Bytes;
use cider_common::settings_validation::EgressPolicy;
use cider_common::slsk::{self, SlskAddress};
use cider_core::ReleaseProtocol;
use cider_download::nzb::{Nzb, Unreadable};
use cider_download::{CopyFault, DownloadError, ReleaseUrl};
use cider_http::client::RedirectPolicy;
use cider_http::egress::EgressGuard;
use cider_http::error::{HttpError, read_body_capped};
use cider_indexers::{Grabbable, Session};
use cider_storage::{IndexerRecord, Storage};

use crate::adapters;
use crate::error::SearchServiceError;

const MAGNET_PREFIX: &str = "magnet:";

// The magnet-URI parameter naming the content by its exact topic, such as `urn:btih:<info-hash>`.
const MAGNET_EXACT_TOPIC: &str = "xt";
const LOCATION_HEADER: &str = "location";

// The egress-guard label a refused `.torrent` download URL is reported under, in the wording the indexer and download-client guards use for their URLs.
const RELEASE_URL_LABEL: &str = "release download url";
const TORRENT_SCHEMES: [&str; 2] = ["http", "https"];
const HTTP_NOT_FOUND: u16 = 404;
const HTTP_GONE: u16 = 410;
const INVALID_PAYLOAD_PREVIEW_LEN: usize = 48;

/// Parse a release URL string into a [`ReleaseUrl`] — the single scheme check
/// every grab path delegates to.
///
/// A `magnet:` URI is a
/// magnet; an `http`/`https` URL is a [`ReleaseUrl::TorrentFile`]; an
/// `slsk://<peer>/<dir>` URI is a peer-addressed folder.
/// Any other scheme (`ftp:`, `file:`, …) is rejected.
pub fn parse_release_url(raw: &str) -> Result<ReleaseUrl, SearchServiceError> {
    if raw.starts_with(MAGNET_PREFIX) {
        return Ok(ReleaseUrl::Magnet(raw.to_owned()));
    }
    if raw.starts_with(slsk::SCHEME) {
        return parse_peer_folder(raw);
    }
    // A link can carry the indexer's key in its path or query, so a refusal
    // names what is wrong with it, never the link itself.
    let url = url::Url::parse(raw).map_err(SearchServiceError::ParseReleaseUrl)?;
    if !TORRENT_SCHEMES.contains(&url.scheme()) {
        return Err(SearchServiceError::Invalid(format!(
            "release URL scheme `{}` is not a magnet: URI, an http(s) .torrent or .nzb URL, or an slsk:// peer-folder URI",
            url.scheme()
        )));
    }
    Ok(ReleaseUrl::TorrentFile { url, content: None })
}

// Parsed by hand rather than through [`url::Url`]: a Soulseek username is case-sensitive and the directory is a verbatim (often Windows, backslashed) path, both of which `url`'s host / opaque-path normalisation would corrupt.
// `remote_dir` is an opaque slskd argument, never a local filesystem path; `..`, drive letters, and UNC prefixes pass through by design.
fn parse_peer_folder(raw: &str) -> Result<ReleaseUrl, SearchServiceError> {
    SlskAddress::parse(raw)
        .filter(SlskAddress::is_well_formed)
        .map(|SlskAddress { peer, path }| ReleaseUrl::PeerFolder {
            peer,
            remote_dir: path,
        })
        .ok_or_else(|| {
            SearchServiceError::Invalid(
                "release URL is not a valid slsk:// peer-folder URI (expected slsk://<peer>/<dir>)"
                    .to_owned(),
            )
        })
}

/// Tell an `.nzb` release from a `.torrent` one by the indexer that serves it.
///
/// An `http(s)` release link ([`ReleaseUrl::TorrentFile`] with no bytes)
/// becomes a [`ReleaseUrl::NzbFile`] when the enabled indexer it belongs to is
/// a Usenet kind; every other release is returned as it came, and a `magnet:`
/// URI stays a magnet whatever its indexer's kind. The indexer is the enabled one named `label`, else, with no
/// label, the one whose configured host is the link's host; a link no enabled
/// indexer owns stays a `.torrent`.
///
/// # Errors
/// [`SearchServiceError::Storage`] when the indexers cannot be read, or
/// [`SearchServiceError::Invalid`] when, with no label, more than one enabled
/// indexer shares the link's host.
pub async fn classify_release_for_indexer(
    storage: &Storage,
    label: Option<&str>,
    release: ReleaseUrl,
) -> Result<ReleaseUrl, SearchServiceError> {
    let ReleaseUrl::TorrentFile { url, content: None } = release else {
        return Ok(release);
    };
    let serves_usenet = matching_indexer(storage, label, &url)
        .await?
        .is_some_and(|record| matches!(record.kind.protocol(), ReleaseProtocol::Usenet));
    Ok(if serves_usenet {
        ReleaseUrl::NzbFile { url, content: None }
    } else {
        ReleaseUrl::TorrentFile { url, content: None }
    })
}

/// Materialise inline `.torrent` or `.nzb` content before enqueue, routing a
/// `.torrent` fetch through a cookie-authenticated tracker adapter when the
/// release came from one.
///
/// A `.torrent` or `.nzb` URL with no pre-fetched bytes is fetched and
/// returned with its bytes inlined, except that a `.torrent` URL fetched
/// cookie-blind and answered by a redirect to a `magnet:` URI carrying an
/// exact-topic (`xt`) parameter returns that magnet, which is never dialled.
/// Magnets, peer folders and already-populated content pass through
/// untouched, short-circuiting before any storage lookup.
///
/// The URL's host — every address a hostname resolves to — is checked against
/// the operator's egress `policy` before it is dialled: a refused host is never
/// fetched. Any other redirect off the URL's origin is never followed. A body
/// that is not the file is refused; a newznab error reply is reported with the
/// indexer's own code and description.
///
/// # Errors
/// [`SearchServiceError::ReleaseEgressBlocked`] when `policy` refuses the URL's
/// host, [`SearchServiceError::Fetch`] when the host does not resolve or the
/// file cannot be fetched or is not the file it should be,
/// [`SearchServiceError::Download`] when an NZB breaks after its `<nzb>` root,
/// [`SearchServiceError::Storage`] on a persistence failure resolving the
/// indexer / session, or [`SearchServiceError::Invalid`],
/// [`SearchServiceError::ParseIndexerUrl`] or [`SearchServiceError::IndexerBuild`]
/// when a matched indexer record is misconfigured.
pub async fn resolve_release_content_for_indexer(
    storage: &Storage,
    label: Option<&str>,
    release: ReleaseUrl,
    now_unix: i64,
    policy: &EgressPolicy,
) -> Result<ReleaseUrl, SearchServiceError> {
    match release {
        ReleaseUrl::TorrentFile { url, content: None } => {
            let tracker = grabbable_for_release(storage, label, &url, policy).await?;
            let served = fetch_torrent(tracker.as_ref(), &url, policy).await?;
            if let Some(resolved) = &tracker {
                persist_refreshed_session(storage, resolved, now_unix).await;
            }
            Ok(served.into_release(url))
        }
        ReleaseUrl::NzbFile { url, content: None } => {
            let bytes = fetch_nzb_bytes(&url, policy).await?;
            Ok(ReleaseUrl::NzbFile {
                url,
                content: Some(bytes),
            })
        }
        resolved @ (ReleaseUrl::Magnet(_)
        | ReleaseUrl::TorrentFile {
            content: Some(_), ..
        }
        | ReleaseUrl::NzbFile {
            content: Some(_), ..
        }
        | ReleaseUrl::PeerFolder { .. }) => Ok(resolved),
    }
}

// The one place every `.torrent` fetch passes, so the operator's egress `policy` is enforced once for all of them.
pub async fn fetch_torrent(
    tracker: Option<&ResolvedGrabbable>,
    url: &url::Url,
    policy: &EgressPolicy,
) -> Result<Served, SearchServiceError> {
    if let Some(reason) = release_url_block_reason(url, policy) {
        return Err(SearchServiceError::ReleaseEgressBlocked(reason));
    }
    match tracker {
        Some(resolved) => resolved
            .grabbable
            .grab(url)
            .await
            .map(Served::File)
            .map_err(|err| match err {
                cider_indexers::IndexerError::Unreachable {
                    source: HttpError::EgressRefused(refused),
                } => SearchServiceError::ReleaseEgressBlocked(refused.reason().to_owned()),
                cider_indexers::IndexerError::Unreachable { ref source }
                    if source
                        .status()
                        .is_some_and(|status| names_a_gone_release(status.as_u16())) =>
                {
                    SearchServiceError::ReleaseGone(redact_indexer_error(&err, url))
                }
                other => SearchServiceError::Fetch(redact_indexer_error(&other, url)),
            }),
        None => {
            fetch_release_file::<Served>(
                url,
                EgressGuard::for_policy(policy.clone(), RELEASE_URL_LABEL),
            )
            .await
        }
    }
}

pub async fn fetch_nzb_bytes(
    url: &url::Url,
    policy: &EgressPolicy,
) -> Result<Bytes, SearchServiceError> {
    match release_url_block_reason(url, policy) {
        Some(reason) => Err(SearchServiceError::ReleaseEgressBlocked(reason)),
        None => {
            fetch_release_file::<Bytes>(
                url,
                EgressGuard::for_policy(policy.clone(), RELEASE_URL_LABEL),
            )
            .await
        }
    }
}

// Enough to judge what a picker may offer; a fetch also judges what the host resolves to ([`fetch_torrent`]).
pub fn release_url_block_reason(url: &url::Url, policy: &EgressPolicy) -> Option<String> {
    policy.block_reason(url.as_str(), RELEASE_URL_LABEL)
}

// The serialized session that was loaded from storage (or `None` when none was provisioned), so a post-grab refresh can be detected and persisted.
pub struct ResolvedGrabbable {
    grabbable: Box<dyn Grabbable>,
    indexer_id: i64,
    loaded_session: Option<Vec<u8>>,
}

async fn grabbable_for_release(
    storage: &Storage,
    label: Option<&str>,
    url: &url::Url,
    policy: &EgressPolicy,
) -> Result<Option<ResolvedGrabbable>, SearchServiceError> {
    let Some(record) = matching_indexer(storage, label, url).await? else {
        return Ok(None);
    };
    grabbable_for_record(storage, &record, policy).await
}

pub async fn grabbable_for_record(
    storage: &Storage,
    record: &IndexerRecord,
    policy: &EgressPolicy,
) -> Result<Option<ResolvedGrabbable>, SearchServiceError> {
    let loaded_session = load_session_bytes(storage, record.id).await?;
    let session = loaded_session
        .as_deref()
        .map(deserialize_session)
        .transpose()?;
    Ok(
        adapters::build_grabbable_indexer(record, session, policy)?.map(|grabbable| {
            ResolvedGrabbable {
                grabbable,
                indexer_id: record.id,
                loaded_session,
            }
        }),
    )
}

// Non-fatal: a write-back failure is logged, never propagated — the grab bytes are already in hand.
pub async fn persist_refreshed_session(
    storage: &Storage,
    resolved: &ResolvedGrabbable,
    now_unix: i64,
) {
    let Some(current) = resolved.grabbable.current_session().await else {
        return;
    };
    let serialized = match serde_json::to_vec(&current) {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::warn!(indexer_id = resolved.indexer_id, error = %err, "grab: could not serialize refreshed session");
            return;
        }
    };
    if resolved.loaded_session.as_deref() == Some(serialized.as_slice()) {
        return;
    }
    if let Err(err) = storage
        .tracker_sessions()
        .upsert(
            resolved.indexer_id,
            &serialized,
            current.expires_at(),
            now_unix,
        )
        .await
    {
        tracing::warn!(indexer_id = resolved.indexer_id, error = %err, "grab: could not persist refreshed session");
    }
}

// Picking the first would apply one account's session cookie to the other's grab, so when more than one enabled indexer matches the host this returns [`SearchServiceError::Invalid`] asking for an indexer label rather than guessing.
async fn matching_indexer(
    storage: &Storage,
    label: Option<&str>,
    url: &url::Url,
) -> Result<Option<IndexerRecord>, SearchServiceError> {
    let enabled = storage
        .indexers()
        .list()
        .await?
        .into_iter()
        .filter(|record| record.enabled);
    match label {
        Some(label) => Ok(enabled.into_iter().find(|record| record.name == label)),
        None => host_match(&enabled.collect::<Vec<_>>(), url),
    }
}

pub fn host_match(
    enabled: &[IndexerRecord],
    url: &url::Url,
) -> Result<Option<IndexerRecord>, SearchServiceError> {
    let mut matches: Vec<IndexerRecord> = enabled
        .iter()
        .filter(|record| indexer_host_matches(record, url))
        .cloned()
        .collect();
    if matches.len() > 1 {
        Err(SearchServiceError::Invalid(format!(
            "ambiguous indexer host match: {} enabled indexers share host {}; grab needs an indexer label",
            matches.len(),
            url.host_str().unwrap_or_default(),
        )))
    } else {
        Ok(matches.pop())
    }
}

fn indexer_host_matches(record: &IndexerRecord, url: &url::Url) -> bool {
    url::Url::parse(&record.url)
        .ok()
        .as_ref()
        .and_then(url::Url::host_str)
        .is_some_and(|host| Some(host) == url.host_str())
}

pub async fn load_session_for(
    storage: &Storage,
    indexer_id: i64,
) -> Result<Option<Session>, SearchServiceError> {
    load_session_bytes(storage, indexer_id)
        .await?
        .as_deref()
        .map(deserialize_session)
        .transpose()
}

async fn load_session_bytes(
    storage: &Storage,
    indexer_id: i64,
) -> Result<Option<Vec<u8>>, SearchServiceError> {
    Ok(storage
        .tracker_sessions()
        .get(indexer_id)
        .await?
        .map(|stored| stored.session))
}

fn deserialize_session(bytes: &[u8]) -> Result<Session, SearchServiceError> {
    serde_json::from_slice::<Session>(bytes)
        .map_err(|err| SearchServiceError::Invalid(format!("stored session: {err}")))
}

// The release `url` carries the indexer apikey in its query and the request carried the session cookie, so the URL is redacted and the error's own `Display` (status / typed reason — never the request URL or cookie) is appended.
fn redact_indexer_error(err: &cider_indexers::IndexerError, url: &url::Url) -> String {
    format!(
        "torrent fetch for {} failed: {err}",
        cider_common::redact::redact_url_for_display(url.as_str())
    )
}

// Mapping any non-printable-ASCII byte to `.`, so a Cloudflare / login / rate-limit HTML page is recognisable without letting control / ANSI bytes reach a log or UI.
fn payload_preview(body: &[u8]) -> String {
    body.iter()
        .take(INVALID_PAYLOAD_PREVIEW_LEN)
        .map(|&byte| {
            if byte.is_ascii_graphic() || byte == b' ' {
                char::from(byte)
            } else {
                '.'
            }
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
enum ReleaseFile {
    Torrent,
    Nzb,
}

impl ReleaseFile {
    // An NZB that breaks after its `<nzb>` root is the copy's own fault, as a daemon's refusal of it is.
    fn refusal(
        self,
        url: &url::Url,
        content_type: &str,
        body: &[u8],
    ) -> Option<SearchServiceError> {
        match self {
            Self::Torrent => (!cider_indexers::looks_like_torrent(body))
                .then(|| SearchServiceError::Fetch(self.payload_failure(url, content_type, body))),
            Self::Nzb => match Nzb::parse(body) {
                Ok(_nzb) => None,
                Err(Unreadable::NotAnNzb { .. }) => Some(SearchServiceError::Fetch(
                    self.payload_failure(url, content_type, body),
                )),
                Err(malformed @ Unreadable::Malformed { .. }) => {
                    Some(SearchServiceError::Download(DownloadError::CopyRefused {
                        reason: self.failure(url, &malformed.to_string()),
                        fault: CopyFault::Release,
                    }))
                }
            },
        }
    }

    // An `.nzb` link is named by its origin only.
    fn failure(self, url: &url::Url, detail: &str) -> String {
        match self {
            Self::Torrent => detail.to_owned(),
            Self::Nzb => format!("NZB fetch from {}: {detail}", nzb_origin(url)),
        }
    }

    fn status_failure<S>(self, url: &url::Url, status: S) -> String
    where
        S: fmt::Display,
    {
        match self {
            Self::Torrent => format!("torrent fetch returned status {status}"),
            Self::Nzb => self.failure(url, &format!("the indexer answered status {status}")),
        }
    }

    // A newznab error reply is named by the indexer's own code and description.
    fn payload_failure(self, url: &url::Url, content_type: &str, body: &[u8]) -> String {
        match self {
            // The host (never the query string) identifies the offending
            // indexer; the apikey lives in the query and is not included.
            Self::Torrent => format!(
                "torrent fetch from {host} returned a non-torrent payload \
                 (content-type: {content_type}; body starts: {preview})",
                host = url.host_str().unwrap_or("<unknown host>"),
                preview = payload_preview(body),
            ),
            Self::Nzb => cider_indexers::newznab_error(body).map_or_else(
                || {
                    format!(
                        "NZB fetch from {origin} returned a non-NZB payload \
                         (content-type: {content_type}; body starts: {preview})",
                        origin = nzb_origin(url),
                        preview = payload_preview(body),
                    )
                },
                |reply| {
                    self.failure(
                        url,
                        &format!(
                            "the indexer answered error {}: {}",
                            cider_common::redact::log_excerpt(&reply.code),
                            cider_common::redact::log_excerpt(&reply.description),
                        ),
                    )
                },
            ),
        }
    }
}

trait ReleaseFetch: Sized {
    const FILE: ReleaseFile;

    // What the link serves in place of the file when it answers with a redirect to `location`, or `None` when the redirect fails the fetch.
    fn redirected(location: &str) -> Option<Self>;

    fn fetched(bytes: Bytes) -> Self;
}

#[derive(Debug)]
pub enum Served {
    File(Bytes),
    // A `magnet:` URI naming the content by a non-empty exact-topic (`xt`) parameter, in place of the file.
    Magnet(String),
}

impl Served {
    fn into_release(self, url: url::Url) -> ReleaseUrl {
        match self {
            Self::File(bytes) => ReleaseUrl::TorrentFile {
                url,
                content: Some(bytes),
            },
            Self::Magnet(magnet) => ReleaseUrl::Magnet(magnet),
        }
    }
}

impl ReleaseFetch for Served {
    const FILE: ReleaseFile = ReleaseFile::Torrent;

    fn redirected(location: &str) -> Option<Self> {
        is_magnet_with_exact_topic(location).then(|| Self::Magnet(location.to_owned()))
    }

    fn fetched(bytes: Bytes) -> Self {
        Self::File(bytes)
    }
}

// An `.nzb` link serves the file's bytes, and nothing in their place.
impl ReleaseFetch for Bytes {
    const FILE: ReleaseFile = ReleaseFile::Nzb;

    fn redirected(_location: &str) -> Option<Self> {
        None
    }

    fn fetched(bytes: Bytes) -> Self {
        bytes
    }
}

fn is_magnet_with_exact_topic(uri: &str) -> bool {
    uri.starts_with(MAGNET_PREFIX)
        && url::Url::parse(uri).is_ok_and(|magnet| {
            magnet
                .query_pairs()
                .any(|(key, topic)| key == MAGNET_EXACT_TOPIC && !topic.is_empty())
        })
}

pub fn nzb_origin(url: &url::Url) -> String {
    // Either the path or the query may carry the indexer's API key.
    cider_common::redact::redact_url_to_origin(url.as_str())
}

// A redirect is followed only within the URL's origin (no host change, no https→http downgrade, no port shift); one off it fails the fetch unless the link serves something in the file's place ([`ReleaseFetch::redirected`]), which is returned undialled.
async fn fetch_release_file<S>(url: &url::Url, egress: EgressGuard) -> Result<S, SearchServiceError>
where
    S: ReleaseFetch,
{
    let file = S::FILE;
    // The URL is indexer-supplied and carries its apikey: a cross-origin hop
    // would replay the key to another endpoint (SSRF / credential leak).
    let client = cider_http::client::Builder::new()
        .with_redirect_policy(RedirectPolicy::SameOriginOnly)
        .with_egress_guard(egress)
        .build()
        .map_err(|err| SearchServiceError::Fetch(format!("http client build: {err}")))?;
    let response = client
        .get(url.clone())
        .send()
        .await
        // Drop the URL from the reqwest error before formatting: a release link
        // carries the indexer apikey, and reqwest's error Display embeds the
        // full URL — without this the credential would reach the grab-error log
        // / API envelope.
        .map_err(|err| match HttpError::from(err.without_url()) {
            HttpError::EgressRefused(refused) => {
                SearchServiceError::ReleaseEgressBlocked(refused.reason().to_owned())
            }
            other => SearchServiceError::Fetch(file.failure(url, &other.to_string())),
        })?;
    if !response.status().is_success() {
        // Prowlarr and Jackett answer the link of a magnet-only tracker's
        // release with a redirect to its magnet; the torrent client fetches
        // what it names.
        return response
            .headers()
            .get(LOCATION_HEADER)
            .filter(|_location| response.status().is_redirection())
            .and_then(|location| location.to_str().ok())
            .and_then(S::redirected)
            .ok_or_else(|| {
                let failure = file.status_failure(url, response.status());
                if names_a_gone_release(response.status().as_u16()) {
                    SearchServiceError::ReleaseGone(failure)
                } else {
                    SearchServiceError::Fetch(failure)
                }
            });
    }
    // Capture the declared content-type before the body reader consumes the
    // response — the message names it so the operator can tell an HTML challenge
    // page from a bencoded-error dict.
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let bytes = read_body_capped(response)
        .await
        .map_err(|err| SearchServiceError::Fetch(file.failure(url, &err.to_string())))?;
    // A 200 does not prove the body is the file: a Cloudflare challenge, a
    // login or rate-limit page and a newznab error reply all answer 200, and
    // handed to a client verbatim fail there opaquely.
    file.refusal(url, &content_type, &bytes)
        .map_or_else(|| Ok(S::fetched(Bytes::from(bytes))), Err)
}

// A release's file link answered so says the copy is gone, not that the
// indexer failed.
fn names_a_gone_release(status: u16) -> bool {
    matches!(status, HTTP_NOT_FOUND | HTTP_GONE)
}

#[cfg(test)]
mod tests;
