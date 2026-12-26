//! A seedable [`ArtistLibrary`] for route tests: empty by default, with
//! builders for the rows, answers, failures and gates a test needs and
//! accessors for the calls it records.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use jiff::Timestamp;

use cider_core::{
    Album, AlbumMetadataSearchResult, Artist, ArtistMetadataSearchResult, EditionExtra, MbId,
    TrackHistory,
};
use cider_import::ImportError;
use cider_import::music::{DownloadFile, FileMapping, MappedFile, MappedOutcome};
use cider_search::{
    GrabRelease, IndexerFailureView, ReleaseOrigin, ReleaseSearchView, ReleaseView,
};
use cider_storage::AlbumCounts;

use crate::music_routes::port::{
    AddArtist, AlbumAddition, AlbumDetail, AlbumRefresh, ArtistDetail, ArtistLibrary,
    ArtistListFilter, ArtistPatch, ManualImportDownload, TrackWantOutcome,
};

#[derive(Default)]
pub struct FakeArtistLibrary {
    artists: Mutex<HashMap<i64, Artist>>,
    details: Mutex<HashMap<i64, ArtistDetail>>,
    album_details: Mutex<HashMap<i64, AlbumDetail>>,
    candidates: Mutex<Vec<ArtistMetadataSearchResult>>,
    album_candidates: Mutex<Vec<AlbumMetadataSearchResult>>,
    add_result: Mutex<Option<Artist>>,
    // What an album add to a seeded artist answers; `None` when unset.
    album_addition: Mutex<Option<AlbumAddition>>,
    // Each album add, as `(artist id, release group)`.
    albums_added: Mutex<Vec<(i64, String)>>,
    studio_albums_lacking: Mutex<u64>,
    last_delete_artist: Mutex<Option<(i64, bool)>>,
    last_delete_album: Mutex<Option<(i64, bool)>>,
    last_refresh_album: Mutex<Option<i64>>,
    refresh: Mutex<AlbumRefresh>,
    history: Mutex<HashMap<i64, Vec<TrackHistory>>>,
    albums: Mutex<HashMap<(i64, i64), Album>>,
    // Each seeded track's edition mark, keyed by `(artist, album, track)`.
    track_marks: Mutex<HashMap<(i64, i64, i64), Option<EditionExtra>>>,
    album_counts: Mutex<HashMap<i64, AlbumCounts>>,
    album_covers: Mutex<HashMap<i64, String>>,
    releases: Mutex<Vec<ReleaseView>>,
    failures: Mutex<Vec<IndexerFailureView>>,
    grabbed: Mutex<Vec<(GrabRelease, ReleaseOrigin)>>,
    manual_downloads: Mutex<Vec<ManualImportDownload>>,
    manual_files: Mutex<Vec<DownloadFile>>,
    last_manual_import: Mutex<Option<(i64, i64, Vec<FileMapping>)>>,
    // What every mapped file of a manual import comes to; `Imported` when unset.
    manual_outcome: Mutex<Option<MappedOutcome>>,
    error: Mutex<Option<ImportError>>,
    missing_calls: Mutex<Vec<i64>>,
    missing_failing: Mutex<HashSet<i64>>,
    missing_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    // Holds each delete, album refresh and manual import from the moment it is reported as a step.
    change_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    // Each tracklist fill, search start and search end, as `fill 1`, `search 1`, `done 1`,
    // each album's search, as `album 1`, and each gated change, as `change 1`.
    steps: Mutex<Option<tokio::sync::mpsc::UnboundedSender<String>>>,
}

