use super::{
    OverlayError, apply, overlay_jellyfin, overlay_metadata, overlay_plex, overlay_webhooks,
};
use crate::config::CiderdConfig;
use cider_common::cadence::{self, Cadence};
use cider_common::config::SecretString;
use cider_common::settings_validation::EgressPolicy;
use cider_storage::test_util::{TestStorage, storage};
use cider_storage::{
    JellyfinSettings, JellyfinSettingsUpdate, MetadataSettings, PlexSettings, PlexSettingsUpdate,
    Storage, WebhooksSettings, WebhooksSettingsUpdate,
};
use tempfile::TempDir;

const WRITTEN: Option<i64> = Some(1_700_000_000);
const NEVER: Option<i64> = None;

fn toml_cfg() -> CiderdConfig {
    // A config holding values an old TOML once set, which the rows replace.
    let mut cfg = CiderdConfig::default();
    cfg.metadata.tmdb.api_key = Some(SecretString::new("toml-tmdb"));
    cfg.metadata.tmdb.region = "GB".to_owned();
    cfg.metadata.tmdb.base_url = Some("http://toml/3/".to_owned());
    cfg.metadata.music.user_agent = Some("toml-ua".to_owned());
    cfg.plex.url = Some("http://toml:32400".to_owned());
    cfg.plex.token = Some(SecretString::new("toml-plex"));
    cfg.plex.movies_section = Some("9".to_owned());
    cfg.webhooks.workers = 2;
    cfg.webhooks.allow_private = false;
    cfg
}

fn metadata_row(updated_at: Option<i64>) -> MetadataSettings {
    MetadataSettings {
        tmdb_api_key: Some("row-tmdb".to_owned()),
        tmdb_region: "US".to_owned(),
        musicbrainz_user_agent: Some("row-ua".to_owned()),
        updated_at,
    }
}

fn plex_row(updated_at: Option<i64>) -> PlexSettings {
    PlexSettings {
        url: Some("http://row:32400".to_owned()),
        token: Some("row-plex".to_owned()),
        movies_section: Some("1".to_owned()),
        series_section: Some("2".to_owned()),
        music_section: Some("3".to_owned()),
        genres_and_covers: false,
        updated_at,
    }
}

fn webhooks_row(updated_at: Option<i64>) -> WebhooksSettings {
    WebhooksSettings {
        workers: 8,
        allow_private: true,
        import_poll_secs: Cadence::from_row(30, cadence::IMPORT_POLL),
        rss_sync_secs: Cadence::from_row(300, cadence::RSS_SYNC),
        rss_min_recheck_secs: 14_400,
        episode_sync_horizon_secs: 86_400,
        updated_at,
    }
}

#[test]
fn written_metadata_row_overrides_toml_including_creds() {
    let mut cfg = toml_cfg();
    overlay_metadata(&mut cfg.metadata, &metadata_row(WRITTEN));
    assert_eq!("row-tmdb", cfg.metadata.tmdb.api_key.unwrap().expose());
    assert_eq!("US", cfg.metadata.tmdb.region);
    assert_eq!(Some("row-ua".to_owned()), cfg.metadata.music.user_agent);
    assert_eq!(
        Some("http://toml/3/".to_owned()),
        cfg.metadata.tmdb.base_url,
        "the base_url escape hatch stays TOML-only even when the row wins",
    );
}

#[test]
fn an_unwritten_row_overrides_the_toml() {
    let mut cfg = toml_cfg();
    overlay_metadata(&mut cfg.metadata, &metadata_row(NEVER));
    assert_eq!(
        ("row-tmdb", "US", Some("row-ua")),
        (
            cfg.metadata
                .tmdb
                .api_key
                .as_ref()
                .map_or("", SecretString::expose),
            cfg.metadata.tmdb.region.as_str(),
            cfg.metadata.music.user_agent.as_deref(),
        ),
        "a row never written still holds the effective metadata settings",
    );
}

