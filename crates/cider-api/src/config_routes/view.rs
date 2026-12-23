//! Wire-format DTOs for the indexer / download-client config routes.
//!
//! The storage records ([`IndexerRecord`], [`DownloadClientRecord`]) carry
//! decrypted plaintext secrets and deliberately do NOT derive `Serialize`.
//! These response *views* omit the secret values entirely and expose only a
//! presence flag (`has_secret`, `has_password`, …) plus a kind discriminator.
//! Create / update request bodies accept the plaintext secrets — that is the
//! write path — but no response type can ever serialise a secret, by
//! construction.

use std::fmt;
use std::num::NonZeroU32;

use cider_common::config::SECRET_DISPLAY;
use cider_core::{
    ApiKeyCredential, CaptchaCookieCredential, FormLoginCredential, Health, IndexerAuth,
    IndexerCategory, IndexerTimeout, SessionCookieCredential,
};
use cider_search::SourceCauseView;
use cider_storage::{
    DownloadClientRecord, FormLoginUpdate, IndexerRecord, IndexerUpdate, PathMappingPair, SitOut,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Wire shape of one remote (container) → local (host) download-path mapping.
///
/// Mirrors `cider_storage::PathMappingPair` on the API surface so the storage
/// type need not carry a utoipa derive. Pure data-transfer type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PathMappingView {
    /// The path prefix the download client reports (container view).
    pub remote: String,
    /// The path prefix cider reads from on the host.
    pub local: String,
}

impl From<PathMappingPair> for PathMappingView {
    fn from(pair: PathMappingPair) -> Self {
        Self {
            remote: pair.remote,
            local: pair.local,
        }
    }
}

impl From<PathMappingView> for PathMappingPair {
    fn from(view: PathMappingView) -> Self {
        Self {
            remote: view.remote,
            local: view.local,
        }
    }
}

/// Write-only discriminated auth input on the indexer create / update path.
///
/// The `kind` tag selects the method and its method-specific secret fields.
/// Each arm maps onto exactly one `IndexerAuth` variant via
/// `Self::into_domain`. This type only ever deserialises (request body); no
/// response type carries it, so a secret can never be serialised back out.
#[derive(Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuthInput {
    /// No authentication — public trackers.
    None,
    /// A single API key sent on each request.
    ApiKey {
        /// Plaintext API key.
        key: String,
    },
    /// A stored session cookie with no automated refresh.
    SessionCookie {
        /// Plaintext session cookie.
        cookie: String,
    },
    /// Username + password driving an automated form login.
    FormLogin {
        /// Login username.
        username: String,
        /// Login password.
        password: String,
    },
    /// An operator-provisioned cookie for a captcha-gated tracker.
    CaptchaGatedCookie {
        /// Plaintext provisioned cookie.
        cookie: String,
    },
}

/// Write-only auth input on the indexer UPDATE path.
///
/// Identical to `AuthInput` except `form_login` carries individually-optional
/// fields: an omitted/blank `username` or `password` keeps the stored value, so
/// the password can be rotated without resending — or wiping — the username
/// (which the client never receives back), and vice versa. Every other kind is
/// a whole-credential replace, exactly like `AuthInput`.
#[derive(Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuthUpdate {
    /// No authentication — public trackers.
    None,
    /// A single API key sent on each request.
    ApiKey {
        /// Plaintext API key.
        key: String,
    },
    /// A stored session cookie with no automated refresh.
    SessionCookie {
        /// Plaintext session cookie.
        cookie: String,
    },
    /// Per-field `form_login` update. An omitted field keeps the stored value.
    FormLogin {
        /// New login username, or absent to keep the stored one.
        #[serde(default)]
        username: Option<String>,
        /// New login password, or absent to keep the stored one.
        #[serde(default)]
        password: Option<String>,
    },
    /// An operator-provisioned cookie for a captcha-gated tracker.
    CaptchaGatedCookie {
        /// Plaintext provisioned cookie.
        cookie: String,
    },
}

enum AuthUpdatePlan {
    Replace(IndexerAuth),
    MergeFormLogin(FormLoginUpdate),
}

