//! Title→provider-candidate matcher and confidence scorer.
//!
//! This layer takes a parsed library title (per media type), calls the matching
//! provider `search_*`, scores each candidate's title similarity, and returns a
//! single [`MatchVerdict`] per match unit — [`MatchVerdict::Confident`] to
//! auto-adopt, [`MatchVerdict::NeedsReview`] for the review queue, or
//! [`MatchVerdict::NoMatch`].
//!
//! Confidence is a set of explicit predicates over one `title_score`,
//! not a blended number: the best candidate whose year agrees with the
//! parsed one (within ±1 when both are present) is confident only when it
//! clears [`CONFIDENT_THRESHOLD`] and beats the next such candidate by
//! [`CONFIDENT_MARGIN`]. Music is two-level and atomic, gated by the weaker of
//! its artist and album score, and a title that names a sibling release of the
//! parsed one is never confident.

use std::collections::HashSet;

use cider_core::{AlbumCredit, AlbumMetadataSearchResult, MbId, MusicRef, ReleaseType, TmdbId};
use url::Url;

use crate::musicbrainz;
use crate::{MetadataError, MovieMetadataProviderCore, MusicMetadataProviderCore};

/// Minimum top-candidate `title_score` to auto-adopt. Inclusive.
pub const CONFIDENT_THRESHOLD: f64 = 0.92;
/// The top candidate must beat the runner-up by at least this, else the pair is
/// ambiguous and goes to review even above threshold.
pub const CONFIDENT_MARGIN: f64 = 0.03;
/// A candidate scoring below this is not offered for review unless it is the
/// tagged release group. Inclusive.
pub const REVIEW_FLOOR: f64 = 0.60;
/// A music candidate none of whose credited artists scores at least this
/// against the folder artist is not offered, unless its release group is the
/// one the album's files are tagged with. Inclusive.
pub const ARTIST_FLOOR: f64 = 0.70;
/// The most artist names, and the most album names, a music unit's search asks
/// for, the folder's own first.
pub const MAX_SEARCHED_NAMES: usize = 4;
/// A candidate whose title numbers disagree with the parsed title's ranks as if
/// its `title_score` were this much lower; the score itself is unchanged.
pub const SIBLING_RANK_PENALTY: f64 = 0.04;

// The highest title score a pair naming two releases of one family can carry:
// below the threshold, so the pair still ranks but only on the review screen.
const SIBLING_RELEASE_CAP: f64 = CONFIDENT_THRESHOLD - CONFIDENT_MARGIN;

// The digit a number may lead with and still be the same number: `vol 02` is
// `vol 2`.
const LEADING_ZERO: char = '0';

// MusicBrainz's Various Artists, as `cider_core::normalize` reads it.
const VARIOUS_ARTISTS: &str = "various artists";

const CREDIT_SEPARATOR: &str = " - ";

const NO_SCORE: f64 = 0.0;

/// One scored provider candidate — enough for the verdict predicates and the
/// review row.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate<Id> {
    /// The provider entity this candidate resolves to.
    pub id: Id,
    /// Display title: the movie's, the series' or the album's.
    pub title: String,
    /// Release / first-aired year, when the provider knows one.
    pub year: Option<u16>,
    /// Poster artwork URL, when the provider carries one (music never does).
    pub poster_url: Option<Box<Url>>,
    /// Title similarity against the parsed name, in `[0.0, 1.0]`.
    pub title_score: f64,
    /// Whether the title carries the parsed title's numbers.
    pub numbers_agree: bool,
    /// The facts its score rests on.
    pub facts: CandidateFacts,
}

/// The facts a candidate's score rests on: its credit, release kind and whether
/// its artist and title halves clear [`CONFIDENT_THRESHOLD`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateFacts {
    /// The album's artist credit as written; music only.
    pub credit: Option<String>,
    /// The album's release kind; music only.
    pub release_type: Option<ReleaseType>,
    /// Whether the credited artist the score took reads as the folder artist, at
    /// [`CONFIDENT_THRESHOLD`]; music only.
    pub artist_agrees: Option<bool>,
    /// Whether the title reads as the parsed title, at [`CONFIDENT_THRESHOLD`].
    pub title_agrees: bool,
    /// Whether the folder's own reading listed it and scores it as it scores,
    /// so it can be confident; false for a candidate only the files' tags, a
    /// provider id or another spelling of the folder's name list or score.
    pub folder_named: bool,
}

