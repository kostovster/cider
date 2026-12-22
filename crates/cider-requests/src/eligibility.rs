//! Whether a title, and each season of a series, is open to a request.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use jiff::Timestamp;

use cider_core::{
    GrabTargetKind, RequestTarget, SPECIALS_SEASON_NUMBER, SeasonDelivery, SeasonPartial,
};
use cider_storage::repo::ActiveRequest;
use cider_storage::{Storage, StorageError};

/// A title's portal standing; the first that holds wins, in declaration order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// A movie holds its file; a series' regular seasons hold every aired episode.
    Have,
    /// A series' regular seasons hold some of their aired episodes.
    Partial,
    /// An open grab of the title has its download in flight.
    Downloading,
    /// An active (pending or approved) request by any user covers the title.
    Requested,
    /// A monitored movie; never a series.
    InLibrary,
    /// None of the above.
    Missing,
}

/// What already covers one season of a series; any of it closes the season to
/// requests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SeasonCoverage {
    /// Every aired episode of the season holds a file.
    pub downloaded: bool,
    /// An active request by any user covers the season.
    pub requested: bool,
    /// The library still wants an episode of the season.
    pub wanted: bool,
}

impl SeasonCoverage {
    const fn covers(self) -> bool {
        self.downloaded || self.requested || self.wanted
    }
}

/// A title's request eligibility: its standing, what covers each season and
/// which asks it admits.
#[derive(Debug, Clone)]
pub struct Eligibility {
    standing: Standing,
    active: Vec<ActiveRequest>,
    monitored: bool,
    download_progress: Option<f32>,
    // `None` for a movie and a series the library does not hold.
    seasons: Option<BTreeMap<u16, SeasonDelivery>>,
    takes: SeasonTakes,
}

impl Eligibility {
    /// Reads `target`'s eligibility at `now`; `downloading` maps each library
    /// title with a download in flight to its furthest completion fraction.
    /// A series is looked up by its TVDB id alone.
    ///
    /// # Errors
    /// [`StorageError`] when a read fails.
    pub async fn read(
        storage: &Storage,
        target: RequestTarget,
        downloading: &HashMap<(GrabTargetKind, i64), f32>,
        now: Timestamp,
    ) -> Result<Self, StorageError> {
        match target {
            RequestTarget::Movie { tmdb_id } => {
                let tracked = storage.movies().tracked_by_tmdb_id(tmdb_id).await?;
                let active = storage.requests().active_requests(target).await?;
                let (have, monitored, download_progress) =
                    tracked.map_or((false, false, None), |tracked| {
                        (
                            tracked.last_imported_at.is_some(),
                            tracked.movie.monitored,
                            downloading
                                .get(&(GrabTargetKind::Movie, tracked.movie.id))
                                .copied(),
                        )
                    });
                Ok(Self::movie(have, monitored, download_progress, active))
            }
            RequestTarget::Series { tvdb_id, .. } => {
                let active = storage.requests().active_requests(target).await?;
                match storage.series().by_tvdb_id(tvdb_id).await? {
                    Some(series) => {
                        let deliveries = storage.episodes().season_delivery(series.id, now).await?;
                        let wanted = storage
                            .episodes()
                            .seasons_wanting_an_episode(series.id)
                            .await?;
                        Ok(Self::series(
                            Some(deliveries),
                            wanted,
                            series.monitored,
                            downloading
                                .get(&(GrabTargetKind::Series, series.id))
                                .copied(),
                            active,
                        ))
                    }
                    None => Ok(Self::series(None, BTreeSet::new(), false, None, active)),
                }
            }
        }
    }

    #[must_use]
    pub const fn standing(&self) -> Standing {
        self.standing
    }

    /// Whether `user_id` holds an active request for the title.
    #[must_use]
    pub fn requested_by(&self, user_id: i64) -> bool {
        self.active
            .iter()
            .any(|request| request.requester_id == user_id)
    }

    /// Whether the library monitors the title; `false` when it holds no row.
    #[must_use]
    pub const fn monitored(&self) -> bool {
        self.monitored
    }

