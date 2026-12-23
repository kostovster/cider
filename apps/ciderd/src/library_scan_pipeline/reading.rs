use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::path::Path;

use url::Url;

use cider_core::{MbId, MediaType, RootFolder, SeriesExternalId, TmdbId, TvdbId};
use cider_import::ImportError;
use cider_import::music::parse::{self, MusicTags};
use cider_import::place;
use cider_import::sidecar::SidecarIds;
use cider_metadata::matcher::{
    self, Candidate, CandidateFacts, FolderAlbum, MatchVerdict, MusicNames,
};
use cider_metadata::{
    Freshness, MetadataError, MovieMetadataProviderCore, SeriesMetadataProviderCore,
};
use cider_parser::LibraryName;

use crate::library_scan::ScanError;
use crate::library_scan::walk::ScanUnit;

use super::video::{self, SeriesKeying};

const NO_FOLDER_TITLE_SCORE: f64 = 0.0;

pub struct Reading<Evidence> {
    pub root_folder_id: i64,
    pub parsed: Option<LibraryName>,
    pub evidence: Evidence,
}

struct RootSegments<'file> {
    root_folder_id: i64,
    segments: Vec<&'file str>,
}

struct Located {
    root_folder_id: i64,
    parsed: Option<LibraryName>,
}

// The files' credits, album artists first, and album tags, each most files first.
struct TagNames {
    credits: Vec<String>,
    albums: Vec<String>,
}

impl TagNames {
    fn of(tags: &[MusicTags]) -> Self {
        let album_artists = ranked(tags.iter().filter_map(|tags| tags.album_artist.as_ref()));
        let artists = ranked(tags.iter().filter_map(|tags| tags.artist.as_ref()));
        Self {
            credits: album_artists.into_iter().chain(artists).collect(),
            albums: ranked(tags.iter().filter_map(|tags| tags.album_title.as_ref())),
        }
    }
}

struct Found<Id> {
    id: Id,
    title: String,
    year: Option<u16>,
    poster_url: Option<Url>,
}

// `ids` caps the tagged ids a music unit searches for, as many as it proves.
pub async fn read_music(
    unit: &ScanUnit,
    roots: &[RootFolder],
    ids: usize,
) -> Result<Option<Reading<MusicNames>>, ScanError> {
    let Some(located) = located(unit, roots) else {
        return Ok(None);
    };
    let names = music_names(unit, located.parsed.as_ref(), ids).await?;
    Ok(Some(Reading {
        root_folder_id: located.root_folder_id,
        parsed: located.parsed,
        evidence: names,
    }))
}

// `ids` reads the unit's own sidecar, a movie's or a series', and runs only for a located unit.
pub async fn read_sidecar(
    unit: &ScanUnit,
    roots: &[RootFolder],
    ids: impl Future<Output = SidecarIds>,
) -> Option<Reading<SidecarIds>> {
    let located = located(unit, roots)?;
    Some(Reading {
        root_folder_id: located.root_folder_id,
        parsed: located.parsed,
        evidence: ids.await,
    })
}

pub fn parsed(unit: &ScanUnit, roots: &[RootFolder]) -> Option<LibraryName> {
    located(unit, roots)?.parsed
}

// A non-UTF-8 segment leaves the file out, as the walk does.
fn below_root<'file>(
    file: &'file Path,
    roots: &[RootFolder],
    media: MediaType,
) -> Option<RootSegments<'file>> {
    let root = place::owning_root(roots, media, file)?;
    let segments: Vec<&str> = file
        .strip_prefix(Path::new(&root.path))
        .ok()?
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect();
    (!segments.is_empty()).then_some(RootSegments {
        root_folder_id: root.id,
        segments,
    })
}

// The names a review search asks for `title` under: the folder's artist, else the files'
// credits; `None` when neither names an artist.
pub fn searched(names: MusicNames, title: &str) -> Option<MusicNames> {
    let names_an_artist =
        names.folder.is_some() || names.credits.iter().any(|credit| !credit.trim().is_empty());
    let albums = if names.folder.is_some() {
        Vec::new()
    } else {
        vec![title.to_owned()]
    };
    names_an_artist.then(|| MusicNames {
        folder: names.folder.map(|folder| FolderAlbum {
            album: title.to_owned(),
            year: None,
            ..folder
        }),
        albums,
        ..names
    })
}

