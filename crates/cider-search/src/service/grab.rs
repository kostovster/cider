//! Pushes a release to its download client and records the grab.

use std::collections::BTreeSet;

use bytes::Bytes;
use cider_core::{GrabStatus, GrabTargetKind};
use cider_download::nzb::{Nzb, Unreadable};
use cider_download::{
    CopyFault, DownloadError, EnqueueRequest, FileSelection, PeerFile, ReleaseUrl, WantedFiles,
};
use cider_storage::{CoveredFile, GrabRecord, GrabRegistration, GrabTarget, GrabbedBy, NewGrab};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::album_match::ExpectedAlbum;
use crate::error::SearchServiceError;
use crate::release_fetch;
use crate::routing::{ClientRouter, StoredClients};
use crate::torrent_meta::{self, FileListing};

use super::SearchService;
use super::release_view::{self, ReleaseView};

const NOT_ON_THE_ALBUM: &str = "an item grab names a track that is not on its album";
const NO_FILE_LIST: &str = "the release has no file list to choose a track's file from";
const NO_TRACK_FILE: &str = "the release's file list holds no file of the track";
const NO_PEER_FILE: &str = "the Soulseek link names no file in a folder";
const NO_EPISODE_FILE: &str = "the release's file list names no episode the grab covers";
const NZB_UNREADABLE: &str = "the NZB does not read";

/// An optional free-form grab target, stored verbatim on the grab's history
/// row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaTarget {
    /// Free-form target hint (e.g. a library folder or label). Optional.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// The actionable release payload `/api/grab` receives. The SPA echoes back
/// the fields it saw in a `ReleaseView`; there is no server-side lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GrabRelease {
    /// Content-derived id echoed from search, recorded for correlation.
    pub release_id: String,
    /// Release title, recorded on the history row.
    pub title: String,
    /// The magnet, `.torrent`, `.nzb` or `slsk://` URL to push to the download client.
    pub download_url: String,
    /// Source indexer label, recorded on the history row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indexer: Option<String>,
}

impl From<&ReleaseView> for GrabRelease {
    fn from(release: &ReleaseView) -> Self {
        Self {
            release_id: release.release_id.clone(),
            title: release.title.clone(),
            download_url: release.download_url.clone(),
            indexer: Some(release.served_by.clone()),
        }
    }
}

/// Acknowledgement returned by `SearchService::grab`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GrabAck {
    /// Surrogate primary key of the recorded grab-history row.
    pub id: i64,
    /// Content-derived release id this grab references.
    pub release_id: String,
    /// Terminal grab status (`grabbed`).
    pub status: String,
    /// Client-side handle id (a qBittorrent info-hash, a SABnzbd `nzo_id`, an
    /// NZBGet `<NZBID>:<digest>` or a Soulseek batch id), when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
}

impl From<GrabRecord> for GrabAck {
    fn from(record: GrabRecord) -> Self {
        Self {
            id: record.id,
            release_id: record.release_id,
            status: record.status.as_str().to_owned(),
            external_id: record.external_id,
        }
    }
}

/// Which search chose an album grab's release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseOrigin {
    /// The album-scoped search: the release downloads whole.
    AlbumSearch,
    /// The artist pack fallback: only the album's files download.
    PackFallback,
}

/// What [`SearchService::push_release`] pushes and records.
pub struct PushRequest<'release> {
    /// The release; its indexer label tells a `.torrent` from an `.nzb` and is
    /// recorded on the grab.
    pub release: &'release GrabRelease,
    /// Whether the `.torrent` fetch reaches its tracker through the label; else
    /// through the tracker whose host the link names.
    pub fetch_by_label: bool,
    /// The library title the grab is for, and which of its files download.
    pub target: PushTarget,
    /// Who chose the release, recorded on the grab.
    pub by: GrabbedBy,
    /// The operator's free-form hint, recorded verbatim.
    pub hint: Option<String>,
    /// The NZB the release's search read ([`ReleaseView::nzb`]), sent instead
    /// of fetching the link again; `None` fetches it. Read for a Usenet
    /// release only.
    pub nzb: Option<Bytes>,
}

