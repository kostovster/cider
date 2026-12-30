//! Pure write-boundary validators for the per-domain settings surfaces.

use std::net::IpAddr;
use std::path::{Component, Path};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use url::Host;

use crate::egress::AddressClass;
use crate::error::CiderError;

/// Floor (hours) for `cleanup_settings.margin_hours` — the safety margin the
/// watched-media cleanup waits past the last qualifying watch before it deletes.
///
/// The smallest margin that is still a margin: a stored `0` collapses the guard
/// and makes deletion immediate, while any positive value is an operator policy
/// choice this floor must not override.
pub const MIN_CLEANUP_MARGIN_HOURS: u32 = 1;

/// The cleanup margin actually in force for a stored row.
///
/// Clamped up to [`MIN_CLEANUP_MARGIN_HOURS`], saturating upward past `u32` —
/// a longer wait is the safe direction for an irreversible deletion.
#[must_use]
pub fn effective_cleanup_margin_hours(stored: i64) -> u32 {
    u32::try_from(stored.max(i64::from(MIN_CLEANUP_MARGIN_HOURS))).unwrap_or(u32::MAX)
}

/// The [`validate_egress_url`] label for the Plex server URL.
pub const PLEX_URL_LABEL: &str = "plex url";

/// The [`validate_egress_url`] label for the Jellyfin server URL.
pub const JELLYFIN_URL_LABEL: &str = "jellyfin url";

/// The [`validate_egress_url`] label for an indexer base URL.
pub const INDEXER_URL_LABEL: &str = "indexer url";

/// The [`validate_egress_url`] label for a download-client base URL.
pub const DOWNLOAD_CLIENT_URL_LABEL: &str = "download-client url";

/// The [`validate_egress_url`] label for the URL of the models that make
/// subtitles.
pub const MODELS_URL_LABEL: &str = "models url";

/// The [`refuse_url_credentials`] fix for a Plex server URL.
pub const PLEX_URL_CREDENTIALS_FIX: &str = "put the Plex token in the Plex token field instead";

/// The [`refuse_url_credentials`] fix for a Jellyfin server URL.
pub const JELLYFIN_URL_CREDENTIALS_FIX: &str =
    "put the Jellyfin API key in the Jellyfin API key field instead";

/// The [`refuse_url_credentials`] fix for an indexer base URL.
pub const INDEXER_URL_CREDENTIALS_FIX: &str =
    "set the indexer's credentials under Authentication instead";

/// The [`refuse_url_credentials`] fix for a download-client base URL.
pub const DOWNLOAD_CLIENT_URL_CREDENTIALS_FIX: &str =
    "set the client's credentials under Auth instead";

/// The [`refuse_url_credentials`] fix for the URL of the models that make
/// subtitles.
pub const MODELS_URL_CREDENTIALS_FIX: &str = "put the models' API key in the API key field instead";

// Memory ordering for the one independent flag `EgressPolicy` holds. No other
// state's visibility rides on it, and a reader that races a flip guards with the
// previous verdict for one more read, so the cheapest ordering suffices.
const POLICY_ORDERING: Ordering = Ordering::Relaxed;

/// The operator's egress opt-in, carried to the seams that dial a stored URL at
/// runtime rather than re-derived from a loose `bool` at each of them.
///
/// A **live handle**, not a snapshot: every clone shares one cell.
///
/// [`Default`] is **fail-closed** (`allow_private` off): a seam constructed
/// without the operator's opt-in refuses a loopback / RFC1918 / CGNAT / ULA host
/// instead of silently dialling the LAN.
#[derive(Debug, Default, Clone)]
pub struct EgressPolicy {
    allow_private: Arc<AtomicBool>,
}

impl EgressPolicy {
    /// The policy for an operator who has (or has not) opted into private-host
    /// egress — the `webhooks_settings.allow_private` toggle. Seeds a fresh cell; hand
    /// out clones so every seam shares it.
    #[must_use]
    pub fn new(allow_private: bool) -> Self {
        Self {
            allow_private: Arc::new(AtomicBool::new(allow_private)),
        }
    }