impl FakeArtistLibrary {
    #[must_use]
    pub fn report_steps(self, steps: tokio::sync::mpsc::UnboundedSender<String>) -> Self {
        *self.steps.lock().expect("lock") = Some(steps);
        self
    }
    fn step(&self, step: String) {
        if let Some(steps) = self.steps.lock().expect("lock").as_ref() {
            steps.send(step).expect("the test still listens");
        }
    }
    #[must_use]
    pub fn seed_manual_downloads(self, downloads: Vec<ManualImportDownload>) -> Self {
        *self.manual_downloads.lock().expect("lock") = downloads;
        self
    }
    #[must_use]
    pub fn seed_manual_files(self, files: Vec<DownloadFile>) -> Self {
        *self.manual_files.lock().expect("lock") = files;
        self
    }
    #[must_use]
    pub fn seed_manual_outcome(self, outcome: MappedOutcome) -> Self {
        *self.manual_outcome.lock().expect("lock") = Some(outcome);
        self
    }
    pub fn last_manual_import(&self) -> Option<(i64, i64, Vec<FileMapping>)> {
        self.last_manual_import.lock().expect("lock").clone()
    }
    #[must_use]
    pub fn fail_missing_search_of(self, artist_id: i64) -> Self {
        self.missing_failing.lock().expect("lock").insert(artist_id);
        self
    }
    #[must_use]
    pub fn gate_missing_searches(self, gate: Arc<tokio::sync::Semaphore>) -> Self {
        *self.missing_gate.lock().expect("lock") = Some(gate);
        self
    }
    #[must_use]
    pub fn gate_changes(self, gate: Arc<tokio::sync::Semaphore>) -> Self {
        *self.change_gate.lock().expect("lock") = Some(gate);
        self
    }
    async fn pass_change_gate(&self, id: i64) {
        let gate = self.change_gate.lock().expect("lock").clone();
        if let Some(gate) = gate {
            self.step(format!("change {id}"));
            gate.acquire().await.expect("gate").forget();
        }
    }
    pub fn missing_calls(&self) -> Vec<i64> {
        self.missing_calls.lock().expect("lock").clone()
    }
    #[must_use]
    pub fn seed_artist(self, artist: Artist) -> Self {
        self.artists.lock().expect("lock").insert(artist.id, artist);
        self
    }
    #[must_use]
    pub fn seed_detail(self, detail: ArtistDetail) -> Self {
        self.details
            .lock()
            .expect("lock")
            .insert(detail.artist.id, detail);
        self
    }
    #[must_use]
    pub fn seed_album_detail(self, detail: AlbumDetail) -> Self {
        self.album_details
            .lock()
            .expect("lock")
            .insert(detail.album.id, detail);
        self
    }
    #[must_use]
    pub fn seed_candidates(self, candidates: Vec<ArtistMetadataSearchResult>) -> Self {
        *self.candidates.lock().expect("lock") = candidates;
        self
    }
    #[must_use]
    pub fn seed_album_candidates(self, candidates: Vec<AlbumMetadataSearchResult>) -> Self {
        *self.album_candidates.lock().expect("lock") = candidates;
        self
    }
    #[must_use]
    pub fn seed_add_result(self, artist: Artist) -> Self {
        *self.add_result.lock().expect("lock") = Some(artist);
        self
    }
    #[must_use]
    pub fn seed_album_addition(self, addition: AlbumAddition) -> Self {
        *self.album_addition.lock().expect("lock") = Some(addition);
        self
    }
    #[must_use]
    pub fn seed_studio_albums_lacking(self, albums: u64) -> Self {
        *self.studio_albums_lacking.lock().expect("lock") = albums;
        self
    }
    pub fn albums_added_to_artists(&self) -> Vec<(i64, String)> {
        self.albums_added.lock().expect("lock").clone()
    }
    #[must_use]
    pub fn seed_history(self, artist_id: i64, rows: Vec<TrackHistory>) -> Self {
        self.history.lock().expect("lock").insert(artist_id, rows);
        self
    }
    #[must_use]
    pub fn seed_album(self, artist_id: i64, album_id: i64, album: Album) -> Self {
        self.albums
            .lock()
            .expect("lock")
            .insert((artist_id, album_id), album);
        self
    }
    #[must_use]
    pub fn seed_track(
        self,
        (artist_id, album_id, track_id): (i64, i64, i64),
        mark: Option<EditionExtra>,
    ) -> Self {
        self.track_marks
            .lock()
            .expect("lock")
            .insert((artist_id, album_id, track_id), mark);
        self
    }
    pub fn track_mark(&self, key: (i64, i64, i64)) -> Option<EditionExtra> {
        self.track_marks
            .lock()
            .expect("lock")
            .get(&key)
            .copied()
            .flatten()
    }
    #[must_use]
    pub fn seed_album_counts(self, artist_id: i64, counts: AlbumCounts) -> Self {
        self.album_counts
            .lock()
            .expect("lock")
            .insert(artist_id, counts);
        self
    }
    #[must_use]
    pub fn seed_album_cover(self, artist_id: i64, cover_url: &str) -> Self {
        self.album_covers
            .lock()
            .expect("lock")
            .insert(artist_id, cover_url.to_owned());
        self
    }
    #[must_use]
    pub fn seed_releases(self, releases: Vec<ReleaseView>) -> Self {
        *self.releases.lock().expect("lock") = releases;
        self
    }
    #[must_use]
    pub fn seed_failures(self, failures: Vec<IndexerFailureView>) -> Self {
        *self.failures.lock().expect("lock") = failures;
        self
    }
    fn found(&self) -> ReleaseSearchView {
        ReleaseSearchView {
            releases: self.releases.lock().expect("lock").clone(),
            failures: self.failures.lock().expect("lock").clone(),
            skipped: Vec::new(),
        }
    }
    #[must_use]
    pub fn seed_refresh(self, refresh: AlbumRefresh) -> Self {
        *self.refresh.lock().expect("lock") = refresh;
        self
    }
    pub fn last_refresh_album(&self) -> Option<i64> {
        *self.last_refresh_album.lock().expect("lock")
    }
    #[must_use]
    pub fn seed_error(self, error: ImportError) -> Self {
        *self.error.lock().expect("lock") = Some(error);
        self
    }
    fn take_error(&self) -> Option<ImportError> {
        self.error.lock().expect("lock").take()
    }
    pub fn grabbed(&self) -> Vec<GrabRelease> {
        self.grabbed
            .lock()
            .expect("lock")
            .iter()
            .map(|(release, _)| release.clone())
            .collect()
    }
    pub fn grab_origins(&self) -> Vec<ReleaseOrigin> {
        self.grabbed
            .lock()
            .expect("lock")
            .iter()
            .map(|(_, origin)| *origin)
            .collect()
    }
    pub fn last_delete_artist(&self) -> Option<(i64, bool)> {
        *self.last_delete_artist.lock().expect("lock")
    }
    pub fn last_delete_album(&self) -> Option<(i64, bool)> {
        *self.last_delete_album.lock().expect("lock")
    }
}

