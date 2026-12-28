//! MusicBrainz's JSON answers and what cider reads from them. Upstream data is
//! not trusted: an id is checked, and text, lengths and lists are bounded.

use std::cmp::Reverse;

use cider_core::{
    AlbumCredit, AlbumMetadata, AlbumMetadataSearchResult, ArtistMetadata,
    ArtistMetadataSearchResult, CreditedArtist, EditionSummary, Genre, MbId, PartialDate,
    ReleaseType, TrackMetadata, VotedGenre,
};
use serde::Deserialize;

use crate::util;
use crate::{MetadataError, ReleaseGroupLookup};

pub const RELEASE_STATUS_OFFICIAL: &str = "Official";
const RELEASE_STATUS_WITHDRAWN: &str = "Withdrawn";

const RELATION_WIKIDATA: &str = "wikidata";
const WIKIDATA_ENTITY_PREFIX: &str = "https://www.wikidata.org/wiki/";

// Far above any real `artist-credit[]` array, which names a handful of
// artists; a longer one is a hostile response, and its overflow is dropped.
const MAX_ARTIST_CREDIT_ENTRIES: usize = 64;

// A real track length never approaches a day, so this is far above any genuine value while bounding a hostile/garbage response.
const MAX_DURATION_MS: i64 = 24 * 60 * 60 * 1_000;

const PRIMARY_ALBUM: &str = "Album";
const PRIMARY_EP: &str = "EP";
const PRIMARY_SINGLE: &str = "Single";
// A present secondary type overrides the primary mapping where it is more specific (a "Compilation" album is a [`ReleaseType::Compilation`]).
const SECONDARY_COMPILATION: &str = "Compilation";
const SECONDARY_LIVE: &str = "Live";
const SECONDARY_SOUNDTRACK: &str = "Soundtrack";

// The MBID is decoded as a raw `String` and validated into [`MbId`] at the mapping boundary (`parse_mbid`), so a non-canonical upstream id surfaces as [`MetadataError::Malformed`] rather than requiring cider-core's `serde` feature here.
#[derive(Debug, Deserialize)]
struct MbArtistCore {
    id: String,
    name: String,
    #[serde(default, rename = "sort-name")]
    sort_name: Option<String>,
    #[serde(default)]
    disambiguation: Option<String>,
    #[serde(default)]
    country: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MbArtistSearch {
    #[serde(default)]
    pub artists: Vec<MbArtistSearchRow>,
}

#[derive(Debug, Deserialize)]
pub struct MbArtistSearchRow {
    #[serde(flatten)]
    inner: MbArtistCore,
}

#[derive(Debug, Deserialize)]
pub struct MbArtist {
    id: String,
    name: String,
    #[serde(default, rename = "sort-name")]
    sort_name: Option<String>,
    #[serde(default)]
    disambiguation: Option<String>,
    #[serde(default)]
    country: Option<String>,
    #[serde(default)]
    genres: Vec<MbGenre>,
    #[serde(default)]
    relations: Vec<MbRelation>,
}

#[derive(Debug, Deserialize)]
struct MbGenre {
    name: String,
    // The votes for it less those against it.
    #[serde(default)]
    count: i64,
}

#[derive(Debug, Deserialize)]
struct MbRelation {
    #[serde(default, rename = "type")]
    relation_type: Option<String>,
    #[serde(default)]
    url: Option<MbRelationUrl>,
}

#[derive(Debug, Deserialize)]
struct MbRelationUrl {
    #[serde(default)]
    resource: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MbReleaseGroupBrowse {
    // No serde default: without the count no page shows the list is whole.
    #[serde(rename = "release-group-count")]
    pub release_group_count: usize,
    #[serde(default, rename = "release-groups")]
    pub release_groups: Vec<MbReleaseGroup>,
}

#[derive(Debug, Deserialize)]
pub struct MbReleaseGroup {
    pub id: String,
    pub title: String,
    #[serde(default, rename = "primary-type")]
    primary_type: Option<String>,
    #[serde(default, rename = "secondary-types")]
    secondary_types: Vec<String>,
    #[serde(default, rename = "first-release-date")]
    first_release_date: Option<String>,
    #[serde(default)]
    genres: Vec<MbGenre>,
}

#[derive(Debug, Deserialize)]
pub struct MbReleaseGroupSearch {
    #[serde(default, rename = "release-groups")]
    pub release_groups: Vec<MbCreditedReleaseGroup>,
}

#[derive(Debug, Deserialize)]
pub struct MbCreditedReleaseGroup {
    #[serde(flatten)]
    group: MbReleaseGroup,
    #[serde(default, rename = "artist-credit")]
    artist_credit: Vec<MbArtistCredit>,
}

#[derive(Debug, Deserialize)]
pub struct MbReleaseGroupLookup {
    #[serde(flatten)]
    credited: MbCreditedReleaseGroup,
    // No serde default: a missing list must not read as a group with no release, which is listed.
    releases: Vec<MbReleaseStatus>,
}

impl MbReleaseGroupLookup {
    pub fn credited_artists(&self) -> Vec<MbId> {
        self.credited
            .artist_credit
            .iter()
            .take(MAX_ARTIST_CREDIT_ENTRIES)
            .filter_map(|credit| credit.artist.as_ref())
            .filter_map(|artist| MbId::try_from(artist.id.clone()).ok())
            .collect()
    }