    /// The furthest completion fraction of the title's downloads in flight,
    /// whatever its standing; `None` when none is in flight.
    #[must_use]
    pub const fn download_progress(&self) -> Option<f32> {
        self.download_progress
    }

    /// The regular episodes of a series, the specials left out; `None` for a
    /// movie and for a series the library does not hold.
    #[must_use]
    pub fn episodes(&self) -> Option<SeasonDelivery> {
        self.seasons.as_ref().map(regular)
    }

    /// The episodes of season `number`; `None` when the library does not hold
    /// that season.
    #[must_use]
    pub fn season_episodes(&self, number: u16) -> Option<SeasonDelivery> {
        self.seasons.as_ref()?.get(&number).copied()
    }

    /// Whether the title takes a request at all: a movie while missing, a
    /// series while missing or partial.
    #[must_use]
    pub const fn admits_title(&self) -> bool {
        matches!(self.standing, Standing::Missing | Standing::Partial)
    }

    /// What covers season `number`; a whole-series request covers every
    /// season.
    #[must_use]
    pub fn season(&self, number: u16) -> SeasonCoverage {
        self.takes.coverage(number)
    }

    /// Whether an ask may name season `number`: the title takes requests and
    /// nothing covers the season.
    #[must_use]
    pub fn admits_season(&self, number: u16) -> bool {
        self.admits_title() && !self.season(number).covers()
    }

    /// Whether the title takes an ask for `partial`'s seasons, or for the
    /// whole title when `None`: a whole series only while none of its regular
    /// seasons is covered.
    #[must_use]
    pub fn admits(&self, partial: Option<&SeasonPartial>) -> bool {
        self.admits_title()
            && partial.map_or_else(
                || !self.takes.covers_a_regular_season(),
                |asked| {
                    asked
                        .season_numbers
                        .iter()
                        .all(|&number| self.admits_season(number))
                },
            )
    }

    fn movie(
        have: bool,
        monitored: bool,
        download_progress: Option<f32>,
        active: Vec<ActiveRequest>,
    ) -> Self {
        let standing = if have {
            Standing::Have
        } else if download_progress.is_some() {
            Standing::Downloading
        } else if !active.is_empty() {
            Standing::Requested
        } else if monitored {
            Standing::InLibrary
        } else {
            Standing::Missing
        };
        Self {
            standing,
            active,
            monitored,
            download_progress,
            seasons: None,
            takes: SeasonTakes::default(),
        }
    }

    // `have` and `partial` read the regular seasons only; the specials count
    // only as a season of their own.
    fn series(
        seasons: Option<BTreeMap<u16, SeasonDelivery>>,
        wanted: BTreeSet<u16>,
        monitored: bool,
        download_progress: Option<f32>,
        active: Vec<ActiveRequest>,
    ) -> Self {
        let regular = seasons.as_ref().map(regular).unwrap_or_default();
        let standing = if regular.is_complete() {
            Standing::Have
        } else if regular.is_partial() {
            Standing::Partial
        } else if download_progress.is_some() {
            Standing::Downloading
        } else if !active.is_empty() {
            Standing::Requested
        } else {
            Standing::Missing
        };
        let takes = SeasonTakes::new(&active, seasons.as_ref(), wanted);
        Self {
            standing,
            active,
            monitored,
            download_progress,
            seasons,
            takes,
        }
    }
}

fn regular(seasons: &BTreeMap<u16, SeasonDelivery>) -> SeasonDelivery {
    seasons
        .iter()
        .filter(|&(&number, _season)| number != SPECIALS_SEASON_NUMBER)
        .map(|(_number, &season)| season)
        .sum()
}

// `covered` holds only the seasons something covers; a whole-series request
// covers every season, listed or not.
#[derive(Debug, Clone, Default)]
struct SeasonTakes {
    whole_series_requested: bool,
    covered: BTreeMap<u16, SeasonCoverage>,
}

