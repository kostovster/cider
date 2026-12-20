//! The unified TV query + scope-match layer shared by the RSS auto-loop and the
//! interactive ranked picker.
//!
//! Data and matching only — each entry point
//! keeps its own control flow.

use cider_api::series_routes::port::SearchScope;
use cider_core::{EpisodeIndex, Series, TitledSeries};
use cider_parser::{EpisodeNumbers, ParsedRelease};
use cider_search::{ReleaseView, SearchTarget, TvSearch};

use crate::acquire::query::{AcquisitionQuery, SearchCategories};
use crate::acquire::strategy::Candidate;

/// Which entry point is issuing a TV query — the axis on which the two entry
/// points deliberately differ.
///
/// Encoding the difference as data keeps each entry point's outbound queries byte-identical.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::tv) enum TvQueryForm {
    /// The RSS / search-missing auto-loop: plain `t=search` on the raw title.
    Loop,
    /// The interactive ranked picker: structured `t=tvsearch` on the cleaned
    /// title.
    Picker,
}

impl TvQueryForm {
    fn title(self, series_title: &str) -> String {
        match self {
            Self::Loop => series_title.to_owned(),
            Self::Picker => cider_core::clean_title(series_title),
        }
    }

    fn tv(self, title: &str, season: u16, episode: Option<u16>) -> Option<TvSearch> {
        match self {
            Self::Loop => None,
            Self::Picker => Some(TvSearch {
                title: title.to_owned(),
                season,
                episode,
            }),
        }
    }
}

/// The Sonarr-style episode query for one episode: `"<title> SxxEyy"` text, plus
/// the structured episode context under [`TvQueryForm::Picker`].
pub(in crate::tv) fn episode_query(
    series_title: &str,
    season: u16,
    episode: u16,
    form: TvQueryForm,
) -> AcquisitionQuery {
    let title = form.title(series_title);
    let tv = form.tv(&title, season, Some(episode));
    AcquisitionQuery {
        text: format!("{title} S{season:02}E{episode:02}"),
        categories: SearchCategories::TV.set(),
        tv,
    }
}

/// The Sonarr-style season-pack query: `"<title> Sxx"` text (no episode suffix)
/// so a whole-season torrent — which carries no `Eyy` in its title — matches,
/// plus the structured season context under [`TvQueryForm::Picker`].
pub(in crate::tv) fn season_pack_query(
    series_title: &str,
    season: u16,
    form: TvQueryForm,
) -> AcquisitionQuery {
    let title = form.title(series_title);
    let tv = form.tv(&title, season, None);
    AcquisitionQuery {
        text: format!("{title} S{season:02}"),
        categories: SearchCategories::TV.set(),
        tv,
    }
}

// Text trackers (RuTracker, Internet Archive, apibay) answer only a bare title query.
pub(in crate::tv) fn bare_query(series_title: &str) -> AcquisitionQuery {
    AcquisitionQuery {
        text: cider_core::clean_title(series_title),
        categories: SearchCategories::TV.set(),
        tv: None,
    }
}

/// The full set of searches the **picker** issues for a scope.
///
/// A `Series`/`Season` scope issues **one `"<title> Sxx"` season-pack query per
/// distinct season** (ascending, de-duplicated) **plus one bare-title query** for
/// the whole scope; the bare-title query is what a text-based tracker (which cannot match the
/// `Sxx` suffix) actually returns results for. An `Episode` scope issues its
/// `SxxEyy` queries plus the same one bare-title query.
///
/// The title is scene-cleaned, so every derived query
/// carries the scene form of the title (`X-Men '97` → `X-Men 97`); an apostrophe
/// or other scene-hostile punctuation left in a search term returns nothing on
/// the trackers that strip it.
pub(in crate::tv) fn tv_search_queries(
    series_title: &str,
    scope: SearchScope,
    episodes: &[(u16, u16)],
) -> Vec<AcquisitionQuery> {
    let mut queries: Vec<AcquisitionQuery> = match scope {
        SearchScope::Episode(_) => episodes
            .iter()
            .map(|(season, episode)| {
                episode_query(series_title, *season, *episode, TvQueryForm::Picker)
            })
            .collect(),
        SearchScope::Series | SearchScope::Season(_) => {
            let mut seasons: Vec<u16> = episodes.iter().map(|(season, _)| *season).collect();
            seasons.sort_unstable();
            seasons.dedup();
            seasons
                .into_iter()
                .map(|season| season_pack_query(series_title, season, TvQueryForm::Picker))
                .collect()
        }
    };
    // One extra bare-title query per scope — the only shape text trackers return
    // for.
    if !episodes.is_empty() {
        queries.push(bare_query(series_title));
    }
    queries
}

