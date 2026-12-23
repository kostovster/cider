//! Top-level binary config — a `ServerConfig` (host, port) flattened
//! with a `StorageConfig` (DB path).

use std::path::{Path, PathBuf};

use cider_common::config::{SecretString, ServerConfig};
use cider_storage::{
    JellyfinSettingsUpdate, MetadataSettingsUpdate, PlexSettingsUpdate, StorageConfig,
};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

const DEFAULT_TMDB_REGION: &str = "US";
const DEFAULT_WEBHOOK_WORKERS: usize = 4;

/// `ciderd` config block. Loaded from TOML.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CiderdConfig {
    /// HTTP server bind config (host + port).
    #[serde(default, flatten)]
    pub server: ServerConfig,
    /// Storage block (SQLite path).
    #[serde(default)]
    pub storage: StorageConfig,
    /// The metadata providers: their keys and region from the
    /// `metadata_settings` row, their `base_url` overrides from `[metadata.*]`.
    #[serde(default)]
    pub metadata: MetadataConfig,
    /// The Plex library-refresh target. Never read from TOML.
    #[serde(skip)]
    pub plex: PlexBlock,
    /// The Jellyfin library-refresh target. Never read from TOML.
    #[serde(skip)]
    pub jellyfin: JellyfinBlock,
    /// The webhook bus's worker count and private-target opt-in. Never read
    /// from TOML.
    #[serde(skip)]
    pub webhooks: WebhooksConfig,
}

impl CiderdConfig {
    /// The folder the database file lies in; `.` when its path has no parent.
    #[must_use]
    pub fn data_dir(&self) -> PathBuf {
        self.storage
            .path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
    }
}

/// The movie-, series- and music-metadata providers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MetadataConfig {
    /// TMDB provider config. TMDB serves movies and TV.
    #[serde(default)]
    pub tmdb: TmdbBlock,
    /// MusicBrainz provider config. The sole music metadata source. Its
    /// `user_agent` unset leaves the music surface failing closed —
    /// unconfigured rather than reaching MusicBrainz with a banned default
    /// User-Agent.
    #[serde(default)]
    pub music: MusicBrainzBlock,
}

impl MetadataConfig {
    /// Takes the TMDB key and region and the MusicBrainz User-Agent from
    /// `settings`; the `base_url` overrides stay as they are.
    pub fn apply_settings(&mut self, settings: MetadataSettingsUpdate) {
        self.tmdb.api_key = settings.tmdb_api_key.map(SecretString::new);
        self.tmdb.region = settings.tmdb_region;
        self.music.user_agent = settings.musicbrainz_user_agent;
    }
}

/// The TMDB metadata provider; only its URL overrides come from
/// `[metadata.tmdb]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TmdbBlock {
    /// TMDB API v3 key. Absent leaves the movie surface failing closed —
    /// movie lookups error until a key is configured. Never read from TOML.
    #[serde(skip)]
    pub api_key: Option<SecretString>,
    /// Region (ISO 3166-1 alpha-2) whose release dates fill the availability
    /// fields. Never read from TOML.
    #[serde(skip, default = "default_tmdb_region")]
    pub region: String,
    /// Override for the TMDB v3 API base URL (a trailing-slash URL, e.g.
    /// `http://127.0.0.1:1234/3/`). Absent (the default) uses the real TMDB
    /// endpoint. When set,
    /// `image_base_url` is also required.
    #[serde(default)]
    pub base_url: Option<String>,
    /// Override for the TMDB image CDN base URL. Required when `base_url` is set;
    /// ignored otherwise.
    #[serde(default)]
    pub image_base_url: Option<String>,
}

impl Default for TmdbBlock {
    fn default() -> Self {
        Self {
            api_key: None,
            region: default_tmdb_region(),
            base_url: None,
            image_base_url: None,
        }
    }
}

fn default_tmdb_region() -> String {
    DEFAULT_TMDB_REGION.to_owned()
}

/// The MusicBrainz metadata provider (the sole music metadata source); only its
/// URL override comes from `[metadata.music]`.
///
/// MusicBrainz **bans** generic User-Agents and caps automated access at one
/// request per second. Not a secret — the UA travels
/// on every request — so it is a plain `String`, not a [`SecretString`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MusicBrainzBlock {
    /// Descriptive User-Agent sent on every MusicBrainz request (e.g.
    /// `cider/0.1.0 (+https://github.com/kostovster/cider; you@example.com)`).
    /// Absent leaves the music surface unconfigured. Never read from TOML.
    #[serde(skip)]
    pub user_agent: Option<String>,
    /// Override for the MusicBrainz WS/2 API base URL (a trailing-slash URL,
    /// e.g. `http://127.0.0.1:1234/ws/2/`). Absent (the default) uses the real
    /// MusicBrainz endpoint.
    #[serde(default)]
    pub base_url: Option<String>,
}

