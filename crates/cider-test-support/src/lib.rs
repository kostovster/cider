//! Dev-dep helpers: the e2e harness, the fakes, the wiremock packs, the storage
//! faults and the media fixtures more than one crate's tests share. A test that
//! has to reach past a repo does so here, so no crate under test needs a raw
//! `sqlx` handle of its own.

// Every caller is a test: setup it cannot finish and an answer it cannot read must
// panic that test. The settings in clippy.toml reach only code under `#[cfg(test)]`.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

pub mod activity_events;
pub mod api_client;
pub mod clock;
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
pub mod plain_user;
pub mod scan_fixture;

pub use api_client::ApiClient;
pub use clock::{freeze_clock, step_once_asked};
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
pub use plain_user::as_plain_user;
