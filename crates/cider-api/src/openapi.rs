//! OpenAPI document assembly.

use std::sync::LazyLock;

use serde_json::Value;
use utoipa::openapi::security::{ApiKey, ApiKeyValue, SecurityScheme};
use utoipa::{Modify, OpenApi};

const SECURITY_SCHEME_API_KEY: &str = "api_key";
const API_KEY_HEADER: &str = "X-API-Key";
const SECURITY_SCHEME_SESSION: &str = "session_cookie";
const SESSION_COOKIE: &str = "cider_session";

const SESSION_DESCRIPTION: &str = "The session a sign-in sets. A request that changes something \
                                   also sends the `cider_csrf` cookie's value in the \
                                   `X-CSRF-Token` header.";

// Registers the `api_key` and `session_cookie` security schemes, so the `security(...)` references of the document and the handlers resolve.
struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        if let Some(components) = openapi.components.as_mut() {
            components.add_security_scheme(
                SECURITY_SCHEME_API_KEY,
                SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::new(API_KEY_HEADER))),
            );
            components.add_security_scheme(
                SECURITY_SCHEME_SESSION,
                SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::with_description(
                    SESSION_COOKIE,
                    SESSION_DESCRIPTION,
                ))),
            );
        }
    }
}

/// Top-level OpenAPI document. Domain-handler annotations are added to
/// `paths(...)` as features ship.
#[derive(OpenApi)]
#[openapi(
    info(
        title = "cider",
        description = "Single-binary media-management API",
        license(name = "GPL-3.0-only", identifier = "GPL-3.0-only")
    ),
    paths(
        crate::ready::ready_handler,
        crate::version::version_handler,
        crate::me_routes::me,
        crate::artwork::get_artwork,
        crate::auth_routes::login,
        crate::auth_routes::logout,
        crate::auth_routes::bootstrap_status,
        crate::auth_routes::bootstrap,
        crate::auth_routes::change_my_password,
        crate::auth_routes::list_my_sessions,
        crate::auth_routes::sign_out_my_session,
        crate::auth_routes::sign_out_my_other_sessions,
        crate::user_routes::list_users,
        crate::user_routes::create_user,
        crate::user_routes::update_user,
        crate::user_routes::delete_user,
        crate::user_routes::create_user_key,
        crate::user_routes::list_user_keys,
        crate::user_routes::revoke_user_key,
        crate::config_routes::indexers::list_indexers,
        crate::config_routes::indexers::create_indexer,
        crate::config_routes::indexers::update_indexer,
        crate::config_routes::indexers::delete_indexer,
        crate::config_routes::indexers::test_indexer,
        crate::config_routes::indexers::test_unsaved_indexer,
        crate::config_routes::download_clients::list_download_clients,
        crate::config_routes::download_clients::create_download_client,
        crate::config_routes::download_clients::update_download_client,
        crate::config_routes::download_clients::delete_download_client,
        crate::config_routes::download_clients::test_download_client,
        crate::config_routes::download_clients::test_unsaved_download_client,
        crate::search_routes::search,
        crate::search_routes::grab,
        crate::search_routes::list_queue,
        crate::search_routes::get_queue_item,
        crate::search_routes::pause_queue_item,
        crate::search_routes::resume_queue_item,
        crate::search_routes::remove_queue_item,
        crate::movie_routes::handlers::list_movies,
        crate::movie_routes::handlers::lookup_movies,
        crate::movie_routes::handlers::lookup_movie_detail,
        crate::movie_routes::handlers::lookup_movie_by_imdb,
        crate::movie_routes::handlers::get_movie,
        crate::movie_routes::handlers::add_movie,
        crate::movie_routes::handlers::update_movie,
        crate::movie_routes::handlers::delete_movie,
        crate::movie_routes::handlers::movie_history,
        crate::acquisition_routes::movie::movie_acquisition,
        crate::movie_routes::handlers::refresh_movie,
        crate::movie_routes::handlers::search_movie,
        crate::movie_routes::handlers::search_movie_missing,
        crate::movie_routes::handlers::grab_release,
        crate::movie_routes::files::list_movie_files,
        crate::movie_routes::files::delete_movie_file,
        crate::fs_routes::browse,
        crate::config_routes::root_folders::list_root_folders,
        crate::config_routes::root_folders::get_root_folder,
        crate::config_routes::root_folders::create_root_folder,
        crate::config_routes::root_folders::delete_root_folder,
        crate::config_routes::root_folders::accept_copies,
        crate::config_routes::quality_profiles::list_quality_profiles,
        crate::config_routes::quality_profiles::get_quality_profile,
        crate::config_routes::quality_profiles::create_quality_profile,
        crate::config_routes::quality_profiles::update_quality_profile,
        crate::config_routes::quality_profiles::delete_quality_profile,
        crate::config_routes::webhooks::list_webhooks,
        crate::config_routes::webhooks::get_webhook,
        crate::config_routes::webhooks::create_webhook,
        crate::config_routes::webhooks::update_webhook,
        crate::config_routes::webhooks::delete_webhook,
        crate::config_routes::webhooks::test_webhook,
        crate::config_routes::webhooks::recent_webhook,
        crate::config_routes::cleanup::get_cleanup_settings,
        crate::config_routes::cleanup::update_cleanup_settings,
        crate::config_routes::cleanup::list_cleanup_runs,
        crate::config_routes::cleanup::run_cleanup,
        crate::config_routes::cleanup::get_cleanup_run,
        crate::config_routes::cleanup::list_cleanup_accounts,
        crate::config_routes::download_settings::get_download_settings,
        crate::config_routes::download_settings::update_download_settings,
        crate::config_routes::download_settings::apply_cutoff,
        crate::config_routes::setup_status::get_setup_status,
        crate::config_routes::setup_status::complete_setup,
        crate::config_routes::metadata_settings::get_metadata_settings,
        crate::config_routes::metadata_settings::update_metadata_settings,
        crate::config_routes::metadata_settings::test_metadata_settings,
        crate::config_routes::plex_settings::get_plex_settings,
        crate::config_routes::plex_settings::update_plex_settings,
        crate::config_routes::plex_settings::test_plex_settings,
        crate::config_routes::plex_settings::list_plex_sections,
        crate::config_routes::jellyfin_settings::get_jellyfin_settings,
        crate::config_routes::jellyfin_settings::update_jellyfin_settings,
        crate::config_routes::jellyfin_settings::test_jellyfin_settings,
        crate::config_routes::subtitle_settings::get_subtitle_settings,
        crate::config_routes::subtitle_settings::update_subtitle_settings,
        crate::config_routes::subtitle_settings::test_subtitle_settings,
        crate::config_routes::subtitle_settings::get_subtitles,
        crate::config_routes::security_status::get_security_status,
        crate::config_routes::webhooks_settings::get_webhooks_settings,
        crate::config_routes::webhooks_settings::update_webhooks_settings,
        crate::config_routes::reconcile_settings::get_reconcile_settings,
        crate::config_routes::reconcile_settings::update_reconcile_settings,
        crate::config_routes::indexer_settings::get_indexer_settings,
        crate::config_routes::indexer_settings::update_indexer_settings,
        crate::config_routes::browse_settings::get_browse_settings,
        crate::config_routes::browse_settings::update_browse_settings,
        crate::config_routes::library_settings::get_library_settings,
        crate::config_routes::library_settings::update_library_settings,
        crate::activity_routes::list_activity,
        crate::activity_routes::list_activity_days,
        crate::blocklist_routes::list_blocklist,
        crate::blocklist_routes::delete_blocklist_entry,
        crate::config_routes::library_scan::handlers::start_scan,
        crate::config_routes::library_scan::handlers::scan_status,
        crate::config_routes::library_scan::handlers::list_scan_review,
        crate::config_routes::library_scan::handlers::get_scan_review_item,
        crate::config_routes::library_scan::handlers::list_scan_review_files,
        crate::config_routes::library_scan::handlers::search_scan_review,
        crate::config_routes::library_scan::handlers::apply_scan_review,
    ),
    modifiers(&SecurityAddon),
    // What an operation takes that states no sign-in of its own, the key or the
    // session. One that takes the session alone, or asks for none, says so.
    security(("api_key" = []), ("session_cookie" = []))
)]
pub struct ApiDoc;