/// The Plex Media Server the libraries refresh.
#[derive(Debug, Clone, Default)]
pub struct PlexBlock {
    /// Base URL of the Plex server (`http://host:32400`). Absent disables the
    /// post-import refresh.
    pub url: Option<String>,
    /// Plex authentication token, sent as `X-Plex-Token`. Required when `url`
    /// is set; the block is ignored when either is absent.
    pub token: Option<SecretString>,
    /// Movies library section id to refresh after an import.
    pub movies_section: Option<String>,
    /// TV-series library section id the TV import pipeline refreshes after an
    /// episode lands.
    pub series_section: Option<String>,
    /// Music library section id the music import pipeline refreshes after an
    /// album lands.
    pub music_section: Option<String>,
}

impl From<PlexSettingsUpdate> for PlexBlock {
    fn from(settings: PlexSettingsUpdate) -> Self {
        Self {
            url: settings.url,
            token: settings.token.map(SecretString::new),
            movies_section: settings.movies_section,
            series_section: settings.series_section,
            music_section: settings.music_section,
        }
    }
}

/// The Jellyfin server the libraries refresh. A URL without a key, or no URL,
/// is "not configured".
#[derive(Debug, Clone, Default)]
pub struct JellyfinBlock {
    /// Base URL of the Jellyfin server, with its base path if it has one.
    pub url: Option<String>,
    /// Dashboard API key.
    pub api_key: Option<SecretString>,
}

impl From<JellyfinSettingsUpdate> for JellyfinBlock {
    fn from(settings: JellyfinSettingsUpdate) -> Self {
        Self {
            url: settings.url,
            api_key: settings.api_key.map(SecretString::new),
        }
    }
}

/// The in-memory CloudEvents delivery bus's boot inputs.
#[derive(Debug, Clone)]
pub struct WebhooksConfig {
    /// Concurrent delivery-attempt count.
    pub workers: usize,
    /// Permit private (RFC 1918 / ULA / CGN) webhook targets when rebuilding the
    /// bus from stored subscribers. Loopback / link-local / cloud-metadata stay
    /// rejected regardless.
    pub allow_private: bool,
}

impl Default for WebhooksConfig {
    fn default() -> Self {
        Self {
            workers: DEFAULT_WEBHOOK_WORKERS,
            allow_private: false,
        }
    }
}

/// The keys a legacy `ciderd.toml` carries that boot no longer reads, each
/// `Some` only when the file sets it. Boot-only keys and the `[metadata.*]`
/// `base_url` overrides are not read.
#[derive(Debug, Deserialize)]
pub struct LegacyDomains {
    auth: Option<LegacyAuth>,
    metadata: Option<LegacyMetadata>,
    plex: Option<LegacyPlex>,
    webhooks: Option<LegacyWebhooks>,
    reconcile: Option<LegacyReconcile>,
    indexers: Option<LegacyIndexers>,
    browse: Option<LegacyBrowse>,
    calendar: Option<LegacyCalendar>,
    cutover: Option<LegacyCutover>,
}

#[derive(Debug, Deserialize)]
struct LegacyAuth {
    // Presence only: the key is skipped, never copied, so `Debug` cannot print it.
    api_key_hmac_key: Option<IgnoredAny>,
}

#[derive(Debug, Deserialize)]
struct LegacyMetadata {
    tmdb: Option<LegacyTmdb>,
    tvdb: Option<LegacyTvdb>,
    music: Option<LegacyMusic>,
}

impl LegacyMetadata {
    // The `base_url` / `image_base_url` overrides are not modelled, so a block carrying only those returns `false`.
    fn has_migrated_key(&self) -> bool {
        self.tmdb
            .as_ref()
            .is_some_and(|t| t.api_key.is_some() || t.region.is_some())
            || self.music.as_ref().is_some_and(|m| m.user_agent.is_some())
    }
}

#[derive(Debug, Deserialize)]
struct LegacyTmdb {
    // `SecretString` so this probe's derived `Debug` never prints the key.
    api_key: Option<SecretString>,
    region: Option<String>,
}

// Presence only: the block's keys are never read, so its API key can never be
// logged.
#[derive(Debug, Deserialize)]
struct LegacyTvdb {}