#[async_trait]
impl ArtistLibrary for FakeArtistLibrary {
    async fn lookup(&self, _query: &str) -> Result<Vec<ArtistMetadataSearchResult>, ImportError> {
        if let Some(err) = self.take_error() {
            return Err(err);
        }
        Ok(self.candidates.lock().expect("lock").clone())
    }

    async fn lookup_albums(
        &self,
        _query: &str,
    ) -> Result<Vec<AlbumMetadataSearchResult>, ImportError> {
        if let Some(err) = self.take_error() {
            return Err(err);
        }
        Ok(self.album_candidates.lock().expect("lock").clone())
    }

    async fn add(&self, request: &AddArtist, _now: Timestamp) -> Result<Artist, ImportError> {
        if let Some(err) = self.take_error() {
            return Err(err);
        }
        self.add_result
            .lock()
            .expect("lock")
            .clone()
            .ok_or_else(|| ImportError::MetadataNotFound {
                query: request.mb_id.as_str().to_owned(),
            })
    }

    async fn add_to_artist(
        &self,
        artist_id: i64,
        release_group: &MbId,
    ) -> Result<Option<AlbumAddition>, ImportError> {
        self.albums_added
            .lock()
            .expect("lock")
            .push((artist_id, release_group.as_str().to_owned()));
        if let Some(err) = self.take_error() {
            return Err(err);
        }
        let held = self.artists.lock().expect("lock").contains_key(&artist_id);
        Ok(held
            .then(|| self.album_addition.lock().expect("lock").clone())
            .flatten())
    }

    async fn monitor_studio_albums(&self, id: i64, named: u64) -> Result<Option<u64>, ImportError> {
        if !self.artists.lock().expect("lock").contains_key(&id) {
            return Ok(None);
        }
        let lacking = *self.studio_albums_lacking.lock().expect("lock");
        if lacking == named {
            Ok(Some(lacking))
        } else {
            Err(ImportError::StudioAlbumsChanged { named, lacking })
        }
    }

    async fn list(&self, filter: &ArtistListFilter) -> Result<Vec<Artist>, ImportError> {
        Ok(self
            .artists
            .lock()
            .expect("lock")
            .values()
            .filter(|artist| filter.matches(artist))
            .cloned()
            .collect())
    }

    async fn album_counts(&self, ids: &[i64]) -> Result<HashMap<i64, AlbumCounts>, ImportError> {
        let seeded = self.album_counts.lock().expect("lock");
        Ok(ids
            .iter()
            .filter_map(|id| seeded.get(id).map(|counts| (*id, *counts)))
            .collect())
    }