/// The series and calendar paths and schemas.
#[derive(OpenApi)]
#[openapi(
    paths(
        crate::home_routes::home,
        crate::home_routes::downloads,
        crate::library_search_routes::search_library,
        crate::series_routes::handlers::list_series,
        crate::series_routes::handlers::lookup_series,
        crate::series_routes::handlers::get_series,
        crate::series_routes::handlers::add_series,
        crate::series_routes::handlers::update_series,
        crate::series_routes::handlers::set_series_aliases,
        crate::series_routes::handlers::delete_series,
        crate::series_routes::handlers::set_season_monitored,
        crate::series_routes::handlers::list_episodes,
        crate::series_routes::handlers::set_episode_monitored,
        crate::series_routes::files::list_episode_files,
        crate::series_routes::files::delete_episode_file,
        crate::series_routes::files::series_owned_files,
        crate::acquisition_routes::episode::episode_acquisition,
        crate::series_routes::handlers::search_series,
        crate::series_routes::handlers::search_series_missing,
        crate::series_routes::handlers::search_season,
        crate::series_routes::handlers::search_episode,
        crate::series_routes::handlers::grab_series,
        crate::series_routes::handlers::grab_season,
        crate::series_routes::handlers::grab_episode,
        crate::series_routes::handlers::series_history,
        crate::series_routes::handlers::refresh_series,
        crate::series_routes::handlers::calendar,
        // The public `GET /api/calendar.ics` feed is intentionally NOT listed: it
        // is a non-JSON (`text/calendar`) endpoint authenticated by a
        // query-string token rather than the `api_key` scheme, so it does not
        // belong in the JSON API spec (same precedent as the movie surface's
        // non-JSON paths). Its token-management endpoints below ARE in the spec.
        crate::calendar_routes::tokens::create_calendar_token,
        crate::calendar_routes::tokens::list_calendar_tokens,
        crate::calendar_routes::tokens::revoke_calendar_token,
    )
)]
pub struct SeriesApiDoc;