impl SeasonTakes {
    fn new(
        active: &[ActiveRequest],
        seasons: Option<&BTreeMap<u16, SeasonDelivery>>,
        wanted: BTreeSet<u16>,
    ) -> Self {
        let mut covered: BTreeMap<u16, SeasonCoverage> = BTreeMap::new();
        for number in active
            .iter()
            .filter_map(|request| request.partial.as_ref())
            .flat_map(|partial| partial.season_numbers.iter().copied())
        {
            covered.entry(number).or_default().requested = true;
        }
        for (&number, _) in seasons
            .into_iter()
            .flatten()
            .filter(|(_, season)| season.is_complete())
        {
            covered.entry(number).or_default().downloaded = true;
        }
        for number in wanted {
            covered.entry(number).or_default().wanted = true;
        }
        Self {
            whole_series_requested: active.iter().any(|request| request.partial.is_none()),
            covered,
        }
    }

    fn coverage(&self, number: u16) -> SeasonCoverage {
        let listed = self.covered.get(&number).copied().unwrap_or_default();
        SeasonCoverage {
            requested: listed.requested || self.whole_series_requested,
            ..listed
        }
    }

    fn covers_a_regular_season(&self) -> bool {
        self.whole_series_requested
            || self
                .covered
                .keys()
                .any(|&number| number != SPECIALS_SEASON_NUMBER)
    }
}

#[cfg(test)]
mod test {
    use std::collections::{BTreeMap, BTreeSet};

    use jiff::Timestamp;

    use cider_core::{EpisodeAiring, SeasonDelivery, SeasonPartial};
    use cider_storage::repo::ActiveRequest;

    use super::{Eligibility, Standing};

    fn delivery(filed: &[bool]) -> SeasonDelivery {
        SeasonDelivery::from_episodes(
            filed.iter().map(|&has_file| {
                (
                    EpisodeAiring::new(Some(Timestamp::UNIX_EPOCH), None),
                    has_file,
                )
            }),
            Timestamp::UNIX_EPOCH,
        )
    }

    fn asking(seasons: &[u16]) -> SeasonPartial {
        SeasonPartial {
            season_numbers: seasons.iter().copied().collect(),
        }
    }

    fn request(seasons: Option<&[u16]>) -> ActiveRequest {
        ActiveRequest {
            requester_id: 1,
            partial: seasons.map(asking),
        }
    }

    // Season 1 held, season 2 wanted, season 3 free, on top of `standing`.
    fn series_reading(standing: Standing) -> Eligibility {
        let mut deliveries = BTreeMap::from([(1, delivery(&[true]))]);
        let mut active = Vec::new();
        let mut progress = None;
        match standing {
            Standing::Have => {}
            Standing::Partial => {
                deliveries.insert(2, delivery(&[false]));
            }
            Standing::Downloading => {
                deliveries.insert(1, delivery(&[false]));
                progress = Some(0.5);
            }
            Standing::Requested => {
                deliveries.insert(1, delivery(&[false]));
                active.push(request(Some(&[4])));
            }
            Standing::InLibrary | Standing::Missing => {
                deliveries.insert(1, delivery(&[false]));
            }
        }
        Eligibility::series(
            Some(deliveries),
            BTreeSet::from([2]),
            true,
            progress,
            active,
        )
    }

    #[test]
    fn a_series_says_how_many_regular_episodes_are_ready() {
        let eligibility = Eligibility::series(
            Some(BTreeMap::from([
                (0, delivery(&[true, true])),
                (1, delivery(&[true, false])),
                (2, delivery(&[true])),
            ])),
            BTreeSet::new(),
            true,
            None,
            Vec::new(),
        );
        assert_eq!(
            Some((2, 3)),
            eligibility
                .episodes()
                .map(|episodes| (episodes.ready(), episodes.aired())),
            "the specials are left out",
        );
    }

