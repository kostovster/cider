//! A configurable [`MusicMetadataProviderCore`].
//!
//! It answers from seeded records, a group's tracks as one edition; an unknown
//! id is [`MetadataError::NotFound`] and an unseeded list empty. Seeded hits
//! and lookups answer in place of the derived ones. A call can fail by script.

use std::collections::HashMap;

use async_trait::async_trait;

use cider_core::{
    AlbumCredit, AlbumMetadata, AlbumMetadataSearchResult, ArtistMetadata,
    ArtistMetadataSearchResult, CreditedArtist, EditionSummary, Editions, MbId, PartialDate,
    TrackMetadata,
};
use cider_metadata::{MetadataError, MusicMetadataProviderCore, ReleaseGroupLookup, TrackListings};

use crate::fake_script::{BeforeCall, FakeFailure, Script};

const PROVIDER_NAME: &str = "fake-music-metadata";

/// A [`MusicMetadataProviderCore`] method, as a script or a count names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MusicCall {
    SearchArtist,
    SearchReleaseGroup,
    Artist,
    ArtistReleaseGroups,
    CreditedReleaseGroup,
    ReleaseGroup,
    AlbumTracks,
    Editions,
    EditionTracks,
    RecordingLength,
    RecordingCredit,
    ReleaseGroupListings,
    RecordingListedLengths,
}

/// An in-memory music metadata provider seeded with fixed records.
#[derive(Clone, Default)]
pub struct FakeMusicMetadataProvider {
    artists: HashMap<String, ArtistMetadata>,
    release_groups: HashMap<String, Vec<AlbumMetadata>>,
    tracks: HashMap<String, Vec<TrackMetadata>>,
    release_group_hits: Option<Vec<AlbumMetadataSearchResult>>,
    release_group_lookups: HashMap<String, AlbumMetadata>,
    // By artist MBID.
    left_out: HashMap<String, Vec<AlbumMetadata>>,
    recording_lengths: HashMap<String, Option<i64>>,
    recording_credits: HashMap<String, Option<String>>,
    listings: HashMap<String, Vec<TrackMetadata>>,
    listed_lengths: HashMap<String, Vec<i64>>,
    script: Script<MusicCall>,
}

impl FakeMusicMetadataProvider {
    /// An empty provider with no seeded records.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Seed (or replace) the [`ArtistMetadata`] returned for its MBID.
    #[must_use]
    pub fn with_artist(mut self, artist: ArtistMetadata) -> Self {
        self.artists
            .insert(artist.mb_id.as_str().to_owned(), artist);
        self
    }

    /// Seed (or replace) the release-group list returned for an artist MBID.
    #[must_use]
    pub fn with_release_groups(mut self, artist_mbid: &MbId, albums: Vec<AlbumMetadata>) -> Self {
        self.release_groups
            .insert(artist_mbid.as_str().to_owned(), albums);
        self
    }

    /// Seed (or replace) the track list returned for a release-group MBID.
    #[must_use]
    pub fn with_tracks(mut self, release_group_mbid: &MbId, tracks: Vec<TrackMetadata>) -> Self {
        self.tracks
            .insert(release_group_mbid.as_str().to_owned(), tracks);
        self
    }

    /// Answer every release-group search with `hits`, in place of the hits
    /// derived from the seeded release groups.
    #[must_use]
    pub fn with_release_group_hits(mut self, hits: Vec<AlbumMetadataSearchResult>) -> Self {
        self.release_group_hits = Some(hits);
        self
    }

    /// Answer a release-group lookup of `mb_id` with `album`, in place of the
    /// seeded release group of that MBID.
    #[must_use]
    pub fn with_release_group(mut self, mb_id: &MbId, album: AlbumMetadata) -> Self {
        self.release_group_lookups
            .insert(mb_id.as_str().to_owned(), album);
        self
    }

    /// Seed `album` as a release group that credits `artist_mbid` and that the
    /// artist's release-group list leaves out.
    #[must_use]
    pub fn with_left_out_release_group(mut self, artist_mbid: &MbId, album: AlbumMetadata) -> Self {
        self.left_out
            .entry(artist_mbid.as_str().to_owned())
            .or_default()
            .push(album);
        self
    }

    /// Seed (or replace) the length answered for recording `recording`.
    #[must_use]
    pub fn with_recording_length(mut self, recording: &MbId, length_ms: Option<i64>) -> Self {
        self.recording_lengths
            .insert(recording.as_str().to_owned(), length_ms);
        self
    }