impl AuthUpdate {
    fn plan(self) -> AuthUpdatePlan {
        match self {
            Self::None => AuthUpdatePlan::Replace(IndexerAuth::None),
            Self::ApiKey { key } => {
                AuthUpdatePlan::Replace(IndexerAuth::ApiKey(ApiKeyCredential::new(key)))
            }
            Self::SessionCookie { cookie } => AuthUpdatePlan::Replace(IndexerAuth::SessionCookie(
                SessionCookieCredential::new(cookie),
            )),
            Self::CaptchaGatedCookie { cookie } => AuthUpdatePlan::Replace(
                IndexerAuth::CaptchaGatedCookie(CaptchaCookieCredential::new(cookie)),
            ),
            Self::FormLogin { username, password } => {
                AuthUpdatePlan::MergeFormLogin(FormLoginUpdate {
                    username: non_blank(username),
                    password: non_blank(password),
                })
            }
        }
    }
}

impl fmt::Debug for AuthUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::ApiKey { key: _ } => f
                .debug_struct("ApiKey")
                .field("key", &SECRET_DISPLAY)
                .finish(),
            Self::SessionCookie { cookie: _ } => f
                .debug_struct("SessionCookie")
                .field("cookie", &SECRET_DISPLAY)
                .finish(),
            Self::FormLogin { username, password } => f
                .debug_struct("FormLogin")
                .field("username", username)
                .field("password", &password.as_ref().map(|_| SECRET_DISPLAY))
                .finish(),
            Self::CaptchaGatedCookie { cookie: _ } => f
                .debug_struct("CaptchaGatedCookie")
                .field("cookie", &SECRET_DISPLAY)
                .finish(),
        }
    }
}

impl AuthInput {
    #[must_use]
    pub fn into_domain(self) -> IndexerAuth {
        match self {
            Self::None => IndexerAuth::None,
            Self::ApiKey { key } => IndexerAuth::ApiKey(ApiKeyCredential::new(key)),
            Self::SessionCookie { cookie } => {
                IndexerAuth::SessionCookie(SessionCookieCredential::new(cookie))
            }
            Self::FormLogin { username, password } => {
                IndexerAuth::FormLogin(FormLoginCredential::new(username, password))
            }
            Self::CaptchaGatedCookie { cookie } => {
                IndexerAuth::CaptchaGatedCookie(CaptchaCookieCredential::new(cookie))
            }
        }
    }
}

impl fmt::Debug for AuthInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::ApiKey { key: _ } => f
                .debug_struct("ApiKey")
                .field("key", &SECRET_DISPLAY)
                .finish(),
            Self::SessionCookie { cookie: _ } => f
                .debug_struct("SessionCookie")
                .field("cookie", &SECRET_DISPLAY)
                .finish(),
            Self::FormLogin {
                username,
                password: _,
            } => f
                .debug_struct("FormLogin")
                .field("username", username)
                .field("password", &SECRET_DISPLAY)
                .finish(),
            Self::CaptchaGatedCookie { cookie: _ } => f
                .debug_struct("CaptchaGatedCookie")
                .field("cookie", &SECRET_DISPLAY)
                .finish(),
        }
    }
}

/// Read view of a configured indexer. The credential is reduced to its kind
/// discriminator plus a presence flag — the secret value is never returned.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct IndexerView {
    /// Surrogate primary key.
    pub id: i64,
    /// Operator-chosen label.
    pub name: String,
    /// Backend discriminant (`newznab`, `torznab`, …).
    pub kind: String,
    /// Base URL of the indexer.
    pub url: String,
    /// Auth method discriminator (`none`, `api_key`, `session_cookie`,
    /// `form_login`, `captcha_gated_cookie`). The secret is never returned.
    pub auth_kind: String,
    /// Whether the stored auth carries a secret. The value is never returned.
    pub has_secret: bool,
    /// Category strings this indexer is queried for.
    pub categories: Vec<String>,
    /// Whether the search loop includes this indexer.
    pub enabled: bool,
    /// Fan-out ordering weight; lower runs first.
    pub priority: i64,
    /// Per-request HTTP timeout override in seconds, or `None` for the client
    /// default. Operator-set (validated 1..=25 on write).
    #[schema(minimum = 1, maximum = 25)]
    pub timeout_secs: Option<i64>,
    /// Creation time, Unix seconds.
    pub created_at: i64,
    /// Last health-probe time, Unix seconds, or `None` if never probed.
    pub last_health_check_at: Option<i64>,
    /// `unhealthy` while it sits out for a failure, `healthy` once probed or
    /// while it holds a run that is no failure, else `None`.
    pub health: Option<HealthView>,
    /// Why it sits out for a failure, while it does, else `None`.
    pub last_error: Option<String>,
    /// Its grabs that imported.
    pub imported_count: u64,
    /// The mean time its answered searches of the last 30 days took, in
    /// milliseconds, or `None` when none answered.
    #[schema(required = true)]
    pub avg_search_ms: Option<u64>,
    /// When a search last dialled it, Unix seconds, or `None` when cider keeps
    /// no search of it.
    #[schema(required = true)]
    pub last_search_at: Option<i64>,
    /// Its run of failures while the default searches leave it out, enabled or
    /// not; `None` with no run, and once a rate limit's or a run of timeouts'
    /// wait has passed.
    #[schema(required = true)]
    pub sit_out: Option<IndexerSitOutView>,
    /// The download client at the same slskd, which a new address or key of
    /// this indexer reaches too; `None` for any other indexer.
    #[schema(required = true)]
    pub download_client_id: Option<i64>,
}