/// The target a search of `series` scores against: the series' title and
/// `titles`, under the series' original language.
pub(in crate::tv) fn series_target<T>(series: &Series, titles: T) -> SearchTarget
where
    T: IntoIterator<Item = String>,
{
    SearchTarget::for_library(std::iter::once(series.title.clone()).chain(titles))
        .with_original_language(series.original_language.clone())
}

/// Whether a release advertised for `series` is a release of it rather than of
/// another show whose name contains, ends in or extends its title.
///
/// A targeted query returns every release whose name carries the searched
/// words (`Outback Terror The Falconio Murder S01E01` for *The Terror*).
pub(in crate::tv) fn release_is_the_series(series: TitledSeries<'_>, release_title: &str) -> bool {
    cider_core::release_names_the_series(series, &cider_parser::series_name_of(release_title))
}

/// The episodes a release or file name is, its episode title judged against
/// the series' `index`; `None` when it names no episode.
pub(in crate::tv) fn episodes_named(name: &str, index: &EpisodeIndex) -> Option<EpisodeNumbers> {
    cider_parser::episode_name_of(name).map(|named| named.episodes_in(index))
}

/// Whether `parsed` is a whole-season pack of exactly `season`: it names the
/// season and carries no episode number.
pub(in crate::tv) fn is_season_pack(parsed: &ParsedRelease, season: u16) -> bool {
    parsed.season == Some(season) && parsed.episodes.is_empty()
}

/// What an RSS auto-loop sub-scope accepts a candidate as.
#[derive(Debug, Clone, Copy)]
pub(in crate::tv) enum TvMatch<'series> {
    /// The per-episode pass: a release of the series that is this episode of
    /// this season, judged against the series' episode `index`.
    Episode {
        series: TitledSeries<'series>,
        index: &'series EpisodeIndex,
        season: u16,
        episode: u16,
    },
    /// The season-pack pass: a release of the series that is a whole-season pack
    /// of exactly this season.
    SeasonPack {
        series: TitledSeries<'series>,
        season: u16,
    },
    /// The span pass: a release of the series spanning one of these seasons,
    /// whatever season it opens at.
    Span {
        series: TitledSeries<'series>,
        seasons: &'series [u16],
    },
}

impl TvMatch<'_> {
    /// Whether `release`, parsed from its advertised title, satisfies this
    /// acceptance.
    pub(in crate::tv) fn accepts_release(&self, release: &ReleaseView) -> bool {
        let parsed = cider_parser::parse(&release.title);
        matches(self, Candidate::of(release, &parsed))
    }
}

/// Whether `candidate` satisfies `target`.
pub(in crate::tv) fn matches(target: &TvMatch<'_>, candidate: Candidate<'_>) -> bool {
    match *target {
        TvMatch::Episode {
            series,
            index,
            season,
            episode,
        } => {
            is_a_scoped_episode(candidate.title, index, &[(season, episode)])
                && release_is_the_series(series, candidate.title)
        }
        TvMatch::SeasonPack { series, season } => {
            is_season_pack(candidate.parsed, season)
                && release_is_the_series(series, candidate.title)
        }
        TvMatch::Span { series, seasons } => {
            cider_parser::season_span_of(candidate.title)
                .is_some_and(|span| seasons.iter().any(|&season| span.covers(season)))
                && release_is_the_series(series, candidate.title)
        }
    }
}