    /// Seed (or replace) the credit answered for recording `recording`.
    #[must_use]
    pub fn with_recording_credit(mut self, recording: &MbId, credit: Option<&str>) -> Self {
        self.recording_credits
            .insert(recording.as_str().to_owned(), credit.map(str::to_owned));
        self
    }

    /// Seed (or replace) the tracks every release of `release_group` lists.
    #[must_use]
    pub fn with_release_group_listings(
        mut self,
        release_group: &MbId,
        tracks: Vec<TrackMetadata>,
    ) -> Self {
        self.listings
            .insert(release_group.as_str().to_owned(), tracks);
        self
    }

    /// Seed (or replace) every length listed for recording `recording`.
    #[must_use]
    pub fn with_recording_listed_lengths(mut self, recording: &MbId, lengths_ms: Vec<i64>) -> Self {
        self.listed_lengths
            .insert(recording.as_str().to_owned(), lengths_ms);
        self
    }

    /// Answer every `call` with `failure`.
    #[must_use]
    pub fn failing(mut self, call: MusicCall, failure: FakeFailure) -> Self {
        self.script.fail(call, failure);
        self
    }

    /// Answer the first `times` of `call` with `failure`, then as seeded.
    #[must_use]
    pub fn failing_first(mut self, call: MusicCall, failure: FakeFailure, times: usize) -> Self {
        self.script.fail_first(call, failure, times);
        self
    }

    /// Await `hook` before answering each call.
    #[must_use]
    pub fn before_each_call(mut self, hook: BeforeCall<MusicCall>) -> Self {
        self.script.run_before_each_call(hook);
        self
    }

    /// How many times `call` was made.
    #[must_use]
    pub fn calls(&self, call: MusicCall) -> usize {
        self.script.calls(call)
    }

    fn seeded_tracks(&self, mb_id: &MbId) -> Vec<TrackMetadata> {
        self.tracks.get(mb_id.as_str()).cloned().unwrap_or_default()
    }

    fn looked_up(&self, mb_id: &MbId) -> Result<ReleaseGroupLookup, MetadataError> {
        let album = self
            .release_group_lookups
            .get(mb_id.as_str())
            .or_else(|| {
                self.release_groups
                    .values()
                    .chain(self.left_out.values())
                    .flatten()
                    .find(|album| album.mb_id == *mb_id)
            })
            .cloned()
            .ok_or(MetadataError::NotFound)?;
        let listed_for = self
            .release_groups
            .iter()
            .filter(|(_, albums)| holds(albums, &album.mb_id))
            .filter_map(|(artist, _)| MbId::try_from(artist.clone()).ok())
            .collect();
        Ok(ReleaseGroupLookup { album, listed_for })
    }
}

fn holds(albums: &[AlbumMetadata], mb_id: &MbId) -> bool {
    albums.iter().any(|album| album.mb_id == *mb_id)
}

#[async_trait]
impl MusicMetadataProviderCore for FakeMusicMetadataProvider {
    fn name(&self) -> &str {
        PROVIDER_NAME
    }

    async fn search_artist(
        &self,
        query: &str,
    ) -> Result<Vec<ArtistMetadataSearchResult>, MetadataError> {
        self.script.enter(MusicCall::SearchArtist).await?;
        let needle = query.to_ascii_lowercase();
        let mut results: Vec<ArtistMetadataSearchResult> = self
            .artists
            .values()
            .filter(|artist| artist.name.to_ascii_lowercase().contains(&needle))
            .map(|artist| ArtistMetadataSearchResult {
                mb_id: artist.mb_id.clone(),
                name: artist.name.clone(),
                sort_name: artist.sort_name.clone(),
                disambiguation: artist.disambiguation.clone(),
                country: artist.country.clone(),
            })
            .collect();
        results.sort_by(|a, b| a.mb_id.as_str().cmp(b.mb_id.as_str()));
        Ok(results)
    }

    async fn search_release_group(
        &self,
        query: &str,
    ) -> Result<Vec<AlbumMetadataSearchResult>, MetadataError> {
        self.script.enter(MusicCall::SearchReleaseGroup).await?;
        if let Some(hits) = &self.release_group_hits {
            return Ok(hits.clone());
        }
        let needle = query.to_ascii_lowercase();
        let mut results: Vec<AlbumMetadataSearchResult> = self
            .release_groups
            .iter()
            .flat_map(|(artist_mbid, albums)| {
                let artist = self.artists.get(artist_mbid);
                albums.iter().map(move |album| AlbumMetadataSearchResult {
                    mb_id: album.mb_id.clone(),
                    title: album.title.clone(),
                    release_type: album.release_type,
                    year: album.first_release.map(PartialDate::year),
                    credit: artist.and_then(|artist| {
                        AlbumCredit::new(
                            artist.name.clone(),
                            vec![CreditedArtist {
                                mb_id: artist.mb_id.clone(),
                                name: artist.name.clone(),
                            }],
                        )
                    }),
                })
            })
            .filter(|result| result.title.to_ascii_lowercase().contains(&needle))
            .collect();
        results.sort_by(|a, b| a.mb_id.as_str().cmp(b.mb_id.as_str()));
        Ok(results)
    }

