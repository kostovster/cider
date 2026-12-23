use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use jiff::Timestamp;

use cider_api::config_routes::library_scan::ReviewQuery;
use cider_api::movie_routes::handlers::MOVIES_DISABLED;
use cider_api::music_routes::handlers::MUSIC_DISABLED;
use cider_api::series_routes::handlers::SERIES_DISABLED;
use cider_api::{
    AdoptionOutcome, FileTagsView, FolderView, ReviewCandidate, ReviewFileView, ReviewFilesView,
    ReviewSearch, ScanReviewError, ScanReviewExecutor, UnrecordedFile,
};
use cider_core::{CandidateRef, MediaType, MusicRef, RootFolder};
use cider_import::fs::FileOpError;
use cider_import::music::parse;
use cider_metadata::MetadataError;
use cider_metadata::matcher;
use cider_parser::LibraryName;
use cider_storage::repo::ScanReviewItem;

use crate::library_scan::ScanError;
use crate::library_scan::walk::{self, ScanUnit, UnitOnDisk};

use super::video::{self, SeriesKeying};
use super::{CiderScanPipeline, Halt, answers, reading};

pub const REVIEW_FOLDER_EMPTY: &str = "the folder holds no file to adopt now: it was moved, emptied \
    or deleted; skip the row, or scan again";

pub const REVIEW_ROOT_UNMOUNTED: &str =
    "the root folder is empty or cannot be read, as when its disk is not mounted";

pub const REVIEW_FOLDER_READ_IN_PART: &str = "no file to adopt was read, and a folder or a file in it \
    cannot be read or has a name that is not UTF-8";

pub const REVIEW_FOLDER_OUTSIDE_ROOTS: &str = "the folder is no longer under a library root folder; \
    skip the row, or add its root folder and scan again";

const ADOPT_UNANSWERED: &str =
    "the metadata provider did not answer a lookup the adoption needs; try again";

const REVIEW_SEARCH_UNANSWERED: &str = "the metadata provider did not answer the search; try again";

pub const REVIEW_SEARCH_NO_ARTIST: &str =
    "this folder names no artist to search under; rename it as Artist/Album and scan again";

impl CiderScanPipeline {
    async fn review_roots(&self) -> Result<Vec<RootFolder>, ScanReviewError> {
        self.storage
            .root_folders()
            .list()
            .await
            .map_err(|err| scan_err_to_review(&ScanError::from(err)))
    }

    async fn parsed_again(&self, unit: &ScanUnit) -> Result<Option<LibraryName>, ScanReviewError> {
        Ok(reading::parsed(unit, &self.review_roots().await?))
    }
}

fn scan_err_to_review(err: &ScanError) -> ScanReviewError {
    ScanReviewError::Failed(err.to_string())
}

// A no-match row (`[]`) lists nothing, so any adopt against it is unlisted.
fn candidate_is_listed(
    candidates_json: &str,
    picked: &CandidateRef,
) -> Result<bool, ScanReviewError> {
    let candidates = ReviewCandidate::decode_list(candidates_json).map_err(|err| {
        ScanReviewError::Failed(format!("stored candidates are not valid JSON: {err}"))
    })?;
    Ok(candidates.iter().any(|candidate| candidate.id == *picked))
}

fn configured<T>(
    collaborators: Option<&Arc<T>>,
    disabled: &'static str,
) -> Result<Arc<T>, ScanReviewError> {
    collaborators
        .cloned()
        .ok_or(ScanReviewError::Unconfigured(disabled))
}