/// The artist, album and metadata-profile paths and schemas.
#[derive(OpenApi)]
#[openapi(paths(
    crate::music_routes::handlers::artists::list_artists,
    crate::music_routes::handlers::artists::lookup_artists,
    crate::music_routes::handlers::albums::lookup_albums,
    crate::music_routes::handlers::artists::get_artist,
    crate::music_routes::handlers::albums::get_album,
    crate::music_routes::handlers::albums::delete_album,
    crate::music_routes::handlers::albums::refresh_album,
    crate::acquisition_routes::album::album_acquisition,
    crate::music_routes::manual_import::list_manual_import_downloads,
    crate::music_routes::manual_import::list_manual_import_files,
    crate::music_routes::manual_import::manual_import,
    crate::music_routes::handlers::albums::list_albums,
    crate::music_routes::files::list_album_files,
    crate::music_routes::files::delete_album_file,
    crate::music_routes::handlers::artists::add_artist,
    crate::music_routes::handlers::artists::add_to_artist,
    crate::music_routes::handlers::artists::get_studio_albums,
    crate::music_routes::handlers::artists::update_artist,
    crate::music_routes::handlers::artists::delete_artist,
    crate::music_routes::handlers::albums::set_album_monitored,
    crate::music_routes::handlers::albums::set_track_monitored,
    crate::music_routes::handlers::albums::search_album,
    crate::music_routes::handlers::artists::search_artist,
    crate::music_routes::handlers::artists::search_artist_missing,
    crate::music_routes::handlers::albums::search_album_missing,
    crate::music_routes::search_all::search_all_missing,
    crate::music_routes::handlers::albums::grab_album,
    crate::music_routes::handlers::artists::artist_history,
    crate::music_routes::layout::get_library_layout,
    crate::music_routes::handlers::metadata_profiles::list_metadata_profiles,
    crate::music_routes::handlers::metadata_profiles::create_metadata_profile,
    crate::music_routes::handlers::metadata_profiles::update_metadata_profile,
    crate::music_routes::handlers::metadata_profiles::delete_metadata_profile,
))]
pub struct MusicApiDoc;