    async fn get_artist_by_mbid(&self, mb_id: &MbId) -> Result<ArtistMetadata, MetadataError> {
        self.script.enter(MusicCall::Artist).await?;
        self.artists
            .get(mb_id.as_str())
            .cloned()
            .ok_or(MetadataError::NotFound)
    }

    async fn artist_release_groups(
        &self,
        mb_id: &MbId,
    ) -> Result<Vec<AlbumMetadata>, MetadataError> {
        self.script.enter(MusicCall::ArtistReleaseGroups).await?;
        Ok(self
            .release_groups
            .get(mb_id.as_str())
            .cloned()
            .unwrap_or_default())
    }

    async fn credited_release_group(
        &self,
        artist: &MbId,
        release_group: &MbId,
    ) -> Result<Option<ReleaseGroupLookup>, MetadataError> {
        self.script.enter(MusicCall::CreditedReleaseGroup).await?;
        self.looked_up(release_group).map(|lookup| {
            let credited = lookup.is_listed_for(artist)
                || self
                    .left_out
                    .get(artist.as_str())
                    .is_some_and(|albums| holds(albums, &lookup.album.mb_id));
            credited.then_some(lookup)
        })
    }

    async fn release_group(&self, mb_id: &MbId) -> Result<ReleaseGroupLookup, MetadataError> {
        self.script.enter(MusicCall::ReleaseGroup).await?;
        self.looked_up(mb_id)
    }

    async fn album_tracks(&self, mb_id: &MbId) -> Result<Vec<TrackMetadata>, MetadataError> {
        self.script.enter(MusicCall::AlbumTracks).await?;
        Ok(self.seeded_tracks(mb_id))
    }

    async fn release_group_editions(
        &self,
        mb_id: &MbId,
    ) -> Result<Option<Editions>, MetadataError> {
        self.script.enter(MusicCall::Editions).await?;
        Ok(self.tracks.get(mb_id.as_str()).and_then(|tracks| {
            let discs = tracks.iter().map(|track| track.disc_number).max();
            let media_track_counts: Vec<u32> = (1..=discs.unwrap_or_default())
                .map(|disc| {
                    tracks
                        .iter()
                        .filter(|track| track.disc_number == disc)
                        .fold(0, |count, _track| count + 1)
                })
                .collect();
            (!tracks.is_empty())
                .then(|| EditionSummary {
                    id: mb_id.clone(),
                    media_track_counts,
                })
                .and_then(|edition| Editions::new(vec![edition]))
        }))
    }

    async fn edition_tracks(&self, release: &MbId) -> Result<Vec<TrackMetadata>, MetadataError> {
        self.script.enter(MusicCall::EditionTracks).await?;
        Ok(self.seeded_tracks(release))
    }

    async fn recording_length(&self, recording: &MbId) -> Result<Option<i64>, MetadataError> {
        self.script.enter(MusicCall::RecordingLength).await?;
        self.recording_lengths
            .get(recording.as_str())
            .copied()
            .ok_or(MetadataError::NotFound)
    }

    async fn recording_credit(&self, recording: &MbId) -> Result<Option<String>, MetadataError> {
        self.script.enter(MusicCall::RecordingCredit).await?;
        self.recording_credits
            .get(recording.as_str())
            .cloned()
            .ok_or(MetadataError::NotFound)
    }
}

#[async_trait]
impl TrackListings for FakeMusicMetadataProvider {
    async fn release_group_listings(
        &self,
        mb_id: &MbId,
    ) -> Result<Vec<TrackMetadata>, MetadataError> {
        self.script.enter(MusicCall::ReleaseGroupListings).await?;
        self.listings
            .get(mb_id.as_str())
            .cloned()
            .ok_or(MetadataError::NotFound)
    }

    async fn recording_listed_lengths(&self, recording: &MbId) -> Result<Vec<i64>, MetadataError> {
        self.script.enter(MusicCall::RecordingListedLengths).await?;
        self.listed_lengths
            .get(recording.as_str())
            .cloned()
            .ok_or(MetadataError::NotFound)
    }
}

#[cfg(test)]
mod test;