// The movie the folder names and the one its own sidecar names, scored against the folder's
// title.
pub async fn movie_verdict(
    provider: &dyn MovieMetadataProviderCore,
    parsed: Option<&LibraryName>,
    ids: &SidecarIds,
) -> Result<MatchVerdict<TmdbId>, MetadataError> {
    let (title, year) = match parsed {
        Some(LibraryName::Movie { title, year }) => (Some(title.as_str()), *year),
        _ => (None, None),
    };
    let by_id = movie_by_id(provider, ids)
        .await?
        .map(|found| sidecar_candidate(title, found));
    let named = match title {
        Some(title) => matcher::movie_candidates(provider, title, year).await?,
        None => Vec::new(),
    };
    Ok(sidecar_verdict(by_id, named, year))
}

// The series the folder names, keyed by TVDB id, and the one its own sidecar names; an
// episode carries no year, so the series year is unconstrained.
pub async fn series_verdict(
    service: &dyn SeriesMetadataProviderCore,
    series_title: Option<&str>,
    ids: &SidecarIds,
) -> Result<MatchVerdict<TvdbId>, MetadataError> {
    let by_id = series_by_id(service, ids)
        .await?
        .map(|found| sidecar_candidate(series_title, found));
    let named = match series_title {
        Some(title) => match video::keyed_series_candidates(service, title).await {
            SeriesKeying::Keyed(candidates) => candidates,
            SeriesKeying::ProviderFailed(err) => return Err(err),
        },
        None => Vec::new(),
    };
    Ok(sidecar_verdict(by_id, named, None))
}

fn located(unit: &ScanUnit, roots: &[RootFolder]) -> Option<Located> {
    let below: Vec<RootSegments<'_>> = unit
        .files
        .iter()
        .filter_map(|file| below_root(Path::new(file), roots, unit.media_type))
        .collect();
    let root_folder_id = below.first()?.root_folder_id;
    let parsed = below
        .iter()
        .find_map(|file| cider_parser::parse_library_name(&file.segments, unit.media_type));
    Some(Located {
        root_folder_id,
        parsed,
    })
}

async fn music_names(
    unit: &ScanUnit,
    parsed: Option<&LibraryName>,
    ids: usize,
) -> Result<MusicNames, ScanError> {
    let mut tags = Vec::with_capacity(unit.files.len());
    for file in &unit.files {
        tags.push(
            parse::read_tags(Path::new(file))
                .await
                .map_err(|err| ScanError::from(ImportError::from(err)))?,
        );
    }
    let release_groups: Vec<MbId> = ranked(
        tags.iter()
            .filter_map(|tags| tags.album_release_group_mbid.as_ref()),
    )
    .into_iter()
    .take(ids)
    .collect();
    debug_assert!(
        release_groups.len() <= ids,
        "the release groups were cut to `ids`"
    );
    let releases = ranked(
        tags.iter()
            .filter(|tags| tags.album_release_group_mbid.is_none())
            .filter_map(|tags| tags.release_mbid.as_ref()),
    )
    .into_iter()
    .take(ids - release_groups.len())
    .collect();
    let named = TagNames::of(&tags);
    Ok(MusicNames {
        folder: folder_album(parsed),
        credits: named.credits,
        albums: named.albums,
        release_groups,
        releases,
    })
}

fn folder_album(parsed: Option<&LibraryName>) -> Option<FolderAlbum> {
    match parsed? {
        LibraryName::Track {
            artist,
            album,
            album_year,
            ..
        } => Some(FolderAlbum {
            artist: artist.clone(),
            album: album.clone(),
            year: *album_year,
        }),
        LibraryName::Movie { .. } | LibraryName::Episode { .. } => None,
    }
}

// Most files first, the lowest on a tie.
fn ranked<'tags, I, T>(values: I) -> Vec<T>
where
    I: Iterator<Item = &'tags T>,
    T: Ord + Clone + 'tags,
{
    let tally = values.fold(BTreeMap::<&T, usize>::new(), |mut tally, value| {
        *tally.entry(value).or_default() += 1;
        tally
    });
    let mut counted: Vec<(&T, usize)> = tally.into_iter().collect();
    counted.sort_by_key(|&(_value, count)| Reverse(count));
    counted
        .into_iter()
        .map(|(value, _count)| value.clone())
        .collect()
}

// A sidecar id the provider does not know names nothing.
async fn movie_by_id(
    provider: &dyn MovieMetadataProviderCore,
    ids: &SidecarIds,
) -> Result<Option<Found<TmdbId>>, MetadataError> {
    if let Some(tmdb_id) = ids.tmdb_movie {
        return match provider.get_movie(tmdb_id, Freshness::Cached).await {
            Ok(movie) => Ok(Some(Found {
                id: tmdb_id,
                title: movie.title,
                year: movie.year,
                poster_url: movie.poster_url,
            })),
            Err(MetadataError::NotFound) => Ok(None),
            Err(err) => Err(err),
        };
    }
    let Some(imdb_id) = &ids.imdb else {
        return Ok(None);
    };
    Ok(provider.find_movie(imdb_id).await?.map(|movie| Found {
        id: movie.tmdb_id,
        title: movie.title,
        year: movie.year,
        poster_url: movie.poster_url,
    }))
}