    /// Whether private-host egress is permitted right now.
    #[must_use]
    pub fn allow_private(&self) -> bool {
        self.allow_private.load(POLICY_ORDERING)
    }

    /// Publish a new opt-in to every holder of this handle.
    ///
    /// Callers store only once the value is persisted, so a failed write never
    /// swaps the policy the running process enforces.
    pub fn set_allow_private(&self, allow_private: bool) {
        self.allow_private.store(allow_private, POLICY_ORDERING);
    }

    /// The reason this policy refuses `url`, or `None` when it permits it.
    /// `label` names the field in the rejection, as [`validate_egress_url`]
    /// renders it.
    #[must_use]
    pub fn block_reason(&self, url: &str, label: &str) -> Option<String> {
        egress_block_reason(url, self.allow_private(), label)
    }

    /// Whether this policy refuses `url` and the operator's opt-in alone would
    /// admit it. Always false for a hostname that is not `localhost`, whose
    /// addresses are judged when it resolves.
    #[must_use]
    pub fn refuses_as_local(&self, url: &str) -> bool {
        matches!(
            classify_egress_url(url, self.allow_private(), ""),
            Err(Refusal::Local(_))
        )
    }

    /// The reason this policy refuses a connection to the address `ip`, or
    /// `None` when it permits it — the verdict [`Self::block_reason`] gives a
    /// URL whose host is that literal address, for a guard that resolves a
    /// hostname and must judge every address it resolves to.
    #[must_use]
    pub fn address_block_reason(&self, ip: IpAddr, label: &str) -> Option<String> {
        classify_egress_class(AddressClass::of(ip), self.allow_private(), label)
            .err()
            .map(Refusal::into_reason)
    }
}

enum Refusal {
    // Only the operator's local-network switch stands in the way.
    Local(String),
    // No setting admits it.
    Always(String),
}

impl Refusal {
    fn into_reason(self) -> String {
        match self {
            Self::Local(reason) | Self::Always(reason) => reason,
        }
    }
}

impl From<Refusal> for CiderError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Local(reason) => Self::LocalNetworkRefused(reason),
            Refusal::Always(reason) => Self::BadRequest(reason),
        }
    }
}

// Convert a duration in seconds into the `i64` storage takes, rejecting an implausibly large value rather than wrapping it.
pub(crate) fn secs_to_i64(secs: u64, field: &str) -> Result<i64, CiderError> {
    i64::try_from(secs).map_err(|_overflow| CiderError::BadRequest(format!("{field} is too large")))
}

/// The event-bus worker count, validated at the write boundary: zero is a hard
/// error (a zero-worker bus is a dead event bus that delivers nothing).
///
/// # Errors
/// [`CiderError::BadRequest`] when the count is zero or too large for `i64`.
pub fn validate_workers(workers: u64) -> Result<i64, CiderError> {
    if workers == 0 {
        return Err(CiderError::BadRequest(
            "workers must be non-zero".to_owned(),
        ));
    }
    secs_to_i64(workers, "workers")
}

/// The watched-media cleanup safety margin, validated at the write boundary.
///
/// A sub-floor margin is a hard error rather than a silent clamp: this is
/// the last guard before an irreversible deletion, so an operator who asks for no
/// margin is told, not quietly handed one.
///
/// # Errors
/// [`CiderError::BadRequest`] when the margin is below
/// [`MIN_CLEANUP_MARGIN_HOURS`].
pub fn validate_cleanup_margin(hours: u32) -> Result<i64, CiderError> {
    if hours < MIN_CLEANUP_MARGIN_HOURS {
        return Err(CiderError::BadRequest(format!(
            "margin_hours must be at least {MIN_CLEANUP_MARGIN_HOURS}"
        )));
    }
    Ok(i64::from(hours))
}