#[tokio::test]
async fn an_unwritten_webhooks_row_seeds_allow_private_from_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let mut cfg = CiderdConfig::default();
    cfg.webhooks.allow_private = true;
    cfg.webhooks.workers = 2;

    apply(&mut cfg, &storage).await.expect("boot overlays");

    assert_eq!(
        (false, 4),
        (cfg.webhooks.allow_private, cfg.webhooks.workers),
        "the seeded webhooks row denies private targets and runs four workers, \
             whatever the config held before",
    );
    storage.close().await;
}

#[test]
fn written_plex_row_overrides_toml_including_token() {
    let mut cfg = toml_cfg();
    overlay_plex(&mut cfg.plex, &plex_row(WRITTEN), false).expect("overlay");
    assert_eq!(Some("http://row:32400".to_owned()), cfg.plex.url);
    assert_eq!("row-plex", cfg.plex.token.unwrap().expose());
    assert_eq!(Some("1".to_owned()), cfg.plex.movies_section);
    assert_eq!(Some("2".to_owned()), cfg.plex.series_section);
    assert_eq!(Some("3".to_owned()), cfg.plex.music_section);
}

fn jellyfin_row(url: &str, updated_at: Option<i64>) -> JellyfinSettings {
    JellyfinSettings {
        url: Some(url.to_owned()),
        api_key: Some("row-jellyfin".to_owned()),
        updated_at,
    }
}

#[test]
fn a_written_jellyfin_row_overlays_url_and_key() {
    let mut cfg = toml_cfg();
    overlay_jellyfin(
        &mut cfg.jellyfin,
        &jellyfin_row("http://row:8096/jellyfin", WRITTEN),
        false,
    )
    .expect("overlay");
    assert_eq!(
        Some("http://row:8096/jellyfin".to_owned()),
        cfg.jellyfin.url
    );
    assert_eq!(
        "row-jellyfin",
        cfg.jellyfin.api_key.expect("the row's key").expose()
    );
}

async fn storage_allowing_private(allow_private: bool) -> (Storage, TempDir) {
    let TestStorage { storage, dir } = storage().await;
    storage
        .webhooks_settings()
        .put(
            &WebhooksSettingsUpdate {
                workers: 4,
                allow_private,
                import_poll_secs: Cadence::from_row(15, cadence::IMPORT_POLL),
                rss_sync_secs: Cadence::from_row(900, cadence::RSS_SYNC),
                rss_min_recheck_secs: 14_400,
                episode_sync_horizon_secs: 86_400,
            },
            1_700_000_000,
        )
        .await
        .expect("write the webhooks row");
    (storage, dir)
}

async fn write_jellyfin_row(storage: &Storage, url: &str) {
    storage
        .jellyfin_settings()
        .put(
            &JellyfinSettingsUpdate {
                url: Some(url.to_owned()),
                api_key: Some("row-jellyfin".to_owned()),
            },
            1_700_000_000,
        )
        .await
        .expect("write the jellyfin row");
}

fn is_jellyfin_url_stop(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<OverlayError>(),
            Some(OverlayError::JellyfinUrl(_))
        )
    })
}

#[tokio::test]
async fn a_stored_link_local_jellyfin_url_stops_boot() {
    let (storage, _dir) = storage_allowing_private(true).await;
    write_jellyfin_row(&storage, "http://169.254.169.254:8096").await;

    let err = apply(&mut CiderdConfig::default(), &storage)
        .await
        .expect_err("a link-local Jellyfin URL in the row must stop boot");
    assert!(
        is_jellyfin_url_stop(&err),
        "the stop names the Jellyfin URL: {err:#}"
    );
    storage.close().await;
}

#[tokio::test]
async fn a_stored_loopback_jellyfin_url_boots_only_with_allow_private() {
    let (refusing, _refusing_dir) = storage_allowing_private(false).await;
    write_jellyfin_row(&refusing, "http://127.0.0.1:8096").await;
    let err = apply(&mut CiderdConfig::default(), &refusing)
        .await
        .expect_err("a loopback Jellyfin URL must stop boot without allow_private");
    assert!(
        is_jellyfin_url_stop(&err),
        "the stop names the Jellyfin URL: {err:#}"
    );
    refusing.close().await;

    let (allowing, _allowing_dir) = storage_allowing_private(true).await;
    write_jellyfin_row(&allowing, "http://127.0.0.1:8096").await;
    let mut cfg = CiderdConfig::default();
    apply(&mut cfg, &allowing)
        .await
        .expect("a loopback Jellyfin URL boots with allow_private");
    assert_eq!(Some("http://127.0.0.1:8096".to_owned()), cfg.jellyfin.url);
    allowing.close().await;
}