    async fn album_cover_fallbacks(
        &self,
        ids: &[i64],
    ) -> Result<HashMap<i64, String>, ImportError> {
        let seeded = self.album_covers.lock().expect("lock");
        Ok(ids
            .iter()
            .filter_map(|id| seeded.get(id).map(|cover| (*id, cover.clone())))
            .collect())
    }

    async fn detail(&self, id: i64) -> Result<Option<ArtistDetail>, ImportError> {
        Ok(self.details.lock().expect("lock").get(&id).cloned())
    }

    async fn album_detail(&self, album_id: i64) -> Result<Option<AlbumDetail>, ImportError> {
        Ok(self
            .album_details
            .lock()
            .expect("lock")
            .get(&album_id)
            .cloned())
    }

    async fn update(&self, id: i64, patch: &ArtistPatch) -> Result<Option<Artist>, ImportError> {
        if let Some(err) = self.take_error() {
            return Err(err);
        }
        let mut artists = self.artists.lock().expect("lock");
        Ok(artists.get_mut(&id).map(|artist| {
            if let Some(monitored) = patch.monitored {
                artist.monitored = monitored;
            }
            if let Some(metadata_profile_id) = patch.metadata_profile_id {
                artist.metadata_profile_id = metadata_profile_id;
            }
            if let Some(quality_profile_id) = patch.quality_profile_id {
                artist.quality_profile_id = quality_profile_id;
            }
            if let Some(root_folder_id) = patch.root_folder_id {
                artist.root_folder_id = root_folder_id;
            }
            artist.clone()
        }))
    }

    async fn delete(&self, id: i64, delete_from_disk: bool) -> Result<(), ImportError> {
        *self.last_delete_artist.lock().expect("lock") = Some((id, delete_from_disk));
        self.pass_change_gate(id).await;
        if self.artists.lock().expect("lock").remove(&id).is_some() {
            Ok(())
        } else {
            Err(ImportError::ArtistNotFound { id })
        }
    }

    async fn delete_album(&self, album_id: i64, delete_files: bool) -> Result<(), ImportError> {
        *self.last_delete_album.lock().expect("lock") = Some((album_id, delete_files));
        self.pass_change_gate(album_id).await;
        if let Some(err) = self.take_error() {
            return Err(err);
        }
        Ok(())
    }

    async fn refresh_album(&self, album_id: i64) -> Result<AlbumRefresh, ImportError> {
        *self.last_refresh_album.lock().expect("lock") = Some(album_id);
        self.pass_change_gate(album_id).await;
        if let Some(err) = self.take_error() {
            return Err(err);
        }
        Ok(*self.refresh.lock().expect("lock"))
    }

    async fn set_album_monitored(
        &self,
        artist_id: i64,
        album_id: i64,
        monitored: bool,
    ) -> Result<Option<Album>, ImportError> {
        Ok(self
            .albums
            .lock()
            .expect("lock")
            .get(&(artist_id, album_id))
            .cloned()
            .map(|mut album| {
                album.monitored = monitored;
                album
            }))
    }

    async fn set_track_wanted(
        &self,
        artist_id: i64,
        album_id: i64,
        track_id: i64,
        wanted: bool,
    ) -> Result<TrackWantOutcome, ImportError> {
        let mut marks = self.track_marks.lock().expect("lock");
        let outcome = match marks.get_mut(&(artist_id, album_id, track_id)) {
            None => TrackWantOutcome::NotFound,
            Some(mark @ Some(_)) => {
                *mark = Some(if wanted {
                    EditionExtra::Wanted
                } else {
                    EditionExtra::Optional
                });
                TrackWantOutcome::Set
            }
            Some(None) if wanted => TrackWantOutcome::Set,
            Some(None) => TrackWantOutcome::OnStandardEdition,
        };
        drop(marks);
        Ok(outcome)
    }

    async fn search_album(
        &self,
        artist_id: i64,
        album_id: i64,
    ) -> Result<ReleaseSearchView, ImportError> {
        if self
            .albums
            .lock()
            .expect("lock")
            .contains_key(&(artist_id, album_id))
        {
            Ok(self.found())
        } else {
            Err(ImportError::AlbumNotFound { id: album_id })
        }
    }