/// A webhook cadence that only rejects zero (no floor above it).
///
/// A zero-period window/sleep would busy-spin or defeat the per-series
/// re-search / episode-sync gate, so it is a hard error, but any positive value
/// is honoured verbatim.
///
/// # Errors
/// [`CiderError::BadRequest`] when the cadence is zero or too large for `i64`.
pub fn validate_nonzero_cadence(secs: u64, field: &str) -> Result<i64, CiderError> {
    if secs == 0 {
        return Err(CiderError::BadRequest(format!("{field} must be non-zero")));
    }
    secs_to_i64(secs, field)
}

/// A plain (non-guarded) duration in seconds, converted to storage's `i64`.
///
/// # Errors
/// [`CiderError::BadRequest`] when the value is too large for `i64`.
pub fn duration_secs(secs: u64, field: &str) -> Result<i64, CiderError> {
    secs_to_i64(secs, field)
}

/// Reject a Plex base URL that is not a well-formed absolute `http(s)` URL with
/// a host, or whose IP-literal host is a blocked egress target.
///
/// Plex servers are commonly plain `http` on the LAN, so `https`
/// is not required (unlike the artwork allowlist).
///
/// # Errors
/// [`CiderError::LocalNetworkRefused`] for a host only `allow_private` would
/// admit; [`CiderError::BadRequest`] for any other refused one or a bad URL.
pub fn validate_plex_url(url: &str, allow_private: bool) -> Result<(), CiderError> {
    validate_egress_url(url, allow_private, PLEX_URL_LABEL)
}

/// Reject a Jellyfin base URL that is not a well-formed absolute `http(s)` URL
/// with a host, or whose IP-literal host is a blocked egress target.
///
/// # Errors
/// [`CiderError::LocalNetworkRefused`] for a host only `allow_private` would
/// admit; [`CiderError::BadRequest`] for any other refused one or a bad URL.
pub fn validate_jellyfin_url(url: &str, allow_private: bool) -> Result<(), CiderError> {
    validate_egress_url(url, allow_private, JELLYFIN_URL_LABEL)
}

/// What a Jellyfin API key of the wrong shape is refused with. It never quotes
/// the key.
pub const JELLYFIN_API_KEY_SHAPE: &str = "paste the Jellyfin API key exactly as Jellyfin shows it under \
     Dashboard, API Keys, with no spaces, quotes, commas or backslashes";

/// Reject a Jellyfin API key Jellyfin's quoted `Token="<key>"` cannot carry.
///
/// A key is accepted only when it is non-empty and every character is visible
/// ASCII (`!` to `~`) other than `"`, `\` and `,`.
///
/// # Errors
/// [`CiderError::BadRequest`] reading [`JELLYFIN_API_KEY_SHAPE`].
pub fn validate_jellyfin_api_key(key: &str) -> Result<(), CiderError> {
    let unsendable = |c: char| !c.is_ascii_graphic() || matches!(c, '"' | '\\' | ',');
    if key.is_empty() || key.chars().any(unsendable) {
        return Err(CiderError::BadRequest(JELLYFIN_API_KEY_SHAPE.to_owned()));
    }
    Ok(())
}

/// What an API key of the models that make subtitles is refused with when no
/// request header can carry it. It never quotes the key.
pub const MODELS_API_KEY_SHAPE: &str =
    "paste the models' API key exactly as the server shows it, with no spaces";

/// Reject an API key of the models unless it is non-empty and every character
/// is visible ASCII (`!` to `~`).
///
/// # Errors
/// [`CiderError::BadRequest`] reading [`MODELS_API_KEY_SHAPE`].
pub fn validate_models_api_key(key: &str) -> Result<(), CiderError> {
    if !key.is_empty() && key.chars().all(|c| c.is_ascii_graphic()) {
        Ok(())
    } else {
        Err(CiderError::BadRequest(MODELS_API_KEY_SHAPE.to_owned()))
    }
}

/// Reject a base URL that is not a safe `http(s)` egress target.
///
/// `label` names the field in the message. A hostname other than `localhost`
/// passes: its addresses are judged when it resolves.
///
/// # Errors
/// [`CiderError::LocalNetworkRefused`] for a host only `allow_private` would
/// admit; [`CiderError::BadRequest`] for any other refused one or a bad URL.
pub fn validate_egress_url(url: &str, allow_private: bool, label: &str) -> Result<(), CiderError> {
    classify_egress_url(url, allow_private, label).map_err(CiderError::from)
}