impl IndexerView {
    /// The view of `record` with what cider recorded of its use.
    #[must_use]
    pub fn new(record: IndexerRecord, stats: IndexerStats) -> Self {
        Self {
            id: record.id,
            name: record.name,
            kind: record.kind.as_str().to_owned(),
            url: record.url,
            auth_kind: record.auth.kind().as_str().to_owned(),
            has_secret: record.auth.has_secret(),
            categories: record
                .categories
                .iter()
                .map(|category| category.newznab_code().to_string())
                .collect(),
            enabled: record.enabled,
            priority: record.priority,
            timeout_secs: record.timeout_secs.map(|timeout| i64::from(timeout.secs())),
            created_at: record.created_at,
            last_health_check_at: record.last_health_check_at,
            health: stats.health.map(HealthView::from),
            last_error: stats.last_error,
            imported_count: stats.imported_count,
            avg_search_ms: stats.avg_search_ms,
            last_search_at: stats.last_search_at,
            sit_out: stats.sit_out,
            download_client_id: stats.download_client_id,
        }
    }
}

/// What cider recorded of an indexer's runs, searches and grabs, and the
/// download client it shares an slskd with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexerStats {
    /// Its health as served: `unhealthy` while it sits out for a failure,
    /// `healthy` once probed or while it holds a run that is no failure, else
    /// `None`.
    pub health: Option<Health>,
    /// Why it sits out for a failure, while it does.
    pub last_error: Option<String>,
    /// Its grabs that imported.
    pub imported_count: u64,
    /// The mean time its recent answered searches took, in whole milliseconds.
    pub avg_search_ms: Option<u64>,
    /// When a search last dialled it, Unix seconds.
    pub last_search_at: Option<i64>,
    /// Its run of failures, while it holds.
    pub sit_out: Option<IndexerSitOutView>,
    /// The download client at the same slskd.
    pub download_client_id: Option<i64>,
}

/// An indexer's run of failures while the default searches leave it out.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct IndexerSitOutView {
    /// Why it sits out.
    pub cause: SourceCauseView,
    /// When the run began, Unix seconds.
    pub since: i64,
    /// Unix seconds: when a rate limit or a run of timeouts lets it back into
    /// the searches, or when cider checks it again.
    pub until: i64,
    /// The failures the run has counted.
    #[schema(value_type = u32, minimum = 1)]
    pub strikes: NonZeroU32,
    /// The newest failure's reason.
    pub detail: String,
    /// Its newest searches that timed out, counted back to the newest that
    /// neither timed out nor was cut.
    pub timeouts_in_a_row: u32,
}

impl IndexerSitOutView {
    /// The view of `run` at `now` (Unix seconds) while it holds, else `None`.
    #[must_use]
    pub fn holding(run: &SitOut, timeouts_in_a_row: u32, now: i64) -> Option<Self> {
        run.holds(now).then(|| Self {
            cause: run.cause().into(),
            since: run.since(),
            until: run.until(),
            strikes: run.strikes(),
            detail: run.detail().as_str().to_owned(),
            timeouts_in_a_row,
        })
    }
}