/// Whether a returned release belongs to the searched `scope`, judged by the
/// season and episodes its title is against the series' episode `index`,
/// against the scoped `(season, episode)` set.
///
/// A `Series`/`Season` scope keeps a release whose parsed season is one of
/// the scoped seasons, and keeps a release whose title parses **no** season at
/// all (ambiguous — a newznab server may already have season-vetted it, or the
/// parser missed a non-standard tag; only a *confirmed wrong* season is dropped).
/// An `Episode` scope is strict: it requires a confirmed `(season, episode)` hit.
pub(in crate::tv) fn release_matches_scope(
    title: &str,
    index: &EpisodeIndex,
    scope: SearchScope,
    scoped: &[(u16, u16)],
) -> bool {
    match scope {
        SearchScope::Episode(_) => is_a_scoped_episode(title, index, scoped),
        SearchScope::Series | SearchScope::Season(_) => episodes_named(title, index)
            .map_or_else(|| pack_season(title), |named| Some(named.season()))
            .is_none_or(|season| {
                scoped
                    .iter()
                    .any(|(scoped_season, _)| *scoped_season == season)
            }),
    }
}

// A name naming no episode has no title to judge: a pack's season is its number.
fn pack_season(title: &str) -> Option<u16> {
    let parsed = cider_parser::parse(title);
    parsed.season
}

