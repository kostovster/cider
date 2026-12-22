//! A configurable [`MusicMetadataProviderCore`].
//!
//! It answers from seeded records, a group's tracks as one edition; an unknown
//! id is [`MetadataError::NotFound`] and an unseeded list empty. Seeded hits
//! and lookups answer in place of the derived ones. A call can fail by script.

use std::collections::HashMap;

use async_trait::async_trait;

use cider_core::{
    AlbumCredit, AlbumMetadata, AlbumMetadataSearchResult, ArtistMetadata,
    ArtistMetadataSearchResult, CreditedArtist, EditionSummary, Editions, MbId, TrackMetadata,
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
                    year: album.year,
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_core::{
        AlbumMetadata, ArtistMetadata, EditionSummary, Editions, MbId, ReleaseType, TrackMetadata,
    };
    use cider_metadata::{
        MetadataError, MusicMetadataProviderCore, ReleaseGroupLookup, TrackListings,
    };

    use super::{FakeMusicMetadataProvider, MusicCall};
    use crate::fake_script::FakeFailure;

    const ARTIST_MBID: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
    const OTHER_ARTIST_MBID: &str = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";
    const RG_MBID: &str = "b1392450-e666-3926-a536-22c65f834433";

    fn mbid(raw: &str) -> MbId {
        MbId::try_from(raw).expect("fixture mbid")
    }

    fn artist(mb_id: &str, name: &str) -> ArtistMetadata {
        ArtistMetadata {
            mb_id: mbid(mb_id),
            name: name.to_owned(),
            sort_name: Some(name.to_owned()),
            disambiguation: None,
            country: Some("GB".to_owned()),
            genres: Vec::new(),
            wikidata_qid: None,
        }
    }

    fn provider() -> FakeMusicMetadataProvider {
        FakeMusicMetadataProvider::new()
            .with_artist(artist(ARTIST_MBID, "Radiohead"))
            .with_artist(artist(OTHER_ARTIST_MBID, "Portishead"))
            .with_release_groups(
                &mbid(ARTIST_MBID),
                vec![AlbumMetadata {
                    mb_id: mbid(RG_MBID),
                    title: "OK Computer".to_owned(),
                    release_type: ReleaseType::Album,
                    year: Some(1997),
                }],
            )
            .with_tracks(
                &mbid(RG_MBID),
                vec![TrackMetadata {
                    mb_id: None,
                    disc_number: 1,
                    track_number: 1,
                    title: "Airbag".to_owned(),
                    artist_credit: "Radiohead".to_owned(),
                    duration_ms: Some(284_000),
                }],
            )
    }

    #[tokio::test]
    async fn get_artist_returns_the_seeded_record() {
        let artist = provider()
            .get_artist_by_mbid(&mbid(ARTIST_MBID))
            .await
            .expect("get");
        assert_eq!("Radiohead", artist.name);
    }

    #[tokio::test]
    async fn get_artist_unknown_mbid_is_not_found() {
        let err = provider()
            .get_artist_by_mbid(&mbid("00000000-0000-4000-8000-000000000000"))
            .await
            .expect_err("unknown id");
        assert!(matches!(err, MetadataError::NotFound));
    }

    #[tokio::test]
    async fn search_filters_by_name_substring() {
        let results = provider().search_artist("head").await.expect("search");
        // Both "Radiohead" and "Portishead" contain "head".
        assert_eq!(2, results.len());
        let radiohead = provider().search_artist("radio").await.expect("search");
        assert_eq!(1, radiohead.len());
        assert_eq!("Radiohead", radiohead[0].name);
    }

    #[tokio::test]
    async fn release_groups_and_tracks_resolve_by_mbid() {
        let albums = provider()
            .artist_release_groups(&mbid(ARTIST_MBID))
            .await
            .expect("release groups");
        assert_eq!(1, albums.len());
        assert_eq!("OK Computer", albums[0].title);

        let tracks = provider()
            .album_tracks(&mbid(RG_MBID))
            .await
            .expect("tracks");
        assert_eq!(1, tracks.len());
        assert_eq!("Airbag", tracks[0].title);
    }

    #[tokio::test]
    async fn a_seeded_tracklist_is_one_edition_named_by_its_release_group() {
        let editions = provider()
            .release_group_editions(&mbid(RG_MBID))
            .await
            .expect("editions");
        let unseeded = provider()
            .release_group_editions(&mbid(ARTIST_MBID))
            .await
            .expect("editions");
        let tracks = provider()
            .edition_tracks(&mbid(RG_MBID))
            .await
            .expect("tracks");
        assert_eq!(
            (
                Editions::new(vec![EditionSummary {
                    id: mbid(RG_MBID),
                    media_track_counts: vec![1],
                }]),
                None,
                vec!["Airbag".to_owned()],
            ),
            (
                editions,
                unseeded,
                tracks
                    .into_iter()
                    .map(|track| track.title)
                    .collect::<Vec<_>>(),
            ),
            "the seeded one-track list is one edition under the release group's id; an \
             unseeded group lists none",
        );
    }

    #[tokio::test]
    async fn a_release_group_resolves_by_its_own_mbid() {
        let lookup = provider()
            .release_group(&mbid(RG_MBID))
            .await
            .expect("release group");
        assert_eq!(
            ReleaseGroupLookup {
                album: AlbumMetadata {
                    mb_id: mbid(RG_MBID),
                    title: "OK Computer".to_owned(),
                    release_type: ReleaseType::Album,
                    year: Some(1997),
                },
                listed_for: vec![mbid(ARTIST_MBID)],
            },
            lookup,
            "the seeded release group resolves by its own id, listed for the artist holding it",
        );
    }

    #[tokio::test]
    async fn a_left_out_release_group_is_credited_and_listed_for_no_artist() {
        let bootleg = AlbumMetadata {
            mb_id: mbid(OTHER_ARTIST_MBID),
            title: "Live in Praha".to_owned(),
            release_type: ReleaseType::Live,
            year: Some(2009),
        };
        let provider = provider().with_left_out_release_group(&mbid(ARTIST_MBID), bootleg.clone());
        let expected = ReleaseGroupLookup {
            album: bootleg.clone(),
            listed_for: Vec::new(),
        };

        let credited = provider
            .credited_release_group(&mbid(ARTIST_MBID), &bootleg.mb_id)
            .await
            .expect("lookup");
        let by_id = provider
            .release_group(&bootleg.mb_id)
            .await
            .expect("lookup");
        let listed = provider
            .artist_release_groups(&mbid(ARTIST_MBID))
            .await
            .expect("release groups");

        assert_eq!(
            (Some(expected.clone()), expected, false),
            (credited, by_id, listed.contains(&bootleg)),
            "both lookups answer the group, and the artist's list does not hold it",
        );
    }

    #[tokio::test]
    async fn release_group_unknown_mbid_is_not_found() {
        let err = provider()
            .release_group(&mbid("00000000-0000-4000-8000-000000000000"))
            .await
            .expect_err("unknown id");
        assert!(
            matches!(err, MetadataError::NotFound),
            "an unseeded release-group id is NotFound, got {err:?}",
        );
    }

    #[tokio::test]
    async fn a_credited_lookup_answers_a_group_seeded_for_the_artist_alone() {
        let provider = provider();
        let credited = provider
            .credited_release_group(&mbid(ARTIST_MBID), &mbid(RG_MBID))
            .await
            .expect("lookup");
        let crediting_others = provider
            .credited_release_group(&mbid(OTHER_ARTIST_MBID), &mbid(RG_MBID))
            .await
            .expect("lookup");
        let unknown = provider
            .credited_release_group(
                &mbid(ARTIST_MBID),
                &mbid("00000000-0000-4000-8000-000000000000"),
            )
            .await;
        assert_eq!(
            (true, None, true),
            (
                credited.is_some(),
                crediting_others,
                matches!(unknown, Err(MetadataError::NotFound))
            ),
            "a group seeded for the artist answers, one seeded for another artist is None, \
             and an unseeded id is NotFound",
        );
    }

    #[tokio::test]
    async fn unseeded_children_are_empty_not_an_error() {
        let albums = provider()
            .artist_release_groups(&mbid(OTHER_ARTIST_MBID))
            .await
            .expect("release groups");
        assert!(albums.is_empty());
    }
    #[tokio::test]
    async fn seeded_hits_and_lookups_answer_in_place_of_the_derived_ones() {
        let other = AlbumMetadata {
            mb_id: mbid(RG_MBID),
            title: "OK Computer OKNOTOK".to_owned(),
            release_type: ReleaseType::Album,
            year: Some(2017),
        };
        let merged = mbid(OTHER_ARTIST_MBID);
        let provider = provider()
            .with_release_group_hits(Vec::new())
            .with_release_group(&merged, other.clone());
        assert_eq!(
            (true, other),
            (
                provider
                    .search_release_group("ok computer")
                    .await
                    .expect("search")
                    .is_empty(),
                provider.release_group(&merged).await.expect("lookup").album,
            ),
            "the seeded hits and lookup answer"
        );
    }

    #[tokio::test]
    async fn seeded_listings_answer_and_unseeded_ones_are_not_found() {
        let listed = TrackMetadata {
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Airbag".to_owned(),
            artist_credit: "Radiohead".to_owned(),
            duration_ms: Some(285_000),
        };
        let provider = provider()
            .with_release_group_listings(&mbid(RG_MBID), vec![listed.clone()])
            .with_recording_listed_lengths(&mbid(ARTIST_MBID), vec![284_000, 290_000]);
        assert_eq!(
            (vec![listed], vec![284_000, 290_000]),
            (
                provider
                    .release_group_listings(&mbid(RG_MBID))
                    .await
                    .expect("seeded listings"),
                provider
                    .recording_listed_lengths(&mbid(ARTIST_MBID))
                    .await
                    .expect("seeded lengths"),
            ),
            "the seeded listings answer",
        );
        let unseeded = (
            provider
                .release_group_listings(&mbid(OTHER_ARTIST_MBID))
                .await,
            provider
                .recording_listed_lengths(&mbid(OTHER_ARTIST_MBID))
                .await,
        );
        assert!(
            matches!(
                unseeded,
                (Err(MetadataError::NotFound), Err(MetadataError::NotFound))
            ),
            "a group or recording the provider does not know is not found: {unseeded:?}",
        );
    }

    #[tokio::test]
    async fn a_scripted_failure_answers_every_call_of_its_method_and_is_counted() {
        let provider = provider().failing(MusicCall::AlbumTracks, FakeFailure::NotFound);
        let handle = provider.clone();
        let err = provider
            .album_tracks(&mbid(RG_MBID))
            .await
            .expect_err("scripted failure");
        assert!(matches!(err, MetadataError::NotFound), "got {err:?}");
        assert!(
            provider
                .edition_tracks(&mbid(RG_MBID))
                .await
                .is_ok_and(|tracks| tracks.len() == 1),
            "another method still answers"
        );
        assert_eq!(
            (1, 1),
            (
                handle.calls(MusicCall::AlbumTracks),
                handle.calls(MusicCall::EditionTracks)
            ),
            "each method's calls are counted"
        );
    }
}