/// The library title a push is for, and which of the release's files download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushTarget {
    /// No library title; every file downloads.
    Untargeted,
    /// A library title, downloading `pack`'s files.
    Title {
        /// The title the grab is recorded against.
        link: GrabTarget,
        /// Which of the release's files download.
        pack: FileSelection,
    },
    /// An album, downloading only its own files, chosen from the fetched
    /// `.torrent` and its tracklist; any other link downloads whole, and so
    /// does a selection keeping every audio and video file.
    AlbumPack {
        /// The album the grab is recorded against.
        album_id: i64,
    },
    /// One track of an album, downloading only the file chosen for it: from
    /// the fetched `.torrent`'s or NZB's file list, or the one file a Soulseek
    /// link names. A link offering no such file is refused, never downloaded
    /// whole for it, though a list holding no other audio or video file is.
    TrackItem {
        /// The album the grab is recorded against.
        album_id: i64,
        /// The album's track the grab covers.
        track_id: i64,
    },
    /// Episodes of a series, downloading only the files whose names read as
    /// one of them, chosen from the fetched `.torrent` or NZB; a link with no
    /// file list, an NZB none of whose files' names reads an episode and a
    /// selection keeping every video file download whole, a file list naming
    /// other episodes only is refused.
    EpisodePack {
        /// The series the grab is recorded against.
        series_id: i64,
        /// The series' episodes the grab covers.
        episode_ids: Vec<i64>,
    },
}

/// A release [`SearchService::push_release`] enqueued and recorded. Its grab
/// stays registered until this value drops.
pub struct Pushed<'storage> {
    pub grab: GrabRecord,
    _registering: GrabRegistration<'storage>,
}

/// Why [`SearchService::push_release`] pushed nothing, or recorded nothing.
#[derive(Debug, thiserror::Error)]
pub enum PushError {
    /// The release's link is not one cider grabs.
    #[error(transparent)]
    Link(SearchServiceError),
    /// A step after the link was read failed.
    #[error(transparent)]
    Push(#[from] SearchServiceError),
}

impl From<PushError> for SearchServiceError {
    fn from(err: PushError) -> Self {
        match err {
            PushError::Link(err) | PushError::Push(err) => err,
        }
    }
}

struct Chosen {
    link: Option<GrabTarget>,
    release_url: ReleaseUrl,
    files: FileChoice,
}

struct Selection {
    files: FileSelection,
    covered: Option<CoveredFile>,
}

// An item's covered file is relative to the content path its download client
// reports for the grab.
enum FileChoice {
    Files(FileSelection),
    ListedItem {
        files: FileSelection,
        covered: CoveredFile,
    },
    PeerItem {
        name: String,
        covered: CoveredFile,
    },
}

impl FileChoice {
    fn into_selection(self) -> Selection {
        match self {
            Self::Files(files) => Selection {
                files,
                covered: None,
            },
            Self::ListedItem { files, covered } => Selection {
                files,
                covered: Some(covered),
            },
            Self::PeerItem { name, covered } => Selection {
                files: FileSelection::Only(WantedFiles::one(name)),
                covered: Some(covered),
            },
        }
    }
}

impl<'a> SearchService<'a> {
    /// Push a release to the enabled download client that takes it and record
    /// its grab. `target` is the free-form operator hint carried verbatim on the
    /// row; `media_target` is the typed library link the import loop resolves a
    /// completed download to, `None` for a grab from the raw search surface.
    /// Never restricts the download to some of its files.
    ///
    /// # Errors
    /// [`SearchServiceError`] for a link cider cannot grab, or when classifying,
    /// routing, fetching, enqueueing or recording fails.
    pub async fn grab(
        &self,
        release: &GrabRelease,
        target: Option<MediaTarget>,
        media_target: Option<GrabTarget>,
        now_unix: i64,
    ) -> Result<GrabAck, SearchServiceError> {
        let request = PushRequest {
            release,
            fetch_by_label: true,
            target: media_target.map_or(PushTarget::Untargeted, |link| PushTarget::Title {
                link,
                pack: FileSelection::Whole,
            }),
            by: GrabbedBy::Cider,
            hint: target.and_then(|target| target.hint),
            nzb: None,
        };
        logged(
            release,
            self.push_with_stored_clients(request, now_unix).await,
        )
    }