/// The request paths and schemas, the portal's and the administrator's.
#[derive(OpenApi)]
#[openapi(paths(
    crate::request_routes::handlers::logout,
    crate::request_routes::handlers::me,
    crate::request_routes::requests::create_movie_request,
    crate::request_routes::requests::create_series_request,
    crate::request_routes::requests::my_requests,
    crate::request_routes::requests::cancel_my_request,
    crate::request_routes::admin::list_requests,
    crate::request_routes::admin::approve_request,
    crate::request_routes::admin::decline_request,
    crate::request_routes::browse::browse_movies,
    crate::request_routes::browse::browse_series,
    crate::request_routes::browse::browse_movie_detail,
    crate::request_routes::browse::browse_series_detail,
))]
pub struct RequestApiDoc;

/// Pre-built OpenAPI JSON `Value`. Computed once at first access.
///
/// On a serialization or parse failure the LazyLock holds
/// `Value::Null`.
pub static OPENAPI_JSON: LazyLock<Value> = LazyLock::new(|| {
    // Merged, not listed in `ApiDoc`: on a schema-name clash (`GrabAck`) a merge
    // keeps the base document's schema, which one combined derive would replace.
    let mut doc = ApiDoc::openapi();
    doc.merge(SeriesApiDoc::openapi());
    doc.merge(MusicApiDoc::openapi());
    doc.merge(RequestApiDoc::openapi());
    match doc.to_pretty_json() {
        Ok(s) => match serde_json::from_str(&s) {
            Ok(v) => v,
            Err(e) => {
                tracing::error!(error = %e, "openapi spec → Value parse failed");
                Value::Null
            }
        },
        Err(e) => {
            tracing::error!(error = %e, "openapi spec serialise failed");
            Value::Null
        }
    }
});

#[cfg(test)]
mod test {
    use super::OPENAPI_JSON;

    #[test]
    fn openapi_value_is_non_null_and_carries_title() {
        let value = &*OPENAPI_JSON;
        assert!(!value.is_null(), "OPENAPI_JSON must successfully build");
        let info = value.get("info").expect("info section");
        assert_eq!(
            "cider",
            info.get("title").and_then(|v| v.as_str()).expect("title"),
        );
    }

    #[test]
    fn auth_input_schema_is_a_tagged_union_on_kind() {
        let schema = OPENAPI_JSON
            .get("components")
            .and_then(|c| c.get("schemas"))
            .and_then(|s| s.get("AuthInput"))
            .expect("AuthInput schema present");
        let variants = schema
            .get("oneOf")
            .and_then(|v| v.as_array())
            .expect("AuthInput renders a oneOf union");
        assert_eq!(5, variants.len(), "five tagged variants: {schema}");

        // serde's internally-tagged representation: each variant is an object
        // carrying a required `kind` property whose enum is the single tag
        // value. That per-variant constant is what discriminates the union.
        let tags: Vec<String> = variants
            .iter()
            .map(|variant| {
                let kind = variant
                    .get("properties")
                    .and_then(|p| p.get("kind"))
                    .and_then(|k| k.get("enum"))
                    .and_then(|e| e.as_array())
                    .and_then(|e| e.first())
                    .and_then(|t| t.as_str())
                    .unwrap_or_else(|| panic!("variant lacks a `kind` tag enum: {variant}"));
                let required = variant
                    .get("required")
                    .and_then(|r| r.as_array())
                    .is_some_and(|r| r.iter().any(|v| v.as_str() == Some("kind")));
                assert!(required, "`kind` must be required: {variant}");
                kind.to_owned()
            })
            .collect();
        assert!(tags.contains(&"none".to_owned()), "tags: {tags:?}");
        assert!(tags.contains(&"api_key".to_owned()), "tags: {tags:?}");
        assert!(
            tags.contains(&"session_cookie".to_owned()),
            "tags: {tags:?}"
        );
        assert!(tags.contains(&"form_login".to_owned()), "tags: {tags:?}");
        assert!(
            tags.contains(&"captcha_gated_cookie".to_owned()),
            "tags: {tags:?}"
        );
    }
}