// A stored key carrying a quote would break out of Jellyfin's quoted
// `Token="<key>"` auth-param, so boot stops on it as it does on a bad URL,
// and the stop never quotes the key.
#[tokio::test]
async fn a_stored_jellyfin_key_of_the_wrong_shape_stops_boot() {
    let (storage, _dir) = storage_allowing_private(true).await;
    storage
        .jellyfin_settings()
        .put(
            &JellyfinSettingsUpdate {
                url: Some("http://127.0.0.1:8096".to_owned()),
                api_key: Some("leaked\"key".to_owned()),
            },
            1_700_000_000,
        )
        .await
        .expect("write the jellyfin row");

    let err = apply(&mut CiderdConfig::default(), &storage)
        .await
        .expect_err("a malformed Jellyfin key in the row must stop boot");
    assert!(
        err.chain().any(|cause| matches!(
            cause.downcast_ref::<OverlayError>(),
            Some(OverlayError::JellyfinApiKey(_))
        )),
        "the stop names the Jellyfin API key: {err:#}"
    );
    assert!(
        !format!("{err:#}").contains("leaked"),
        "the stop never quotes the key: {err:#}"
    );
    storage.close().await;
}

// Production's shape after the Jellyfin settings migration: Plex saved on
// loopback with local-network addresses allowed, the Jellyfin row seeded and
// never written. Boot overlays Plex and builds no Jellyfin client.
#[tokio::test]
async fn a_written_plex_row_and_an_unwritten_jellyfin_row_boot_plex_only() {
    let (storage, _dir) = storage_allowing_private(true).await;
    storage
        .plex_settings()
        .put(
            &PlexSettingsUpdate {
                url: Some("http://127.0.0.1:32400".to_owned()),
                token: Some("row-plex".to_owned()),
                movies_section: Some("1".to_owned()),
                series_section: Some("2".to_owned()),
                music_section: Some("3".to_owned()),
                genres_and_covers: false,
            },
            1_700_000_000,
        )
        .await
        .expect("write the plex row");
    assert_eq!(
        None,
        storage
            .jellyfin_settings()
            .get()
            .await
            .expect("the migrated database seeds the jellyfin row")
            .updated_at,
        "precondition: the Jellyfin row was never written",
    );

    let mut cfg = CiderdConfig::default();
    apply(&mut cfg, &storage).await.expect("boot overlays");

    assert_eq!(Some("http://127.0.0.1:32400".to_owned()), cfg.plex.url);
    assert!(
        crate::adapters::build_plex(&cfg.plex, EgressPolicy::new(true))
            .expect("the overlaid Plex block builds")
            .is_some(),
        "boot builds the Plex client",
    );
    assert!(
        crate::adapters::build_jellyfin(&cfg.jellyfin, EgressPolicy::new(true))
            .expect("an empty Jellyfin block builds nothing")
            .is_none(),
        "boot builds no Jellyfin client",
    );
    storage.close().await;
}

