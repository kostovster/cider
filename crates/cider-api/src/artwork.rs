//! `GET /api/artwork` — server-side artwork proxy + on-disk cache.
//!
//! The `url` is caller-controlled and both the operator admin SPA and the public
//! request portal reach this route, so the fetch target is validated against a
//! strict host `ALLOWLIST` and must be `https`. Anything else is a `400`.
//!
//! An upstream `404` / `410` is a definitive "no image here". The proxy answers
//! `404` (not `502`). Every other upstream failure stays a `502`.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Response, StatusCode, header};
use axum::response::IntoResponse as _;
use cider_common::api::AppQuery;
use cider_common::egress::AddressClass;
use cider_common::error::{CiderError, ThirdPartyFailure};
use cider_common::hex;
use cider_http::egress::EgressGuard;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, OnceCell};
use utoipa::IntoParams;

const ARTWORK_SUBDIR: &str = "artwork";
const CONTENT_TYPE_EXT: &str = "ct";
// Long-lived immutable cache directive — the cache key is the content hash, so a stored entry never changes.
const CACHE_CONTROL_IMMUTABLE: &str = "public, max-age=31536000, immutable";
const DEFAULT_CONTENT_TYPE: &str = "application/octet-stream";
// Artwork is small; a larger body is treated as an upstream error rather than cached, bounding memory + disk.
const MAX_ARTWORK_BYTES: u64 = 25 * 1024 * 1024;
// The real artwork chains are short (Cover Art Archive is 307→302→200), so a small cap covers every legitimate case while bounding a redirect loop.
const MAX_REDIRECT_HOPS: u8 = 5;
// A cover-less album then costs one upstream probe a day instead of one per page view, and art added upstream later (a Cover Art Archive upload) still shows up within a day.
const UPSTREAM_MISS_TTL: Duration = Duration::from_hours(24);
// Sized far above the distinct cover-less URLs a whole library yields, so it only binds under abuse.
const MAX_UPSTREAM_MISSES: usize = 4096;
const NON_PUBLIC_REASON: &str = "artwork host resolves to a non-public address";

const ALLOWLIST: [AllowedHost; 8] = [
    AllowedHost::Exact("image.tmdb.org"),
    AllowedHost::Suffix("coverartarchive.org"),
    AllowedHost::Suffix("archive.org"),
    AllowedHost::Exact("commons.wikimedia.org"),
    AllowedHost::Exact("upload.wikimedia.org"),
    AllowedHost::Exact("thumb.wikimedia.org"),
    // Bare apex forms of the two suffix domains, for completeness of intent.
    AllowedHost::Exact("coverartarchive.org"),
    AllowedHost::Exact("archive.org"),
];

enum AllowedHost {
    Exact(&'static str),
    Suffix(&'static str),
}

impl AllowedHost {
    // Whether `host` (already lowercased) matches this entry.
    fn matches(&self, host: &str) -> bool {
        match self {
            Self::Exact(name) => host == *name,
            Self::Suffix(domain) => {
                host == *domain
                    || host
                        .strip_suffix(domain)
                        .is_some_and(|prefix| prefix.ends_with('.'))
            }
        }
    }
}

/// Query parameters for `GET /api/artwork`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ArtworkQuery {
    /// The source artwork URL to proxy. Must be `https` and its host must be on
    /// the artwork allowlist (TMDB / Cover Art Archive / Internet Archive /
    /// Wikimedia).
    pub url: String,
    /// Advisory size hint. The source URL already encodes any provider-side
    /// sizing, so this is accepted for forward compatibility but not used to
    /// rewrite the fetch — the source URL is authoritative for the cache key.
    #[serde(default)]
    pub size: Option<String>,
}

/// Artwork proxy state. Cheap to clone (all shared behind `Arc`).
#[derive(Clone)]
pub struct ArtworkCache {
    cache_dir: Arc<PathBuf>,
    client: Arc<OnceCell<reqwest::Client>>,
    in_flight: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    upstream_misses: Arc<Mutex<UpstreamMisses>>,
    // Refuses every non-public address a fetch hop resolves to or names as a literal (SSRF defence-in-depth against DNS rebinding of an allowlisted host).
    guard: EgressGuard,
    admit: fn(&str) -> Result<url::Url, CiderError>,
}

// `bytes` is a refcounted `bytes::Bytes`, so serving/cloning the body is an O(1) refcount bump, not a deep copy.
struct StoredArtwork {
    bytes: bytes::Bytes,
    content_type: String,
}

// A miss holds for `UPSTREAM_MISS_TTL`; the log never grows past `MAX_UPSTREAM_MISSES` entries.
#[derive(Default)]
struct UpstreamMisses {
    recorded: HashMap<String, Instant>,
}

impl UpstreamMisses {
    fn holds(&self, hash: &str, now: Instant) -> bool {
        self.recorded
            .get(hash)
            .is_some_and(|recorded_at| miss_still_holds(*recorded_at, now))
    }