    #[test]
    fn a_season_not_in_the_library_has_no_count() {
        let held = Eligibility::series(
            Some(BTreeMap::from([(1, delivery(&[true, false]))])),
            BTreeSet::new(),
            true,
            None,
            Vec::new(),
        );
        let absent = Eligibility::series(None, BTreeSet::new(), false, None, Vec::new());
        let movie = Eligibility::movie(true, true, None, Vec::new());
        assert_eq!(
            (Some(delivery(&[true, false])), None, None, None, None),
            (
                held.season_episodes(1),
                held.season_episodes(2),
                absent.season_episodes(1),
                absent.episodes(),
                movie.episodes(),
            ),
        );
    }

    #[test]
    fn a_series_admits_by_its_standing_and_its_free_seasons() {
        let whole = None;
        let free = asking(&[3]);
        let taken = asking(&[2, 3]);
        let specials = asking(&[0]);
        // Under Missing every season but the wanted one is free, since season 1
        // has no file there.
        for (standing, expected) in [
            (Standing::Have, [false, false, false, false]),
            (Standing::Partial, [false, true, false, true]),
            (Standing::Downloading, [false, false, false, false]),
            (Standing::Requested, [false, false, false, false]),
            (Standing::Missing, [false, true, false, true]),
        ] {
            let eligibility = series_reading(standing);
            assert_eq!(
                (standing, expected),
                (
                    eligibility.standing(),
                    [
                        eligibility.admits(whole),
                        eligibility.admits(Some(&free)),
                        eligibility.admits(Some(&taken)),
                        eligibility.admits(Some(&specials)),
                    ],
                ),
                "whole, free season, taken season, specials only",
            );
        }
    }

    #[test]
    fn a_missing_series_with_no_season_taken_admits_the_whole_series() {
        let eligibility = Eligibility::series(
            Some(BTreeMap::from([(1, delivery(&[false]))])),
            BTreeSet::from([0]),
            false,
            None,
            Vec::new(),
        );
        assert_eq!(
            (Standing::Missing, true, false),
            (
                eligibility.standing(),
                eligibility.admits(None),
                eligibility.admits(Some(&asking(&[0]))),
            ),
            "a wanted specials season blocks no whole-series ask, only itself",
        );
    }

    #[test]
    fn a_whole_series_request_takes_every_season() {
        let eligibility = Eligibility::series(
            Some(BTreeMap::from([
                (1, delivery(&[true])),
                (2, delivery(&[false])),
            ])),
            BTreeSet::new(),
            true,
            None,
            vec![request(None)],
        );
        assert_eq!(
            (Standing::Partial, false, false, true),
            (
                eligibility.standing(),
                eligibility.admits(Some(&asking(&[9]))),
                eligibility.admits_season(9),
                eligibility.season(9).requested,
            ),
        );
    }

    #[test]
    fn a_movie_admits_only_while_missing() {
        for (have, monitored, progress, active, standing) in [
            (true, true, Some(0.5), vec![request(None)], Standing::Have),
            (
                false,
                true,
                Some(0.5),
                vec![request(None)],
                Standing::Downloading,
            ),
            (false, false, Some(0.5), Vec::new(), Standing::Downloading),
            (false, true, None, vec![request(None)], Standing::Requested),
            (false, true, None, Vec::new(), Standing::InLibrary),
            (false, false, None, Vec::new(), Standing::Missing),
        ] {
            let eligibility = Eligibility::movie(have, monitored, progress, active);
            assert_eq!(
                (standing, standing == Standing::Missing),
                (eligibility.standing(), eligibility.admits(None)),
            );
        }
    }

    #[test]
    fn a_season_reads_each_take_and_its_requestable_bit() {
        let eligibility = Eligibility::series(
            Some(BTreeMap::from([
                (1, delivery(&[true])),
                (2, delivery(&[false])),
            ])),
            BTreeSet::from([2]),
            true,
            None,
            vec![request(Some(&[3]))],
        );
        let bits = |number| {
            let season = eligibility.season(number);
            (
                season.downloaded,
                season.requested,
                season.wanted,
                eligibility.admits_season(number),
            )
        };
        assert_eq!(
            [
                (true, false, false, false),
                (false, false, true, false),
                (false, true, false, false),
                (false, false, false, true),
            ],
            [bits(1), bits(2), bits(3), bits(4)],
        );
    }
}