// The settings PUTs refuse a URL carrying a username or password, but a row
// already stored with one must never stop startup: boot overlays it and
// builds both clients.
#[tokio::test]
async fn stored_plex_and_jellyfin_urls_with_userinfo_still_boot() {
    const PLEX_URL: &str = "http://user:pass@plex.example.com:32400";
    const JELLYFIN_URL: &str = "http://user:pass@jellyfin.example.com:8096";
    let (storage, _dir) = storage_allowing_private(false).await;
    storage
        .plex_settings()
        .put(
            &PlexSettingsUpdate {
                url: Some(PLEX_URL.to_owned()),
                token: Some("row-plex".to_owned()),
                movies_section: Some("1".to_owned()),
                series_section: Some("2".to_owned()),
                music_section: Some("3".to_owned()),
                genres_and_covers: false,
            },
            1_700_000_000,
        )
        .await
        .expect("write the plex row");
    write_jellyfin_row(&storage, JELLYFIN_URL).await;

    let mut cfg = CiderdConfig::default();
    apply(&mut cfg, &storage)
        .await
        .expect("a stored URL with userinfo must not stop boot");

    assert_eq!(Some(PLEX_URL.to_owned()), cfg.plex.url);
    assert_eq!(Some(JELLYFIN_URL.to_owned()), cfg.jellyfin.url);
    assert!(
        crate::adapters::build_plex(&cfg.plex, EgressPolicy::new(false))
            .expect("the overlaid Plex block builds")
            .is_some(),
        "boot builds the Plex client",
    );
    assert!(
        crate::adapters::build_jellyfin(&cfg.jellyfin, EgressPolicy::new(false))
            .expect("the overlaid Jellyfin block builds")
            .is_some(),
        "boot builds the Jellyfin client",
    );
    storage.close().await;
}

#[test]
fn written_webhooks_row_overrides_workers_and_allow_private() {
    let mut cfg = toml_cfg();
    overlay_webhooks(&mut cfg.webhooks, &webhooks_row(WRITTEN)).expect("overlay");
    assert_eq!(8, cfg.webhooks.workers);
    assert!(cfg.webhooks.allow_private);
}

#[test]
fn hostile_plex_url_row_fails_boot() {
    let mut cfg = toml_cfg();
    let hostile = PlexSettings {
        url: Some("http://169.254.169.254:32400".to_owned()),
        token: Some("row-plex".to_owned()),
        movies_section: None,
        series_section: None,
        music_section: None,
        genres_and_covers: false,
        updated_at: WRITTEN,
    };
    // The always-reject link-local / cloud-metadata class fails boot even
    // with allow_private on — a corrupt / hostile row is surfaced, not served.
    assert!(
        overlay_plex(&mut cfg.plex, &hostile, true).is_err(),
        "a link-local Plex URL in the row must fail boot",
    );
}

#[test]
fn private_plex_url_row_is_gated_on_allow_private() {
    let private = PlexSettings {
        url: Some("http://192.168.1.20:32400".to_owned()),
        token: Some("row-plex".to_owned()),
        movies_section: None,
        series_section: None,
        music_section: None,
        genres_and_covers: false,
        updated_at: WRITTEN,
    };
    // Without the opt-in a private-LAN URL fails boot; with it, it overlays.
    assert!(
        overlay_plex(&mut toml_cfg().plex, &private, false).is_err(),
        "a private-LAN Plex URL must fail boot without allow_private",
    );
    let mut cfg = toml_cfg();
    overlay_plex(&mut cfg.plex, &private, true).expect("overlay with allow_private");
    assert_eq!(Some("http://192.168.1.20:32400".to_owned()), cfg.plex.url);
}

#[test]
fn cgnat_plex_url_row_is_gated_on_allow_private() {
    // Mirrors the RFC1918 case above: the shared egress classifier gates the
    // RFC 6598 range the same way, and the Plex leg reaches it at BOOT — so
    // a stored CGNAT URL refuses startup without the opt-in.
    let cgnat = PlexSettings {
        url: Some("http://100.64.0.10:32400".to_owned()),
        token: Some("row-plex".to_owned()),
        movies_section: None,
        series_section: None,
        music_section: None,
        genres_and_covers: false,
        updated_at: WRITTEN,
    };
    assert!(
        overlay_plex(&mut toml_cfg().plex, &cgnat, false).is_err(),
        "a CGNAT Plex URL must fail boot without allow_private",
    );
    let mut cfg = toml_cfg();
    overlay_plex(&mut cfg.plex, &cgnat, true).expect("overlay with allow_private");
    assert_eq!(Some("http://100.64.0.10:32400".to_owned()), cfg.plex.url);
}