fn is_a_scoped_episode(title: &str, index: &EpisodeIndex, scoped: &[(u16, u16)]) -> bool {
    episodes_named(title, index).is_some_and(|named| {
        scoped.iter().any(|(season, episode)| {
            named.season() == *season && named.episodes().contains(episode)
        })
    })
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::collections::BTreeSet;

    use cider_core::{Episode, EpisodeIndex, IndexerCategory};

    use super::{
        SearchScope, TvQueryForm, bare_query, episode_query, release_matches_scope,
        season_pack_query, tv_search_queries,
    };

    fn tv_categories() -> BTreeSet<IndexerCategory> {
        BTreeSet::from([
            IndexerCategory::TVHD,
            IndexerCategory::TVUHD,
            IndexerCategory::TVAnime,
        ])
    }

    fn no_episodes() -> EpisodeIndex {
        std::iter::empty::<(u16, &Episode)>().collect()
    }

    #[test]
    fn season_pack_query_is_title_plus_zero_padded_season() {
        // Text stays byte-identical (text trackers rely on it); the structured
        // context carries the clean title and season with no episode.
        let pack = season_pack_query("Breaking Bad", 3, TvQueryForm::Picker);
        let tv = pack.tv.as_ref().expect("season pack carries tv context");
        assert_eq!("Breaking Bad S03", pack.text);
        assert_eq!("Breaking Bad", tv.title);
        assert_eq!(3, tv.season);
        assert_eq!(None, tv.episode);
        assert_eq!(tv_categories(), pack.categories);
        assert_eq!(
            "Show S12",
            season_pack_query("Show", 12, TvQueryForm::Picker).text
        );
    }

    #[test]
    fn episode_query_composes_text_and_structured_context() {
        // The composed text keeps the SxxEyy suffix for text trackers; the
        // structured context carries the clean title and discrete numbers.
        let query = episode_query("Breaking Bad", 3, 8, TvQueryForm::Picker);
        let tv = query.tv.as_ref().expect("episode query carries tv context");
        assert_eq!("Breaking Bad S03E08", query.text);
        assert_eq!("Breaking Bad", tv.title);
        assert_eq!(3, tv.season);
        assert_eq!(Some(8), tv.episode);
        assert_eq!(tv_categories(), query.categories);
    }

    #[test]
    fn bare_query_is_the_clean_title_with_no_structured_context() {
        let query = bare_query("Breaking Bad");
        assert_eq!("Breaking Bad", query.text);
        assert!(
            query.tv.is_none(),
            "a bare query carries no t=tvsearch context",
        );
        assert_eq!(tv_categories(), query.categories);
    }

    #[test]
    fn loop_form_episode_query_is_plain_search_no_structured_context() {
        // The auto-loop searches with a plain `t=search` (`tv: None`), the exact
        // shape the RSS sync's wiremock pins with `query_param("t","search")`.
        let query = episode_query("Breaking Bad", 3, 7, TvQueryForm::Loop);
        assert_eq!("Breaking Bad S03E07", query.text);
        assert!(
            query.tv.is_none(),
            "the auto-loop searches with plain t=search"
        );
        assert_eq!(tv_categories(), query.categories);
    }

    #[test]
    fn loop_form_season_pack_query_is_plain_search_no_structured_context() {
        let query = season_pack_query("Breaking Bad", 3, TvQueryForm::Loop);
        assert_eq!("Breaking Bad S03", query.text);
        assert!(query.tv.is_none());
        assert_eq!(tv_categories(), query.categories);
    }

    #[test]
    fn the_loop_form_keeps_scene_punctuation_while_the_picker_cleans_it() {
        // The auto-loop searches on the raw `series.title`; the picker cleans via
        // `cider_core::clean_title`. Both forms are load-bearing (trackers index scene
        // names differently), so the entry point is the only thing that changes.
        let loop_q = season_pack_query("X-Men '97", 2, TvQueryForm::Loop);
        assert_eq!("X-Men '97 S02", loop_q.text, "loop keeps the apostrophe");
        let picker_q = season_pack_query("X-Men '97", 2, TvQueryForm::Picker);
        assert_eq!(
            "X-Men 97 S02", picker_q.text,
            "picker cleans the apostrophe"
        );
    }

    #[test]
    fn series_scope_emits_one_season_pack_per_season_plus_the_bare_title() {
        // Two seasons, three episodes → one season-pack query per season (S01,
        // S02) plus one bare-title query, the Sonarr season-search model: the bare
        // query is what text trackers return for, and the per-scope filter narrows
        // the results back to the monitored seasons.
        let episodes = [(1_u16, 1_u16), (1, 2), (2, 1)];
        let queries = tv_search_queries("Breaking Bad", SearchScope::Series, &episodes);
        let texts: Vec<&str> = queries.iter().map(|q| q.text.as_str()).collect();

        assert_eq!(
            3,
            queries.len(),
            "one query per season plus the bare title: {texts:?}"
        );
        assert!(texts.contains(&"Breaking Bad S01"));
        assert!(texts.contains(&"Breaking Bad S02"));
        assert!(
            texts.contains(&"Breaking Bad"),
            "the bare clean title is emitted: {texts:?}",
        );
        assert_eq!(
            1,
            queries.iter().filter(|q| q.tv.is_none()).count(),
            "exactly one bare (contextless) query: {texts:?}",
        );
    }

    #[test]
    fn season_scope_emits_the_season_pack_and_the_bare_title() {
        let episodes = [(3_u16, 7_u16), (3, 8)];
        let queries = tv_search_queries("Breaking Bad", SearchScope::Season(3), &episodes);
        let texts: Vec<&str> = queries.iter().map(|q| q.text.as_str()).collect();

        assert_eq!(2, queries.len(), "season pack + bare title: {texts:?}");
        assert!(texts.contains(&"Breaking Bad S03"));
        assert!(texts.contains(&"Breaking Bad"));
        assert_eq!(
            1,
            queries.iter().filter(|q| q.tv.is_none()).count(),
            "exactly one bare query",
        );
    }

    #[test]
    fn a_scope_cleans_scene_hostile_punctuation_in_the_title() {
        // The apostrophe form returns almost nothing on the trackers that strip
        // it; every derived query carries the cleaned title.
        let episodes = [(2_u16, 1_u16)];
        let queries = tv_search_queries("X-Men '97", SearchScope::Season(2), &episodes);
        let texts: Vec<&str> = queries.iter().map(|q| q.text.as_str()).collect();

        assert!(
            texts.contains(&"X-Men 97 S02"),
            "cleaned season query: {texts:?}"
        );
        assert!(texts.contains(&"X-Men 97"), "cleaned bare query: {texts:?}");
        assert!(
            !texts.iter().any(|t| t.contains('\'')),
            "no apostrophe survives into a derived query: {texts:?}",
        );
    }

    #[test]
    fn episode_scope_emits_the_episode_query_plus_the_bare_title_no_pack() {
        // An episode scope keeps its SxxEyy query and adds the bare title (the
        // only shape text trackers return for); the per-scope filter then keeps
        // only the requested episode, so no season pack leaks in.
        let episodes = [(2_u16, 5_u16)];
        let queries = tv_search_queries("Show", SearchScope::Episode(42), &episodes);
        let texts: Vec<&str> = queries.iter().map(|q| q.text.as_str()).collect();

        assert_eq!(2, queries.len(), "episode query + bare title: {texts:?}");
        assert!(texts.contains(&"Show S02E05"));
        assert!(texts.contains(&"Show"));
        assert!(
            !texts.iter().any(|t| t == &"Show S02"),
            "no season-pack query on an episode scope: {texts:?}",
        );
    }

    #[test]
    fn season_scope_filter_keeps_the_season_and_drops_the_wrong_season() {
        let index = no_episodes();
        let scoped = [(2_u16, 1_u16), (2, 2), (2, 3)];
        // A season-2 episode and a season-2 pack (no episode) are kept.
        assert!(release_matches_scope(
            "Show.S02E01.1080p.WEB-DL",
            &index,
            SearchScope::Season(2),
            &scoped
        ));
        assert!(release_matches_scope(
            "Show.S02.1080p.WEB-DL",
            &index,
            SearchScope::Season(2),
            &scoped
        ));
        // A season-1 pack from the bare query is dropped.
        assert!(!release_matches_scope(
            "Show.S01.1080p.WEB-DL",
            &index,
            SearchScope::Season(2),
            &scoped
        ));
        // An unparseable season is kept (ambiguous, not a confirmed mismatch).
        assert!(release_matches_scope(
            "Show.1080p.WEB-DL",
            &index,
            SearchScope::Season(2),
            &scoped
        ));
    }

    #[test]
    fn series_scope_filter_keeps_every_monitored_season() {
        let index = no_episodes();
        let scoped = [(1_u16, 1_u16), (2, 1)];
        assert!(release_matches_scope(
            "Show.S01E01.1080p.WEB-DL",
            &index,
            SearchScope::Series,
            &scoped
        ));
        assert!(release_matches_scope(
            "Show.S02.1080p.WEB-DL",
            &index,
            SearchScope::Series,
            &scoped
        ));
        assert!(!release_matches_scope(
            "Show.S03.1080p.WEB-DL",
            &index,
            SearchScope::Series,
            &scoped
        ));
    }

    #[test]
    fn episode_scope_filter_requires_a_confirmed_episode_hit() {
        let index = no_episodes();
        let scoped = [(2_u16, 5_u16)];
        // Exactly the requested episode is kept.
        assert!(release_matches_scope(
            "Show.S02E05.1080p.WEB-DL",
            &index,
            SearchScope::Episode(42),
            &scoped
        ));
        // A season pack (no episode) is dropped — an episode search wants no pack.
        assert!(!release_matches_scope(
            "Show.S02.1080p.WEB-DL",
            &index,
            SearchScope::Episode(42),
            &scoped
        ));
        // Wrong episode / wrong season / unparseable are all dropped.
        assert!(!release_matches_scope(
            "Show.S02E06.1080p.WEB-DL",
            &index,
            SearchScope::Episode(42),
            &scoped
        ));
        assert!(!release_matches_scope(
            "Show.S01E05.1080p.WEB-DL",
            &index,
            SearchScope::Episode(42),
            &scoped
        ));
        assert!(!release_matches_scope(
            "Show.1080p.WEB-DL",
            &index,
            SearchScope::Episode(42),
            &scoped
        ));
    }
}