    /// Push a release to the enabled download client that takes it for album
    /// `album_id` and record its grab; only a release the pack fallback chose
    /// is cut down to the album's files.
    ///
    /// # Errors
    /// [`SearchServiceError`] for a link cider cannot grab, or when classifying,
    /// routing, fetching, enqueueing or recording fails.
    pub async fn grab_album(
        &self,
        release: &GrabRelease,
        album_id: i64,
        origin: ReleaseOrigin,
        now_unix: i64,
    ) -> Result<GrabAck, SearchServiceError> {
        let request = PushRequest {
            release,
            fetch_by_label: true,
            target: match origin {
                ReleaseOrigin::AlbumSearch => PushTarget::Title {
                    link: GrabTarget {
                        kind: GrabTargetKind::Album,
                        id: album_id,
                    },
                    pack: FileSelection::Whole,
                },
                ReleaseOrigin::PackFallback => PushTarget::AlbumPack { album_id },
            },
            by: GrabbedBy::Operator { episode_id: None },
            hint: None,
            nzb: None,
        };
        logged(
            release,
            self.push_with_stored_clients(request, now_unix).await,
        )
    }

    async fn push_with_stored_clients(
        &self,
        request: PushRequest<'_>,
        now_unix: i64,
    ) -> Result<GrabAck, SearchServiceError> {
        let router = StoredClients::new(self.storage.clone(), self.clients.clone());
        let pushed = self.push_release(request, &router, now_unix).await?;
        Ok(GrabAck::from(pushed.grab))
    }

    /// Push `request`'s release to the client `router` picks and record its
    /// grab with an item push's coverage, the grab registering until the
    /// returned [`Pushed`] drops.
    ///
    /// # Errors
    /// [`PushError::Link`] for a link cider cannot grab; [`PushError::Push`]
    /// when a later step fails or an item push is refused. A pack whose file
    /// selection fails is removed from its client again.
    pub async fn push_release(
        &self,
        request: PushRequest<'_>,
        router: &dyn ClientRouter,
        now_unix: i64,
    ) -> Result<Pushed<'a>, PushError> {
        let release = request.release;
        let link =
            release_fetch::parse_release_url(&release.download_url).map_err(PushError::Link)?;
        let parsed = match release_fetch::classify_release_for_indexer(
            self.storage,
            release.indexer.as_deref(),
            link,
        )
        .await?
        {
            ReleaseUrl::NzbFile { url, content: None } => ReleaseUrl::NzbFile {
                url,
                content: request.nzb,
            },
            classified => classified,
        };
        let destination = router.route(&parsed).await?;
        let release_url = release_fetch::resolve_release_content_for_indexer(
            self.storage,
            release
                .indexer
                .as_deref()
                .filter(|_label| request.fetch_by_label),
            parsed,
            now_unix,
            &self.clients.policy(),
        )
        .await?;
        // The match comes from the search this server recorded, keyed by
        // the link the grab fetches, never from the caller's release id.
        let soulseek_match = self
            .storage
            .soulseek_expectations()
            .get(&release_view::release_id_of_url(&release.download_url))
            .await
            .map_err(SearchServiceError::from)?;
        let Chosen {
            link,
            release_url,
            files,
        } = self
            .chosen_files(request.target, release_url, &release.title)
            .await?;
        let Selection {
            files: selection,
            covered,
        } = files.into_selection();
        let registering = self.storage.grab_registration();
        let enqueued = destination
            .client
            .enqueue(EnqueueRequest {
                release_url,
                title: release.title.clone(),
                save_path: None,
                files: selection,
                soulseek_match,
            })
            .await;
        let handle = match enqueued {
            Ok(handle) => handle,
            // A download that cannot take its selection is removed, never left
            // half-configured; the info-hash stays out of the log.
            Err(DownloadError::SelectionRefused { handle, source }) => {
                if let Err(cleanup) = crate::removal::remove_from_client(
                    self.storage,
                    destination.client.as_ref(),
                    &handle,
                    true,
                )
                .await
                {
                    tracing::warn!(
                        error = %cleanup,
                        "could not remove a download whose file selection failed",
                    );
                }
                return Err(SearchServiceError::from(*source).into());
            }
            Err(err) => return Err(SearchServiceError::from(err).into()),
        };
        let new_grab = NewGrab {
            release_id: release.release_id.clone(),
            title: release.title.clone(),
            indexer: release.indexer.clone(),
            download_client: destination.id,
            external_id: Some(handle.external_id),
            target: request.hint,
            media_target: link,
            by: request.by,
            status: GrabStatus::Grabbed,
            grabbed_at: now_unix,
        };
        Ok(Pushed {
            grab: self.record_grab(&new_grab, covered.as_slice()).await?,
            _registering: registering,
        })
    }

