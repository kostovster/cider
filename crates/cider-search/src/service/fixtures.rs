//! The release views the tests of several modules share.

use cider_core::{QualityTier, ReleaseProtocol};

use crate::service::{ReleaseView, ScoreView};

pub fn album_candidate(id: &str, url: &str) -> ReleaseView {
    ReleaseView {
        release_id: id.to_owned(),
        title: format!("Pink Floyd - Animals {id}"),
        download_url: url.to_owned(),
        protocol: ReleaseProtocol::Torrent,
        size_bytes: 100,
        seeders: Some(10),
        leechers: None,
        quality: QualityTier::Flac,
        published_at: 0,
        categories: vec![3040],
        served_by: "primary".to_owned(),
        indexers: vec!["primary".to_owned()],
        score: ScoreView {
            total: 1,
            components: std::collections::BTreeMap::new(),
        },
        source_signals: None,
        imdb_id: None,
        source: None,
        languages: None,
        expected_audio_count: None,
        soulseek_match: None,
        pack_files: None,
        track_file: None,
        nzb: None,
        audio_extensions: None,
        pack: false,
        blocklisted: false,
    }
}

pub fn usenet_candidate(id: &str, url: &str) -> ReleaseView {
    ReleaseView {
        protocol: ReleaseProtocol::Usenet,
        seeders: None,
        ..album_candidate(id, url)
    }
}