impl CandidateFacts {
    /// The facts of a movie or series candidate the folder's title search
    /// found, whose title scored `title_score`.
    #[must_use]
    pub fn titled(title_score: f64) -> Self {
        Self {
            credit: None,
            release_type: None,
            artist_agrees: None,
            title_agrees: CONFIDENT_THRESHOLD <= title_score,
            folder_named: true,
        }
    }
}

impl Candidate<MusicRef> {
    fn is_release_group(&self, release_group: &MbId) -> bool {
        self.id.release_group == *release_group
    }
}

impl<Id> Candidate<Id> {
    const fn rank_score(&self) -> f64 {
        if self.numbers_agree {
            self.title_score
        } else {
            self.title_score - SIBLING_RANK_PENALTY
        }
    }
}

/// The per-match-unit verdict — the contract the scan engine and
/// review queue compile against.
#[derive(Debug, Clone, PartialEq)]
pub enum MatchVerdict<Id> {
    /// Top candidate cleared threshold, margin, and year agreement — auto-adopt.
    Confident {
        /// The candidate to adopt.
        pick: Candidate<Id>,
        /// The other candidates, as [`MatchVerdict::NeedsReview`] would list
        /// them.
        runners_up: Vec<Candidate<Id>>,
    },
    /// The candidates clearing [`REVIEW_FLOOR`], score-desc (less
    /// [`SIBLING_RANK_PENALTY`] where the numbers disagree), for the review
    /// queue, led by the tagged release group whatever it scores.
    NeedsReview(Vec<Candidate<Id>>),
    /// No candidate cleared [`REVIEW_FLOOR`], and none is the tagged release
    /// group.
    NoMatch,
}

/// What a music unit is searched and scored by: its folder's reading and its
/// files' tags.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MusicNames {
    /// The artist and album the folder reads as, when it reads as one.
    pub folder: Option<FolderAlbum>,
    /// The files' album-artist and artist tags, album artists first, most
    /// files first; searched after the folder's artist, up to
    /// [`MAX_SEARCHED_NAMES`] artist names in all.
    pub credits: Vec<String>,
    /// The files' album tags, most files first; searched after the folder's
    /// album, up to [`MAX_SEARCHED_NAMES`] album names in all.
    pub albums: Vec<String>,
    /// The release groups the files are tagged with, most files first.
    pub release_groups: Vec<MbId>,
    /// The releases the files without a release-group tag are tagged with,
    /// most files first.
    pub releases: Vec<MbId>,
}

/// The artist and album a music folder reads as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderAlbum {
    /// The artist folder.
    pub artist: String,
    /// The album the album folder names.
    pub album: String,
    /// The album's year, when the folder names one.
    pub year: Option<u16>,
}

struct Found {
    row: AlbumMetadataSearchResult,
    listed_by_name: bool,
    id_rank: Option<usize>,
}

impl Found {
    fn merged(found: Vec<Self>) -> Vec<Self> {
        found
            .into_iter()
            .fold(Vec::new(), |mut kept: Vec<Self>, next| {
                match kept
                    .iter_mut()
                    .find(|seen| seen.row.mb_id == next.row.mb_id)
                {
                    Some(seen) => {
                        seen.listed_by_name |= next.listed_by_name;
                        seen.id_rank = seen.id_rank.or(next.id_rank);
                    }
                    None => kept.push(next),
                }
                kept
            })
    }
}

struct CreditScore<'names> {
    total: f64,
    artist: f64,
    album: f64,
    album_name: &'names str,
}

struct NameSet<'names> {
    folder: Option<&'names FolderAlbum>,
    artists: Vec<&'names str>,
    albums: Vec<&'names str>,
    release_groups: &'names [MbId],
    releases: &'names [MbId],
}