    async fn chosen_files(
        &self,
        target: PushTarget,
        release_url: ReleaseUrl,
        release_title: &str,
    ) -> Result<Chosen, SearchServiceError> {
        match target {
            PushTarget::Untargeted => Ok(Chosen {
                link: None,
                release_url,
                files: FileChoice::Files(FileSelection::Whole),
            }),
            PushTarget::Title { link, pack } => Ok(Chosen {
                link: Some(link),
                release_url,
                files: FileChoice::Files(pack),
            }),
            PushTarget::AlbumPack { album_id } => self
                .album_pack_files(album_id, &release_url)
                .await
                .map(|pack| Chosen {
                    link: Some(GrabTarget {
                        kind: GrabTargetKind::Album,
                        id: album_id,
                    }),
                    files: FileChoice::Files(pack),
                    release_url,
                }),
            PushTarget::TrackItem { album_id, track_id } => {
                self.item_files(album_id, track_id, release_url, release_title)
                    .await
            }
            PushTarget::EpisodePack {
                series_id,
                episode_ids,
            } => self
                .episode_pack_files(series_id, &episode_ids, &release_url, release_title)
                .await
                .map(|files| Chosen {
                    link: Some(GrabTarget {
                        kind: GrabTargetKind::Series,
                        id: series_id,
                    }),
                    files: FileChoice::Files(files),
                    release_url,
                }),
        }
    }

    async fn record_grab(
        &self,
        grab: &NewGrab,
        covered: &[CoveredFile],
    ) -> Result<GrabRecord, SearchServiceError> {
        if covered.is_empty() {
            self.storage
                .grab_history()
                .insert(grab)
                .await
                .map_err(SearchServiceError::from)
        } else {
            self.storage
                .grab_tracks()
                .insert_item_grab(grab, covered)
                .await
                .map_err(SearchServiceError::from)
                .and_then(|record| {
                    record.ok_or_else(|| SearchServiceError::Invalid(NOT_ON_THE_ALBUM.to_owned()))
                })
        }
    }

