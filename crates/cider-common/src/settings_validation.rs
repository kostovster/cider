//! Pure write-boundary validators for the per-domain settings surfaces.

use std::net::{IpAddr, Ipv4Addr};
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
        classify_egress_address(ip, self.allow_private(), label)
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
/// As [`validate_egress_url`].
pub fn validate_plex_url(url: &str, allow_private: bool) -> Result<(), CiderError> {
    validate_egress_url(url, allow_private, PLEX_URL_LABEL)
}

/// Reject a Jellyfin base URL that is not a well-formed absolute `http(s)` URL
/// with a host, or whose IP-literal host is a blocked egress target.
///
/// # Errors
/// As [`validate_egress_url`].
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

/// Reject a base URL that is not a safe `http(s)` egress target.
///
/// Rejects a URL that is not a well-formed absolute `http(s)` URL with a host,
/// or whose IP-literal host is a blocked egress target. `label` names the field
/// in the rejection message (`"plex url"`, `"indexer url"`, …).
///
/// # Egress guard (SECURITY L1)
/// For an IP-literal host, gated on the `webhooks_settings.allow_private`
/// operator flag:
/// - **link-local / cloud-metadata** (IPv4 `169.254.0.0/16`, IPv6 `fe80::/10`)
///   are **always rejected** — no legitimate server lives there and the
///   metadata endpoint is the classic SSRF target.
/// - **unspecified / broadcast / multicast** (IPv4 `0.0.0.0/8`,
///   `255.255.255.255`, `224.0.0.0/4`; IPv6 `::`, `ff00::/8`) are **always
///   rejected** — no service answers on them, so a request naming one is either
///   a probe or a mistake.
/// - **loopback** (`127.0.0.0/8`, `::1`) and **private** (`10/8`, `172.16/12`,
///   `192.168/16`, CGNAT `100.64/10`, ULA `fc00::/7`) are rejected **unless
///   `allow_private` is set**.
///   These services legitimately run on loopback / the LAN, so an operator who
///   deploys them there opts in with the same flag the webhook egress uses; the
///   default-deny keeps an SSRF probe off the internal network when the operator
///   has not.
///
/// A hostname is judged here only when its answer is fixed by name: `localhost`
/// and every name under it (RFC 6761), with trailing dots and case folded, are
/// judged as the loopback address they always resolve to. Any other hostname
/// passes — its addresses are unknown until DNS resolves, so they are judged at
/// connect time by the HTTP client's egress guard (`cider_http::egress`).
///
/// # Errors
/// [`CiderError::LocalNetworkRefused`] on a loopback / private IP host or a
/// `localhost` name without `allow_private`; [`CiderError::BadRequest`] on a
/// malformed URL, a non-`http(s)` scheme, a missing host, or an IP host no
/// setting admits.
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
    match host {
        Host::Domain(name) => classify_egress_domain(name, allow_private, label),
        Host::Ipv4(addr) => classify_egress_address(IpAddr::V4(*addr), allow_private, label),
        Host::Ipv6(addr) => classify_egress_address(IpAddr::V6(*addr), allow_private, label),
    }
}

// `url` keeps trailing dots, and the resolver treats `localhost.` (or `localhost..`) as `localhost`, so every trailing dot is stripped before the reserved-name check; a name that is only dots is no host.
fn classify_egress_domain(name: &str, allow_private: bool, label: &str) -> Result<(), Refusal> {
    const LOCALHOST_NAME: &str = "localhost";
    const LOCALHOST_SUFFIX: &str = ".localhost";
    let lower = name.to_ascii_lowercase();
    let name = lower.trim_end_matches('.');
    if name.is_empty() {
        return Err(Refusal::Always(format!("{label} has no host")));
    }
    if name == LOCALHOST_NAME || name.ends_with(LOCALHOST_SUFFIX) {
        return classify_egress_address(IpAddr::V4(Ipv4Addr::LOCALHOST), allow_private, label);
    }
    Ok(())
}