    // When it is still full the miss goes unrecorded, so that URL is asked upstream again on its next request rather than the log growing past its bound.
    fn record(&mut self, hash: &str, now: Instant) {
        if MAX_UPSTREAM_MISSES <= self.recorded.len() {
            self.recorded
                .retain(|_hash, recorded_at| miss_still_holds(*recorded_at, now));
        }
        if self.recorded.len() < MAX_UPSTREAM_MISSES {
            self.recorded.insert(hash.to_owned(), now);
        }
    }
}

impl ArtworkCache {
    /// Build the cache over `data_dir` — the bytes live under
    /// `<data_dir>/artwork/`.
    #[must_use]
    pub fn new(mut data_dir: PathBuf) -> Self {
        data_dir.push(ARTWORK_SUBDIR);
        Self {
            cache_dir: Arc::new(data_dir),
            client: Arc::new(OnceCell::new()),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            upstream_misses: Arc::new(Mutex::new(UpstreamMisses::default())),
            guard: EgressGuard::new(artwork_block_reason),
            admit: validate_url,
        }
    }

    // Test-only — production always guards.
    #[cfg(any(test, feature = "test-util"))]
    fn allow_private_ips(mut self) -> Self {
        self.guard = EgressGuard::new(|_ip| None);
        self
    }

    /// Admit any parseable `url` — plain `http`, any host, any address.
    /// Behind the `test-util` feature: it switches off the SSRF
    /// allowlist and the address guard, so no production build may enable it.
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn admitting_any_upstream(mut self) -> Self {
        self.admit = admit_any_url;
        self.allow_private_ips()
    }

    /// The image at `url` as its host serves it now, read past the cache and not
    /// kept in it; `None` when the host has none there.
    ///
    /// # Errors
    /// [`CiderError::BadRequest`] when `url` or the address it leads to is not
    /// one artwork may come from, [`CiderError::Upstream`] when the host fails.
    pub async fn fetch_uncached(&self, url: &str) -> Result<Option<bytes::Bytes>, CiderError> {
        match self.fetch(&(self.admit)(url)?).await {
            Ok(fetched) => Ok(Some(fetched.bytes)),
            Err(CiderError::NotFound) => Ok(None),
            Err(err) => Err(err),
        }
    }

    // Redirects are disabled at the client — the client following a redirect itself would bypass the SSRF guard.
    async fn client(&self) -> Result<&reqwest::Client, CiderError> {
        self.client
            .get_or_try_init(|| async {
                cider_http::client::Builder::new()
                    .with_redirect_policy(cider_http::client::RedirectPolicy::None)
                    .with_egress_guard(self.guard.clone())
                    .build()
                    .map_err(|err| {
                        CiderError::Internal(format!("build artwork http client: {err}"))
                    })
            })
            .await
    }

    fn bytes_path(&self, hash: &str) -> PathBuf {
        self.cache_dir.join(hash)
    }

    fn content_type_path(&self, hash: &str) -> PathBuf {
        self.cache_dir.join(format!("{hash}.{CONTENT_TYPE_EXT}"))
    }

    // The bytes file's existence is the commit marker (it is written last), so a present bytes file always has its final content.
    async fn read_from_disk(&self, hash: &str) -> Result<Option<StoredArtwork>, CiderError> {
        let bytes = match tokio::fs::read(self.bytes_path(hash)).await {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(CiderError::Internal(format!("read artwork cache: {err}"))),
        };
        let content_type = match tokio::fs::read_to_string(self.content_type_path(hash)).await {
            Ok(value) if !value.trim().is_empty() => value.trim().to_owned(),
            _ => DEFAULT_CONTENT_TYPE.to_owned(),
        };
        Ok(Some(StoredArtwork {
            bytes: bytes::Bytes::from(bytes),
            content_type,
        }))
    }

    // Writes the content-type sidecar first and the bytes file last, so a reader keying on the bytes file never sees a half-written entry.
    async fn write_to_disk(&self, hash: &str, stored: &StoredArtwork) -> Result<(), CiderError> {
        tokio::fs::create_dir_all(self.cache_dir.as_ref())
            .await
            .map_err(|err| CiderError::Internal(format!("create artwork cache dir: {err}")))?;
        tokio::fs::write(self.content_type_path(hash), stored.content_type.as_bytes())
            .await
            .map_err(|err| CiderError::Internal(format!("write artwork content-type: {err}")))?;
        tokio::fs::write(self.bytes_path(hash), stored.bytes.as_ref())
            .await
            .map_err(|err| CiderError::Internal(format!("write artwork bytes: {err}")))?;
        Ok(())
    }