/// Create body for `POST /api/indexers`. Carries the plaintext credential on
/// the write path via the discriminated `AuthInput`.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateIndexerRequest {
    /// Operator-chosen label.
    pub name: String,
    /// Backend discriminant.
    pub kind: String,
    /// Base URL of the indexer.
    pub url: String,
    /// Discriminated authentication input.
    pub auth: AuthInput,
    /// Category strings this indexer is queried for.
    #[serde(default)]
    pub categories: Vec<String>,
    /// Whether the search loop includes this indexer.
    pub enabled: bool,
    /// Fan-out ordering weight; lower runs first.
    pub priority: i64,
    /// Per-request HTTP timeout override in seconds, or absent for the client
    /// default. Validated 1..=25 on write.
    #[serde(default)]
    #[schema(minimum = 1, maximum = 25)]
    pub timeout_secs: Option<u32>,
    /// Where an slskd puts finished downloads, for a `soulseek` indexer alone:
    /// it is added as a download client too. Required unless a download client
    /// has the same address.
    #[serde(default)]
    pub downloads_dir: Option<String>,
}

/// Body of `POST /api/indexers/test`: indexer settings to probe without saving
/// them, either a whole new indexer or unsaved changes to a stored one.
///
/// A body carrying a key from the other mode is a 400, never a probe of the
/// mode its tag names.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProbeIndexerRequest {
    /// Settings for an indexer that has not been created yet.
    New {
        /// The body a `POST /api/indexers` would send.
        indexer: CreateIndexerRequest,
    },
    /// Unsaved changes to a stored indexer, applied over its stored settings.
    Existing {
        /// The stored indexer's id.
        id: i64,
        /// The body a `PATCH /api/indexers/{id}` would send.
        changes: UpdateIndexerRequest,
    },
}

/// Partial update body for `PATCH /api/indexers/{id}`. An absent `auth`
/// leaves the stored credential unchanged; a present `auth` replaces it. An
/// unknown key is a `400`.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateIndexerRequest {
    /// New display name, or absent to leave unchanged.
    #[serde(default)]
    pub name: Option<String>,
    /// New base URL, or absent to leave unchanged.
    #[serde(default)]
    pub url: Option<String>,
    /// New auth, or absent to keep it. Every kind except `form_login` is a
    /// whole-credential replace; `form_login` is a per-field merge (an omitted
    /// `username`/`password` keeps the stored value).
    #[serde(default)]
    pub auth: Option<AuthUpdate>,
    /// New category set, or absent to leave unchanged.
    #[serde(default)]
    pub categories: Option<Vec<String>>,
    /// New enabled flag, or absent to leave unchanged.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// New priority, or absent to leave unchanged.
    #[serde(default)]
    pub priority: Option<i64>,
    /// New per-request timeout override in seconds, or absent to leave the
    /// stored value unchanged. Validated 1..=25 on write; an explicit `10`
    /// reproduces the client default.
    #[serde(default)]
    #[schema(minimum = 1, maximum = 25)]
    pub timeout_secs: Option<u32>,
}

impl UpdateIndexerRequest {
    /// The update this request makes, with `categories` in place of its
    /// category tokens and `timeout_secs` in place of its seconds.
    #[must_use]
    pub fn into_update(
        self,
        categories: Option<Vec<IndexerCategory>>,
        timeout_secs: Option<IndexerTimeout>,
    ) -> IndexerUpdate {
        // `form_login` routes to the per-field merge path; every other kind is a
        // whole-auth replace. The two are mutually exclusive on `IndexerUpdate`.
        let (auth, form_login_merge) = match self.auth.map(AuthUpdate::plan) {
            Some(AuthUpdatePlan::Replace(auth)) => (Some(auth), None),
            Some(AuthUpdatePlan::MergeFormLogin(merge)) => (None, Some(merge)),
            None => (None, None),
        };
        IndexerUpdate {
            name: self.name,
            url: self.url,
            auth,
            form_login_merge,
            categories,
            enabled: self.enabled,
            priority: self.priority,
            timeout_secs,
        }
    }
}

// Treat a blank (whitespace-only) update field as absent — the same omit-when-blank rule the client's secret-field applies, enforced server-side so an empty string never blanks a stored field.
fn non_blank(value: Option<String>) -> Option<String> {
    value.filter(|v| !keeps_stored(Some(v.as_str())))
}

