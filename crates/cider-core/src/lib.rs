//! Domain types — pure, no I/O, no async, zero workspace deps.
//!
//! The optional `serde` feature derives `Serialize`/`Deserialize` on the
//! types that cross a serialization boundary. A plain build derives no
//! serialization on cider-core types.

mod audio_attributes;
mod audio_codec;
mod audio_format;
mod availability;
mod candidate_ref;
mod cast;
mod cleanup;
mod disc_folder;
mod download_client_kind;
mod episode_title;
mod failure_reason;
mod genre;
mod grab;
mod health;
mod identifiers;
mod indexer_auth;
mod indexer_category;
mod indexer_timeout;
mod language;
mod library_state;
mod media_type;
mod metadata;
mod metadata_profile;
mod movie;
mod music;
mod music_metadata;
mod name_search;
mod naming;
mod protocol;
mod quality;
mod request;
mod resolution;
mod role;
mod search_cadence;
mod series;
mod series_metadata;
mod similarity;
mod soulseek_match;
mod source;
mod source_signals;
mod subtitle;
mod title_agreement;
mod title_decoration;
mod tracker_kind;
mod video_file;

pub use audio_attributes::AudioAttributes;
pub use audio_codec::AudioCodec;
pub use audio_format::AudioFormat;
pub use availability::{MovieRelease, ReleaseDate, ReleaseDates, SearchOpening};
pub use candidate_ref::{CandidateRef, CandidateRefError, MusicRef};
pub use cast::{CastMember, Sex};
pub use cleanup::WatchQuorumRule;
pub use disc_folder::{disc_folder_number, medium_folder_number, part_number};
pub use download_client_kind::{DownloadClientAuthKind, DownloadClientKind, ReleaseUrlKind};
pub use episode_title::{EpisodeIndex, NamedEpisode};
pub use failure_reason::{FailureReason, LengthRefusal};
pub use genre::{
    AlbumGenres, Genre, GenreSource, GenreSources, VotedGenre, genres_of_songs, names_a_fine_genre,
};
pub use grab::{GrabStatus, GrabTargetKind};
pub use health::Health;
pub use identifiers::{IdError, ImdbId, MbId, TmdbId, TvdbId};
pub use indexer_auth::{
    ApiKeyCredential, AuthKind, CaptchaCookieCredential, FormLoginCredential, IndexerAuth,
    SessionCookieCredential,
};
pub use indexer_category::IndexerCategory;
pub use indexer_timeout::{IndexerTimeout, IndexerTimeoutError};
pub use language::{Language, LanguageCode, LanguageError, ProfileLanguage, ReleaseLanguages};
pub use library_state::{
    EpisodeAiring, LeafWant, LibraryState, MonitoredChild, NewSeasons, SEASON_PACK_MIN_EPISODES,
    SPAN_FALLBACK_EMPTY_CYCLES, SeasonAirDates, SeasonDelivery, SeasonStart, TrackState,
    album_state, episode_accepts_import, episode_is_wanted, episode_state, leaf_want, movie_state,
    rollup, takes_item_fill, takes_pack_fallback, track_state,
};
pub use media_type::MediaType;
pub use metadata::{MovieCandidate, MovieDetail};
pub use metadata_profile::{MetadataProfile, MetadataProfileKind};
pub use movie::{Movie, MovieFile, MovieHistory, MovieHistoryKind, RootFolder, RootFolderKey};
pub use music::{
    Album, AlbumEdition, Artist, EditionExtra, ReleaseType, Track, TrackFile, TrackHistory,
    TrackHistoryKind, VARIOUS_ARTISTS_MBID, release_group_cover_art_url,
};
pub use music_metadata::{
    AlbumCredit, AlbumMetadata, AlbumMetadataSearchResult, ArtistMetadata,
    ArtistMetadataSearchResult, CreditedArtist, EditionSummary, Editions, PartialDate,
    TrackMetadata, known_credit,
};
pub use name_search::{NameMatch, NameQuery, SearchName};
pub use naming::format_season_episode_tag;
pub use protocol::ReleaseProtocol;
pub use quality::{BetterCopy, HeldStays, QualityProfile, QualityTier};
pub use request::{
    Request, RequestStatus, RequestTarget, RequestTargetKind, SeasonPartial, TargetSummary,
    asks_for_season,
};
pub use resolution::Resolution;
pub use role::Role;
pub use search_cadence::{
    DAY, MAX_RETRIES_AT_ONCE, NextSearch, RETRY_WINDOW, RetryAtOnce, SearchCadence, SearchTier,
    SearchTurn, SearchedItem, Sought,
};
pub use series::{
    Episode, EpisodeFile, EpisodeHistory, EpisodeHistoryKind, SPECIALS_SEASON_NUMBER, Season,
    SeasonNumbers, Series,
};
pub use series_metadata::{
    EpisodeDetail, SeriesCandidate, SeriesDetail, SeriesExternalId, SeriesFull, SeriesStatus,
};
pub use similarity::{
    SeriesAlias, SeriesAliasError, SeriesTitleKey, TargetTitles, TitledAlbum, TitledSeries,
    TitledWork, clean_title, is_apostrophe, is_disc_image_or_3d_for_target,
    is_disc_image_or_3d_past_title, is_promo_content_for_target, is_promo_content_past_title,
    jaro_winkler, normalize, normalize_file_name, release_names_the_album,
    release_names_the_series, series_years_agree, title_carries_extra_tokens, title_tokens,
};
pub use soulseek_match::SoulseekMatch;
pub use source::Source;
pub use source_signals::SourceSignals;
pub use subtitle::{
    EnglishSource, Stamp, StampError, SubtitleLanguage, SubtitlesBeside, SubtitlesInFile,
};
pub use title_agreement::{
    FileTitle, QUALIFIER_DASHES, SlotTitle, album_titles_agree, cut_group_names_a_version_beyond,
    fold_to_base_letters, names_a_guest_beyond, names_a_version_beyond, normalise_for_match,
};
pub use title_decoration::{TrailingGroup, is_feat_keyword, is_version_word};
pub use tracker_kind::TrackerKind;
pub use video_file::is_video_extension;