impl<'names> NameSet<'names> {
    // Various Artists never names the files' artist, so its tag joins no name set.
    fn of(names: &'names MusicNames) -> Self {
        let folder = names.folder.as_ref();
        let credits = names
            .credits
            .iter()
            .filter(|credit| cider_core::normalize(credit) != VARIOUS_ARTISTS);
        Self {
            folder,
            artists: distinct(folder.map(|folder| folder.artist.as_str()), credits),
            albums: distinct(
                folder.map(|folder| folder.album.as_str()),
                names.albums.iter(),
            ),
            release_groups: &names.release_groups,
            releases: &names.releases,
        }
    }

    fn terms(&self) -> musicbrainz::ReleaseGroupTerms<'_> {
        musicbrainz::ReleaseGroupTerms {
            albums: &self.albums,
            artists: &self.artists,
            release_groups: self.release_groups,
            releases: self.releases,
        }
    }

    fn year(&self) -> Option<u16> {
        self.folder.and_then(|folder| folder.year)
    }

    fn is_tagged(&self, release_group: &MbId) -> bool {
        self.release_groups.contains(release_group)
    }

    // The title clauses of a common title fill the result page ahead of the id clauses, and
    // a release id names no group the results show, so the ids are asked for on their own.
    async fn with_tagged(
        &self,
        provider: &dyn MusicMetadataProviderCore,
        searched: Vec<AlbumMetadataSearchResult>,
    ) -> Result<Vec<Found>, MetadataError> {
        let by_name = !self.albums.is_empty();
        let mut found: Vec<Found> = searched
            .into_iter()
            .enumerate()
            .map(|(rank, row)| Found {
                row,
                listed_by_name: by_name,
                id_rank: (!by_name).then_some(rank),
            })
            .collect();
        let missing: Vec<MbId> = self
            .release_groups
            .iter()
            .filter(|id| !found.iter().any(|found| found.row.mb_id == **id))
            .cloned()
            .collect();
        let asked = (by_name && !(missing.is_empty() && self.releases.is_empty()))
            .then(|| musicbrainz::release_group_id_query(&missing, self.releases))
            .flatten();
        if let Some(query) = asked {
            let by_id = provider.search_release_group(&query).await?;
            found.extend(by_id.into_iter().enumerate().map(|(rank, row)| Found {
                row,
                listed_by_name: false,
                id_rank: Some(rank),
            }));
        }
        Ok(Found::merged(found))
    }

    fn lead(&self, found: &[Found]) -> Option<MbId> {
        let listed = |id: &&MbId| found.iter().any(|found| found.row.mb_id == **id);
        self.release_groups
            .iter()
            .find(listed)
            .cloned()
            .or_else(|| {
                (!self.releases.is_empty())
                    .then(|| {
                        found
                            .iter()
                            .filter_map(|found| found.id_rank.map(|rank| (rank, &found.row.mb_id)))
                            .min_by_key(|(rank, _id)| *rank)
                    })
                    .flatten()
                    .map(|(_rank, id)| id.clone())
            })
    }

    fn offers(&self, found: &Found) -> bool {
        found.id_rank.is_some() || self.is_tagged(&found.row.mb_id) || self.resembles(found)
    }

    fn resembles(&self, found: &Found) -> bool {
        found.row.credit.as_ref().is_some_and(|credit| {
            credit.artists().any(|credited| {
                self.artists
                    .iter()
                    .any(|name| ARTIST_FLOOR <= similarity(name, &credited.name))
            })
        })
    }

    fn candidate(&self, found: Found) -> Option<Candidate<MusicRef>> {
        let Found {
            row,
            listed_by_name,
            id_rank: _,
        } = found;
        let credit = row.credit?;
        let stripped = self
            .folder
            .and_then(|folder| without_credit_prefix(&folder.album, &credit));
        // Ties keep the earlier credit.
        let (named, score) = credit
            .artists()
            .map(|credited| {
                let score = self.credit_score(&credited.name, stripped, &row.title);
                (credited, score)
            })
            .reduce(|best, next| {
                if best.1.total < next.1.total {
                    next
                } else {
                    best
                }
            })?;
        let folder_named = listed_by_name && self.names_by_folder(&credit, &row.title, score.total);
        Some(Candidate {
            id: MusicRef {
                artist: named.mb_id.clone(),
                release_group: row.mb_id,
            },
            year: row.year,
            poster_url: None,
            title_score: score.total,
            numbers_agree: numbers_agree(score.album_name, &row.title),
            facts: CandidateFacts {
                credit: Some(credit.line().to_owned()),
                release_type: Some(row.release_type),
                artist_agrees: Some(CONFIDENT_THRESHOLD <= score.artist),
                title_agrees: CONFIDENT_THRESHOLD <= score.album,
                folder_named,
            },
            title: row.title,
        })
    }

    fn credit_score(
        &self,
        credited: &str,
        stripped: Option<&'names str>,
        title: &str,
    ) -> CreditScore<'names> {
        let artist = self
            .artists
            .iter()
            .map(|name| similarity(name, credited))
            .fold(NO_SCORE, f64::max);
        let (album_name, album) = self
            .albums
            .iter()
            .copied()
            .chain(stripped)
            .map(|name| (name, self::title_score(name, title)))
            .reduce(|best, next| if best.1 < next.1 { next } else { best })
            .unwrap_or_default();
        CreditScore {
            total: artist.min(album),
            artist,
            album,
            album_name,
        }
    }

    // The folder's reading alone reaches `score`, from a credit written as the folder
    // artist when the search also asked for another spelling of it.
    fn names_by_folder(&self, credit: &AlbumCredit, title: &str, score: f64) -> bool {
        self.folder.is_some_and(|folder| {
            let spelled = !musicbrainz::is_spelled_otherwise(&folder.artist)
                || credit.artists().any(|credited| {
                    credited
                        .name
                        .trim()
                        .eq_ignore_ascii_case(folder.artist.trim())
                });
            let album = without_credit_prefix(&folder.album, credit)
                .map_or(NO_SCORE, |album| self::title_score(album, title))
                .max(self::title_score(&folder.album, title));
            let alone = credit
                .artists()
                .map(|credited| similarity(&folder.artist, &credited.name).min(album))
                .fold(NO_SCORE, f64::max);
            spelled && score <= alone
        })
    }
}