    async fn cached(&self, hash: &str) -> Result<Option<StoredArtwork>, CiderError> {
        if self
            .upstream_misses
            .lock()
            .await
            .holds(hash, Instant::now())
        {
            return Err(CiderError::NotFound);
        }
        self.read_from_disk(hash).await
    }

    async fn resolve(&self, hash: &str, url: &url::Url) -> Result<StoredArtwork, CiderError> {
        if let Some(stored) = self.cached(hash).await? {
            return Ok(stored);
        }
        // Miss: serialize concurrent misses for this key so the herd collapses to
        // one upstream fetch. The key lock is cloned out under the map lock, then
        // held across the fetch; the map lock itself is never held across I/O.
        let key_lock = {
            let mut guard = self.in_flight.lock().await;
            Arc::clone(guard.entry(hash.to_owned()).or_default())
        };
        let _permit = key_lock.lock().await;
        // A racing task may have resolved the key while we waited on the lock.
        let result = match self.cached(hash).await {
            Ok(Some(stored)) => Ok(stored),
            Ok(None) => self.fetch_and_store(hash, url).await,
            Err(err) => Err(err),
        };
        // Drop the map entry when no other task still holds the key lock (map
        // ref + our local clone == 2), so the guard map does not grow unbounded.
        let mut guard = self.in_flight.lock().await;
        if Arc::strong_count(&key_lock) <= 2 {
            guard.remove(hash);
        }
        result
    }

    // The caller holds the per-key in-flight lock across this.
    async fn fetch_and_store(
        &self,
        hash: &str,
        url: &url::Url,
    ) -> Result<StoredArtwork, CiderError> {
        match self.fetch(url).await {
            Ok(fetched) => {
                self.write_to_disk(hash, &fetched).await?;
                Ok(fetched)
            }
            Err(CiderError::NotFound) => {
                self.upstream_misses
                    .lock()
                    .await
                    .record(hash, Instant::now());
                Err(CiderError::NotFound)
            }
            Err(err) => Err(err),
        }
    }

    // Following redirects by hand so every hop is re-validated against the allowlist.
    async fn fetch(&self, initial: &url::Url) -> Result<StoredArtwork, CiderError> {
        let client = self.client().await?;
        let mut current = initial.clone();
        for _hop in 0..=MAX_REDIRECT_HOPS {
            if let Some(refused) = self.guard.literal_refusal(&current) {
                return Err(CiderError::BadRequest(refused.reason().to_owned()));
            }
            let response = client
                .get(current.as_str())
                .send()
                .await
                .map_err(fetch_error)?;
            let status = response.status();
            if status.is_redirection() {
                current = redirect_target(&current, &response)?;
                continue;
            }
            if is_upstream_miss(status) {
                return Err(CiderError::NotFound);
            }
            if !status.is_success() {
                return Err(CiderError::Upstream(format!(
                    "artwork upstream status {status}"
                )));
            }
            return read_body(response).await;
        }
        Err(CiderError::Upstream(
            "artwork too many redirects".to_owned(),
        ))
    }
}

fn miss_still_holds(recorded_at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(recorded_at) < UPSTREAM_MISS_TTL
}

// `404` (the Cover Art Archive's answer for a release group without a cover) or `410` — a definitive answer, unlike a failure a retry can fix.
const fn is_upstream_miss(status: StatusCode) -> bool {
    matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE)
}

// A redirect the upstream chose to a non-allowlisted host / non-`https` target is refused as an upstream error (the caller's URL was fine; the upstream misbehaved).
fn redirect_target(
    current: &url::Url,
    response: &reqwest::Response,
) -> Result<url::Url, CiderError> {
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| CiderError::Upstream("artwork redirect without a location".to_owned()))?;
    let target = current
        .join(location)
        .map_err(|_| CiderError::Upstream("artwork redirect to an invalid location".to_owned()))?;
    validate_url(target.as_str())
        .map_err(|_| CiderError::Upstream("artwork redirect to a disallowed target".to_owned()))
}

async fn read_body(response: reqwest::Response) -> Result<StoredArtwork, CiderError> {
    if response
        .content_length()
        .is_some_and(|len| len > MAX_ARTWORK_BYTES)
    {
        return Err(CiderError::Upstream(
            "artwork upstream too large".to_owned(),
        ));
    }
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map_or_else(|| DEFAULT_CONTENT_TYPE.to_owned(), str::to_owned);
    let bytes = response
        .bytes()
        .await
        .map_err(|err| CiderError::Upstream(format!("artwork body: {}", err.without_url())))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_ARTWORK_BYTES {
        return Err(CiderError::Upstream(
            "artwork upstream too large".to_owned(),
        ));
    }
    Ok(StoredArtwork {
        bytes,
        content_type,
    })
}