// The walk of the unit key runs on the blocking pool (`std::fs`), never the async runtime.
#[async_trait]
impl ScanReviewExecutor for CiderScanPipeline {
    async fn adopt(
        &self,
        item: &ScanReviewItem,
        candidate: &CandidateRef,
        now: Timestamp,
    ) -> Result<AdoptionOutcome, ScanReviewError> {
        let media = MediaType::from(item.media_type);
        // The picked id must be one the review row actually offered: reject
        // an unlisted id BEFORE any add/adopt side effect, so an operator can
        // only adopt a candidate the scan surfaced.
        if !candidate_is_listed(&item.candidates, candidate)? {
            return Err(ScanReviewError::unlisted(&candidate.to_string()));
        }
        let roots = self.review_roots().await?;
        let root = super::review_root(&roots, item)
            .ok_or(ScanReviewError::FolderMissing(REVIEW_FOLDER_OUTSIDE_ROOTS))?;
        let root_folder_id = root.id;
        let on_disk = super::read_under_mounted(item, root, &roots)
            .await
            .map_err(|err| review_read_failed(&err))?;
        let unreadable = |path: &str, source| {
            review_read_failed(&FileOpError::Io {
                path: path.to_owned(),
                source,
            })
        };
        let unit = match on_disk {
            None => {
                return Err(unreadable(
                    &root.path,
                    io::Error::other(REVIEW_ROOT_UNMOUNTED),
                ));
            }
            Some(UnitOnDisk::Gone) => {
                return Err(ScanReviewError::FolderMissing(REVIEW_FOLDER_EMPTY));
            }
            Some(UnitOnDisk::Unreadable(err)) => return Err(unreadable(&item.path, err)),
            Some(UnitOnDisk::Partial(unit)) if unit.files.is_empty() => {
                return Err(unreadable(
                    &item.path,
                    io::Error::other(REVIEW_FOLDER_READ_IN_PART),
                ));
            }
            Some(UnitOnDisk::Partial(unit) | UnitOnDisk::Present(unit)) => unit,
        };
        let Some(file) = unit.files.first() else {
            return Err(ScanReviewError::FolderMissing(REVIEW_FOLDER_EMPTY));
        };
        match (media, candidate) {
            (MediaType::Movies, CandidateRef::Movie(tmdb_id)) => {
                let bundle = configured(self.movie.as_ref(), MOVIES_DISABLED)?;
                self.adopt_movie_in_place(bundle.as_ref(), *tmdb_id, root_folder_id, file, now)
                    .await
                    .map_err(|err| scan_err_to_review(&err))?
            }
            (MediaType::Tv, CandidateRef::Series(tvdb_id)) => {
                let bundle = configured(self.tv.as_ref(), SERIES_DISABLED)?;
                self.adopt_series_in_place(bundle.as_ref(), *tvdb_id, root_folder_id, &unit, now)
                    .await
                    .map_err(|err| scan_err_to_review(&err))?
            }
            (
                MediaType::Music,
                CandidateRef::Music(MusicRef {
                    artist,
                    release_group,
                }),
            ) => {
                let bundle = configured(self.music.as_ref(), MUSIC_DISABLED)?;
                let outcome = self
                    .adopt_music_in_place(
                        bundle.as_ref(),
                        artist.clone(),
                        release_group.clone(),
                        root_folder_id,
                        &unit,
                        now,
                    )
                    .await
                    .map_err(|halt| match halt {
                        Halt::Unanswered(_) => ScanReviewError::ProviderFailed(ADOPT_UNANSWERED),
                        Halt::Failed(err) => scan_err_to_review(&err),
                    })?;
                answers::music_review_answer(outcome, unit.key_path())
            }
            // A row lists only its own library's candidates.
            _ => Err(ScanReviewError::UnknownCandidate(format!(
                "`{candidate}` is not a valid candidate id"
            ))),
        }
    }

    async fn folders(&self, items: &[ScanReviewItem]) -> Result<Vec<FolderView>, ScanReviewError> {
        let roots = self.review_roots().await?;
        let units: Vec<(String, MediaType)> = items
            .iter()
            .map(|item| (item.path.clone(), item.media_type.into()))
            .collect();
        let context = units
            .first()
            .map_or_else(PathBuf::new, |(key, _)| PathBuf::from(key));
        cider_import::fs::blocking(&context, move || {
            Ok(units
                .into_iter()
                .map(|(key, media)| {
                    folder_view_blocking(&listed_files_blocking(&key, media, &roots))
                })
                .collect())
        })
        .await
        .map_err(|err: FileOpError| review_read_failed(&err))
    }

    async fn files(&self, item: &ScanReviewItem) -> Result<ReviewFilesView, ScanReviewError> {
        let media = MediaType::from(item.media_type);
        let roots = self.review_roots().await?;
        let key = item.path.clone();
        let listed = cider_import::fs::blocking(Path::new(&item.path), move || {
            Ok(listed_files_blocking(&key, media, &roots))
        })
        .await
        .map_err(|err: FileOpError| review_read_failed(&err))?;
        ReviewFilesView::listing(listed, |file| async move {
            let tags = if media == MediaType::Music {
                let tags = parse::read_tags(&file.path)
                    .await
                    .map_err(|err| review_read_failed(&err))?;
                let length_ms = tags.length_ms();
                Some(FileTagsView {
                    album: tags.album_title,
                    artist: tags.artist,
                    disc: tags.disc,
                    track: tags.track,
                    length_ms,
                })
            } else {
                None
            };
            Ok(ReviewFileView {
                name: file.name,
                size_bytes: file.size_bytes,
                format: file.format,
                tags,
                refusal: None,
            })
        })
        .await
    }