/// Title similarity of a parsed name against a candidate title.
///
/// A pair naming two releases of one family scores below
/// [`CONFIDENT_THRESHOLD`]: one normalized title a strict word-prefix of the
/// other (`halloween` / `halloween ii`), or titles carrying different numbers
/// (`Vol. 7` / `Vol. 8`, `7 Days` / `8 Days`; `Vol. 02` is `Vol. 2`). A year
/// passed apart from the title is none of its numbers.
#[must_use]
pub fn title_score(parsed: &str, candidate: &str) -> f64 {
    let score = similarity(parsed, candidate);
    if names_a_sibling_release(parsed, candidate) {
        score.min(SIBLING_RELEASE_CAP)
    } else {
        score
    }
}

/// Whether `candidate` carries the same numbers as `parsed`, in the same order
/// (`Vol. 02` is `Vol. 2`). A year passed apart from the title is none of its
/// numbers.
#[must_use]
pub fn numbers_agree(parsed: &str, candidate: &str) -> bool {
    numbers_of(parsed).eq(numbers_of(candidate))
}

/// Two-level atomic music score: the weaker of the artist similarity and the
/// album's title score, so either half low is not confident.
///
/// The artist half carries no sibling cap, so a credit extending the folder's
/// artist (`Calibre` / `Calibre & DRS`) still names it.
#[must_use]
pub fn music_title_score(
    parsed_artist: &str,
    parsed_album: &str,
    candidate_artist: &str,
    candidate_album: &str,
) -> f64 {
    similarity(parsed_artist, candidate_artist).min(title_score(parsed_album, candidate_album))
}