/// Whether a `form_login` update field keeps the stored value: an omitted or
/// blank field does.
pub(super) fn keeps_stored(field: Option<&str>) -> bool {
    field.is_none_or(|value| value.trim().is_empty())
}

/// Read view of a configured download client. The password is reduced to a
/// presence flag.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct DownloadClientView {
    /// Surrogate primary key.
    pub id: i64,
    /// Operator-chosen label.
    pub name: String,
    /// Backend discriminant (`qbittorrent`, `soulseek`, `sabnzbd` or `nzbget`).
    pub kind: String,
    /// Base URL of the client's Web API.
    pub url: String,
    /// Authentication mode: `subnet` or `password` for qBittorrent, `password`
    /// for NZBGet, `api_key` for Soulseek and SABnzbd.
    pub auth_kind: String,
    /// Username, or `None` when the authentication mode takes none.
    pub username: Option<String>,
    /// Whether a password or API key is stored. The value itself is never
    /// returned.
    pub has_password: bool,
    /// Configured host downloads directory, or `None`. Required for a Soulseek
    /// client.
    pub downloads_dir: Option<String>,
    /// Remote (container) → local (host) download-path mappings.
    pub path_mappings: Vec<PathMappingView>,
    /// Whether the import loop uses this client.
    pub enabled: bool,
    /// Creation time, Unix seconds.
    pub created_at: i64,
    /// When its health last changed or was last tested, Unix seconds, or `None`
    /// before the first.
    pub last_health_check_at: Option<i64>,
    /// Its health, or `None` before cider first read it.
    pub health: Option<HealthView>,
    /// Why it is unhealthy, or `None`.
    pub last_error: Option<String>,
    /// Since when cider cannot read its queue, Unix seconds; `null` while it
    /// can.
    #[schema(required = true)]
    pub unread_since: Option<i64>,
    /// The indexer at the same slskd, which a new address or key of this
    /// client reaches too; `null` for any other client.
    #[schema(required = true)]
    pub indexer_id: Option<i64>,
}

impl DownloadClientView {
    /// The view of `record`, which shares its slskd with the indexer
    /// `indexer_id` or with none.
    #[must_use]
    pub fn new(record: DownloadClientRecord, indexer_id: Option<i64>) -> Self {
        Self {
            id: record.id,
            name: record.name,
            kind: record.kind.as_str().to_owned(),
            url: record.url,
            auth_kind: record.auth_kind.as_str().to_owned(),
            username: record.username,
            has_password: record.password.is_some(),
            downloads_dir: record.downloads_dir,
            path_mappings: record
                .path_mappings
                .into_iter()
                .map(PathMappingView::from)
                .collect(),
            enabled: record.enabled,
            created_at: record.created_at,
            last_health_check_at: record.last_health_check_at,
            health: record.health.map(HealthView::from),
            last_error: record.last_error,
            unread_since: record.unread_since,
            indexer_id,
        }
    }
}

/// Create body for `POST /api/download-clients`.
///
/// Carries the plaintext password on the write path. `deny_unknown_fields` so a
/// stray key is a 400, not a silently-dropped field — the retired `category`
/// is the live example: without it, a caller still setting one would get
/// a 201 and no indication the value went nowhere.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateDownloadClientRequest {
    /// Operator-chosen label.
    pub name: String,
    /// Backend discriminant (`qbittorrent`, `soulseek`, `sabnzbd` or `nzbget`).
    pub kind: String,
    /// Base URL of the client's Web API.
    pub url: String,
    /// Authentication mode: `subnet` or `password` for qBittorrent, `password`
    /// for NZBGet, `api_key` for Soulseek and SABnzbd.
    pub auth_kind: String,
    /// Username, or `None` when the authentication mode takes none.
    #[serde(default)]
    pub username: Option<String>,
    /// Plaintext password, or the API key under `api_key` auth; `None` when
    /// `auth_kind` is `subnet`.
    #[serde(default)]
    pub password: Option<String>,
    /// Configured host downloads directory. Required for a Soulseek client
    /// (validated at the write boundary); absent for other kinds.
    #[serde(default)]
    pub downloads_dir: Option<String>,
    /// Remote → local download-path mappings. Absent means none.
    #[serde(default)]
    pub path_mappings: Vec<PathMappingView>,
    /// Whether the import loop uses this client.
    pub enabled: bool,
}

