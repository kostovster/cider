//! Which recorded files the import's length rule refuses at their own number.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use cider_core::{Album, Track, TrackFile};
use cider_metadata::{MetadataError, TrackListings};
use cider_storage::Storage;

use crate::error::ImportError;
use crate::landing;

use super::super::own_length::{self, OwnLength, OwnNumber};
use super::super::parse::{self, FilePlacement, MusicTags};

// v0.67.0 shipped this migration beside the length rule, so a file recorded
// before it was applied landed unjudged, whatever its grab's matcher says now.
const LENGTH_RULE_MIGRATION: i64 = 128;

#[derive(Debug, Clone)]
pub(super) struct Recorded {
    pub file: TrackFile,
    pub track: Track,
    pub album: Album,
    pub tags: MusicTags,
    pub length: Duration,
}

#[derive(Debug, Default)]
pub(super) struct Judgement {
    pub refused: Vec<Recorded>,
    pub unjudged: BTreeMap<i64, MetadataError>,
    pub read: usize,
    pub stopped: bool,
}

pub(super) async fn judge(
    storage: &Storage,
    listings: &dyn TrackListings,
    stopping: &AtomicBool,
) -> Result<Judgement, ImportError> {
    let mut judgement = Judgement::default();
    let files = storage
        .track_files()
        .landed_by_album_grabs_before(LENGTH_RULE_MIGRATION)
        .await?;
    let mut albums: Vec<(Album, Vec<Track>, Vec<TrackFile>)> = Vec::new();
    for file in files {
        match albums.last_mut() {
            Some((_, tracks, held)) if tracks.iter().any(|track| track.id == file.track_id) => {
                held.push(file);
            }
            Some(_) | None => {
                if let Some(album) = album_of(storage, &file).await? {
                    let tracks = storage.tracks().by_album(album.id).await?;
                    albums.push((album, tracks, vec![file]));
                }
            }
        }
    }
    for (album, tracks, files) in albums {
        if stopping.load(Ordering::Acquire) {
            judgement.stopped = true;
            break;
        }
        judgement.read += files.len();
        judge_album(listings, album, &tracks, files, &mut judgement).await?;
    }
    Ok(judgement)
}

async fn album_of(storage: &Storage, file: &TrackFile) -> Result<Option<Album>, ImportError> {
    let Some(track) = storage.tracks().by_id(file.track_id).await? else {
        return Ok(None);
    };
    Ok(storage.albums().by_id(track.album_id).await?)
}

async fn judge_album(
    listings: &dyn TrackListings,
    album: Album,
    tracks: &[Track],
    files: Vec<TrackFile>,
    judgement: &mut Judgement,
) -> Result<(), ImportError> {
    let mut own = Vec::new();
    for file in files {
        let Some(track) = tracks.iter().find(|track| track.id == file.track_id) else {
            continue;
        };
        let source = Path::new(&file.path);
        let tags = parse::read_tags(source).await?;
        if let (Some(length), true) = (tags.duration, at_own_number(source, &tags, track, tracks)) {
            own.push(Recorded {
                file,
                track: track.clone(),
                album: album.clone(),
                tags,
                length,
            });
        }
    }
    let claims: Vec<OwnNumber<'_>> = own
        .iter()
        .map(|recorded| OwnNumber {
            length: recorded.length,
            track: &recorded.track,
            release_group: album.mb_id.as_ref(),
        })
        .collect();
    let verdicts = own_length::judged(listings, &claims).await;
    let mut refused = Vec::new();
    for (recorded, verdict) in own.iter().zip(verdicts) {
        match verdict {
            OwnLength::Lands => {}
            OwnLength::Refused => refused.push(recorded.clone()),
            OwnLength::Unanswered(err) => {
                judgement.unjudged.insert(album.id, err);
                return Ok(());
            }
        }
    }
    judgement.refused.extend(refused);
    Ok(())
}

// The file's own number, as the import reads it (its tags, else its name),
// names its track's slot.
fn at_own_number(source: &Path, tags: &MusicTags, track: &Track, tracks: &[Track]) -> bool {
    let slot = FilePlacement::read(source, &landing::file_stem_lossy(source)).slot(
        tags,
        |disc_number, track_number| {
            tracks
                .iter()
                .any(|track| track.disc_number == disc_number && track.track_number == track_number)
        },
    );
    slot.disc == track.disc_number && slot.track == Some(track.track_number)
}