async fn series_by_id(
    service: &dyn SeriesMetadataProviderCore,
    ids: &SidecarIds,
) -> Result<Option<Found<TvdbId>>, MetadataError> {
    let Some(id) = ids
        .tvdb
        .map(SeriesExternalId::Tvdb)
        .or_else(|| ids.imdb.clone().map(SeriesExternalId::Imdb))
    else {
        return Ok(None);
    };
    let Some(found) = service.find_series(&id).await? else {
        return Ok(None);
    };
    let tvdb_id = match (&id, found.tmdb_id) {
        (SeriesExternalId::Tvdb(tvdb_id), _tmdb_id) => Some(*tvdb_id),
        (SeriesExternalId::Imdb(_imdb_id), Some(tmdb_id)) => {
            service.resolve_tvdb_from_tmdb(tmdb_id).await?
        }
        (SeriesExternalId::Imdb(_imdb_id), None) => None,
    };
    Ok(tvdb_id.map(|tvdb_id| Found {
        id: tvdb_id,
        title: found.title,
        year: found.year,
        poster_url: found.poster_url,
    }))
}

fn sidecar_candidate<Id>(folder_title: Option<&str>, found: Found<Id>) -> Candidate<Id> {
    let score = folder_title.map_or(NO_FOLDER_TITLE_SCORE, |title| {
        matcher::title_score(title, &found.title)
    });
    Candidate {
        id: found.id,
        numbers_agree: folder_title.is_none_or(|title| matcher::numbers_agree(title, &found.title)),
        title: found.title,
        year: found.year,
        poster_url: found.poster_url.map(Box::new),
        title_score: score,
        facts: CandidateFacts {
            folder_named: false,
            ..CandidateFacts::titled(score)
        },
    }
}

// A title's own sidecar id adopts when its year agrees with the folder's, else it leads the
// review; with none the folder's search decides.
fn sidecar_verdict<Id>(
    by_id: Option<Candidate<Id>>,
    named: Vec<Candidate<Id>>,
    year: Option<u16>,
) -> MatchVerdict<Id>
where
    Id: PartialEq + Clone,
{
    let Some(by_id) = by_id else {
        return matcher::decide(named, year, None);
    };
    let adopts = matcher::year_agrees(year, by_id.year);
    let lead = by_id.id.clone();
    let candidates = std::iter::once(by_id).chain(named).collect();
    match matcher::decide(candidates, year, Some(&lead)) {
        MatchVerdict::NeedsReview(mut listed)
            if adopts && listed.first().is_some_and(|first| first.id == lead) =>
        {
            let pick = listed.remove(0);
            MatchVerdict::Confident {
                pick,
                runners_up: listed,
            }
        }
        verdict => verdict,
    }
}

#[cfg(test)]
mod test {
    use cider_core::{MediaType, RootFolder};
    use cider_parser::LibraryName;
    use jiff::Timestamp;

    use crate::library_scan::walk::ScanUnit;

    use super::{located, parsed};

    const OUTER_ID: i64 = 1;
    const INNER_ID: i64 = 2;

    fn music_root(id: i64, path: &str) -> RootFolder {
        RootFolder {
            id,
            path: path.to_owned(),
            media_type: MediaType::Music,
            created_at: Timestamp::UNIX_EPOCH,
            copies_accepted_at: None,
        }
    }

    #[test]
    fn a_unit_under_nested_roots_is_read_below_the_deepest() {
        let outer = music_root(OUTER_ID, "/music");
        let inner = music_root(INNER_ID, "/music/classical");
        let unit = ScanUnit {
            media_type: MediaType::Music,
            key: "/music/classical/Bach/Mass in B minor".to_owned(),
            files: vec!["/music/classical/Bach/Mass in B minor/01.flac".to_owned()],
        };
        let read = |roots: &[RootFolder]| {
            (
                located(&unit, roots).map(|located| located.root_folder_id),
                parsed(&unit, roots),
            )
        };
        let below_the_inner = (
            Some(INNER_ID),
            Some(LibraryName::Track {
                artist: "Bach".to_owned(),
                album: "Mass in B minor".to_owned(),
                album_year: None,
                track_number: Some(1),
            }),
        );

        assert_eq!(
            [below_the_inner.clone(), below_the_inner],
            [read(&[outer.clone(), inner.clone()]), read(&[inner, outer]),],
            "the inner root's artist and album, whichever root is listed first",
        );
    }
}
