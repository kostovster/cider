// Every outcome that leaves a file unrecorded names the file and why; the
// outcomes that record the file name nothing.
#[test]
fn an_unrecorded_file_is_named_with_why() {
    use cider_import::music::{LandedTrack, MusicImportOutcome};

    use cider_api::UnrecordedCause;

    use super::Unrecorded;

    let landed = LandedTrack {
        track_id: 1,
        disc: 1,
        track: 1,
        title: "Track".to_owned(),
        artist: None,
        path: "/i.flac".to_owned(),
        source: "/i.flac".to_owned(),
        size_bytes: 1,
        quality: None,
    };
    let outcomes = [
        MusicImportOutcome::Imported {
            album_id: 1,
            landed: landed.clone(),
        },
        MusicImportOutcome::SkippedIdentical {
            album_id: 1,
            landed,
        },
        MusicImportOutcome::Conflict {
            album_id: 1,
            source: "/c.flac".to_owned(),
            destination: "/d.flac".to_owned(),
        },
        MusicImportOutcome::NoTrackMatch {
            source: "/n.flac".to_owned(),
        },
        MusicImportOutcome::ContestedSlot {
            album_id: 1,
            track_id: 1,
            source: "/h.flac".to_owned(),
            duration_ms: None,
            held: true,
        },
        MusicImportOutcome::ContestedSlot {
            album_id: 1,
            track_id: 1,
            source: "/y.flac".to_owned(),
            duration_ms: None,
            held: false,
        },
        MusicImportOutcome::RecordedOnAnotherAlbum {
            album_id: 1,
            source: "/o.flac".to_owned(),
        },
        MusicImportOutcome::TaggedForAnotherAlbum {
            album_id: 1,
            source: "/t.flac".to_owned(),
        },
        MusicImportOutcome::SkippedNonUtf8Path {
            path: "/u.flac".to_owned(),
        },
    ];
    assert_eq!(
        vec![
            None,
            None,
            Some(Unrecorded {
                file: "/c.flac",
                cause: UnrecordedCause::Conflict,
            }),
            Some(Unrecorded {
                file: "/n.flac",
                cause: UnrecordedCause::NoTrack,
            }),
            Some(Unrecorded {
                file: "/h.flac",
                cause: UnrecordedCause::HeldTrack,
            }),
            Some(Unrecorded {
                file: "/y.flac",
                cause: UnrecordedCause::CompetingClaim,
            }),
            Some(Unrecorded {
                file: "/o.flac",
                cause: UnrecordedCause::OnAnotherAlbum,
            }),
            Some(Unrecorded {
                file: "/t.flac",
                cause: UnrecordedCause::TaggedForAnotherAlbum,
            }),
            Some(Unrecorded {
                file: "/u.flac",
                cause: UnrecordedCause::NonUtf8Path,
            }),
        ],
        outcomes
            .iter()
            .map(super::unrecorded_file)
            .collect::<Vec<_>>(),
    );
}
