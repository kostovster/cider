//! Repository layer — persistence only.
//!
//! Repos hold no business logic
//! and no clock: timestamps are `i64` Unix seconds supplied by the caller.

// A `query!` source is string literals joined by `+`, never a const, so each
// rule several queries share is written once here and spliced in as a literal:
// the derived monitored rules, and the track `t` that counts toward its album
// being wanted, and the albums that hold files with `files`, which tells one set
// of an album's files from another: a new or replaced file is a row of its own,
// imported when it came, while a file that only moved keeps its row. A `name!()` in the source splices the literal its row module's
// macro `name` holds, a row type's column list, so the list lives beside its
// row and compiles under the row's own features.
macro_rules! with_sql {
    ($($callee:ident)::+ { $($body:tt)* }) => {
        $crate::repo::with_sql!(@splice [$($callee)::+] [] $($body)*)
    };
    (@splice [$($callee:ident)::+] [$($done:tt)*] $columns:ident!() $($rest:tt)*) => {
        $columns!(@splice [$($callee)::+] [$($done)*] $($rest)*)
    };
    (@splice [$($callee:ident)::+] [$($done:tt)*] SERIES_MONITORED $($rest:tt)*) => {
        $crate::repo::with_sql!(@splice [$($callee)::+] [$($done)*
            "(EXISTS(SELECT 1 FROM seasons WHERE seasons.series_id = series.id AND seasons.monitored = 1) \
             OR EXISTS(SELECT 1 FROM episodes WHERE episodes.series_id = series.id AND episodes.monitored = 1) \
             OR (series.monitors_new_seasons = 1 AND series.status <> 'ended'))"
        ] $($rest)*)
    };
    (@splice [$($callee:ident)::+] [$($done:tt)*] ARTIST_MONITORED $($rest:tt)*) => {
        $crate::repo::with_sql!(@splice [$($callee)::+] [$($done)*
            "EXISTS(SELECT 1 FROM albums WHERE albums.artist_id = artists.id AND albums.monitored = 1)"
        ] $($rest)*)
    };
    (@splice [$($callee:ident)::+] [$($done:tt)*] WANTED_TRACK $($rest:tt)*) => {
        $crate::repo::with_sql!(@splice [$($callee)::+] [$($done)*
            "t.edition_extra IS NOT 'optional'"
        ] $($rest)*)
    };
    (@splice [$($callee:ident)::+] [$($done:tt)*] FILES_OF_ALBUMS $($rest:tt)*) => {
        $crate::repo::with_sql!(@splice [$($callee)::+] [$($done)*
            "SELECT t.album_id AS album_id, max(f.imported_at) AS newest, \
                    count(*) || ':' || sum(f.id) || ':' || max(f.imported_at) AS files \
               FROM track_files f JOIN tracks t ON t.id = f.track_id \
              GROUP BY t.album_id"
        ] $($rest)*)
    };
    (@splice [$($callee:ident)::+] [$($done:tt)*] $next:tt $($rest:tt)*) => {
        $crate::repo::with_sql!(@splice [$($callee)::+] [$($done)* $next] $($rest)*)
    };
    (@splice [$($callee:ident)::+] [$($done:tt)*]) => {
        $($callee)::+!($($done)*)
    };
}
pub(crate) use with_sql;

use cider_core::FailureReason;

mod activity;
mod activity_days;
mod activity_event;
mod album;
mod api_key;
mod artist;
mod blocklist;
mod browse_settings;
#[cfg(feature = "auth")]
mod calendar_token;
mod cleanup;
mod convert;
mod cutoff;
#[cfg(feature = "crypto")]
mod download_client;
mod download_hold;
mod download_settings;
mod episode;
mod episode_file;
mod episode_history;
mod failure_backoff;
mod grab_history;
mod grab_refusal;
mod grab_target;
mod grab_track;
#[cfg(feature = "crypto")]
mod indexer;
mod indexer_health_settings;
mod indexer_search_outcome;
#[cfg(feature = "crypto")]
mod jellyfin_settings;
mod left_name;
mod library_settings;
mod library_title;
mod metadata_profile;
#[cfg(feature = "crypto")]
mod metadata_settings;
mod movie;
mod movie_file;
mod movie_history;
mod on_delete;
#[cfg(feature = "crypto")]
mod optional_secret;
mod plex_looks;
#[cfg(feature = "crypto")]
mod plex_settings;
mod quality_profile;
mod reconcile_settings;
mod rejection;
mod request;
mod root_folder;
mod scan;
mod search_outcome;
mod season;
mod series;
mod session;
mod setup_settings;
mod sit_out;
#[cfg(feature = "crypto")]
mod slskd;
mod soulseek_expectation;
#[cfg(feature = "crypto")]
mod subscriber;
#[cfg(feature = "crypto")]
mod subtitle_settings;
mod subtitle_work;
mod title_delete;
mod track;
mod track_file;
mod track_history;
#[cfg(feature = "crypto")]
mod tracker_session;
mod user;
mod webhooks_settings;

