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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_common::config::SecretString;
    use cider_storage::{JellyfinSettingsUpdate, MetadataSettingsUpdate, PlexSettingsUpdate};

    use super::{
        CiderdConfig, JellyfinBlock, LegacyDomains, MetadataConfig, PlexBlock,
        legacy_auth_key_present, legacy_calendar_present, legacy_cutover_present,
        legacy_tvdb_present, stale_legacy_domains,
    };

    #[test]
    fn a_plex_block_takes_every_settings_field_and_hides_the_token() {
        let block = PlexBlock::from(PlexSettingsUpdate {
            url: Some("http://plex:32400".to_owned()),
            token: Some("plex-token".to_owned()),
            movies_section: Some("1".to_owned()),
            series_section: Some("2".to_owned()),
            music_section: Some("3".to_owned()),
        });
        assert_eq!(
            (
                Some("http://plex:32400"),
                Some("plex-token"),
                Some("1"),
                Some("2"),
                Some("3"),
            ),
            (
                block.url.as_deref(),
                block.token.as_ref().map(SecretString::expose),
                block.movies_section.as_deref(),
                block.series_section.as_deref(),
                block.music_section.as_deref(),
            ),
        );
        assert!(
            !format!("{block:?}").contains("plex-token"),
            "the block's Debug never prints the token: {block:?}",
        );
    }

    #[test]
    fn a_jellyfin_block_takes_every_settings_field_and_hides_the_key() {
        let block = JellyfinBlock::from(JellyfinSettingsUpdate {
            url: Some("http://jellyfin:8096/jellyfin".to_owned()),
            api_key: Some("jellyfin-key".to_owned()),
        });
        assert_eq!(
            (Some("http://jellyfin:8096/jellyfin"), Some("jellyfin-key")),
            (
                block.url.as_deref(),
                block.api_key.as_ref().map(SecretString::expose),
            ),
        );
        assert!(
            !format!("{block:?}").contains("jellyfin-key"),
            "the block's Debug never prints the key: {block:?}",
        );
    }

    #[test]
    fn metadata_settings_replace_the_credentials_and_keep_the_base_urls() {
        let mut cfg = MetadataConfig::default();
        cfg.tmdb.api_key = Some(SecretString::new("old-tmdb"));
        cfg.tmdb.base_url = Some("http://toml/3/".to_owned());
        cfg.tmdb.image_base_url = Some("http://toml/img/".to_owned());
        cfg.music.user_agent = Some("old-ua".to_owned());
        cfg.music.base_url = Some("http://toml/ws/2/".to_owned());

        cfg.apply_settings(MetadataSettingsUpdate {
            tmdb_api_key: Some("tmdb-key".to_owned()),
            tmdb_region: "DE".to_owned(),
            musicbrainz_user_agent: Some("row-ua".to_owned()),
        });

        assert_eq!(
            (
                Some("tmdb-key"),
                "DE",
                Some("row-ua"),
                Some("http://toml/3/"),
                Some("http://toml/img/"),
                Some("http://toml/ws/2/"),
            ),
            (
                cfg.tmdb.api_key.as_ref().map(SecretString::expose),
                cfg.tmdb.region.as_str(),
                cfg.music.user_agent.as_deref(),
                cfg.tmdb.base_url.as_deref(),
                cfg.tmdb.image_base_url.as_deref(),
                cfg.music.base_url.as_deref(),
            ),
        );
        assert!(
            !format!("{cfg:?}").contains("tmdb-key"),
            "the config's Debug never prints the TMDB key: {cfg:?}",
        );
    }

    #[test]
    fn metadata_settings_without_credentials_clear_them() {
        let mut cfg = MetadataConfig::default();
        cfg.tmdb.api_key = Some(SecretString::new("old-tmdb"));
        cfg.music.user_agent = Some("old-ua".to_owned());

        cfg.apply_settings(MetadataSettingsUpdate {
            tmdb_api_key: None,
            tmdb_region: "US".to_owned(),
            musicbrainz_user_agent: None,
        });

        assert_eq!(
            (true, None),
            (cfg.tmdb.api_key.is_none(), cfg.music.user_agent.as_deref()),
        );
    }

    #[test]
    fn default_config_uses_localhost_8080_and_data_cider_db() {
        let cfg = CiderdConfig::default();
        assert_eq!("127.0.0.1", cfg.server.host);
        assert_eq!(8080, cfg.server.port);
        assert_eq!(
            std::path::PathBuf::from("./data/cider.db"),
            cfg.storage.path,
        );
    }

    #[test]
    fn parses_inline_toml() {
        let raw = r#"
host = "0.0.0.0"
port = 9090

[storage]
path = "/var/lib/cider/db.sqlite"
"#;
        let cfg: CiderdConfig = toml::from_str(raw).expect("parse");
        assert_eq!("0.0.0.0", cfg.server.host);
        assert_eq!(9090, cfg.server.port);
        assert_eq!(
            std::path::PathBuf::from("/var/lib/cider/db.sqlite"),
            cfg.storage.path,
        );
    }

    #[test]
    fn phase4_blocks_default_to_unconfigured() {
        let cfg = CiderdConfig::default();
        assert!(cfg.metadata.tmdb.api_key.is_none());
        assert_eq!("US", cfg.metadata.tmdb.region);
        assert!(cfg.metadata.tmdb.base_url.is_none());
        assert!(cfg.metadata.tmdb.image_base_url.is_none());
        assert!(cfg.plex.url.is_none());
        assert!(cfg.plex.token.is_none());
        assert_eq!(4, cfg.webhooks.workers);
        assert!(!cfg.webhooks.allow_private);
    }

    #[test]
    fn a_stale_calendar_block_parses_and_is_flagged_for_its_warn() {
        let raw = "[calendar]\ndefault_token_expiry_secs = 2592000\n";
        let parsed = toml::from_str::<CiderdConfig>(raw).is_ok();
        assert_eq!(
            (true, true, Vec::<&str>::new(), false),
            (
                parsed,
                legacy_calendar_present(&probe(raw)),
                stale_legacy_domains(&probe(raw)),
                legacy_calendar_present(&probe("")),
            ),
            "a [calendar] block parses, is flagged for its WARN and has nothing to migrate, \
             and a config without one is not flagged",
        );
    }

    #[test]
    fn legacy_cutover_present_detects_the_retired_block() {
        let probe: LegacyDomains =
            toml::from_str("[cutover]\nenabled = true\n").expect("parse probe");
        assert!(
            legacy_cutover_present(&probe),
            "a present [cutover] block must be detected for the retirement WARN",
        );
        assert!(
            stale_legacy_domains(&probe).is_empty(),
            "[cutover] is never a migratable domain",
        );
    }

    #[test]
    fn legacy_cutover_absent_is_not_flagged() {
        let probe: LegacyDomains = toml::from_str("").expect("parse empty probe");
        assert!(!legacy_cutover_present(&probe));
    }

    #[test]
    fn stale_cleanup_block_is_ignored_not_rejected() {
        // The `[cleanup]` block moved to the DB. An operator's config may
        // still carry the old block; `CiderdConfig` has no `deny_unknown_fields`,
        // so it must parse and be ignored rather than fail boot.
        let raw = r#"
[cleanup]
enabled = true
report_only = false
schedule_time = "05:00"
watch_quorum = "2/3"
margin_hours = 48
"#;
        let cfg: CiderdConfig =
            toml::from_str(raw).expect("stale [cleanup] block must not break boot");
        assert_eq!(8080, cfg.server.port, "the rest of the config still parses");
    }

    #[test]
    fn legacy_reconcile_and_indexers_blocks_parse_and_are_flagged_for_the_warn() {
        let raw = r"
[reconcile]
reconcile_enabled = false
reconcile_interval_secs = 120
stall_ttl_secs = 1800
removal_grace_secs = 600
soulseek_removal_grace_secs = 43200
remove_failed_from_client = false
orphan_tmp_min_age_secs = 7200
orphan_sweep_interval_secs = 7200

[indexers]
health_reprobe_secs = 300
";
        let port = toml::from_str::<CiderdConfig>(raw).map(|cfg| cfg.server.port);
        assert_eq!(
            (Ok(8080), vec!["reconcile", "indexers"]),
            (
                port.map_err(|err| err.to_string()),
                stale_legacy_domains(&probe(raw))
            ),
            "both blocks parse into the config and are named in the stale-sections WARN: \
             their live values are the settings rows",
        );
    }

    #[test]
    fn stale_remove_imported_key_is_ignored_not_rejected() {
        // `CiderdConfig` sets no `deny_unknown_fields`, so an operator's config
        // still carrying this key parses and is ignored rather than failing boot.
        let raw = r"
[reconcile]
remove_imported_from_client = true
";
        let cfg: CiderdConfig =
            toml::from_str(raw).expect("stale [reconcile] key must not break boot");
        assert_eq!(8080, cfg.server.port, "the rest of the config still parses");
    }

    #[test]
    fn a_stale_browse_block_parses_and_is_flagged_for_its_warn() {
        let raw = "[browse]\nroots = [\"/data/movies\", \"/mnt/media\"]\n";
        let parsed = toml::from_str::<CiderdConfig>(raw).is_ok();
        assert_eq!(
            (true, vec!["browse"]),
            (parsed, stale_legacy_domains(&probe(raw))),
            "a [browse] block parses and is named in the stale-sections WARN: the picker reads \
             the roots saved in Settings",
        );
    }

    #[test]
    fn settings_keys_in_the_toml_parse_and_only_the_base_urls_are_read() {
        let raw = r#"
[metadata.tmdb]
api_key = "tmdb-secret"
region = "GB"
base_url = "http://127.0.0.1:9001/3/"
image_base_url = "http://127.0.0.1:9001/img/"

[metadata.music]
user_agent = "cider/0.1.0 (you@example.com)"
base_url = "http://127.0.0.1:9002/ws/2/"

[webhooks]
workers = 8
allow_private = true
import_poll_secs = 1
"#;
        let cfg: CiderdConfig = toml::from_str(raw).expect("parse");
        assert_eq!(
            (
                (None, "US".to_owned(), None),
                (4, false),
                (
                    Some("http://127.0.0.1:9001/3/".to_owned()),
                    Some("http://127.0.0.1:9001/img/".to_owned()),
                    Some("http://127.0.0.1:9002/ws/2/".to_owned()),
                ),
            ),
            (
                (
                    cfg.metadata.tmdb.api_key.map(|key| key.expose().to_owned()),
                    cfg.metadata.tmdb.region,
                    cfg.metadata.music.user_agent,
                ),
                (cfg.webhooks.workers, cfg.webhooks.allow_private),
                (
                    cfg.metadata.tmdb.base_url,
                    cfg.metadata.tmdb.image_base_url,
                    cfg.metadata.music.base_url,
                ),
            ),
            "the settings rows hold the keys, the region and the webhook bus inputs; \
             the TOML still sets the provider base URLs",
        );
    }

    #[test]
    fn stale_tvdb_block_is_ignored_not_rejected() {
        // TMDB is the only TV provider. Neither `CiderdConfig` nor `MetadataConfig`
        // sets `deny_unknown_fields`, so an operator's config still carrying the
        // old `[metadata.tvdb]` block parses and the block is ignored.
        let raw = r#"
[metadata.tmdb]
base_url = "http://127.0.0.1:9001/3/"

[metadata.tvdb]
api_key = "tvdb-secret"
base_url = "http://127.0.0.1:9001/v4"
"#;
        let cfg: CiderdConfig =
            toml::from_str(raw).expect("a stale [metadata.tvdb] block must not break boot");
        assert_eq!(
            Some("http://127.0.0.1:9001/3/".to_owned()),
            cfg.metadata.tmdb.base_url,
        );
    }

    #[test]
    fn a_stale_tvdb_block_is_flagged_for_its_warn_and_names_no_stale_domain() {
        let stale = probe(
            r#"
[metadata.tvdb]
api_key = "tvdb-secret"
"#,
        );
        let tmdb_only = probe("[metadata.tmdb]\nregion = \"GB\"\n");
        assert_eq!(
            (true, Vec::<&str>::new(), false),
            (
                legacy_tvdb_present(&stale),
                stale_legacy_domains(&stale),
                legacy_tvdb_present(&tmdb_only),
            ),
            "a [metadata.tvdb] block is flagged for its retirement WARN and has nothing to \
             migrate, and a config without one is not flagged",
        );
    }

    fn probe(raw: &str) -> LegacyDomains {
        toml::from_str(raw).expect("parse legacy probe")
    }

    #[test]
    fn stale_reconcile_and_plex_are_both_named() {
        let probe = probe(
            r#"
host = "0.0.0.0"
port = 9090

[storage]
path = "/var/lib/cider/cider.db"

[plex]
url = "http://plex:32400"
token = "plex-secret"

[reconcile]
reconcile_interval_secs = 120
stall_ttl_secs = 1800
"#,
        );
        assert_eq!(vec!["plex", "reconcile"], stale_legacy_domains(&probe));
    }

    #[test]
    fn a_toml_plex_url_parses_reaches_nothing_and_is_named_in_the_warning() {
        let raw = "[plex]\nurl = \"http://127.0.0.1:32400\"\n";
        let cfg: CiderdConfig = toml::from_str(raw).expect("a [plex] block still parses");
        assert_eq!(
            (None, vec!["plex"]),
            (cfg.plex.url, stale_legacy_domains(&probe(raw))),
            "the Plex URL comes only from Settings, and boot names the ignored block",
        );
    }

    #[test]
    fn boot_only_keys_yield_no_stale_domains() {
        let probe = probe(
            r#"
host = "0.0.0.0"
port = 9090
shutdown_timeout_secs = 30

[storage]
path = "/var/lib/cider/cider.db"
"#,
        );
        assert_eq!(
            (Vec::<&str>::new(), false),
            (
                stale_legacy_domains(&probe),
                legacy_auth_key_present(&probe)
            ),
        );
    }

    #[test]
    fn an_auth_signing_key_is_flagged_for_its_warn_and_names_no_stale_domain() {
        let probe = probe("[auth]\napi_key_hmac_key = \"pepper-from-an-old-config\"\n");
        assert_eq!(
            (true, Vec::<&str>::new()),
            (
                legacy_auth_key_present(&probe),
                stale_legacy_domains(&probe)
            ),
            "an [auth] signing key gets its own WARN: the pepper file, not Settings, holds \
             the key",
        );
    }

    #[test]
    fn metadata_base_url_only_is_not_stale_but_api_key_is() {
        let base_url_only = probe(
            r#"
[metadata.tmdb]
base_url = "http://127.0.0.1:9001/3/"
image_base_url = "http://127.0.0.1:9001/img/"
"#,
        );
        assert!(
            stale_legacy_domains(&base_url_only).is_empty(),
            "a [metadata.tmdb] block carrying only the base_url escape hatch is still honored",
        );

        let with_api_key = probe(
            r#"
[metadata.tmdb]
api_key = "tmdb-secret"
base_url = "http://127.0.0.1:9001/3/"
"#,
        );
        assert_eq!(vec!["metadata"], stale_legacy_domains(&with_api_key));
    }

    #[test]
    fn legacy_domains_debug_redacts_secrets() {
        // The probe's secret fields wrap in SecretString or are presence-only,
        // so a `Debug` of the parsed probe never prints a key.
        let probe = probe(
            r#"
[metadata.tmdb]
api_key = "tmdb-secret"

[metadata.tvdb]
api_key = "tvdb-secret"

[plex]
url = "http://plex:32400"
token = "plex-secret"

[auth]
api_key_hmac_key = "auth-secret"
"#,
        );
        let rendered = format!("{probe:?}");
        for secret in ["tmdb-secret", "tvdb-secret", "plex-secret", "auth-secret"] {
            assert!(
                !rendered.contains(secret),
                "Debug of LegacyDomains leaked {secret}",
            );
        }
    }
}