// Loopback stays gated on `allow_private` because an indexer, download client, or Plex server legitimately runs on `127.0.0.1` here.
fn classify_egress_address(ip: IpAddr, allow_private: bool, label: &str) -> Result<(), Refusal> {
    match AddressClass::of(ip) {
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
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use crate::error::CiderError;

    use super::{
        DOWNLOAD_CLIENT_URL_CREDENTIALS_FIX, DOWNLOAD_CLIENT_URL_LABEL, EgressPolicy,
        JELLYFIN_API_KEY_SHAPE, JELLYFIN_URL_LABEL, MIN_CLEANUP_MARGIN_HOURS, duration_secs,
        effective_cleanup_margin_hours, egress_block_reason, refuse_url_credentials,
        validate_browse_root, validate_cleanup_margin, validate_egress_url,
        validate_jellyfin_api_key, validate_jellyfin_url, validate_nonzero_cadence,
        validate_plex_url, validate_workers,
    };

    const LAN_CLIENT: &str = "http://10.0.0.5:9091";

    #[test]
    fn a_stored_opt_in_reaches_every_clone_of_the_policy() {
        let policy = EgressPolicy::new(false);
        let seam = policy.clone();
        assert!(
            seam.block_reason(LAN_CLIENT, DOWNLOAD_CLIENT_URL_LABEL)
                .is_some(),
            "a seam holding a clone must refuse the LAN until the operator opts in",
        );

        policy.set_allow_private(true);

        assert_eq!(
            None,
            seam.block_reason(LAN_CLIENT, DOWNLOAD_CLIENT_URL_LABEL),
            "the clone reads the one shared cell, so a stored opt-in reaches it with no rebuild",
        );

        policy.set_allow_private(false);

        assert!(
            seam.block_reason(LAN_CLIENT, DOWNLOAD_CLIENT_URL_LABEL)
                .is_some(),
            "turning the opt-in back off must re-close the seam just as immediately",
        );
    }

    #[test]
    fn a_policy_built_without_an_opt_in_is_fail_closed() {
        assert!(
            EgressPolicy::default()
                .block_reason(LAN_CLIENT, DOWNLOAD_CLIENT_URL_LABEL)
                .is_some(),
            "the default policy must refuse the LAN, so a seam wired without the opt-in cannot \
             dial it",
        );
    }

    #[test]
    fn an_address_is_judged_exactly_as_a_url_with_that_literal_host() {
        use std::net::IpAddr;

        for (address, url) in [
            ("127.0.0.1", "http://127.0.0.1/x"),
            ("10.0.0.5", "http://10.0.0.5/x"),
            ("169.254.169.254", "http://169.254.169.254/x"),
            ("::1", "http://[::1]/x"),
            ("::ffff:127.0.0.1", "http://[::ffff:127.0.0.1]/x"),
            ("93.184.216.34", "http://93.184.216.34/x"),
        ] {
            let ip: IpAddr = address.parse().expect("a literal address parses");
            for allow_private in [false, true] {
                let policy = EgressPolicy::new(allow_private);
                assert_eq!(
                    policy.block_reason(url, DOWNLOAD_CLIENT_URL_LABEL),
                    policy.address_block_reason(ip, DOWNLOAD_CLIENT_URL_LABEL),
                    "{address} with allow_private={allow_private} gets the literal URL's verdict",
                );
            }
        }
    }

    #[test]
    fn workers_rejects_zero() {
        assert!(validate_workers(0).is_err());
    }

    #[test]
    fn workers_passes_a_valid_value() {
        assert_eq!(8, validate_workers(8).expect("stored"));
    }

    #[test]
    fn effective_cleanup_margin_floors_a_sub_floor_row() {
        assert_eq!(
            MIN_CLEANUP_MARGIN_HOURS,
            effective_cleanup_margin_hours(0),
            "a stored zero must read as the floor",
        );
        assert_eq!(
            MIN_CLEANUP_MARGIN_HOURS,
            effective_cleanup_margin_hours(-5),
            "a stored negative must read as the floor",
        );
    }

    #[test]
    fn effective_cleanup_margin_saturates_past_u32() {
        assert_eq!(
            u32::MAX,
            effective_cleanup_margin_hours(i64::MAX),
            "an oversized stored margin must saturate upward, never collapse",
        );
    }

    #[test]
    fn cleanup_margin_rejects_zero_hours() {
        assert!(
            validate_cleanup_margin(0).is_err(),
            "a zero margin deletes the moment the watch quorum flips",
        );
    }

    #[test]
    fn cleanup_margin_passes_a_valid_value() {
        assert_eq!(48, validate_cleanup_margin(48).expect("stored"));
        assert_eq!(1, validate_cleanup_margin(1).expect("the floor stores"));
    }

    #[test]
    fn nonzero_cadence_rejects_zero() {
        assert!(validate_nonzero_cadence(0, "rss_min_recheck_secs").is_err());
    }

    #[test]
    fn nonzero_cadence_passes_any_positive_value() {
        assert_eq!(
            1,
            validate_nonzero_cadence(1, "episode_sync_horizon_secs").expect("stored"),
        );
    }

    #[test]
    fn duration_secs_passes_through() {
        assert_eq!(
            3_600,
            duration_secs(3_600, "stall_ttl_secs").expect("stored")
        );
    }

    #[test]
    fn plex_url_rejects_a_non_url() {
        assert!(validate_plex_url("not a url", true).is_err());
    }

    #[test]
    fn plex_url_rejects_ipv6_link_local() {
        assert!(validate_plex_url("http://[fe80::1]:32400", false).is_err());
        assert!(validate_plex_url("http://[fe80::1]:32400", true).is_err());
    }

    #[test]
    fn plex_url_loopback_is_gated_on_allow_private() {
        assert!(validate_plex_url("http://127.0.0.1:32400", false).is_err());
        assert!(validate_plex_url("http://127.0.0.1:32400", true).is_ok());
        assert!(validate_plex_url("http://[::1]:32400", false).is_err());
        assert!(validate_plex_url("http://[::1]:32400", true).is_ok());
    }

    #[test]
    fn plex_url_private_lan_is_gated_on_allow_private() {
        for raw in [
            "http://192.168.1.20:32400",
            "http://10.0.0.5:32400",
            "http://172.16.0.1:32400",
        ] {
            assert!(validate_plex_url(raw, false).is_err(), "must gate {raw}");
            assert!(
                validate_plex_url(raw, true).is_ok(),
                "must allow {raw} opted-in"
            );
        }
    }

    #[test]
    fn plex_url_cgnat_is_gated_on_allow_private() {
        // The Plex leg wraps the shared classifier, so the CGNAT widening
        // reaches it too — including at boot, where a gated stored URL refuses
        // startup exactly as an RFC1918 one already does.
        assert!(validate_plex_url("http://100.64.0.10:32400", false).is_err());
        assert!(validate_plex_url("http://100.64.0.10:32400", true).is_ok());
    }

    #[test]
    fn a_jellyfin_api_key_of_32_hex_digits_is_accepted() {
        validate_jellyfin_api_key("0123456789abcdef0123456789abcdef")
            .expect("a dashboard key has the right shape");
    }

    #[test]
    fn a_jellyfin_api_key_that_cannot_ride_the_auth_header_is_rejected() {
        for key in [
            "",
            "abc\"def",
            "abc\\def",
            "abc,def",
            "abc def",
            " abcdef",
            "abc\tdef",
            "abc\u{a0}def",
            "abc\ndef",
            "abc\u{7f}def",
            "abc\u{e9}def",
        ] {
            assert_eq!(
                Some(JELLYFIN_API_KEY_SHAPE.to_owned()),
                validate_jellyfin_api_key(key).err().map(|err| match err {
                    CiderError::BadRequest(message) => message,
                    other => panic!("{key:?} must be a 400, got {other:?}"),
                }),
                "{key:?} must be refused with the plain sentence",
            );
        }
    }

    #[test]
    fn jellyfin_url_label_names_jellyfin() {
        let err = validate_jellyfin_url("http://169.254.169.254:8096", true)
            .expect_err("a cloud-metadata host must reject");
        assert!(
            matches!(&err, CiderError::BadRequest(msg) if msg.starts_with(JELLYFIN_URL_LABEL)),
            "the rejection names the Jellyfin URL, got {err:?}"
        );
        assert!(
            JELLYFIN_URL_LABEL.contains("jellyfin"),
            "the label names Jellyfin: {JELLYFIN_URL_LABEL}"
        );
    }

    #[test]
    fn a_link_local_jellyfin_url_is_rejected_even_with_allow_private() {
        for raw in [
            "http://169.254.169.254:8096",
            "http://[fe80::1]:8096",
            "http://[::ffff:169.254.169.254]:8096",
        ] {
            assert!(
                validate_jellyfin_url(raw, false).is_err(),
                "must reject {raw}"
            );
            assert!(
                validate_jellyfin_url(raw, true).is_err(),
                "must reject {raw} even opted-in"
            );
        }
    }

    #[test]
    fn a_loopback_jellyfin_url_needs_allow_private() {
        for raw in [
            "http://127.0.0.1:8096",
            "http://[::1]:8096",
            "http://192.168.1.20:8096",
        ] {
            assert!(
                validate_jellyfin_url(raw, false).is_err(),
                "must gate {raw}"
            );
            assert!(
                validate_jellyfin_url(raw, true).is_ok(),
                "must allow {raw} opted-in"
            );
        }
    }

    #[test]
    fn localhost_is_judged_as_loopback_for_jellyfin() {
        for raw in ["http://localhost:8096/", "http://jellyfin.localhost./"] {
            let refused = validate_jellyfin_url(raw, false)
                .expect_err("a localhost name is refused without the opt-in");
            assert!(
                refused.to_string().contains("loopback"),
                "{raw} is refused as the loopback address it names: {refused}",
            );
            assert!(
                validate_jellyfin_url(raw, true).is_ok(),
                "{raw} is allowed opted-in, as 127.0.0.1 is"
            );
        }
    }

    #[test]
    fn egress_url_folds_ipv4_compatible_literals_into_the_v4_rules() {
        // The deprecated `::a.b.c.d` form (RFC 4291 §2.5.5.1) is a v4 address in
        // v6 clothing; classifying it as a plain v6 host would let every v4 rule
        // be bypassed by rewriting the literal.
        for (raw, opted_in_passes) in [
            ("http://[::7f00:1]/", true),     // 127.0.0.1
            ("http://[::a00:5]/", true),      // 10.0.0.5
            ("http://[::6440:1]/", true),     // 100.64.0.1
            ("http://[::a9fe:a9fe]/", false), // 169.254.169.254, never allowed
        ] {
            assert!(
                validate_egress_url(raw, false, "indexer url").is_err(),
                "must reject {raw}"
            );
            assert_eq!(
                opted_in_passes,
                validate_egress_url(raw, true, "indexer url").is_ok(),
                "opted-in verdict for {raw}",
            );
        }
    }

    #[test]
    fn egress_url_keeps_bare_ipv6_unspecified_and_loopback_out_of_the_v4_rules() {
        // `::` and `::1` are v6 addresses in their own right, not embedded v4 —
        // folding them would read them as 0.0.0.0 / 0.0.0.1 and apply the
        // always-reject "this host" rule to what is really v6 loopback.
        assert!(validate_egress_url("http://[::]:8080/", true, "indexer url").is_err());
        assert!(validate_egress_url("http://[::1]:8080/", false, "indexer url").is_err());
        assert!(
            validate_egress_url("http://[::1]:8080/", true, "indexer url").is_ok(),
            "v6 loopback stays gated on the opt-in, never always-rejected",
        );
    }

    #[test]
    fn plex_url_ula_is_gated_on_allow_private() {
        assert!(validate_plex_url("http://[fd00::1]:32400", false).is_err());
        assert!(validate_plex_url("http://[fd00::1]:32400", true).is_ok());
    }

    #[test]
    fn plex_url_rejects_ipv4_mapped_metadata_even_opted_in() {
        // ::ffff:169.254.169.254 must fold to v4 and hit the always-reject path.
        assert!(validate_plex_url("http://[::ffff:169.254.169.254]:32400", true).is_err());
    }

    #[test]
    fn plex_url_allows_a_public_address_without_opt_in() {
        assert!(validate_plex_url("http://plex.example.com:32400", false).is_ok());
        assert!(validate_plex_url("http://[2606:4700:4700::1111]:32400", false).is_ok());
    }

    #[test]
    fn egress_url_names_the_supplied_label_in_the_error() {
        let err = validate_egress_url("http://169.254.169.254/", false, "indexer url")
            .expect_err("metadata host must reject");
        assert!(
            matches!(&err, CiderError::BadRequest(msg) if msg.starts_with("indexer url")),
            "message must carry the label, got {err:?}"
        );
    }

    #[test]
    fn egress_block_reason_is_none_when_permitted_and_carries_the_guard_wording_when_not() {
        assert_eq!(
            None,
            egress_block_reason("http://127.0.0.1:8082", true, DOWNLOAD_CLIENT_URL_LABEL),
            "an opted-in loopback client is permitted, so there is no reason to report"
        );
        let reason = egress_block_reason("http://127.0.0.1:8082", false, DOWNLOAD_CLIENT_URL_LABEL)
            .expect("a loopback client without the opt-in must be blocked");
        let rejection =
            validate_egress_url("http://127.0.0.1:8082", false, DOWNLOAD_CLIENT_URL_LABEL)
                .expect_err("the same url must fail the guard");
        assert!(
            matches!(&rejection, CiderError::LocalNetworkRefused(message) if *message == reason),
            "the reported reason must be the guard's own wording verbatim, got {reason:?}"
        );
    }

    #[test]
    fn only_a_refusal_the_switch_lifts_is_the_local_network_s() {
        #[derive(Debug, PartialEq, Eq)]
        enum Verdict {
            Admitted,
            Local,
            Refused,
        }
        for (raw, expected) in [
            ("http://192.168.1.20:8080", Verdict::Local),
            ("http://10.0.0.5:9091", Verdict::Local),
            ("http://172.16.0.1/", Verdict::Local),
            ("http://100.64.0.1/", Verdict::Local),
            ("http://127.0.0.1:8082", Verdict::Local),
            ("http://2130706433/", Verdict::Local),
            ("http://localhost:8082", Verdict::Local),
            ("http://api.localhost./", Verdict::Local),
            ("http://[::1]:8080/", Verdict::Local),
            ("http://[fd00::1]/", Verdict::Local),
            ("http://[::ffff:192.168.1.20]/", Verdict::Local),
            ("http://[::7f00:1]/", Verdict::Local),
            ("http://169.254.169.254/", Verdict::Refused),
            ("http://[::ffff:169.254.169.254]/", Verdict::Refused),
            ("http://[::a9fe:a9fe]/", Verdict::Refused),
            ("http://2852039166/", Verdict::Refused),
            ("http://[fe80::1]/", Verdict::Refused),
            ("http://0.0.0.0/", Verdict::Refused),
            ("http://[::]/", Verdict::Refused),
            ("http://224.0.0.1/", Verdict::Refused),
            ("http://[ff02::1]/", Verdict::Refused),
            ("ftp://192.168.1.20/", Verdict::Refused),
            ("192.168.1.20:8080", Verdict::Refused),
            ("http://../", Verdict::Refused),
            ("http://93.184.216.34/", Verdict::Admitted),
            ("http://qbittorrent:8080/", Verdict::Admitted),
        ] {
            let verdict = match validate_egress_url(raw, false, DOWNLOAD_CLIENT_URL_LABEL) {
                Ok(()) => Verdict::Admitted,
                Err(CiderError::LocalNetworkRefused(_)) => Verdict::Local,
                Err(CiderError::BadRequest(_)) => Verdict::Refused,
                Err(other) => panic!("{raw}: an egress refusal is a 400, got {other:?}"),
            };
            assert_eq!(
                (expected == Verdict::Local, false),
                (
                    EgressPolicy::new(false).refuses_as_local(raw),
                    EgressPolicy::new(true).refuses_as_local(raw)
                ),
                "{raw}: the policy tells the same refusals, and none once opted in",
            );
            assert_eq!(expected, verdict, "{raw}");
        }
    }

    #[test]
    fn egress_url_applies_the_same_classification_as_plex() {
        // Always-reject metadata regardless of opt-in.
        assert!(validate_egress_url("http://169.254.169.254/", false, "indexer url").is_err());
        assert!(validate_egress_url("http://169.254.169.254/", true, "indexer url").is_err());
        // Loopback / RFC1918 gated on allow_private.
        assert!(
            validate_egress_url("http://127.0.0.1:8080", false, "download-client url").is_err()
        );
        assert!(validate_egress_url("http://127.0.0.1:8080", true, "download-client url").is_ok());
        assert!(validate_egress_url("http://10.0.0.5:9091", false, "download-client url").is_err());
        assert!(validate_egress_url("http://10.0.0.5:9091", true, "download-client url").is_ok());
        // Non-http scheme and public host.
        assert!(validate_egress_url("ftp://host/x", true, "indexer url").is_err());
        assert!(validate_egress_url("https://indexer.example.com", false, "indexer url").is_ok());
    }

    #[test]
    fn egress_url_cgnat_is_gated_on_allow_private() {
        for raw in [
            "http://100.64.0.1:9117/",
            "http://100.100.0.1:9117/",
            "http://100.127.255.254:9117/",
        ] {
            assert!(
                validate_egress_url(raw, false, "indexer url").is_err(),
                "must gate {raw}"
            );
            assert!(
                validate_egress_url(raw, true, "indexer url").is_ok(),
                "must allow {raw} opted-in"
            );
        }
        // The neighbours outside 100.64.0.0/10 stay public.
        assert!(validate_egress_url("http://100.63.255.255/", false, "indexer url").is_ok());
        assert!(validate_egress_url("http://100.128.0.0/", false, "indexer url").is_ok());
    }

    #[test]
    fn egress_url_always_rejects_unroutable_classes() {
        for raw in [
            "http://0.0.0.0:8080/",
            "http://0.1.2.3:8080/",
            "http://255.255.255.255/",
            "http://224.0.0.1/",
            "http://239.255.255.250:1900/",
            "http://[::]:8080/",
            "http://[ff02::1]:8080/",
        ] {
            assert!(
                validate_egress_url(raw, false, "indexer url").is_err(),
                "must reject {raw}"
            );
            assert!(
                validate_egress_url(raw, true, "indexer url").is_err(),
                "must reject {raw} even opted-in"
            );
        }
    }

    #[test]
    fn egress_url_judges_localhost_names_as_loopback() {
        for raw in [
            "http://localhost:8080/",
            "http://LocalHost./",
            "http://localhost../",
            "http://foo.localhost/",
            "http://api.foo.localhost./",
        ] {
            let refused = validate_egress_url(raw, false, "indexer url")
                .expect_err("a localhost name is refused without the opt-in");
            assert!(
                refused.to_string().contains("loopback"),
                "{raw} is refused as the loopback address it names: {refused}",
            );
            assert!(
                validate_egress_url(raw, true, "indexer url").is_ok(),
                "{raw} is allowed opted-in, as 127.0.0.1 is"
            );
        }
        assert!(
            validate_egress_url("http://notlocalhost/", false, "indexer url").is_ok(),
            "only the reserved name and names under it are loopback"
        );
    }

    #[test]
    fn egress_url_rejects_a_host_of_only_dots() {
        assert!(
            validate_egress_url("http://../", true, "indexer url").is_err(),
            "a host of only dots names no host and is refused even opted-in"
        );
    }

    #[test]
    fn egress_url_judges_the_canonical_form_of_every_ipv4_spelling() {
        for raw in [
            "http://2130706433/",
            "http://0177.0.0.1/",
            "http://0x7f.0.0.1/",
            "http://0x7f000001/",
            "http://127.1/",
        ] {
            assert!(
                validate_egress_url(raw, false, "indexer url").is_err(),
                "{raw} is 127.0.0.1 and is refused without the opt-in"
            );
            assert!(
                validate_egress_url(raw, true, "indexer url").is_ok(),
                "{raw} is 127.0.0.1 and is allowed opted-in"
            );
        }
        for raw in [
            "http://2852039166/",
            "http://0xa9fea9fe/",
            "http://0251.254.169.254/",
        ] {
            assert!(
                validate_egress_url(raw, true, "indexer url").is_err(),
                "{raw} is 169.254.169.254 and is refused even opted-in"
            );
        }
    }

    #[test]
    fn browse_root_rejects_a_relative_path() {
        assert!(validate_browse_root("data/movies").is_err());
    }

    #[test]
    fn browse_root_rejects_parent_traversal() {
        assert!(validate_browse_root("/data/../etc").is_err());
    }

    #[test]
    fn browse_root_rejects_empty() {
        assert!(validate_browse_root("   ").is_err());
    }

    #[test]
    fn browse_root_accepts_an_absolute_path() {
        assert!(validate_browse_root("/data/movies").is_ok());
    }

    #[test]
    fn a_url_with_a_username_or_password_is_refused_with_the_fix() {
        for url in [
            "http://user:pass@client.example:8080",
            "http://user@client.example:8080",
            "http://:pass@client.example:8080",
        ] {
            let err = refuse_url_credentials(
                url,
                DOWNLOAD_CLIENT_URL_LABEL,
                DOWNLOAD_CLIENT_URL_CREDENTIALS_FIX,
            )
            .expect_err("a URL carrying userinfo is refused");
            assert_eq!(
                "bad request: download-client url must not contain a username or password; \
                 set the client's credentials under Auth instead",
                err.to_string(),
                "{url} is refused with the sentence naming the fix"
            );
        }
    }

    #[test]
    fn a_url_without_userinfo_passes_the_credentials_check() {
        for url in [
            "http://client.example:8080",
            "http://@client.example:8080/a@b",
        ] {
            assert!(
                refuse_url_credentials(url, DOWNLOAD_CLIENT_URL_LABEL, "x").is_ok(),
                "{url} carries no username or password, so it passes"
            );
        }
    }

    #[test]
    fn a_malformed_url_is_refused_by_the_credentials_check_as_invalid() {
        let err = refuse_url_credentials("not a url", DOWNLOAD_CLIENT_URL_LABEL, "x")
            .expect_err("a malformed URL is refused");
        assert_eq!(
            "bad request: download-client url is not a valid url",
            err.to_string(),
            "a malformed URL is refused as invalid, never echoed"
        );
    }

    // The dial guards and boot judge a stored URL through the egress classifier
    // alone, so a row already stored with userinfo keeps working.
    #[test]
    fn the_egress_classifier_still_accepts_a_url_with_userinfo() {
        assert_eq!(
            None,
            EgressPolicy::new(false).block_reason(
                "http://user:pass@client.example:8080",
                DOWNLOAD_CLIENT_URL_LABEL
            ),
        );
        assert!(
            validate_egress_url("http://user:pass@plex.example:32400", false, "plex url").is_ok()
        );
    }
}