// The request URL is stripped first, so the logged reason never carries the upstream path or query.
fn fetch_error(err: reqwest::Error) -> CiderError {
    let err = err.without_url();
    cider_http::egress::refusal(&err).map_or_else(
        || CiderError::Upstream(format!("artwork fetch: {err}")),
        |refused| CiderError::BadRequest(refused.reason().to_owned()),
    )
}

fn artwork_block_reason(ip: IpAddr) -> Option<String> {
    is_forbidden_ip(ip).then(|| NON_PUBLIC_REASON.to_owned())
}

// This guard has no `allow_private` axis by design: nothing on the artwork allowlist lives on an internal address.
fn is_forbidden_ip(ip: IpAddr) -> bool {
    !matches!(AddressClass::of(ip), AddressClass::Public)
}

fn validate_url(url: &str) -> Result<url::Url, CiderError> {
    let parsed = url::Url::parse(url)
        .map_err(|_| CiderError::BadRequest("invalid artwork url".to_owned()))?;
    if parsed.scheme() != "https" {
        return Err(CiderError::BadRequest(
            "artwork url must be https".to_owned(),
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| CiderError::BadRequest("artwork url has no host".to_owned()))?
        .to_ascii_lowercase();
    if ALLOWLIST.iter().any(|entry| entry.matches(&host)) {
        Ok(parsed)
    } else {
        Err(CiderError::BadRequest(
            "artwork host not on the allowlist".to_owned(),
        ))
    }
}

#[cfg(feature = "test-util")]
fn admit_any_url(url: &str) -> Result<url::Url, CiderError> {
    url::Url::parse(url).map_err(|_| CiderError::BadRequest("invalid artwork url".to_owned()))
}

fn cache_key(url: &url::Url) -> String {
    hex::lower(&Sha256::digest(url.as_str().as_bytes()))
}

/// `GET /api/artwork?url=<encoded>&size=<opt>` — proxy + cache third-party
/// artwork behind the allowlist SSRF guard.
#[utoipa::path(
    get,
    path = "/api/artwork",
    tag = "artwork",
    params(ArtworkQuery),
    responses(
        (status = 200, description = "The proxied artwork bytes", content_type = "image/*"),
        (status = 304, description = "Not modified (ETag matched)"),
        (status = 400, description = "Missing/invalid url, non-https, or host not on the allowlist"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "The upstream has no image at this url (remembered for 24 hours before asking again)"),
        (status = 502, description = "Upstream artwork fetch failed")
    )
)]
pub async fn get_artwork(
    State(cache): State<ArtworkCache>,
    headers: HeaderMap,
    query: AppQuery<ArtworkQuery>,
) -> Result<Response<Body>, CiderError> {
    let query = query.into_inner();
    // `size` is advisory only (the source URL encodes provider sizing); read it
    // so the accepted parameter is not silently dropped, then ignore it.
    let _ = query.size;
    let url = (cache.admit)(&query.url)?;
    let hash = cache_key(&url);
    let etag = format!("\"{hash}\"");

    if let Some(inm) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        && etag_matches(inm, &etag)
    {
        return Ok(not_modified(&etag));
    }

    match cache.resolve(&hash, &url).await {
        Ok(stored) => Ok(served_response(&stored, &etag)),
        Err(CiderError::Upstream(error)) => {
            Ok(ThirdPartyFailure::new(url.as_str(), error).into_response())
        }
        Err(err) => Err(err),
    }
}

// The cached entries are strong tags only.
fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    if_none_match.trim() == "*"
        || if_none_match
            .split(',')
            .map(str::trim)
            .any(|candidate| candidate == etag)
}

fn not_modified(etag: &str) -> Response<Body> {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::NOT_MODIFIED;
    set_cache_headers(resp.headers_mut(), etag);
    resp
}

fn served_response(stored: &StoredArtwork, etag: &str) -> Response<Body> {
    let mut resp = Response::new(Body::from(stored.bytes.clone()));
    let headers = resp.headers_mut();
    let content_type = HeaderValue::from_str(&stored.content_type)
        .unwrap_or_else(|_| HeaderValue::from_static(DEFAULT_CONTENT_TYPE));
    headers.insert(header::CONTENT_TYPE, content_type);
    set_cache_headers(headers, etag);
    resp
}

// An `ETag` that fails to parse as a header value is simply omitted; the hash payload is hex so this never fires in practice.
fn set_cache_headers(headers: &mut HeaderMap, etag: &str) {
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(CACHE_CONTROL_IMMUTABLE),
    );
    if let Ok(value) = HeaderValue::from_str(etag) {
        headers.insert(header::ETAG, value);
    }
}

#[cfg(test)]
mod test;