    // The rule of the browse's `website-default`: a group with no release, or with a release of one
    // of these statuses or of none. It reads a group's first 25 releases alone, all a lookup holds.
    fn is_on_artist_pages(&self) -> bool {
        self.releases.is_empty()
            || self.releases.iter().any(|release| {
                matches!(
                    release.status.as_deref(),
                    None | Some(RELEASE_STATUS_OFFICIAL | RELEASE_STATUS_WITHDRAWN)
                )
            })
    }
}

#[derive(Debug, Deserialize)]
struct MbReleaseStatus {
    #[serde(default)]
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MbCreditedArtist {
    id: String,
}

#[derive(Debug, Deserialize)]
pub struct MbReleaseBrowse {
    #[serde(default, rename = "release-count")]
    pub release_count: usize,
    #[serde(default)]
    pub releases: Vec<MbRelease>,
}

#[derive(Debug, Deserialize)]
pub struct MbRelease {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub disambiguation: Option<String>,
    #[serde(default)]
    pub media: Vec<MbMediumSummary>,
    #[serde(default, rename = "release-group")]
    pub release_group: Option<MbReleaseGroup>,
}

#[derive(Debug, Deserialize)]
pub struct MbMediumSummary {
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default, rename = "track-count")]
    pub track_count: u32,
}

#[derive(Debug, Deserialize)]
pub struct MbReleaseDetail {
    #[serde(default)]
    media: Vec<MbMedium>,
}

#[derive(Debug, Deserialize)]
pub struct MbMedium {
    #[serde(default = "default_disc_position")]
    position: u16,
    #[serde(default)]
    pub tracks: Vec<MbTrack>,
}

#[derive(Debug, Deserialize)]
pub struct MbTrack {
    // Display track number; a string because vinyl uses "A1" etc.
    #[serde(default)]
    number: Option<String>,
    #[serde(default = "default_disc_position")]
    position: u16,
    title: String,
    #[serde(default, rename = "artist-credit")]
    artist_credit: Vec<MbArtistCredit>,
    // Track length in milliseconds, when known.
    #[serde(default)]
    pub length: Option<i64>,
    #[serde(default)]
    recording: Option<MbRecording>,
}

#[derive(Debug, Deserialize)]
struct MbArtistCredit {
    name: String,
    #[serde(default)]
    joinphrase: String,
    #[serde(default)]
    artist: Option<MbCreditedArtist>,
}

#[derive(Debug, Deserialize)]
struct MbRecording {
    #[serde(default)]
    id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MbRecordingLookup {
    // Milliseconds, when known.
    #[serde(default)]
    pub length: Option<i64>,
    #[serde(default, rename = "artist-credit")]
    artist_credit: Vec<MbArtistCredit>,
    #[serde(default)]
    pub releases: Vec<MbRecordingRelease>,
}

impl MbRecordingLookup {
    pub fn credit(&self) -> Option<String> {
        cider_core::known_credit(&credit_line(&self.artist_credit)).map(str::to_owned)
    }
}

// A release of a looked-up recording: each medium lists only the recording's
// own tracks.
#[derive(Debug, Deserialize)]
pub struct MbRecordingRelease {
    #[serde(default)]
    pub media: Vec<MbMedium>,
}

#[derive(Debug, Deserialize)]
pub struct MbReleaseListingBrowse {
    #[serde(default, rename = "release-count")]
    pub release_count: usize,
    #[serde(default)]
    pub releases: Vec<MbReleaseDetail>,
}

fn default_disc_position() -> u16 {
    1
}

// A hostile or buggy upstream must not store a malformed id.
fn parse_mbid(raw: String, context: &str) -> Result<MbId, MetadataError> {
    MbId::try_from(raw).map_err(|err| MetadataError::Malformed {
        detail: format!("{context}: {err}"),
    })
}

pub fn to_search_result(
    artist: MbArtistSearchRow,
) -> Result<ArtistMetadataSearchResult, MetadataError> {
    Ok(ArtistMetadataSearchResult {
        mb_id: parse_mbid(artist.inner.id, "artist search mbid")?,
        name: util::clamp_title(artist.inner.name),
        sort_name: opt_text(artist.inner.sort_name),
        disambiguation: opt_text(artist.inner.disambiguation),
        country: opt_text(artist.inner.country),
    })
}

pub fn to_artist_metadata(artist: MbArtist) -> Result<ArtistMetadata, MetadataError> {
    let wikidata_qid = extract_wikidata_qid(&artist.relations);
    Ok(ArtistMetadata {
        mb_id: parse_mbid(artist.id, "artist lookup mbid")?,
        name: util::clamp_title(artist.name),
        sort_name: opt_text(artist.sort_name),
        disambiguation: opt_text(artist.disambiguation),
        country: opt_text(artist.country),
        genres: util::cap_genres(artist.genres.into_iter().map(|genre| genre.name).collect()),
        wikidata_qid,
    })
}

fn extract_wikidata_qid(relations: &[MbRelation]) -> Option<String> {
    relations
        .iter()
        .filter(|relation| relation.relation_type.as_deref() == Some(RELATION_WIKIDATA))
        .find_map(|relation| {
            let resource = relation.url.as_ref()?.resource.as_deref()?;
            resource
                .strip_prefix(WIKIDATA_ENTITY_PREFIX)
                .filter(|qid| !qid.is_empty())
                .map(str::to_owned)
        })
}

pub fn to_album_search_result(
    row: MbCreditedReleaseGroup,
) -> Result<AlbumMetadataSearchResult, MetadataError> {
    let credit = album_credit(row.artist_credit);
    Ok(AlbumMetadataSearchResult {
        mb_id: parse_mbid(row.group.id, "release-group search mbid")?,
        title: util::clamp_title(row.group.title),
        release_type: map_release_type(
            row.group.primary_type.as_deref(),
            &row.group.secondary_types,
        ),
        year: row
            .group
            .first_release_date
            .as_deref()
            .and_then(PartialDate::parse)
            .map(PartialDate::year),
        credit,
    })
}

fn album_credit(credits: Vec<MbArtistCredit>) -> Option<AlbumCredit> {
    let line = credit_line(&credits);
    let artists = credits
        .into_iter()
        .take(MAX_ARTIST_CREDIT_ENTRIES)
        .filter_map(credited_artist)
        .collect();
    AlbumCredit::new(line, artists)
}

// An entry whose artist id is not canonical stays in the credit line but is
// no add key, so it is left out rather than failing the page.
fn credited_artist(credit: MbArtistCredit) -> Option<CreditedArtist> {
    let mb_id = MbId::try_from(credit.artist?.id).ok()?;
    opt_text(Some(credit.name)).map(|name| CreditedArtist { mb_id, name })
}

pub fn to_release_group_lookup(
    lookup: MbReleaseGroupLookup,
) -> Result<ReleaseGroupLookup, MetadataError> {
    let listed_for = if lookup.is_on_artist_pages() {
        lookup.credited_artists()
    } else {
        Vec::new()
    };
    to_album_metadata(lookup.credited.group).map(|album| ReleaseGroupLookup { album, listed_for })
}

pub fn to_album_metadata(group: MbReleaseGroup) -> Result<AlbumMetadata, MetadataError> {
    Ok(AlbumMetadata {
        mb_id: parse_mbid(group.id, "release-group mbid")?,
        title: util::clamp_title(group.title),
        release_type: map_release_type(group.primary_type.as_deref(), &group.secondary_types),
        first_release: group
            .first_release_date
            .as_deref()
            .and_then(PartialDate::parse),
        genres: voted_genres(group.genres),
    })
}

fn voted_genres(genres: Vec<MbGenre>) -> Vec<VotedGenre> {
    let mut voted: Vec<VotedGenre> = genres
        .into_iter()
        .filter_map(|genre| {
            let votes = u32::try_from(genre.count).ok().filter(|&votes| 0 < votes)?;
            Genre::named_by_musicbrainz(&util::clamp_title(genre.name))
                .map(|genre| VotedGenre { genre, votes })
        })
        .collect();
    voted.sort_by(|one, other| {
        (Reverse(one.votes), one.genre.name()).cmp(&(Reverse(other.votes), other.genre.name()))
    });
    voted.truncate(util::MAX_GENRES);
    voted
}

pub fn to_edition_summary(release: &MbRelease) -> Result<EditionSummary, MetadataError> {
    parse_mbid(release.id.clone(), "edition mbid").map(|id| EditionSummary {
        id,
        media_track_counts: release
            .media
            .iter()
            .map(|medium| medium.track_count)
            .collect(),
    })
}

pub fn to_tracks(release: MbReleaseDetail) -> Vec<TrackMetadata> {
    let mut tracks = Vec::new();
    for medium in release.media {
        let disc_number = medium.position;
        for track in medium.tracks {
            // A non-canonical recording id is optional metadata, not a reason to
            // fail the whole album: validate it and drop it to `None` if bad.
            let recording_mbid = track
                .recording
                .and_then(|recording| recording.id)
                .and_then(|raw| MbId::try_from(raw).ok());
            tracks.push(TrackMetadata {
                mb_id: recording_mbid,
                disc_number,
                track_number: parse_track_number(track.number.as_deref(), track.position),
                title: util::clamp_title(track.title),
                artist_credit: credit_line(&track.artist_credit),
                duration_ms: clamp_duration_ms(track.length),
            });
        }
    }
    tracks
}

fn map_release_type(primary: Option<&str>, secondary: &[String]) -> ReleaseType {
    if secondary.iter().any(|s| s == SECONDARY_SOUNDTRACK) {
        return ReleaseType::Soundtrack;
    }
    if secondary.iter().any(|s| s == SECONDARY_LIVE) {
        return ReleaseType::Live;
    }
    if secondary.iter().any(|s| s == SECONDARY_COMPILATION) {
        return ReleaseType::Compilation;
    }
    match primary {
        Some(PRIMARY_ALBUM) => ReleaseType::Album,
        Some(PRIMARY_EP) => ReleaseType::Ep,
        Some(PRIMARY_SINGLE) => ReleaseType::Single,
        _ => ReleaseType::Other,
    }
}

fn credit_line(credits: &[MbArtistCredit]) -> String {
    let mut out = String::new();
    for credit in credits.iter().take(MAX_ARTIST_CREDIT_ENTRIES) {
        out.push_str(&credit.name);
        out.push_str(&credit.joinphrase);
    }
    util::clamp_title(out)
}

pub fn clamp_duration_ms(length: Option<i64>) -> Option<i64> {
    length.filter(|&ms| (0..=MAX_DURATION_MS).contains(&ms))
}

fn parse_track_number(number: Option<&str>, position: u16) -> u16 {
    number
        .and_then(|raw| raw.parse::<u16>().ok())
        .unwrap_or(position)
}

fn opt_text(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .map(util::clamp_title)
}

#[cfg(test)]
mod test;
