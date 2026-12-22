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
    security(("session_cookie" = []), ("api_key" = [])),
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{
        ALLOWLIST, ArtworkCache, MAX_UPSTREAM_MISSES, NON_PUBLIC_REASON, UPSTREAM_MISS_TTL,
        UpstreamMisses, artwork_block_reason, cache_key, etag_matches, is_forbidden_ip,
        is_upstream_miss, validate_url,
    };
    use axum::http::{HeaderMap, StatusCode, header};
    use cider_common::api::AppQuery;
    use cider_common::error::CiderError;
    use cider_common::settings_validation::{self, EgressPolicy};
    use cider_events::SafeWebhookUrl;
    use cider_events::url as webhook_url;
    use cider_http::egress::{EgressGuard, LookupFuture};
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // A name the test zone answers; never resolvable through real DNS.
    const ART_HOST: &str = "art.test";
    const GUARD_LABEL: &str = "indexer url";
    const SETTINGS_LINK_LOCAL: &str =
        "indexer url host must not be a link-local or cloud-metadata address";
    const SETTINGS_UNROUTABLE: &str =
        "indexer url host must not be an unspecified, broadcast, or multicast address";
    const SETTINGS_PRIVATE: &str = "indexer url host must not be a loopback or private address \
         unless Allow local-network addresses is turned on in Settings → Network";
    const ARTWORK_NON_PUBLIC: &str = "artwork host resolves to a non-public address";
    // (address, its range, the address the webhook guard's text names)
    const GUARD_TABLE: &[(&str, Range, &str)] = &[
        ("169.253.255.255", Range::Public, "169.253.255.255"),
        ("169.254.0.0", Range::LinkLocal, "169.254.0.0"),
        ("169.254.169.254", Range::LinkLocal, "169.254.169.254"),
        ("169.254.255.255", Range::LinkLocal, "169.254.255.255"),
        ("169.255.0.0", Range::Public, "169.255.0.0"),
        ("0.0.0.0", Range::Unroutable, "0.0.0.0"),
        ("0.255.255.255", Range::Unroutable, "0.255.255.255"),
        ("1.0.0.0", Range::Public, "1.0.0.0"),
        ("223.255.255.255", Range::Public, "223.255.255.255"),
        ("224.0.0.1", Range::Unroutable, "224.0.0.1"),
        ("239.255.255.255", Range::Unroutable, "239.255.255.255"),
        ("240.0.0.0", Range::Public, "240.0.0.0"),
        ("255.255.255.254", Range::Public, "255.255.255.254"),
        ("255.255.255.255", Range::Unroutable, "255.255.255.255"),
        ("127.0.0.1", Range::Loopback, "127.0.0.1"),
        ("127.255.255.255", Range::Loopback, "127.255.255.255"),
        ("10.0.0.1", Range::Private, "10.0.0.1"),
        ("172.15.255.255", Range::Public, "172.15.255.255"),
        ("172.16.0.0", Range::Private, "172.16.0.0"),
        ("172.31.255.255", Range::Private, "172.31.255.255"),
        ("172.32.0.0", Range::Public, "172.32.0.0"),
        ("192.168.1.1", Range::Private, "192.168.1.1"),
        ("100.63.255.255", Range::Public, "100.63.255.255"),
        ("100.64.0.0", Range::Private, "100.64.0.0"),
        ("100.127.255.255", Range::Private, "100.127.255.255"),
        ("100.128.0.0", Range::Public, "100.128.0.0"),
        ("8.8.8.8", Range::Public, "8.8.8.8"),
        ("fe7f:ffff::", Range::Public, "fe7f:ffff::"),
        ("fe80::", Range::LinkLocal, "fe80::"),
        ("febf:ffff::", Range::LinkLocal, "febf:ffff::"),
        ("fec0::", Range::Public, "fec0::"),
        ("fbff:ffff::", Range::Public, "fbff:ffff::"),
        ("fc00::", Range::Private, "fc00::"),
        ("fdff::", Range::Private, "fdff::"),
        ("fe00::", Range::Public, "fe00::"),
        ("::", Range::Unroutable, "::"),
        ("ff02::1", Range::Unroutable, "ff02::1"),
        ("::1", Range::Loopback, "::1"),
        ("2606:4700::1111", Range::Public, "2606:4700::1111"),
        ("::ffff:127.0.0.1", Range::Loopback, "127.0.0.1"),
        ("::ffff:10.0.0.1", Range::Private, "10.0.0.1"),
        ("::ffff:100.64.0.1", Range::Private, "100.64.0.1"),
        (
            "::ffff:169.254.169.254",
            Range::LinkLocal,
            "169.254.169.254",
        ),
        ("::ffff:8.8.8.8", Range::Public, "8.8.8.8"),
        ("::7f00:1", Range::Loopback, "127.0.0.1"),
        ("::0.1.2.3", Range::Unroutable, "0.1.2.3"),
        ("2002:7f00:1::", Range::Public, "2002:7f00:1::"),
    ];

    #[derive(Clone, Copy)]
    enum Range {
        LinkLocal,
        Unroutable,
        Loopback,
        Private,
        Public,
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().expect("parse ip")
    }

    // A lookup seam answering each name in `zone` with its address and failing every other name, so no test reaches real DNS.
    fn answering(
        zone: &'static [(&'static str, &'static str)],
    ) -> impl Fn(&str) -> LookupFuture + Send + Sync + 'static {
        move |asked| {
            let answer = zone
                .iter()
                .find(|(name, _address)| *name == asked)
                .map(|(_name, address)| vec![ip(address)])
                .ok_or_else(|| std::io::Error::other(format!("{asked} is not in the test zone")));
            Box::pin(async move { answer })
        }
    }

    // The production verdict, except that `127.0.0.1` stands in for a public address so a loopback wiremock server can play a permitted upstream.
    fn loopback_as_public(ip: IpAddr) -> Option<String> {
        (ip != IpAddr::V4(Ipv4Addr::LOCALHOST))
            .then(|| artwork_block_reason(ip))
            .flatten()
    }

    fn art_host_url(server: &MockServer, route: &str) -> url::Url {
        url::Url::parse(&format!(
            "http://{ART_HOST}:{}{route}",
            server.address().port()
        ))
        .expect("a test url parses")
    }

    fn assert_refused_as_non_public(err: &CiderError) {
        assert!(
            matches!(err, CiderError::BadRequest(reason) if reason == NON_PUBLIC_REASON),
            "the fetch is refused with the guard's wording, got {err:?}",
        );
    }

    fn settings_verdict(range: Range, allow_private: bool) -> Option<String> {
        match (range, allow_private) {
            (Range::LinkLocal, _) => Some(SETTINGS_LINK_LOCAL.to_owned()),
            (Range::Unroutable, _) => Some(SETTINGS_UNROUTABLE.to_owned()),
            (Range::Loopback | Range::Private, false) => Some(SETTINGS_PRIVATE.to_owned()),
            (Range::Loopback | Range::Private, true) | (Range::Public, _) => None,
        }
    }

    fn webhook_verdict(range: Range, allow_private: bool, named: &str) -> Option<String> {
        match (range, allow_private) {
            (Range::LinkLocal | Range::Unroutable | Range::Loopback, _) => Some(format!(
                "webhook url host {named} is a forbidden internal/loopback address"
            )),
            (Range::Private, false) => Some(format!(
                "webhook url host {named} is a private address; private targets need Allow \
                 local-network addresses turned on in Settings → Network"
            )),
            (Range::Private, true) | (Range::Public, _) => None,
        }
    }

    fn artwork_verdict(range: Range) -> Option<String> {
        (!matches!(range, Range::Public)).then(|| ARTWORK_NON_PUBLIC.to_owned())
    }

    #[test]
    fn allowlist_admits_the_known_hosts_and_subdomains() {
        assert!(ALLOWLIST.iter().any(|e| e.matches("image.tmdb.org")));
        assert!(ALLOWLIST.iter().any(|e| e.matches("coverartarchive.org")));
        assert!(
            ALLOWLIST
                .iter()
                .any(|e| e.matches("ia800000.us.archive.org"))
        );
        assert!(ALLOWLIST.iter().any(|e| e.matches("upload.wikimedia.org")));
        assert!(
            ALLOWLIST.iter().any(|e| e.matches("thumb.wikimedia.org")),
            "thumb.wikimedia.org is allowlisted"
        );
    }

    #[test]
    fn allowlist_rejects_lookalikes_and_others() {
        // A suffix match must be on a dot boundary, not a bare string suffix.
        assert!(!ALLOWLIST.iter().any(|e| e.matches("evilarchive.org")));
        assert!(!ALLOWLIST.iter().any(|e| e.matches("archive.org.evil.com")));
        assert!(!ALLOWLIST.iter().any(|e| e.matches("tmdb.org")));
        assert!(!ALLOWLIST.iter().any(|e| e.matches("artworks.thetvdb.com")));
        assert!(!ALLOWLIST.iter().any(|e| e.matches("localhost")));
        assert!(!ALLOWLIST.iter().any(|e| e.matches("169.254.169.254")));
        assert!(
            !ALLOWLIST.iter().any(|e| e.matches("wikimedia.org")),
            "the bare wikimedia.org apex is not allowlisted"
        );
        assert!(
            !ALLOWLIST
                .iter()
                .any(|e| e.matches("thumb.wikimedia.org.evil.com")),
            "a lookalike host ending in thumb.wikimedia.org.evil.com is refused"
        );
    }

    #[test]
    fn validate_rejects_non_https_and_off_allowlist() {
        assert!(validate_url("http://image.tmdb.org/x.jpg").is_err());
        assert!(
            validate_url("http://thumb.wikimedia.org/x.jpg").is_err(),
            "plain http to thumb.wikimedia.org is refused"
        );
        assert!(validate_url("https://evil.example/x.jpg").is_err());
        assert!(validate_url("not a url").is_err());
        assert!(validate_url("https://image.tmdb.org/t/p/w500/x.jpg").is_ok());
    }

    #[test]
    fn cache_key_is_the_lowercase_hex_sha256_of_the_url() {
        let url = validate_url("https://image.tmdb.org/t/p/w500/poster.jpg").expect("url");

        // The cache names files already on disk, so this value never changes.
        assert_eq!(
            "ea2eddeae778a1719901ba6e8324b047ce8071081ed6d230658264ec485b3617",
            cache_key(&url),
        );
    }

    #[test]
    fn etag_matches_exact_list_and_wildcard() {
        assert!(etag_matches("\"abc\"", "\"abc\""));
        assert!(etag_matches("\"x\", \"abc\"", "\"abc\""));
        assert!(etag_matches("*", "\"abc\""));
        assert!(!etag_matches("\"other\"", "\"abc\""));
    }

    #[tokio::test]
    async fn miss_fetches_persists_then_hit_serves_from_disk() {
        let server = MockServer::start().await;
        // One upstream call cap: the second resolve must be a disk hit.
        Mock::given(method("GET"))
            .and(path("/poster.jpg"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "image/jpeg")
                    .set_body_bytes(b"JPEGBYTES".to_vec()),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = TempDir::new().expect("tempdir");
        // The wiremock host is loopback and not on the real allowlist, so drive
        // `resolve` directly with a synthetic hash and the IP guard disabled —
        // this exercises fetch + persist + hit without a live allowlisted host.
        let cache = ArtworkCache::new(dir.path().to_path_buf()).allow_private_ips();
        let url = url::Url::parse(&format!("{}/poster.jpg", server.uri())).expect("url");
        let hash = "testhashkey";
        let first = cache.resolve(hash, &url).await.expect("miss fetch");
        assert_eq!(&first.bytes[..], b"JPEGBYTES");
        assert_eq!("image/jpeg", first.content_type);
        // A second resolve is served from disk — the mock's `expect(1)` verifies
        // no second upstream call was made.
        let second = cache.resolve(hash, &url).await.expect("disk hit");
        assert_eq!(&second.bytes[..], b"JPEGBYTES");
        assert_eq!("image/jpeg", second.content_type);
    }

    #[tokio::test]
    async fn upstream_404_is_not_found_and_not_asked_again() {
        let server = MockServer::start().await;
        // One upstream call cap: the second resolve must answer from the
        // remembered miss instead of asking the upstream again.
        Mock::given(method("GET"))
            .and(path("/no-cover.jpg"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        let dir = TempDir::new().expect("tempdir");
        let cache = ArtworkCache::new(dir.path().to_path_buf()).allow_private_ips();
        let url = url::Url::parse(&format!("{}/no-cover.jpg", server.uri())).expect("url");
        for attempt in ["first", "second"] {
            let err = cache.resolve("missHash", &url).await.err();
            assert!(
                matches!(err, Some(CiderError::NotFound)),
                "the {attempt} resolve of an upstream 404 is NotFound, got {err:?}",
            );
        }
        assert!(
            !dir.path().join("artwork").join("missHash").exists(),
            "a miss writes nothing to the on-disk cache",
        );
    }

    #[tokio::test]
    async fn upstream_failure_stays_an_upstream_error_and_is_retried() {
        let server = MockServer::start().await;
        // A 503 is not a definitive miss: both resolves must reach the upstream.
        Mock::given(method("GET"))
            .and(path("/flaky.jpg"))
            .respond_with(ResponseTemplate::new(503))
            .expect(2)
            .mount(&server)
            .await;
        let dir = TempDir::new().expect("tempdir");
        let cache = ArtworkCache::new(dir.path().to_path_buf()).allow_private_ips();
        let url = url::Url::parse(&format!("{}/flaky.jpg", server.uri())).expect("url");
        for attempt in ["first", "second"] {
            let err = cache.resolve("flakyHash", &url).await.err();
            assert!(
                matches!(err, Some(CiderError::Upstream(_))),
                "the {attempt} resolve of an upstream 503 is an upstream error, got {err:?}",
            );
        }
    }

    #[test]
    fn only_not_found_and_gone_are_upstream_misses() {
        assert!(is_upstream_miss(StatusCode::NOT_FOUND));
        assert!(is_upstream_miss(StatusCode::GONE));
        for status in [
            StatusCode::FORBIDDEN,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
        ] {
            assert!(
                !is_upstream_miss(status),
                "{status} is retryable, not a miss"
            );
        }
    }

    #[test]
    fn an_upstream_miss_holds_until_its_ttl_elapses() {
        let recorded_at = Instant::now();
        let mut misses = UpstreamMisses::default();
        misses.record("key", recorded_at);
        assert!(
            misses.holds(
                "key",
                recorded_at + UPSTREAM_MISS_TTL.saturating_sub(Duration::from_secs(1)),
            ),
            "a miss holds for its whole TTL",
        );
        assert!(
            !misses.holds("key", recorded_at + UPSTREAM_MISS_TTL),
            "an expired miss sends the next request upstream again",
        );
        assert!(
            !misses.holds("other", recorded_at),
            "a key with no recorded miss holds none",
        );
    }

    #[test]
    fn a_full_upstream_miss_log_never_grows_past_its_bound() {
        let start = Instant::now();
        let mut misses = UpstreamMisses::default();
        for index in 0..MAX_UPSTREAM_MISSES {
            misses.record(&format!("live{index}"), start);
        }
        misses.record("overflow", start);
        assert!(
            !misses.holds("overflow", start),
            "a log full of live misses leaves a new one unrecorded",
        );
        assert_eq!(MAX_UPSTREAM_MISSES, misses.recorded.len());
        let later = start + UPSTREAM_MISS_TTL;
        misses.record("fresh", later);
        assert!(
            misses.holds("fresh", later),
            "expired misses make room for a new one",
        );
        assert_eq!(1, misses.recorded.len(), "every expired miss was dropped");
    }

    #[tokio::test]
    async fn get_artwork_answers_a_remembered_miss_with_404() {
        const COVER: &str = "https://coverartarchive.org/release-group/00000000-0000-0000-0000-000000000000/front-500";
        let dir = TempDir::new().expect("tempdir");
        let cache = ArtworkCache::new(dir.path().to_path_buf());
        let hash = cache_key(&validate_url(COVER).expect("allowlisted url"));
        cache
            .upstream_misses
            .lock()
            .await
            .record(&hash, Instant::now());
        let err = super::get_artwork(
            axum::extract::State(cache),
            HeaderMap::new(),
            AppQuery::new(super::ArtworkQuery {
                url: COVER.to_owned(),
                size: None,
            }),
        )
        .await
        .expect_err("a remembered miss is not served");
        assert!(matches!(err, CiderError::NotFound), "got {err:?}");
    }

    #[test]
    fn is_forbidden_ip_flags_non_public_ranges() {
        // Loopback / RFC1918 / link-local (metadata) / unspecified / CGNAT.
        assert!(is_forbidden_ip(ip("127.0.0.1")));
        assert!(is_forbidden_ip(ip("10.1.2.3")));
        assert!(is_forbidden_ip(ip("172.16.0.9")));
        assert!(is_forbidden_ip(ip("192.168.1.1")));
        assert!(is_forbidden_ip(ip("169.254.169.254"))); // cloud metadata
        assert!(is_forbidden_ip(ip("0.0.0.0")));
        assert!(is_forbidden_ip(ip("100.64.0.1"))); // RFC6598 CGNAT
        // IPv6 loopback / ULA / link-local / v4-mapped-private.
        assert!(is_forbidden_ip(ip("::1")));
        assert!(is_forbidden_ip(ip("fc00::1")));
        assert!(is_forbidden_ip(ip("fe80::1")));
        assert!(is_forbidden_ip(ip("::ffff:10.0.0.1")));
        // The deprecated `::a.b.c.d` compatible form folds onto the same v4
        // rules as the mapped form: 127.0.0.1, 10.0.0.1, 169.254.169.254.
        assert!(is_forbidden_ip(ip("::7f00:1")));
        assert!(is_forbidden_ip(ip("::a00:1")));
        assert!(is_forbidden_ip(ip("::a9fe:a9fe")));
        assert!(!is_forbidden_ip(ip("8.8.8.8")));
        assert!(!is_forbidden_ip(ip("99.86.0.1")));
        assert!(!is_forbidden_ip(ip("2606:4700::1111")));
    }

    #[test]
    fn is_forbidden_ip_flags_multicast_and_the_this_network_block() {
        // Nothing answers a request on either class, and both were reachable
        // here while the sibling egress guards already rejected them.
        assert!(is_forbidden_ip(ip("224.0.0.1")));
        assert!(is_forbidden_ip(ip("239.255.255.250"))); // SSDP
        assert!(is_forbidden_ip(ip("ff02::1")));
        assert!(is_forbidden_ip(ip("0.1.2.3")));
        // A low `::x` literal folds into the same v4 block.
        assert!(is_forbidden_ip(ip("::0.1.2.3")));
        // The neighbours just outside both classes stay public.
        assert!(!is_forbidden_ip(ip("223.255.255.255")));
        assert!(!is_forbidden_ip(ip("2606:4700::1111")));
    }

    #[test]
    fn every_guard_keeps_its_verdict_and_text_per_address() {
        for &(raw, range, named) in GUARD_TABLE {
            let address = ip(raw);
            let url = match address {
                IpAddr::V4(v4) => format!("http://{v4}/"),
                IpAddr::V6(v6) => format!("http://[{v6}]/"),
            };
            assert_eq!(
                artwork_verdict(range),
                artwork_block_reason(address),
                "artwork verdict for {raw}"
            );
            for allow_private in [false, true] {
                let settings = settings_verdict(range, allow_private);
                let webhook = webhook_verdict(range, allow_private, named);
                let context = format!("{raw} with allow_private {allow_private}");
                assert_eq!(
                    settings,
                    EgressPolicy::new(allow_private).address_block_reason(address, GUARD_LABEL),
                    "settings address verdict for {context}"
                );
                assert_eq!(
                    settings,
                    settings_validation::egress_block_reason(&url, allow_private, GUARD_LABEL),
                    "settings url verdict for {context}"
                );
                assert_eq!(
                    webhook,
                    webhook_url::address_block_reason(address, allow_private),
                    "webhook address verdict for {context}"
                );
                let parsed = if allow_private {
                    SafeWebhookUrl::parse_allowing_private(&url)
                } else {
                    SafeWebhookUrl::parse(&url)
                };
                assert_eq!(
                    webhook,
                    parsed.err().map(|err| err.to_string()),
                    "webhook url verdict for {context}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_literal_internal_host_is_refused_before_any_dial() {
        let dir = TempDir::new().expect("tempdir");
        let cache = ArtworkCache::new(dir.path().to_path_buf());
        for literal in [
            "https://127.0.0.1/x.jpg",
            "https://169.254.169.254/latest/meta-data",
        ] {
            let url = url::Url::parse(literal).expect("url");
            let err = cache
                .resolve("literalHash", &url)
                .await
                .err()
                .expect("an internal literal is refused");
            assert_refused_as_non_public(&err);
        }
    }

    #[tokio::test]
    async fn a_name_resolving_to_a_private_address_at_connect_time_is_refused() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"JPEGBYTES".to_vec()))
            .expect(0)
            .mount(&server)
            .await;
        let dir = TempDir::new().expect("tempdir");
        let mut cache = ArtworkCache::new(dir.path().to_path_buf());
        cache.guard = EgressGuard::new(artwork_block_reason)
            .with_lookup(answering(&[(ART_HOST, "127.0.0.1")]));

        let err = cache
            .resolve("rebindHash", &art_host_url(&server, "/poster.jpg"))
            .await
            .err()
            .expect("a name resolving to loopback is never dialled");

        assert_refused_as_non_public(&err);
    }

    #[tokio::test]
    async fn the_fetch_connects_to_the_address_the_guard_judged() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/poster.jpg"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"JPEGBYTES".to_vec()))
            .expect(1)
            .mount(&server)
            .await;
        let dir = TempDir::new().expect("tempdir");
        let mut cache = ArtworkCache::new(dir.path().to_path_buf());
        cache.guard =
            EgressGuard::new(loopback_as_public).with_lookup(answering(&[(ART_HOST, "127.0.0.1")]));

        let stored = cache
            .resolve("judgedHash", &art_host_url(&server, "/poster.jpg"))
            .await
            .expect("the name the guard permitted is fetched from the address it judged");

        // content_type is left unchecked: the body alone shows the judged
        // address answered.
        assert_eq!(&b"JPEGBYTES"[..], &stored.bytes[..]);
    }

    #[tokio::test]
    async fn a_redirect_hop_resolving_to_a_private_address_is_refused() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/start.jpg"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", "https://image.tmdb.org/t/p/w500/x.jpg"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = TempDir::new().expect("tempdir");
        let mut cache = ArtworkCache::new(dir.path().to_path_buf());
        cache.guard = EgressGuard::new(loopback_as_public).with_lookup(answering(&[
            (ART_HOST, "127.0.0.1"),
            ("image.tmdb.org", "10.0.0.7"),
        ]));

        let err = cache
            .resolve("hopHash", &art_host_url(&server, "/start.jpg"))
            .await
            .err()
            .expect("an allowlisted hop resolving to a private address is never dialled");

        assert_refused_as_non_public(&err);
    }

    #[tokio::test]
    async fn a_wikimedia_redirect_to_its_thumbnail_host_is_followed() {
        // `Special:FilePath` with a width answers with a redirect to Wikimedia's
        // thumbnail host; the hop passes the allowlist and meets the address
        // guard like any allowlisted hop, which here refuses its private address.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/w/index.php"))
            .respond_with(ResponseTemplate::new(301).insert_header(
                "location",
                "https://thumb.wikimedia.org/wikipedia/commons/thumb/5/50/Tribe_2009.jpg/500px-Tribe_2009.jpg",
            ))
            .expect(1)
            .mount(&server)
            .await;
        let dir = TempDir::new().expect("tempdir");
        let mut cache = ArtworkCache::new(dir.path().to_path_buf());
        cache.guard = EgressGuard::new(loopback_as_public).with_lookup(answering(&[
            (ART_HOST, "127.0.0.1"),
            ("thumb.wikimedia.org", "10.0.0.7"),
        ]));

        let err = cache
            .resolve("thumbHash", &art_host_url(&server, "/w/index.php"))
            .await
            .err()
            .expect("the thumbnail hop is judged by the address guard");

        assert_refused_as_non_public(&err);
    }

    #[tokio::test]
    async fn fetch_refuses_a_redirect_to_a_non_allowlisted_host() {
        let server = MockServer::start().await;
        // Upstream 302s to an off-allowlist host; the manual redirect loop must
        // re-validate the Location and refuse it rather than follow it (SSRF).
        Mock::given(method("GET"))
            .and(path("/redir.jpg"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("location", "https://evil.example/x.jpg"),
            )
            .mount(&server)
            .await;
        let dir = TempDir::new().expect("tempdir");
        let cache = ArtworkCache::new(dir.path().to_path_buf()).allow_private_ips();
        let url = url::Url::parse(&format!("{}/redir.jpg", server.uri())).expect("url");
        match cache.resolve("rediHash", &url).await {
            Err(cider_common::error::CiderError::Upstream(_)) => {}
            _ => panic!("redirect to a non-allowlisted host must be refused as an upstream error"),
        }
    }

    #[tokio::test]
    async fn get_artwork_off_allowlist_is_400() {
        let dir = TempDir::new().expect("tempdir");
        let cache = ArtworkCache::new(dir.path().to_path_buf());
        let err = super::get_artwork(
            axum::extract::State(cache),
            HeaderMap::new(),
            AppQuery::new(super::ArtworkQuery {
                url: "https://evil.example/x.jpg".to_owned(),
                size: None,
            }),
        )
        .await
        .expect_err("off-allowlist host must be rejected");
        assert!(
            matches!(err, cider_common::error::CiderError::BadRequest(_)),
            "got {err:?}",
        );
    }

    #[tokio::test]
    async fn served_response_carries_immutable_cache_and_etag() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/a.png"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "image/png")
                    .set_body_bytes(b"PNG".to_vec()),
            )
            .mount(&server)
            .await;
        let dir = TempDir::new().expect("tempdir");
        let cache = ArtworkCache::new(dir.path().to_path_buf()).allow_private_ips();
        let url = url::Url::parse(&format!("{}/a.png", server.uri())).expect("url");
        let hash = cache_key(&url);
        let etag = format!("\"{hash}\"");
        let stored = cache.resolve(&hash, &url).await.expect("resolve");
        let resp = super::served_response(&stored, &etag);
        assert_eq!(
            "public, max-age=31536000, immutable",
            resp.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok())
                .expect("cache-control"),
        );
        assert_eq!(
            etag,
            resp.headers()
                .get(header::ETAG)
                .and_then(|v| v.to_str().ok())
                .expect("etag"),
        );
    }
}