pub use activity::{
    ACTIVITY_PAGE_MAX, ActivityCursor, ActivityFilter, ActivityKind, ActivityKinds, ActivityMedia,
    ActivityPage, ActivityRecord, ActivityRepo, Arrivals, ArrivedEpisodes, ArrivedMovie,
    ArrivedSeries,
};
pub use activity_days::{
    DayAbout, DayOffset, DayOutcome, DayShow, DayTitle, TitleDay, TitleDaysPage, TriedReason,
};
pub use activity_event::{
    ActivityEventRepo, ActivitySubject, ActivitySubjectKind, AutoUnmonitorReason, CopySettled,
    CutoffSweep, SetAsideFile, StoredSearchOutcome,
};
pub use album::{
    AlbumCounts, AlbumFileAggregate, AlbumMerge, AlbumRelease, AlbumRepo, AlbumTitle,
    AlbumTrackFacets, AlbumUpdate, AlbumWithArtist, DueGenres, HoldingAlbum, NewAlbum, OneWorkPair,
    ShelfTotals, StudioMonitoring,
};
pub use api_key::{ApiKeyRecord, ApiKeyRepo};
pub use artist::{
    ArtistEnrichment, ArtistRepo, ArtistUpdate, ArtistWrite, DueDiscography, NewArtist,
};
pub use blocklist::{
    BlocklistEntry, BlocklistKind, BlocklistRepo, BlocklistSnapshot, MatcherVersion,
    NewBlocklistEntry,
};
pub use browse_settings::{BrowseSettings, BrowseSettingsRepo, BrowseSettingsUpdate};
#[cfg(feature = "auth")]
pub use calendar_token::{CalendarToken, CalendarTokenRepo, CalendarTokenView};
pub use cleanup::{
    CleanupRunRecord, CleanupRunRepo, CleanupSettings, CleanupSettingsRepo, CleanupSettingsUpdate,
    NewCleanupRun, WatchAccount,
};
pub use cutoff::CutoffRepo;
#[cfg(feature = "crypto")]
pub use download_client::{
    ClientVerdict, DownloadClientRecord, DownloadClientRepo, DownloadClientUpdate,
    NewDownloadClient, PathMappingPair, UnreadRun,
};
pub use download_hold::{DownloadHoldRepo, HeldDownload};
pub use download_settings::{DownloadSettings, DownloadSettingsRepo, DownloadSettingsUpdate};
pub use episode::{
    CalendarEpisode, EpisodeRepo, EpisodeUpdate, EpisodeWithFile, NewEpisode, NextAiring,
    SeasonEpisodeCounts, SeriesEpisodeCounts, SeriesListFacets, SeriesMonitoredCounts,
};
pub use episode_file::{
    EpisodeCopyChange, EpisodeFileRepo, EpisodeRefile, EpisodeRelocation, EpisodeUnlink,
    GrabbedEpisodeFile, HeldEpisodeFile, NewEpisodeFile, NewEpisodeImport, RecordedEpisodeImport,
    SettledEpisodeCopy,
};
pub use episode_history::{
    EpisodeFailure, EpisodeGrabCoverage, EpisodeHistoryRepo, EpisodeRemoval, NewEpisodeHistory,
    REMOVED_AFTER_WATCHING,
};
pub use failure_backoff::ConsecutiveFailures;
pub use grab_history::{
    GrabHistoryRepo, GrabRecord, GrabbedBy, JudgedRelease, NewGrab, OpenDownload, OpenGrabTarget,
    RetryScope, StuckGrab,
};
pub use grab_refusal::{GrabRefusal, GrabRefusalRepo, NewGrabRefusal, Refusal};
pub use grab_target::GrabTarget;
pub use grab_track::{Coverage, CoveredFile, GrabTrack, GrabTrackRepo, NewGrabTrack};
#[cfg(feature = "crypto")]
pub use indexer::{FormLoginUpdate, IndexerRecord, IndexerRepo, IndexerUpdate, NewIndexer};
pub use indexer_health_settings::{
    IndexerHealthSettings, IndexerHealthSettingsRepo, IndexerHealthSettingsUpdate,
};
pub use indexer_search_outcome::{
    AnswerCache, IndexerSearchOutcome, IndexerSearchOutcomeRepo, IndexerStreak, SearchOutcomeKind,
    Streak,
};
#[cfg(feature = "crypto")]
pub use jellyfin_settings::{JellyfinSettings, JellyfinSettingsRepo, JellyfinSettingsUpdate};
pub use left_name::{LeftBy, LeftName, LeftNameRepo};
pub use library_settings::{LibrarySettings, LibrarySettingsRepo, LibrarySettingsUpdate};
pub use library_title::{LibraryTitleKind, LibraryTitleRepo, NamedTitle};
pub use metadata_profile::{MetadataProfileRepo, NewMetadataProfile};
#[cfg(feature = "crypto")]
pub use metadata_settings::{MetadataSettings, MetadataSettingsRepo, MetadataSettingsUpdate};
pub use movie::{
    MovieMetadataPatch, MovieRepo, MovieTitleKey, MovieUpdate, NewMovie, TrackedMovie,
};
pub use movie_file::{
    MovieCopyChange, MovieFileRepo, MovieRelocation, NewMovieFile, NewMovieImport,
    RecordedMovieImport, SettledMovieCopy,
};
pub use movie_history::{MovieFailure, MovieHistoryRepo, NewMovieHistory};
pub use on_delete::OnDelete;
pub use plex_looks::{DueLook, LooksDue, PlexLook, PlexLookRepo};
#[cfg(feature = "crypto")]
pub use plex_settings::{PlexSettings, PlexSettingsRepo, PlexSettingsUpdate};
pub use quality_profile::{
    NewQualityProfile, ProfileReferenceCounts, QualityProfileRecord, QualityProfileRepo,
    QualityProfileUpdate,
};
pub use reconcile_settings::{ReconcileSettings, ReconcileSettingsRepo, ReconcileSettingsUpdate};
pub use rejection::Rejection;
pub use request::{
    ActiveRequest, ApprovedTitle, DecideOutcome, NewRequest, RequestDecision, RequestRepo,
    TakeBack, TakenBack, TitleChange,
};
pub use root_folder::{
    NewRootFolder, RootFolderDeletion, RootFolderRepo, RootFolderStats, RootFolderUse,
    normalise_path as normalise_root_folder_path,
};
pub use scan::{
    NewScanReviewItem, ParsedGuess, ReviewMedia, ReviewRefusal, ReviewStatus, ScanEnd, ScanPhase,
    ScanProgress, ScanReviewItem, ScanReviewItemRepo, ScanRun, ScanRunRepo,
};
pub use search_outcome::{
    MISSED_SEARCHES_BEFORE_COUNTING, SAMPLE_TITLE_CHARS, SAMPLE_TITLES, SOURCES_KEPT, SearchCycle,
    SearchEnd, SearchOutcomeReason, SourceNames, TargetSearchOutcome,
};
pub use season::{NewSeason, SeasonRepo};
pub use series::{
    AliasRefusal, AliasWrite, NewSeasonWithEpisodes, NewSeries, OwnedFiles, RefreshedSeries,
    SeriesMetadataPatch, SeriesRepo, SeriesUpdate,
};
pub use session::{NewSession, SessionRecord, SessionRepo};
pub use setup_settings::{SetupSettings, SetupSettingsRepo};
pub use sit_out::{
    Judge, ProbeReport, ProbeVerdict, Prober, SearchDial, SitOut, SitOutChange, SitOutDetail,
    SitOutNote, SitOutRepo, SourceCause,
};
#[cfg(feature = "crypto")]
pub use slskd::{SlskdAddresses, SlskdHalf, SlskdRepo};
pub use soulseek_expectation::SoulseekExpectationRepo;
#[cfg(feature = "crypto")]
pub use subscriber::{NewSubscriber, SubscriberRecord, SubscriberRepo, SubscriberUpdate};
#[cfg(feature = "crypto")]
pub use subtitle_settings::{
    MissingPart, SubtitleChoices, SubtitleSettings, SubtitleSettingsRepo, WorkOrder,
};
pub use subtitle_work::{
    LanguageCount, LookedVideo, StoredDraft, SubtitleCounts, SubtitleTask, SubtitleTitle,
    SubtitleWorkRepo, Video, VideoFile,
};
pub use title_delete::{LeftDownload, LeftDownloads};
pub use track::{
    AlbumFileCounts, AlbumFill, EditionRewrite, EditionTrack, FileAdoption, KeptTrack, NewTrack,
    PlannedTrack, SourceTrack, TrackRepo, TrackUpdate,
};
pub use track_file::{
    AlbumEvent, FolderOwnFile, NamedFile, NamesMark, NewTrackFile, Reassignment, RecordedUnder,
    RecordingFile, Refile, RejudgedSet, Relocation, Replacement, SettledUnit, TrackFileRepo,
};
pub use track_history::{
    AlbumEntry, AlbumTracks, EntryGrab, FileNote, HistoryLine, NewTrackHistory, OperatorDeletes,
    TrackHistoryRepo,
};
#[cfg(feature = "crypto")]
pub use tracker_session::{TrackerSession, TrackerSessionRepo};
pub use user::{
    KEY_OWNER_PASSWORD_HASH, UserDeletion, UserProfile, UserRecord, UserRepo, UserUpdate,
    UserUpdateOutcome,
};
pub use webhooks_settings::{WebhooksSettings, WebhooksSettingsRepo, WebhooksSettingsUpdate};

const VANISHED_LEAD: &str = "file disappeared outside cider: ";

fn vanished_note(path: &str) -> String {
    format!("{VANISHED_LEAD}{path}")
}

const IMPORT_CONFLICT_LEAD: &str = "import conflict: ";

fn import_conflict_note(path: &str) -> String {
    FailureReason::ImportConflict {
        destination: path.to_owned(),
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use cider_core::EditionExtra;

    #[test]
    fn only_a_track_stored_as_optional_does_not_count_toward_its_album_being_wanted() {
        assert_eq!(
            format!(
                "t.edition_extra IS NOT '{}'",
                EditionExtra::Optional.as_str()
            ),
            super::with_sql!(concat { WANTED_TRACK }),
            "the shared rule leaves out the mark an optional track is stored with",
        );
    }
}