/// The verdict on scored `candidates` for a name parsed with `parsed_year`, the unit's files
/// naming the candidate `lead` by its provider id; one entity counts once, at its best score.
///
/// The best folder-named candidate clearing [`REVIEW_FLOOR`] whose year agrees is
/// [`MatchVerdict::Confident`] past [`CONFIDENT_THRESHOLD`] and [`CONFIDENT_MARGIN`], when it
/// is `lead` or there is none. The others clearing it, led by `lead` whatever it scores, are
/// its runners-up, else [`MatchVerdict::NeedsReview`] ([`MatchVerdict::NoMatch`]).
#[must_use]
pub fn decide<Id>(
    candidates: Vec<Candidate<Id>>,
    parsed_year: Option<u16>,
    lead: Option<&Id>,
) -> MatchVerdict<Id>
where
    Id: PartialEq,
{
    let (mut ranked, below_floor): (Vec<Candidate<Id>>, Vec<Candidate<Id>>) = deduped(candidates)
        .into_iter()
        .partition(|c| REVIEW_FLOOR <= c.title_score);
    ranked.sort_by(ranking);

    let pick = confident_rank(&ranked, parsed_year)
        .filter(|&rank| lead.is_none_or(|id| ranked[rank].id == *id))
        .map(|rank| ranked.remove(rank));
    let is_lead = |c: &Candidate<Id>| lead.is_some_and(|id| c.id == *id);
    let lead = ranked.iter().position(is_lead).map_or_else(
        || below_floor.into_iter().find(is_lead),
        |rank| Some(ranked.remove(rank)),
    );
    if let Some(lead) = lead {
        ranked.insert(0, lead);
    }
    match pick {
        Some(pick) => MatchVerdict::Confident {
            pick,
            runners_up: ranked,
        },
        None if ranked.is_empty() => MatchVerdict::NoMatch,
        None => MatchVerdict::NeedsReview(ranked),
    }
}

/// Match a parsed movie title against the movie provider and score the result.
pub async fn match_movie(
    provider: &dyn MovieMetadataProviderCore,
    title: &str,
    year: Option<u16>,
) -> Result<MatchVerdict<TmdbId>, MetadataError> {
    movie_candidates(provider, title, year)
        .await
        .map(|candidates| decide(candidates, year, None))
}

/// The movie provider's search results for `title` of `year`, each scored
/// against `title`.
pub async fn movie_candidates(
    provider: &dyn MovieMetadataProviderCore,
    title: &str,
    year: Option<u16>,
) -> Result<Vec<Candidate<TmdbId>>, MetadataError> {
    Ok(provider
        .search_movie(title, year)
        .await?
        .into_iter()
        .map(|c| {
            let score = title_score(title, &c.title);
            Candidate {
                id: c.tmdb_id,
                title_score: score,
                numbers_agree: numbers_agree(title, &c.title),
                title: c.title,
                year: c.year,
                poster_url: c.poster_url.map(Box::new),
                facts: CandidateFacts::titled(score),
            }
        })
        .collect())
}

/// The verdict on the provider's release groups for a music unit's `names`.
///
/// Each scores by its credited artist best matching a name, its add key, and its title
/// against the best album name. One with no such artist scoring [`ARTIST_FLOOR`] is left out
/// unless the files' ids name it; the group the most files name leads whatever it scores, and
/// only a candidate the folder's reading names can be confident.
pub async fn match_music(
    provider: &dyn MusicMetadataProviderCore,
    names: &MusicNames,
) -> Result<MatchVerdict<MusicRef>, MetadataError> {
    let names = NameSet::of(names);
    let Some(query) = musicbrainz::release_group_query(&names.terms()) else {
        return Ok(MatchVerdict::NoMatch);
    };
    let searched = provider.search_release_group(&query).await?;
    let found = names.with_tagged(provider, searched).await?;
    let lead = names.lead(&found);
    let candidates: Vec<Candidate<MusicRef>> = found
        .into_iter()
        .filter(|found| names.offers(found))
        .filter_map(|found| names.candidate(found))
        .collect();
    let lead = lead.and_then(|id| {
        candidates
            .iter()
            .find(|candidate| candidate.is_release_group(&id))
            .map(|candidate| candidate.id.clone())
    });
    Ok(decide(candidates, names.year(), lead.as_ref()))
}

// A remix filed under its remixer names the remixed artist first: `Ganja White Night - Chak Chel`.
fn without_credit_prefix<'album>(album: &'album str, credit: &AlbumCredit) -> Option<&'album str> {
    album
        .split_once(CREDIT_SEPARATOR)
        .filter(|(prefix, rest)| {
            let prefix = cider_core::normalize(prefix);
            !rest.trim().is_empty()
                && credit
                    .artists()
                    .any(|credited| cider_core::normalize(&credited.name) == prefix)
        })
        .map(|(_prefix, rest)| rest.trim())
}

