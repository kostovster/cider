use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};

use tokio::task::JoinHandle;
use wiremock::MockServer;

use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_core::MediaType;
use cider_events::{BusConfig, EventBus};
use cider_http::test_util;
use cider_import::settle::fingerprint::Program;
use cider_mediaserver::{LibraryNotifier, PlexClient, PlexConfig, PlexSections};
use cider_test_support::media_files;

// `pub`: a test binary uses only part of them, and a private module's unused items fail the build as dead code.
pub mod conflicts;
pub mod music;
pub mod track_files;

static LENGTHS: LazyLock<Program> =
    LazyLock::new(|| Program::new(PathBuf::from(media_files::LENGTH_CHILD)));

// What the pipelines read lengths through, as no test here can run `ciderd`.
pub fn lengths() -> &'static Program {
    &LENGTHS
}

// The dispatcher join handle is kept alive for the test's duration.
pub fn quiet_bus() -> (EventBus, JoinHandle<()>) {
    EventBus::start(BusConfig::default(), Vec::new()).expect("event bus")
}

// A Plex server at `server` with only `media`'s section, as the one media server the pipeline notifies; a failing server answers once.
pub fn plex_notifier(server: &MockServer, media: MediaType) -> Arc<dyn LibraryNotifier> {
    Arc::new(
        PlexClient::create(
            PlexConfig::new(
                BaseUrl::parse(&server.uri()).expect("server uri"),
                SecretString::new("plex-token"),
                PlexSections {
                    movies: matches!(media, MediaType::Movies).then(|| "1".to_owned()),
                    series: matches!(media, MediaType::Tv).then(|| "1".to_owned()),
                    music: matches!(media, MediaType::Music).then(|| "1".to_owned()),
                },
                test_util::open_egress(),
            ),
            test_util::roomy_bucket(),
            test_util::fast_retry(1),
        )
        .expect("plex client"),
    )
}

pub async fn finishes_unheld<F>(import: Pin<&mut F>) -> bool
where
    F: Future,
{
    const TURNS_A_FREE_IMPORT_NEEDS: usize = 100_000;
    tokio::select! {
        biased;
        _ = import => true,
        () = async {
            for _ in 0..TURNS_A_FREE_IMPORT_NEEDS {
                tokio::task::yield_now().await;
            }
        } => false,
    }
}

// A silent 8 kHz 8-bit mono PCM stream.
pub fn wav_bytes() -> Vec<u8> {
    const RATE: u32 = 8_000;
    let data = vec![0x80_u8; 624];
    let data_len = u32::try_from(data.len()).expect("fits");
    let mut bytes = b"RIFF".to_vec();
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&RATE.to_le_bytes());
    bytes.extend_from_slice(&RATE.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&8_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    bytes.extend_from_slice(&data);
    bytes
}