    async fn search_artist(&self, artist_id: i64) -> Result<ReleaseSearchView, ImportError> {
        if let Some(err) = self.take_error() {
            return Err(err);
        }
        if self.artists.lock().expect("lock").contains_key(&artist_id) {
            Ok(self.found())
        } else {
            Err(ImportError::ArtistNotFound { id: artist_id })
        }
    }

    async fn grab_album(
        &self,
        artist_id: i64,
        album_id: i64,
        release: &GrabRelease,
        origin: ReleaseOrigin,
        _now: Timestamp,
    ) -> Result<Option<String>, ImportError> {
        if let Some(err) = self.take_error() {
            return Err(err);
        }
        if self
            .albums
            .lock()
            .expect("lock")
            .contains_key(&(artist_id, album_id))
        {
            self.grabbed
                .lock()
                .expect("lock")
                .push((release.clone(), origin));
            Ok(Some(format!("handle-{}", release.release_id)))
        } else {
            Ok(None)
        }
    }

    async fn history(&self, artist_id: i64) -> Result<Vec<TrackHistory>, ImportError> {
        if self.artists.lock().expect("lock").contains_key(&artist_id)
            || self.history.lock().expect("lock").contains_key(&artist_id)
        {
            Ok(self
                .history
                .lock()
                .expect("lock")
                .get(&artist_id)
                .cloned()
                .unwrap_or_default())
        } else {
            Err(ImportError::ArtistNotFound { id: artist_id })
        }
    }

    async fn manual_import_downloads(
        &self,
        _album_id: i64,
    ) -> Result<Vec<ManualImportDownload>, ImportError> {
        if let Some(err) = self.take_error() {
            return Err(err);
        }
        Ok(self.manual_downloads.lock().expect("lock").clone())
    }

    async fn manual_import_files(
        &self,
        _album_id: i64,
        _grab_id: i64,
    ) -> Result<Vec<DownloadFile>, ImportError> {
        if let Some(err) = self.take_error() {
            return Err(err);
        }
        Ok(self.manual_files.lock().expect("lock").clone())
    }

    async fn manual_import(
        &self,
        album_id: i64,
        grab_id: i64,
        mappings: &[FileMapping],
        _now: Timestamp,
    ) -> Result<Vec<MappedFile>, ImportError> {
        *self.last_manual_import.lock().expect("lock") =
            Some((album_id, grab_id, mappings.to_vec()));
        self.pass_change_gate(album_id).await;
        if let Some(err) = self.take_error() {
            return Err(err);
        }
        let outcome = self
            .manual_outcome
            .lock()
            .expect("lock")
            .unwrap_or(MappedOutcome::Imported);
        Ok(mappings
            .iter()
            .map(|mapping| MappedFile {
                index: mapping.index,
                track_id: mapping.track_id,
                outcome,
            })
            .collect())
    }

    async fn fill_tracklists(&self, id: i64, _now: Timestamp) -> Result<(), ImportError> {
        self.step(format!("fill {id}"));
        Ok(())
    }

    async fn search_missing(
        &self,
        id: i64,
        _now: Timestamp,
    ) -> Result<Option<crate::search_missing::SearchMissingSummary>, ImportError> {
        self.missing_calls.lock().expect("lock").push(id);
        self.step(format!("search {id}"));
        let gate = self.missing_gate.lock().expect("lock").clone();
        if let Some(gate) = gate {
            gate.acquire().await.expect("gate").forget();
        }
        self.step(format!("done {id}"));
        if self.missing_failing.lock().expect("lock").contains(&id) {
            return Err(ImportError::ArtistNotFound { id });
        }
        if self.artists.lock().expect("lock").contains_key(&id) {
            Ok(Some(crate::search_missing::SearchMissingSummary {
                considered: 1,
                grabbed: 1,
                rejected: 0,
                errored: 0,
                unmatched: 0,
                unreached: 2,
            }))
        } else {
            Ok(None)
        }
    }

    async fn search_album_missing(
        &self,
        album_id: i64,
        _now: Timestamp,
    ) -> Result<Option<crate::search_missing::SearchMissingSummary>, ImportError> {
        self.step(format!("album {album_id}"));
        let known = self
            .albums
            .lock()
            .expect("lock")
            .keys()
            .any(|&(_artist, album)| album == album_id);
        Ok(
            known.then_some(crate::search_missing::SearchMissingSummary {
                considered: 1,
                grabbed: 1,
                ..crate::search_missing::SearchMissingSummary::default()
            }),
        )
    }
}
