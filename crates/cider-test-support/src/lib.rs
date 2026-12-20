//! Dev-dep helpers — mocks, fixtures, e2e harness primitives.
//!
//! - [`Harness`] spawns the real `ciderd` binary against a temp-dir SQLite for
//!   subprocess HTTP e2e tests, and [`ApiClient`] calls its API.
//! - [`hard_link::is_hard_link_of`] tells whether an import hard-linked its
//!   download.
//! - [`FakeDownloadClient`] doubles a download client, and each metadata trait
//!   has one [`fake_script`]-scripted fake (`fake_*`).
//! - [`mocks`] holds the wiremock packs for the external boundaries (TMDB, a
//!   newznab indexer, a webhook subscriber, SABnzbd and NZBGet).
//! - [`fault`] arms storage faults ([`drop_table`], [`fail_inserts`]) for the
//!   fail-closed and atomicity tests, and writes rows behind the repos
//!   ([`delete_behind_the_repo`], [`fault::set_season_flag_alone`]), so no crate under test needs a raw `sqlx`
//!   handle of its own.
//! - [`file_grab_link`] reads and seeds the landing-grab link a library file row
//!   carries, for the same reason.
//! - [`activity_events`] reads back the activity events a subject carries, for
//!   the same reason.

pub mod activity_events;
pub mod api_client;
pub mod e2e;
pub mod fake_download;
pub mod fake_enrichment;
pub mod fake_metadata;
pub mod fake_music_metadata;
pub mod fake_script;
pub mod fake_series_metadata;
pub mod fault;
pub mod file_grab_link;
pub mod grab_verdict;
pub mod hard_link;
pub mod media_files;
pub mod mocks;
pub mod scan_fixture;

pub use api_client::ApiClient;
pub use e2e::{Harness, HarnessBuilder};
pub use fake_download::FakeDownloadClient;
pub use fake_enrichment::FakeEnrichmentSource;
pub use fake_metadata::FakeMetadataProvider;
pub use fake_music_metadata::FakeMusicMetadataProvider;
pub use fake_script::FakeFailure;
pub use fake_series_metadata::FakeSeriesMetadataProvider;
pub use fault::{
    clear_insert_fault, clear_tracks_refreshed, delete_behind_the_repo,
    delete_ignoring_foreign_keys, drop_table, fail_inserts, fail_inserts_matching, fail_updates,
    rename_column,
};