    // The files come from storage and the link or the fetched metainfo, never
    // from a caller, so a hand-crafted grab cannot choose them.
    async fn item_files(
        &self,
        album_id: i64,
        track_id: i64,
        release_url: ReleaseUrl,
        release_title: &str,
    ) -> Result<Chosen, SearchServiceError> {
        let link = Some(GrabTarget {
            kind: GrabTargetKind::Album,
            id: album_id,
        });
        let track = self
            .storage
            .tracks()
            .by_id(track_id)
            .await?
            .filter(|track| track.album_id == album_id)
            .ok_or_else(|| SearchServiceError::Invalid(NOT_ON_THE_ALBUM.to_owned()))?;
        match release_url {
            ReleaseUrl::TorrentFile {
                content: Some(ref bytes),
                ..
            } => torrent_meta::parse_torrent_meta(bytes)
                .ok_or_else(|| SearchServiceError::Invalid(NO_FILE_LIST.to_owned()))
                .and_then(|listing| listed_item(&listing, track_id, &track.title))
                .map(|files| Chosen {
                    link,
                    release_url,
                    files,
                }),
            // An NZB naming no audio or video file, or any archive part, has no list, so it is no item.
            ReleaseUrl::NzbFile {
                content: Some(ref bytes),
                ..
            } => Nzb::parse(bytes)
                .map_err(|unreadable| unreadable_nzb(&unreadable))
                .and_then(|nzb| {
                    FileListing::of_nzb(&nzb, release_title)
                        .ok_or_else(|| SearchServiceError::Invalid(NO_FILE_LIST.to_owned()))
                })
                .and_then(|listing| listed_item(&listing, track_id, &track.title))
                .map(|files| Chosen {
                    link,
                    release_url,
                    files,
                }),
            ReleaseUrl::PeerFolder { peer, remote_dir } => PeerFile::of(&remote_dir)
                .ok_or_else(|| SearchServiceError::Invalid(NO_PEER_FILE.to_owned()))
                .map(|file| Chosen {
                    link,
                    files: FileChoice::PeerItem {
                        name: file.name().to_owned(),
                        covered: CoveredFile {
                            track_id,
                            file: file.content_file(),
                        },
                    },
                    release_url: ReleaseUrl::PeerFolder {
                        peer,
                        remote_dir: file.folder().to_owned(),
                    },
                }),
            ReleaseUrl::TorrentFile { content: None, .. }
            | ReleaseUrl::Magnet(_)
            | ReleaseUrl::NzbFile { content: None, .. } => {
                Err(SearchServiceError::Invalid(NO_FILE_LIST.to_owned()))
            }
        }
    }

    // The episodes come from storage and the files from the fetched metainfo,
    // so a hand-crafted grab cannot choose its files.
    async fn episode_pack_files(
        &self,
        series_id: i64,
        episode_ids: &[i64],
        release_url: &ReleaseUrl,
        release_title: &str,
    ) -> Result<FileSelection, SearchServiceError> {
        let listed = match release_url {
            ReleaseUrl::TorrentFile {
                content: Some(bytes),
                ..
            } => torrent_meta::parse_torrent_meta(bytes)
                .map(|listing| (listing, false))
                .or_else(|| {
                    tracing::warn!(
                        series_id,
                        release_title = %cider_common::redact::log_excerpt(release_title),
                        "a series pack's .torrent did not decode, so it downloads whole",
                    );
                    None
                }),
            // One that does not read goes to the daemon as it is, which refuses it.
            ReleaseUrl::NzbFile {
                content: Some(bytes),
                ..
            } => Nzb::parse(bytes)
                .inspect_err(|unreadable| {
                    tracing::warn!(
                        series_id,
                        release_title = %cider_common::redact::log_excerpt(release_title),
                        error = %unreadable,
                        "a series pack's NZB does not read, so it goes to the client as fetched",
                    );
                })
                .ok()
                .and_then(|nzb| FileListing::of_nzb(&nzb, release_title))
                .map(|listing| (listing, true)),
            ReleaseUrl::TorrentFile { content: None, .. }
            | ReleaseUrl::NzbFile { content: None, .. }
            | ReleaseUrl::Magnet(_)
            | ReleaseUrl::PeerFolder { .. } => None,
        };
        match listed {
            Some((listing, names_alone)) => {
                self.episode_selection(series_id, episode_ids, &listing, names_alone)
                    .await
            }
            None => Ok(FileSelection::Whole),
        }
    }