    async fn search(
        &self,
        item: &ScanReviewItem,
        query: &ReviewQuery,
    ) -> Result<ReviewSearch, ScanReviewError> {
        let media = MediaType::from(item.media_type);
        let title = query.as_str();
        let roots = self.review_roots().await?;
        let on_disk = walk::read_unit_on_pool(&item.path, media, roots)
            .await
            .map_err(|err| review_read_failed(&err))?;
        // A unit read with no file is searched as its key names it, so a movie row keeps the guess its name reads.
        let unit = match on_disk {
            UnitOnDisk::Partial(unit) | UnitOnDisk::Present(unit) if !unit.files.is_empty() => unit,
            UnitOnDisk::Gone
            | UnitOnDisk::Unreadable(_)
            | UnitOnDisk::Partial(_)
            | UnitOnDisk::Present(_) => ScanUnit::named(item.path.clone(), media),
        };
        let (parsed, candidates) = match media {
            MediaType::Movies => {
                let bundle = configured(self.movie.as_ref(), MOVIES_DISABLED)?;
                let parsed = self.parsed_again(&unit).await?;
                let provider = bundle.tmdb();
                let verdict = matcher::match_movie(&*provider, title, None)
                    .await
                    .map_err(|err| search_unanswered(&err))?;
                (
                    parsed,
                    super::review_candidates(&super::review_order(verdict), None),
                )
            }
            MediaType::Tv => {
                let bundle = configured(self.tv.as_ref(), SERIES_DISABLED)?;
                let parsed = self.parsed_again(&unit).await?;
                let service = bundle.series();
                let verdict = match video::keyed_series_candidates(&*service, title).await {
                    SeriesKeying::Keyed(candidates) => matcher::decide(candidates, None, None),
                    SeriesKeying::ProviderFailed(err) => return Err(search_unanswered(&err)),
                };
                (
                    parsed,
                    super::review_candidates(&super::review_order(verdict), None),
                )
            }
            MediaType::Music => {
                let bundle = configured(self.music.as_ref(), MUSIC_DISABLED)?;
                let read = self
                    .music_reading_of(&unit)
                    .await
                    .map_err(|err| scan_err_to_review(&err))?;
                let (parsed, names) = read.map_or((None, None), |read| {
                    (read.parsed, reading::searched(read.evidence, title))
                });
                let names = names.ok_or(ScanReviewError::Unsearchable(REVIEW_SEARCH_NO_ARTIST))?;
                let provider = bundle.metadata();
                let verdict = matcher::match_music(&*provider, &names)
                    .await
                    .map_err(|err| search_unanswered(&err))?;
                (
                    parsed,
                    super::review_candidates(&super::review_order(verdict), None),
                )
            }
        };
        Ok(ReviewSearch {
            parsed_guess: parsed.map(super::parsed_guess),
            candidates,
        })
    }
}

fn review_read_failed(err: &FileOpError) -> ScanReviewError {
    ScanReviewError::Failed(format!("review folder read failed: {err}"))
}

fn search_unanswered(err: &MetadataError) -> ScanReviewError {
    tracing::warn!(error = %err, "[scan] a review search got no answer from the metadata provider");
    ScanReviewError::ProviderFailed(REVIEW_SEARCH_UNANSWERED)
}

struct ListedFile {
    path: PathBuf,
    name: String,
    size_bytes: u64,
    format: String,
}

fn listed_files_blocking(key: &str, media: MediaType, roots: &[RootFolder]) -> Vec<ListedFile> {
    let unit = match walk::read_unit(key.to_owned(), media, roots) {
        UnitOnDisk::Partial(unit) | UnitOnDisk::Present(unit) => unit,
        UnitOnDisk::Gone | UnitOnDisk::Unreadable(_) => return Vec::new(),
    };
    // A movie unit is its one file; the folder its name is relative to holds it.
    let folder = match media {
        MediaType::Movies => {
            let Some(parent) = Path::new(key).parent() else {
                unreachable!(
                    "invariant: a movie unit's key is a file the scan walk found under a root"
                )
            };
            parent.to_path_buf()
        }
        MediaType::Tv | MediaType::Music => PathBuf::from(key),
    };
    unit.files
        .into_iter()
        .filter_map(|path| listed_file_blocking(&folder, PathBuf::from(path)))
        .collect()
}

fn listed_file_blocking(folder: &Path, path: PathBuf) -> Option<ListedFile> {
    let size_bytes = match std::fs::metadata(&path) {
        Ok(meta) => meta.len(),
        Err(err) => {
            tracing::warn!(
                file = %super::sanitized(&path.to_string_lossy()),
                error = %err,
                "[scan] a review folder's file could not be read; it is left out",
            );
            return None;
        }
    };
    let (name, format) = listed_name_and_format(folder, &path);
    Some(ListedFile {
        path,
        name,
        size_bytes,
        format,
    })
}

fn listed_name_and_format(folder: &Path, path: &Path) -> (String, String) {
    let Some(name) = UnrecordedFile::relative_path(folder, path) else {
        unreachable!("invariant: the scan walk lists UTF-8 files inside the unit's folder")
    };
    let Some(extension) = Path::new(name).extension().and_then(OsStr::to_str) else {
        unreachable!("invariant: the scan walk lists only files with an importable extension")
    };
    (name.to_owned(), extension.to_ascii_uppercase())
}

fn folder_view_blocking(files: &[ListedFile]) -> FolderView {
    let counts = files
        .iter()
        .fold(BTreeMap::<&str, usize>::new(), |mut counts, file| {
            *counts.entry(file.format.as_str()).or_default() += 1;
            counts
        });
    let mut formats: Vec<(&str, usize)> = counts.into_iter().collect();
    formats.sort_by(|(left, left_count), (right, right_count)| {
        right_count.cmp(left_count).then_with(|| left.cmp(right))
    });
    FolderView {
        file_count: files.len(),
        size_bytes: files.iter().map(|file| file.size_bytes).sum(),
        formats: formats
            .into_iter()
            .map(|(format, _)| format.to_owned())
            .collect(),
    }
}