impl fmt::Debug for CreateDownloadClientRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateDownloadClientRequest")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("url", &self.url)
            .field("auth_kind", &self.auth_kind)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| SECRET_DISPLAY))
            .field("downloads_dir", &self.downloads_dir)
            .field("path_mappings", &self.path_mappings)
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// Partial update body for `PATCH /api/download-clients/{id}`.
///
/// A `null`/absent password leaves the stored password unchanged; a present
/// password rotates it. `deny_unknown_fields` so a stray key is a 400 rather
/// than a silent no-op (see `CreateDownloadClientRequest`).
#[derive(Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateDownloadClientRequest {
    /// New display name, or absent to leave unchanged.
    #[serde(default)]
    pub name: Option<String>,
    /// New Web API URL, or absent to leave unchanged.
    #[serde(default)]
    pub url: Option<String>,
    /// New auth mode (`subnet`, `password` or `api_key`), or absent to leave
    /// unchanged.
    #[serde(default)]
    pub auth_kind: Option<String>,
    /// New username, or absent to leave unchanged.
    #[serde(default)]
    pub username: Option<String>,
    /// New plaintext password or API key to rotate to, or absent to keep the
    /// stored one.
    #[serde(default)]
    pub password: Option<String>,
    /// New path-mapping set to replace the stored one, or absent to leave it
    /// unchanged. An explicit empty list clears the mappings.
    #[serde(default)]
    pub path_mappings: Option<Vec<PathMappingView>>,
    /// New downloads directory, or absent to leave unchanged.
    #[serde(default)]
    pub downloads_dir: Option<String>,
    /// New enabled flag, or absent to leave unchanged.
    #[serde(default)]
    pub enabled: Option<bool>,
}

impl fmt::Debug for UpdateDownloadClientRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateDownloadClientRequest")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("auth_kind", &self.auth_kind)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| SECRET_DISPLAY))
            .field("path_mappings", &self.path_mappings)
            .field("downloads_dir", &self.downloads_dir)
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// Body of `POST /api/download-clients/test`: download-client settings to probe
/// without saving them, either a whole new client or unsaved changes to a
/// stored one.
///
/// A body carrying a key from the other mode is a 400, never a probe of the
/// mode its tag names.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProbeDownloadClientRequest {
    /// Settings for a client that has not been created yet.
    New {
        /// The body a `POST /api/download-clients` would send.
        download_client: CreateDownloadClientRequest,
    },
    /// Unsaved changes to a stored client, applied over its stored settings.
    Existing {
        /// The stored client's id.
        id: i64,
        /// The body a `PATCH /api/download-clients/{id}` would send.
        changes: UpdateDownloadClientRequest,
    },
}

/// A connection's health verdict as served.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = Health)]
pub enum HealthView {
    /// The connection answered as it should.
    Healthy,
    /// The connection was reached but failed.
    Unhealthy,
}

impl From<Health> for HealthView {
    fn from(health: Health) -> Self {
        match health {
            Health::Healthy => Self::Healthy,
            Health::Unhealthy => Self::Unhealthy,
        }
    }
}

/// A `/test` probe's verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = ProbeStatus)]
pub enum ProbeStatusView {
    /// The connection answered as it should.
    Healthy,
    /// The connection was reached but failed.
    Unhealthy,
    /// The indexer's site answered with a rate limit.
    RateLimited,
    /// The address is on this machine or the home network, and only the
    /// local-network switch keeps cider from it. Nothing was dialled.
    LocalNetworkRefused,
}

/// Result of a `/test` health probe, rendered for the operator.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct ProbeResult {
    pub status: ProbeStatusView,
    /// Human-readable detail on a non-healthy probe, or `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl ProbeResult {
    pub(super) const fn passed() -> Self {
        Self {
            status: ProbeStatusView::Healthy,
            detail: None,
        }
    }

    pub(super) fn failed(reason: &str, refused_locally: bool) -> Self {
        Self {
            status: if refused_locally {
                ProbeStatusView::LocalNetworkRefused
            } else {
                ProbeStatusView::Unhealthy
            },
            detail: Some(reason.to_owned()),
        }
    }
}

#[cfg(test)]
mod test;