    // An NZB that names no episode by its files' names (`names_alone`) is judged by its name, so it downloads whole.
    async fn episode_selection(
        &self,
        series_id: i64,
        episode_ids: &[i64],
        listing: &FileListing,
        names_alone: bool,
    ) -> Result<FileSelection, SearchServiceError> {
        let seasons = self.storage.seasons().numbers(series_id).await?;
        let episodes = self.storage.episodes().by_series(series_id).await?;
        let index = cider_core::EpisodeIndex::of_series(&seasons, &episodes);
        let covered: BTreeSet<(u16, u16)> = episodes
            .iter()
            .filter(|episode| episode_ids.contains(&episode.id))
            .filter_map(|episode| {
                seasons
                    .number_of(episode.season_id)
                    .map(|season| (season, episode.number))
            })
            .collect();
        let files = listing.episode_files(&index, |numbers| {
            numbers
                .episodes()
                .iter()
                .any(|&episode| covered.contains(&(numbers.season(), episode)))
        });
        match WantedFiles::new(files) {
            Some(wanted) => Ok(listing.selecting(wanted)),
            None if names_alone && listing.episode_files(&index, |_numbers| true).is_empty() => {
                Ok(FileSelection::Whole)
            }
            None => Err(SearchServiceError::Download(DownloadError::CopyRefused {
                reason: NO_EPISODE_FILE.to_owned(),
                fault: CopyFault::Release,
            })),
        }
    }

    // The tracklist comes from storage and the files from the fetched metainfo,
    // never a client-supplied list, so a hand-crafted grab cannot choose its files.
    async fn album_pack_files(
        &self,
        album_id: i64,
        release_url: &ReleaseUrl,
    ) -> Result<FileSelection, SearchServiceError> {
        let listing = match release_url {
            ReleaseUrl::TorrentFile {
                content: Some(bytes),
                ..
            } => torrent_meta::parse_torrent_meta(bytes),
            ReleaseUrl::TorrentFile { content: None, .. }
            | ReleaseUrl::NzbFile { .. }
            | ReleaseUrl::Magnet(_)
            | ReleaseUrl::PeerFolder { .. } => None,
        };
        match listing {
            Some(listing) => ExpectedAlbum::wanted(self.storage, album_id)
                .await
                .map_err(SearchServiceError::from)
                .map(|expected| {
                    listing
                        .album_files(&expected)
                        .map_or(FileSelection::Whole, |wanted| listing.selecting(wanted))
                }),
            None => Ok(FileSelection::Whole),
        }
    }
}

// Every grab entry point funnels here, so a failed grab is diagnosable from the
// production default filter, not only under RUST_LOG=debug.
fn logged(
    release: &GrabRelease,
    result: Result<GrabAck, SearchServiceError>,
) -> Result<GrabAck, SearchServiceError> {
    if let Err(err) = &result {
        tracing::warn!(title = %cider_common::redact::log_excerpt(&release.title), error = %err, "grab failed");
    }
    result
}

// An NZB that does not read at the push is the copy's own fault, as a daemon's refusal of it is.
fn unreadable_nzb(unreadable: &Unreadable) -> SearchServiceError {
    SearchServiceError::Download(DownloadError::CopyRefused {
        reason: format!("{NZB_UNREADABLE}: {unreadable}"),
        fault: CopyFault::Release,
    })
}

fn listed_item(
    listing: &FileListing,
    track_id: i64,
    title: &str,
) -> Result<FileChoice, SearchServiceError> {
    listing
        .track_file(title)
        .ok_or_else(|| SearchServiceError::Invalid(NO_TRACK_FILE.to_owned()))
        .map(|file| FileChoice::ListedItem {
            files: listing.selecting(WantedFiles::one(file.clone())),
            covered: CoveredFile { track_id, file },
        })
}

#[cfg(test)]
mod tests;