/// Why `url` is refused as an egress target, or `None` when it is permitted.
pub fn egress_block_reason(url: &str, allow_private: bool, label: &str) -> Option<String> {
    classify_egress_url(url, allow_private, label)
        .err()
        .map(Refusal::into_reason)
}

/// Reject a URL that carries a username or password, naming `fix` as the way
/// to supply the credential instead.
///
/// # Errors
/// [`CiderError::BadRequest`] on a malformed URL, or one with a username or a
/// password.
pub fn refuse_url_credentials(url: &str, label: &str, fix: &str) -> Result<(), CiderError> {
    use url::Url;

    let parsed = Url::parse(url)
        .map_err(|_err| CiderError::BadRequest(format!("{label} is not a valid url")))?;
    if parsed.username().is_empty() && parsed.password().is_none() {
        Ok(())
    } else {
        Err(CiderError::BadRequest(format!(
            "{label} must not contain a username or password; {fix}"
        )))
    }
}

fn classify_egress_url(url: &str, allow_private: bool, label: &str) -> Result<(), Refusal> {
    let parsed = url::Url::parse(url)
        .map_err(|_err| Refusal::Always(format!("{label} is not a valid url")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(Refusal::Always(format!(
            "{label} scheme must be http or https"
        )));
    }
    parsed.host().map_or_else(
        || Err(Refusal::Always(format!("{label} has no host"))),
        |host| classify_egress_host(&host, allow_private, label),
    )
}

// Any other domain passes (its address is unknown until DNS resolves).
fn classify_egress_host(
    host: &Host<&str>,
    allow_private: bool,
    label: &str,
) -> Result<(), Refusal> {
    // `url` keeps trailing dots, so a name of only dots arrives as a host.
    if matches!(host, Host::Domain(name) if name.trim_end_matches('.').is_empty()) {
        return Err(Refusal::Always(format!("{label} has no host")));
    }
    AddressClass::of_host(host).map_or(Ok(()), |class| {
        classify_egress_class(class, allow_private, label)
    })
}

// Loopback stays gated on `allow_private` because an indexer, download client, or Plex server legitimately runs on `127.0.0.1` here.
fn classify_egress_class(
    class: AddressClass,
    allow_private: bool,
    label: &str,
) -> Result<(), Refusal> {
    match class {
        AddressClass::LinkLocal => Err(Refusal::Always(format!(
            "{label} host must not be a link-local or cloud-metadata address"
        ))),
        AddressClass::Unroutable => Err(Refusal::Always(format!(
            "{label} host must not be an unspecified, broadcast, or multicast address"
        ))),
        class if class.is_local() && !allow_private => Err(Refusal::Local(format!(
            "{label} host must not be a loopback or private address unless \
             Allow local-network addresses is turned on in Settings → Network"
        ))),
        AddressClass::Loopback | AddressClass::Private | AddressClass::Public => Ok(()),
    }
}

/// Validate one declared browse root at the write boundary.
///
/// Enforces the structural invariants the `/api/fs/browse` consumer's stage-1
/// lexical confinement relies on: a root must be a non-empty absolute path with
/// no `..` component. On-disk existence and
/// symlink canonicalisation are deliberately left to the consumer — a
/// root may legitimately not yet exist or be mounted when it is declared.
///
/// # Errors
/// [`CiderError::BadRequest`] naming the offending root on an empty, relative,
/// or `..`-carrying path.
pub fn validate_browse_root(root: &str) -> Result<(), CiderError> {
    if root.trim().is_empty() {
        return Err(CiderError::BadRequest(
            "a browse root must not be empty".to_owned(),
        ));
    }
    let path = Path::new(root);
    if !path.is_absolute() {
        return Err(CiderError::BadRequest(format!(
            "browse root `{root}` must be an absolute path"
        )));
    }
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(CiderError::BadRequest(format!(
            "browse root `{root}` must not contain `..`"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