fn distinct<'names, I, S>(first: Option<&'names str>, rest: I) -> Vec<&'names str>
where
    I: Iterator<Item = &'names S>,
    S: AsRef<str> + 'names + ?Sized,
{
    let mut seen = HashSet::new();
    first
        .into_iter()
        .chain(rest.map(AsRef::as_ref))
        .map(str::trim)
        .filter(|name| !name.is_empty() && seen.insert(cider_core::normalize(name)))
        .take(MAX_SEARCHED_NAMES)
        .collect()
}

// One entity listed twice counts once, at its best score and named by the folder when a
// listing as good is, so it never holds itself within the margin.
fn deduped<Id>(candidates: Vec<Candidate<Id>>) -> Vec<Candidate<Id>>
where
    Id: PartialEq,
{
    candidates
        .into_iter()
        .fold(Vec::new(), |mut kept, candidate| {
            match kept.iter_mut().find(|seen| seen.id == candidate.id) {
                Some(seen)
                    if (seen.title_score, seen.facts.folder_named)
                        < (candidate.title_score, candidate.facts.folder_named) =>
                {
                    *seen = candidate;
                }
                Some(_) => {}
                None => kept.push(candidate),
            }
            kept
        })
}

fn ranking<Id>(a: &Candidate<Id>, b: &Candidate<Id>) -> std::cmp::Ordering {
    b.rank_score().total_cmp(&a.rank_score())
}

fn confident_rank<Id>(ranked: &[Candidate<Id>], parsed_year: Option<u16>) -> Option<usize> {
    debug_assert!(
        ranked.is_sorted_by(|a, b| ranking(a, b).is_le()),
        "ranked is sorted by its rank score, best first",
    );
    let mut agreeing = ranked
        .iter()
        .enumerate()
        .filter(|(_, candidate)| year_agrees(parsed_year, candidate.year));
    let best = agreeing.next();
    let runner_up = agreeing.next();
    best.filter(|(_, top)| {
        top.facts.folder_named
            && CONFIDENT_THRESHOLD <= top.title_score
            && runner_up
                .is_none_or(|(_, next)| CONFIDENT_MARGIN <= top.title_score - next.title_score)
    })
    .map(|(rank, _)| rank)
}

/// The year rule: a candidate's year agrees within ±1 of a parsed one, never
/// when the parse carries a year the candidate lacks, and always when the
/// parse carries none.
#[must_use]
pub const fn year_agrees(parsed_year: Option<u16>, candidate_year: Option<u16>) -> bool {
    match (parsed_year, candidate_year) {
        (Some(parsed), Some(candidate)) => parsed.abs_diff(candidate) <= 1,
        // A parse that carried a year the candidate cannot corroborate is a
        // wrong-edition risk, not a free pass. Only when both sides lack a
        // year does the title term decide alone.
        (Some(_), None) => false,
        (None, _) => true,
    }
}

fn similarity(parsed: &str, candidate: &str) -> f64 {
    cider_core::jaro_winkler(
        &cider_core::normalize(parsed),
        &cider_core::normalize(candidate),
    )
}

fn names_a_sibling_release(parsed: &str, candidate: &str) -> bool {
    let parsed_form = cider_core::normalize(parsed);
    let candidate_form = cider_core::normalize(candidate);
    let parsed_words: Vec<&str> = parsed_form.split_whitespace().collect();
    let candidate_words: Vec<&str> = candidate_form.split_whitespace().collect();
    extends(&parsed_words, &candidate_words)
        || extends(&candidate_words, &parsed_words)
        || !numbers_agree(parsed, candidate)
}

fn extends(longer: &[&str], shorter: &[&str]) -> bool {
    shorter.len() < longer.len() && longer.starts_with(shorter)
}

fn numbers_of(title: &str) -> impl Iterator<Item = &str> + use<'_> {
    title
        .split(|c: char| !c.is_ascii_digit())
        .filter(|run| !run.is_empty())
        .map(|run| run.trim_start_matches(LEADING_ZERO))
}
