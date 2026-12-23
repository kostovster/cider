//! MusicBrainz's JSON answers and what cider reads from them. Upstream data is
//! not trusted: an id is checked, and text, lengths and lists are bounded.

use cider_core::{
    AlbumCredit, AlbumMetadata, AlbumMetadataSearchResult, ArtistMetadata,
    ArtistMetadataSearchResult, CreditedArtist, EditionSummary, MbId, ReleaseType, TrackMetadata,
};

use super::{
    MAX_ARTIST_CREDIT_ENTRIES, MbArtist, MbArtistCredit, MbArtistSearchRow, MbCreditedReleaseGroup,
    MbRelation, MbRelease, MbReleaseDetail, MbReleaseGroup, MbReleaseGroupLookup,
};
use crate::util;
use crate::{MetadataError, ReleaseGroupLookup};

const RELATION_WIKIDATA: &str = "wikidata";
const WIKIDATA_ENTITY_PREFIX: &str = "https://www.wikidata.org/wiki/";

// A real track length never approaches a day, so this is far above any genuine value while bounding a hostile/garbage response.
const MAX_DURATION_MS: i64 = 24 * 60 * 60 * 1_000;

const PRIMARY_ALBUM: &str = "Album";
const PRIMARY_EP: &str = "EP";
const PRIMARY_SINGLE: &str = "Single";
// A present secondary type overrides the primary mapping where it is more specific (a "Compilation" album is a [`ReleaseType::Compilation`]).
const SECONDARY_COMPILATION: &str = "Compilation";
const SECONDARY_LIVE: &str = "Live";
const SECONDARY_SOUNDTRACK: &str = "Soundtrack";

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
            .and_then(parse_partial_year),
        credit,
    })
}

fn album_credit(credits: Vec<MbArtistCredit>) -> Option<AlbumCredit> {
    let line = util::clamp_title(join_artist_credit(&credits));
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
        year: group
            .first_release_date
            .as_deref()
            .and_then(parse_partial_year),
    })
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
                artist_credit: util::clamp_title(join_artist_credit(&track.artist_credit)),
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

fn join_artist_credit(credits: &[MbArtistCredit]) -> String {
    let mut out = String::new();
    for credit in credits.iter().take(MAX_ARTIST_CREDIT_ENTRIES) {
        out.push_str(&credit.name);
        out.push_str(&credit.joinphrase);
    }
    out
}

pub fn clamp_duration_ms(length: Option<i64>) -> Option<i64> {
    length.filter(|&ms| (0..=MAX_DURATION_MS).contains(&ms))
}

fn parse_track_number(number: Option<&str>, position: u16) -> u16 {
    number
        .and_then(|raw| raw.parse::<u16>().ok())
        .unwrap_or(position)
}

// TMDB's full-date parser would drop a bare-year value, so this reads only the leading 4-digit year.
fn parse_partial_year(raw: &str) -> Option<u16> {
    let year_part = raw.split('-').next()?;
    if year_part.len() != 4 || !year_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    year_part.parse::<u16>().ok()
}

fn opt_text(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .map(util::clamp_title)
}