#[derive(Debug, Deserialize)]
struct LegacyMusic {
    user_agent: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LegacyPlex {
    url: Option<String>,
    // `SecretString` so this probe's derived `Debug` never prints the token.
    token: Option<SecretString>,
    movies_section: Option<String>,
    series_section: Option<String>,
    music_section: Option<String>,
}

impl LegacyPlex {
    fn has_key(&self) -> bool {
        self.url.is_some()
            || self.token.is_some()
            || self.movies_section.is_some()
            || self.series_section.is_some()
            || self.music_section.is_some()
    }
}

#[derive(Debug, Deserialize)]
struct LegacyWebhooks {
    workers: Option<u64>,
    allow_private: Option<bool>,
    import_poll_secs: Option<u64>,
    rss_sync_secs: Option<u64>,
    rss_min_recheck_secs: Option<u64>,
    episode_sync_horizon_secs: Option<u64>,
}

impl LegacyWebhooks {
    fn has_key(&self) -> bool {
        self.workers.is_some()
            || self.allow_private.is_some()
            || self.import_poll_secs.is_some()
            || self.rss_sync_secs.is_some()
            || self.rss_min_recheck_secs.is_some()
            || self.episode_sync_horizon_secs.is_some()
    }
}

#[derive(Debug, Deserialize)]
struct LegacyReconcile {
    reconcile_enabled: Option<bool>,
    reconcile_interval_secs: Option<u64>,
    stall_ttl_secs: Option<u64>,
    removal_grace_secs: Option<u64>,
    soulseek_removal_grace_secs: Option<u64>,
    remove_failed_from_client: Option<bool>,
    orphan_tmp_min_age_secs: Option<u64>,
    orphan_sweep_interval_secs: Option<u64>,
}

impl LegacyReconcile {
    fn has_key(&self) -> bool {
        self.reconcile_enabled.is_some()
            || self.reconcile_interval_secs.is_some()
            || self.stall_ttl_secs.is_some()
            || self.removal_grace_secs.is_some()
            || self.soulseek_removal_grace_secs.is_some()
            || self.remove_failed_from_client.is_some()
            || self.orphan_tmp_min_age_secs.is_some()
            || self.orphan_sweep_interval_secs.is_some()
    }
}

#[derive(Debug, Deserialize)]
struct LegacyIndexers {
    health_reprobe_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct LegacyBrowse {
    roots: Option<Vec<String>>,
}

// Presence marker: calendar-feed links take no default expiry, so no key of a
// retired `[calendar]` block matters.
#[derive(Debug, Deserialize)]
struct LegacyCalendar {}

// Presence marker: nothing reads a `[cutover]` block, so it takes any shape and
// its presence alone triggers the boot WARN.
#[derive(Debug, Deserialize)]
struct LegacyCutover {}

/// The DB-backed config domains the legacy `ciderd.toml` still sets an
/// operator key for, in a fixed order. A domain whose only keys are ignored ones
/// (a `base_url` override) is not listed, and `[cutover]` never is.
#[must_use]
pub fn stale_legacy_domains(probe: &LegacyDomains) -> Vec<&'static str> {
    let mut domains = Vec::new();
    if probe
        .metadata
        .as_ref()
        .is_some_and(LegacyMetadata::has_migrated_key)
    {
        domains.push("metadata");
    }
    if probe.plex.as_ref().is_some_and(LegacyPlex::has_key) {
        domains.push("plex");
    }
    if probe.webhooks.as_ref().is_some_and(LegacyWebhooks::has_key) {
        domains.push("webhooks");
    }
    if probe
        .reconcile
        .as_ref()
        .is_some_and(LegacyReconcile::has_key)
    {
        domains.push("reconcile");
    }
    if probe
        .indexers
        .as_ref()
        .is_some_and(|i| i.health_reprobe_secs.is_some())
    {
        domains.push("indexers");
    }
    if probe.browse.as_ref().is_some_and(|b| b.roots.is_some()) {
        domains.push("browse");
    }
    domains
}

/// Whether the legacy `ciderd.toml` still carries a `[cutover]` block, which
/// nothing reads.
#[must_use]
pub fn legacy_cutover_present(probe: &LegacyDomains) -> bool {
    probe.cutover.is_some()
}

/// Whether the legacy `ciderd.toml` still carries a `[calendar]` block, which
/// nothing reads.
#[must_use]
pub fn legacy_calendar_present(probe: &LegacyDomains) -> bool {
    probe.calendar.is_some()
}

/// Whether the legacy `ciderd.toml` still sets `[auth] api_key_hmac_key`, which
/// nothing reads: the api-key pepper file is the only signing key.
#[must_use]
pub fn legacy_auth_key_present(probe: &LegacyDomains) -> bool {
    probe
        .auth
        .as_ref()
        .is_some_and(|auth| auth.api_key_hmac_key.is_some())
}

/// Whether the legacy `ciderd.toml` still carries a `[metadata.tvdb]` block,
/// which nothing reads.
#[must_use]
pub fn legacy_tvdb_present(probe: &LegacyDomains) -> bool {
    probe.metadata.as_ref().is_some_and(|m| m.tvdb.is_some())
}

#[cfg(test)]
mod test;
