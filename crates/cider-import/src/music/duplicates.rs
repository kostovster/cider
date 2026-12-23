//! Settling the copies of an album's tracks that a library unit holds: which
//! file each track keeps, which copies go, and which better copy replaces a
//! track's recorded file.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use cider_core::{
    Album, FileTitle, MediaType, QualityProfile, QualityTier, SlotTitle, Track, TrackFile,
};
use cider_storage::Storage;

use super::matching::{self, AS_WRITTEN, CandidateTrack, SlotMatch};
use super::parse::{self, FilePlacement, MusicTags};
use super::payload;
use crate::error::ImportError;
use crate::landing;
use crate::place::{self, TitleFolder};
use crate::reference;
use crate::settle::fingerprint::{Listener, Program};
use crate::settle::{self, Claim, Heard, Judgement, SlotCopy, Winner};

const IMAGE_LENGTH_FACTOR: u32 = 2;

const IMAGE_MIN_EXCESS: Duration = Duration::from_mins(1);

// A track's title before the first of these is the title namesakes share.
const OPENING_BRACKETS: [char; 2] = ['(', '['];

/// What an album's tracks hold when a unit's copies settle against them: each
/// track's one file as the same-content judge reads it, the quality profile
/// copies rank by, and the album's title folder.
#[derive(Debug, Clone)]
pub struct HeldFiles {
    profile: QualityProfile,
    home: Option<TitleFolder>,
    roots: Vec<PathBuf>,
    by_track: BTreeMap<i64, Held>,
    heard: BTreeMap<PathBuf, BTreeMap<PathBuf, Heard>>,
}

impl HeldFiles {
    /// Read what `tracks`, the stored tracks of `album`, hold now, and the
    /// facts of each one file.
    ///
    /// # Errors
    /// [`ImportError`] when storage or a blocking tag read fails, or the
    /// album's artist or quality profile is gone.
    pub async fn read(
        storage: &Storage,
        album: &Album,
        tracks: &[Track],
    ) -> Result<Self, ImportError> {
        Self::read_where(storage, album, tracks, None).await
    }

    // What `track_id` holds alone; every other track reads as holding nothing.
    pub(super) async fn read_track(
        storage: &Storage,
        album: &Album,
        tracks: &[Track],
        track_id: i64,
    ) -> Result<Self, ImportError> {
        Self::read_where(storage, album, tracks, Some(track_id)).await
    }

    async fn read_where(
        storage: &Storage,
        album: &Album,
        tracks: &[Track],
        only: Option<i64>,
    ) -> Result<Self, ImportError> {
        let profile = album_profile(storage, album).await?;
        let AlbumFiles { rows, roots } = AlbumFiles::read(storage, tracks).await?;
        let home = album_home(&rows, &roots);
        let filled: BTreeSet<i64> = rows
            .iter()
            .filter(|(_, files)| !files.is_empty())
            .map(|(track, _)| track.id)
            .collect();
        let candidates = CandidateTrack::prepare(tracks.to_vec(), &filled);
        let mut by_track = BTreeMap::new();
        for (track, files) in rows
            .into_iter()
            .filter(|(track, _)| only.is_none_or(|only| only == track.id))
        {
            let held = match files.as_slice() {
                [] => None,
                [one] => Some(Held::One(Box::new(
                    HeldFile::read(one, track, &candidates, home.as_ref(), &roots).await?,
                ))),
                _ => Some(Held::Several),
            };
            by_track.extend(held.map(|held| (track.id, held)));
        }
        Ok(Self {
            profile,
            home,
            roots,
            by_track,
            heard: BTreeMap::new(),
        })
    }

    /// An album none of whose tracks holds a file, its copies ranked by
    /// `profile`.
    #[must_use]
    pub const fn none(profile: QualityProfile) -> Self {
        Self {
            profile,
            home: None,
            roots: Vec::new(),
            by_track: BTreeMap::new(),
            heard: BTreeMap::new(),
        }
    }

    /// Measure which held files each of `files` carries the audio payload of,
    /// among those within 3 s of its length.
    ///
    /// # Errors
    /// [`ImportError`] when a blocking comparison did not complete.
    pub async fn measure(&mut self, files: &[TaggedSource<'_>]) -> Result<(), ImportError> {
        for &TaggedSource {
            source,
            tags: file_tags,
        } in files
        {
            let length = file_tags.duration;
            let mut same = BTreeMap::new();
            for held in self.by_track.values().filter_map(Held::one) {
                let near =
                    held.copy.length.zip(length).is_some_and(|(held, file)| {
                        held.abs_diff(file) <= settle::AUDIO_LENGTH_BAR
                    });
                if near
                    && held.path() != source
                    && payload::same_payload(source, held.path()).await?
                {
                    same.insert(held.path().to_path_buf(), Heard::Payload);
                }
            }
            if !same.is_empty() {
                self.heard
                    .entry(source.to_path_buf())
                    .or_default()
                    .append(&mut same);
            }
        }
        Ok(())
    }

    // Measure, by fingerprint, how each claim's file sounds against its
    // track's one file and against the other claims on its track, for each
    // pair the other facts leave undecided, and give each claim what was heard.
    pub(super) async fn listen(
        &mut self,
        claims: &mut [FileClaim<'_>],
        listener: &mut Listener<'_>,
    ) {
        for at in 0..claims.len() {
            let track_id = claims[at].slot.track.id;
            if let Some(held) = self.held_file(track_id).map(|held| held.copy.clone()) {
                self.hear(&claims[at].copy, &held, listener).await;
            }
            for rival in claims[at + 1..]
                .iter()
                .filter(|rival| rival.slot.track.id == track_id)
            {
                self.hear(&claims[at].copy, &rival.copy, listener).await;
            }
        }
        for claim in claims {
            claim.copy.heard = self
                .heard
                .get(&claim.copy.path)
                .cloned()
                .unwrap_or_default();
        }
    }

    async fn hear(&mut self, copy: &SlotCopy, other: &SlotCopy, listener: &mut Listener<'_>) {
        if copy.needs_hearing(other, &self.profile) {
            self.keep_what_is_heard(copy, other, listener).await;
        }
    }

    // A pair only its title joins must be heard related to count: its
    // matching title and length decide nothing. Whether they now are.
    async fn hear_namesake(
        &mut self,
        copy: &SlotCopy,
        other: &SlotCopy,
        listener: &mut Listener<'_>,
    ) -> bool {
        if copy.may_be_heard(other, &self.profile) {
            self.keep_what_is_heard(copy, other, listener).await;
        }
        self.heard
            .get(&copy.path)
            .is_some_and(|heard| heard.contains_key(&other.path))
    }

    async fn keep_what_is_heard(
        &mut self,
        copy: &SlotCopy,
        other: &SlotCopy,
        listener: &mut Listener<'_>,
    ) {
        if let Some(heard) = listener.hear(copy, other).await {
            self.heard
                .entry(copy.path.clone())
                .or_default()
                .insert(other.path.clone(), heard);
        }
    }

    // Tracks holding files nothing settles against.
    #[cfg(test)]
    pub fn holding_unread(profile: QualityProfile, track_ids: &[i64]) -> Self {
        Self {
            by_track: track_ids.iter().map(|id| (*id, Held::Several)).collect(),
            ..Self::none(profile)
        }
    }

    /// The same files, each held by the track that takes its stored track's
    /// place; a held track no move names holds nothing.
    #[must_use]
    pub fn moved_to(&self, moves: &[TrackMove]) -> Self {
        Self {
            by_track: moves
                .iter()
                .filter_map(|each| {
                    self.by_track
                        .get(&each.stored)
                        .map(|held| (each.listed, held.clone()))
                })
                .collect(),
            ..self.clone()
        }
    }

    /// The ids of the tracks holding a file.
    #[must_use]
    pub fn track_ids(&self) -> BTreeSet<i64> {
        self.by_track.keys().copied().collect()
    }

    /// Settle the claims of a unit's files, track by track: the strongest
    /// claims of a track are judged against its one file, or against each
    /// other when it holds none or an image a claim takes it from; a weaker claim yields.
    #[must_use]
    pub(super) fn settle(&self, claims: Vec<FileClaim<'_>>) -> BTreeMap<usize, Verdict<'_>> {
        let mut by_track = BTreeMap::<i64, Vec<FileClaim<'_>>>::new();
        for claim in claims {
            by_track.entry(claim.slot.track.id).or_default().push(claim);
        }
        by_track
            .into_iter()
            .flat_map(|(track_id, claims)| self.settle_track(track_id, claims))
            .collect()
    }

    fn settle_track(
        &self,
        track_id: i64,
        mut claims: Vec<FileClaim<'_>>,
    ) -> Vec<(usize, Verdict<'_>)> {
        claims.sort_by_key(|claim| (claim.slot.agreement, claim.file));
        let held = self.by_track.get(&track_id);
        let strongest = claims.first().map(|claim| claim.slot.agreement);
        let (rivals, weaker): (Vec<FileClaim<'_>>, Vec<FileClaim<'_>>) = claims
            .into_iter()
            .partition(|claim| Some(claim.slot.agreement) == strongest);
        let yielding = Verdict::Yields {
            held: held.is_some(),
        };
        let settled = match held {
            None => self.twins(&rivals),
            Some(Held::One(file)) => self
                .over_image(file, &rivals)
                .unwrap_or_else(|| self.against(file, &rivals)),
            Some(Held::Several) => vec![yielding; rivals.len()],
        };
        rivals
            .iter()
            .map(|claim| claim.file)
            .zip(settled)
            .chain(weaker.iter().map(|claim| (claim.file, yielding)))
            .collect()
    }

    // Copies of one track that holds no file: the winner lands only when every
    // other copy holds its content, so the folder's order never picks one version.
    fn twins(&self, rivals: &[FileClaim<'_>]) -> Vec<Verdict<'_>> {
        let copies: Vec<SlotCopy> = rivals.iter().map(|claim| claim.copy.clone()).collect();
        let winner = settle::winner_of(None, &copies, &self.profile);
        let judged = settle::judge(None, copies, &self.profile);
        let one_content = judged.iter().enumerate().all(|(index, judged)| {
            winner == Some(Winner::Candidate(index)) || judged.judgement == Judgement::Redundant
        });
        match winner {
            Some(Winner::Candidate(won)) if one_content => (0..rivals.len())
                .map(|index| {
                    if index == won {
                        Verdict::Lands
                    } else {
                        Verdict::Copy {
                            kept: Kept::File(rivals[won].file),
                        }
                    }
                })
                .collect(),
            Some(Winner::Candidate(_) | Winner::Held) | None => {
                vec![Verdict::Yields { held: false }; rivals.len()]
            }
        }
    }

    fn over_image<'held>(
        &'held self,
        image: &'held HeldFile,
        rivals: &[FileClaim<'_>],
    ) -> Option<Vec<Verdict<'held>>> {
        if !image.copy.image_of_slot {
            return None;
        }
        let settled = self.twins(rivals);
        let won = settled
            .iter()
            .position(|verdict| matches!(verdict, Verdict::Lands))?;
        claims_at_length(&rivals[won].copy).then(|| {
            settled
                .into_iter()
                .map(|verdict| match verdict {
                    Verdict::Lands => Verdict::TakesFromImage { image },
                    Verdict::Copy { .. }
                    | Verdict::Replaces { .. }
                    | Verdict::TakesFromImage { .. }
                    | Verdict::Yields { .. } => verdict,
                })
                .collect()
        })
    }

    // A copy is deleted only for a winner that ends on the track: the held
    // file, or the better copy that replaces it.
    fn against<'held>(
        &self,
        held: &'held HeldFile,
        rivals: &[FileClaim<'_>],
    ) -> Vec<Verdict<'held>> {
        let copies: Vec<SlotCopy> = rivals.iter().map(|claim| claim.copy.clone()).collect();
        let winner = settle::winner_of(Some(&held.copy), &copies, &self.profile);
        let judged = settle::judge(Some(&held.copy), copies, &self.profile);
        let kept = match winner {
            Some(Winner::Held) => Some(Kept::Held(held)),
            Some(Winner::Candidate(won)) if judged[won].judgement == Judgement::Replaces => {
                Some(Kept::File(rivals[won].file))
            }
            Some(Winner::Candidate(_)) | None => None,
        };
        judged
            .iter()
            .map(|judged| match (judged.judgement, kept) {
                (Judgement::Replaces, Some(_)) => Verdict::Replaces { held },
                (Judgement::Redundant, Some(kept)) => Verdict::Copy { kept },
                (Judgement::Replaces | Judgement::Redundant | Judgement::Distinct, _) => {
                    Verdict::Yields { held: true }
                }
            })
            .collect()
    }

    /// The judge's facts of the unit's file at `source`, of `size` bytes,
    /// claiming `track`, its own number and title naming the track as written
    /// when `title_as_written`.
    pub(super) fn copy_of(
        &self,
        source: &Path,
        tags: &MusicTags,
        size: u64,
        track: &Track,
        title_as_written: bool,
    ) -> SlotCopy {
        SlotCopy {
            heard: self.heard.get(source).cloned().unwrap_or_default(),
            ..slot_copy(
                source,
                tags,
                size,
                None,
                track,
                strict_claim(tags, track, title_as_written),
                in_home(source, self.home.as_ref(), &self.roots),
            )
        }
    }

    pub(super) fn candidates(&self, tracks: Vec<Track>) -> Vec<CandidateTrack> {
        CandidateTrack::prepare(tracks, &self.track_ids())
    }

    // `row`, a file another album records, as a file of `track`, one of this
    // album's tracks.
    pub(super) async fn recorded_copy(
        &self,
        row: &TrackFile,
        track: &Track,
        candidates: &[CandidateTrack],
    ) -> Result<HeldFile, ImportError> {
        HeldFile::read(row, track, candidates, self.home.as_ref(), &self.roots).await
    }

    // What the settle makes of `copy` claiming `track_id`: it lands on a track
    // holding no file, and against the track's one file it is deleted as a
    // copy, replaces it, or yields.
    pub(super) fn settle_one(&self, track_id: i64, copy: &HeldFile) -> AloneVerdict<'_> {
        self.verdict_of(track_id, copy.copy.clone())
    }

    fn verdict_of(&self, track_id: i64, copy: SlotCopy) -> AloneVerdict<'_> {
        let held = match self.by_track.get(&track_id) {
            None => return AloneVerdict::Lands,
            Some(Held::Several) => return AloneVerdict::Yields,
            Some(Held::One(held)) => held,
        };
        let copies = vec![copy];
        let winner = settle::winner_of(Some(&held.copy), &copies, &self.profile);
        let judged = settle::judge(Some(&held.copy), copies, &self.profile);
        match (winner, judged.first().map(|judged| judged.judgement)) {
            (Some(Winner::Held), Some(Judgement::Redundant)) => AloneVerdict::Copy { kept: held },
            (Some(Winner::Candidate(0)), Some(Judgement::Replaces)) => {
                AloneVerdict::Replaces { held }
            }
            _ => AloneVerdict::Yields,
        }
    }

    /// The one file `track_id` holds when `copy`, a file claiming the track,
    /// is a better copy of it.
    pub(super) fn replaced_by(&self, track_id: i64, copy: SlotCopy) -> Option<&HeldFile> {
        let held = self.held_file(track_id)?;
        let judged = settle::judge(Some(&held.copy), vec![copy], &self.profile);
        judged
            .first()
            .is_some_and(|judged| judged.judgement == Judgement::Replaces)
            .then_some(held)
    }

    fn held_file(&self, track_id: i64) -> Option<&HeldFile> {
        self.by_track.get(&track_id).and_then(Held::one)
    }

    /// Whether `track_id` holds a file.
    pub fn holds(&self, track_id: i64) -> bool {
        self.by_track.contains_key(&track_id)
    }

    fn holding_audio_of<'held>(
        &'held self,
        source: &Path,
    ) -> impl Iterator<Item = i64> + use<'held> {
        let heard = self.heard.get(source);
        self.by_track
            .iter()
            .filter_map(|(track_id, held)| held.one().map(|file| (*track_id, file)))
            .filter(move |(_, file)| {
                heard.is_some_and(|heard| heard.get(file.path()) == Some(&Heard::Payload))
            })
            .map(|(track_id, _)| track_id)
    }

    /// The album's title folder: the one holding most of its files.
    pub const fn home(&self) -> Option<&TitleFolder> {
        self.home.as_ref()
    }

    /// The music library's root folders.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }
}

/// A stored track and the listed track that takes its place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackMove {
    pub stored: i64,
    pub listed: i64,
}

/// A track's one recorded file, as read.
#[derive(Debug, Clone)]
pub struct HeldFile {
    row: TrackFile,
    track: Track,
    tags: MusicTags,
    title_as_written: bool,
    copy: SlotCopy,
}

impl HeldFile {
    pub const fn row(&self) -> &TrackFile {
        &self.row
    }

    pub const fn track(&self) -> &Track {
        &self.track
    }

    pub fn path(&self) -> &Path {
        Path::new(&self.row.path)
    }

    /// The track artist its tags name.
    pub fn track_artist(&self) -> Option<&str> {
        self.tags.artist.as_deref()
    }

    /// Whether its number and its title as written name its track.
    pub const fn title_as_written(&self) -> bool {
        self.title_as_written
    }

    async fn read(
        row: &TrackFile,
        track: &Track,
        candidates: &[CandidateTrack],
        home: Option<&TitleFolder>,
        roots: &[PathBuf],
    ) -> Result<Self, ImportError> {
        let path = PathBuf::from(&row.path);
        let facts = parse::read_tags_and_size(&path).await?;
        let title_as_written = title_as_written(&path, &facts.tags, track, candidates);
        let copy = slot_copy(
            &path,
            &facts.tags,
            facts.size_bytes.unwrap_or(row.size_bytes),
            row.quality,
            track,
            strict_claim(&facts.tags, track, title_as_written),
            in_home(&path, home, roots),
        );
        Ok(Self {
            row: row.clone(),
            track: track.clone(),
            tags: facts.tags,
            title_as_written,
            copy,
        })
    }
}

/// What the settle makes of one file's claim on its track.
#[derive(Debug, Clone, Copy)]
pub enum Verdict<'held> {
    /// It takes its track.
    Lands,
    /// It holds what the file the track keeps holds, as well or worse: it is
    /// deleted.
    Copy { kept: Kept<'held> },
    /// It is a better copy of `held`, the track's one recorded file, and takes
    /// its place.
    Replaces { held: &'held HeldFile },
    /// It takes its track from `image`, the track's one recorded file, a
    /// whole-album or side image, which stays on disk unrecorded.
    TakesFromImage { image: &'held HeldFile },
    /// It stays unrecorded, the track holding a file (`held`) or another file
    /// of the unit claiming it.
    Yields { held: bool },
}

impl Verdict<'_> {
    /// Whether the file's content ends on its track: it lands, replaces the
    /// recorded file, takes the track from an image, or is a copy of the file
    /// that does.
    pub const fn takes_its_track(self) -> bool {
        matches!(
            self,
            Self::Lands | Self::Copy { .. } | Self::Replaces { .. } | Self::TakesFromImage { .. }
        )
    }
}

/// What the settle makes of one file claiming a track on its own.
#[derive(Debug, Clone, Copy)]
pub enum AloneVerdict<'held> {
    /// It takes its track, which holds no file.
    Lands,
    /// It holds what `kept`, the track's one file, holds, as well or worse: it
    /// is deleted.
    Copy { kept: &'held HeldFile },
    /// It is a better copy of `held`, the track's one file, and takes its place.
    Replaces { held: &'held HeldFile },
    /// It stays unrecorded: the track holds a file of other content, or several.
    Yields,
}

/// The file a deleted copy's content stays in.
#[derive(Debug, Clone, Copy)]
pub enum Kept<'held> {
    /// The track's recorded file.
    Held(&'held HeldFile),
    /// The unit's file at this index, which takes the track.
    File(usize),
}

/// A new file and the tags it was read with.
#[derive(Debug, Clone, Copy)]
pub struct TaggedSource<'file> {
    pub source: &'file Path,
    pub tags: &'file MusicTags,
}

/// How a library-scan unit's files are also compared by fingerprint.
#[derive(Debug, Clone, Copy)]
pub struct Listening<'unit> {
    /// The program the fingerprints are taken through.
    pub program: &'unit Program,
    /// The unit's artists: a file is compared with each of their tracks
    /// whose title before any bracket is the file's.
    pub artists: &'unit [i64],
}

/// What the library holds of a library-scan unit's files no track of their
/// own album takes: for each, the track whose one file it copies or is the
/// better copy of, on any album.
pub struct LibraryCopies {
    albums: BTreeMap<i64, HeldAlbum>,
    files: Vec<LeftOver>,
}

impl LibraryCopies {
    /// Judge each of `files` against the one file of each track of the library
    /// whose recording is the file's and, with `album`, of each track of
    /// `album` whose file carries the file's audio payload; with `listening`
    /// also by fingerprint, against those files and the one file of each
    /// track of its artists whose title before any bracket is the file's.
    ///
    /// # Errors
    /// [`ImportError`] when storage or a blocking file read fails.
    pub async fn read(
        storage: &Storage,
        album: Option<&Album>,
        files: &[PathBuf],
        listening: Option<Listening<'_>>,
    ) -> Result<Self, ImportError> {
        let mut copies = Self {
            albums: BTreeMap::new(),
            files: Vec::with_capacity(files.len()),
        };
        let mut listener = listening.map(|listening| Listener::new(listening.program));
        let mut namesakes = Namesakes::default();
        for source in files {
            let facts = parse::read_tags_and_size(source).await?;
            let mut measured = BTreeSet::new();
            let mut tracks = Vec::new();
            if let Some(album) = album
                && copies
                    .measured(storage, album.id, source, &facts.tags)
                    .await?
            {
                measured.insert(album.id);
                if let Some(own) = copies.albums.get(&album.id) {
                    tracks.extend(own.held.holding_audio_of(source).map(|track_id| HeldTrack {
                        album_id: album.id,
                        track_id,
                    }));
                }
            }
            if let Some(recording) = &facts.tags.recording_mbid {
                for track in storage.tracks().by_recording(recording).await? {
                    let named = HeldTrack {
                        album_id: track.album_id,
                        track_id: track.id,
                    };
                    if tracks.contains(&named) {
                        continue;
                    }
                    if measured.contains(&track.album_id)
                        || copies
                            .measured(storage, track.album_id, source, &facts.tags)
                            .await?
                    {
                        measured.insert(track.album_id);
                        tracks.push(named);
                    }
                }
            }
            if let (Some(listening), Some(listener), Some(size)) =
                (listening, listener.as_mut(), facts.size_bytes)
            {
                let file = FileFacts {
                    path: source,
                    tags: &facts.tags,
                    size,
                };
                for named in &tracks {
                    copies.hear(&file, *named, listener).await;
                }
                for named in namesakes
                    .of(storage, listening.artists, &facts.tags)
                    .await?
                {
                    if !tracks.contains(&named)
                        && (measured.contains(&named.album_id)
                            || copies
                                .measured(storage, named.album_id, source, &facts.tags)
                                .await?)
                    {
                        measured.insert(named.album_id);
                        if copies.holds_by_sound(&file, named, listener).await {
                            tracks.push(named);
                        }
                    }
                }
            }
            let held = match (source.to_str(), facts.size_bytes) {
                (Some(_), Some(size)) => copies.judged(source, &facts.tags, size, &tracks),
                _ => None,
            };
            copies.files.push(LeftOver {
                source: source.clone(),
                tags: facts.tags,
                held,
            });
        }
        Ok(copies)
    }

    /// Whether the library holds the content of every file, as well or
    /// better, or the file is the better copy of one file it holds that no
    /// other of the files claims.
    #[must_use]
    pub fn hold_every_file(&self) -> bool {
        let mut claims = BTreeMap::<i64, (usize, bool)>::new();
        for held in self.files.iter().filter_map(|file| file.held.as_ref()) {
            let (count, replaced) = claims.entry(held.track.id).or_default();
            *count += 1;
            *replaced |= held.verdict == ElsewhereVerdict::Replaces;
        }
        !self.files.is_empty()
            && self.files.iter().all(|file| file.held.is_some())
            && claims
                .values()
                .all(|(count, replaced)| *count == 1 || !replaced)
    }

    pub(super) fn into_albums(self) -> Vec<AlbumCopies> {
        let Self { mut albums, files } = self;
        let mut settling = BTreeMap::<i64, Vec<(LeftOver, Elsewhere)>>::new();
        for mut file in files {
            if let Some(held) = file.held.take() {
                settling
                    .entry(held.track.album_id)
                    .or_default()
                    .push((file, held));
            }
        }
        settling
            .into_iter()
            .filter_map(|(album_id, files)| {
                albums
                    .remove(&album_id)
                    .map(|HeldAlbum { album, held, .. }| AlbumCopies { album, held, files })
            })
            .collect()
    }

    // False when the album is gone.
    async fn measured(
        &mut self,
        storage: &Storage,
        album_id: i64,
        source: &Path,
        file_tags: &MusicTags,
    ) -> Result<bool, ImportError> {
        let held = match self.albums.entry(album_id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let Some(album) = storage.albums().by_id(album_id).await? else {
                    return Ok(false);
                };
                let tracks = storage.tracks().by_album(album_id).await?;
                let held = HeldFiles::read(storage, &album, &tracks).await?;
                let candidates = held.candidates(tracks);
                entry.insert(HeldAlbum {
                    album,
                    candidates,
                    held,
                })
            }
        };
        held.held
            .measure(&[TaggedSource {
                source,
                tags: file_tags,
            }])
            .await?;
        Ok(true)
    }

    async fn hear(
        &mut self,
        source: &FileFacts<'_>,
        named: HeldTrack,
        listener: &mut Listener<'_>,
    ) {
        if let Some(Pair { claim, held }) = self.pair(source, named)
            && let Some(held_album) = self.albums.get_mut(&named.album_id)
        {
            held_album.held.hear(&claim, &held, listener).await;
        }
    }

    // Whether the one file of `named`, a track only the file's title names,
    // holds the file's content: measured identical or heard alike or one
    // inside the other, and then the file it copies or the one it is the
    // better copy of.
    async fn holds_by_sound(
        &mut self,
        source: &FileFacts<'_>,
        named: HeldTrack,
        listener: &mut Listener<'_>,
    ) -> bool {
        let heard = match (
            self.pair(source, named),
            self.albums.get_mut(&named.album_id),
        ) {
            (Some(Pair { claim, held }), Some(held_album)) => {
                held_album.held.hear_namesake(&claim, &held, listener).await
            }
            _ => false,
        };
        heard
            && self.pair(source, named).is_some_and(|Pair { claim, .. }| {
                self.albums.get(&named.album_id).is_some_and(|held_album| {
                    matches!(
                        held_album.held.verdict_of(named.track_id, claim),
                        AloneVerdict::Copy { .. } | AloneVerdict::Replaces { .. }
                    )
                })
            })
    }

    fn pair(&self, source: &FileFacts<'_>, named: HeldTrack) -> Option<Pair> {
        let held_album = self.albums.get(&named.album_id)?;
        let track = held_album
            .candidates
            .iter()
            .map(|candidate| &candidate.track)
            .find(|track| track.id == named.track_id)?;
        let held = held_album.held.held_file(named.track_id)?.copy.clone();
        let as_written = title_as_written(source.path, source.tags, track, &held_album.candidates);
        let claim =
            held_album
                .held
                .copy_of(source.path, source.tags, source.size, track, as_written);
        Some(Pair { claim, held })
    }

    // A file goes only when every track judged keeps its content as well or
    // better; it replaces a file only when it is judged against that one alone.
    fn judged(
        &self,
        source: &Path,
        file_tags: &MusicTags,
        size: u64,
        tracks: &[HeldTrack],
    ) -> Option<Elsewhere> {
        let mut judged = Vec::new();
        for HeldTrack { album_id, track_id } in tracks {
            let Some((held_album, track)) = self.albums.get(album_id).and_then(|held_album| {
                held_album
                    .candidates
                    .iter()
                    .map(|candidate| &candidate.track)
                    .find(|track| track.id == *track_id)
                    .map(|track| (held_album, track))
            }) else {
                continue;
            };
            let as_written = title_as_written(source, file_tags, track, &held_album.candidates);
            let copy = held_album
                .held
                .copy_of(source, file_tags, size, track, as_written);
            let verdict = match held_album.held.verdict_of(track.id, copy) {
                AloneVerdict::Lands => continue,
                AloneVerdict::Copy { kept } => Some((ElsewhereVerdict::Copy, kept)),
                AloneVerdict::Replaces { held } => Some((ElsewhereVerdict::Replaces, held)),
                AloneVerdict::Yields => None,
            };
            judged.push(verdict.map(|(verdict, held)| Elsewhere {
                track: track.clone(),
                verdict,
                as_written,
                held: held.clone(),
            }));
        }
        let all_copies = judged.iter().all(|held| {
            held.as_ref()
                .is_some_and(|held| held.verdict == ElsewhereVerdict::Copy)
        });
        if judged.len() == 1 || all_copies {
            judged.into_iter().next().flatten()
        } else {
            None
        }
    }
}

/// One file of a unit claiming a track, with the judge's facts of the file.
#[derive(Debug)]
pub(super) struct FileClaim<'claim> {
    pub file: usize,
    pub slot: &'claim SlotMatch,
    pub copy: SlotCopy,
}

pub(super) struct AlbumCopies {
    pub album: Album,
    pub held: HeldFiles,
    pub files: Vec<(LeftOver, Elsewhere)>,
}

#[derive(Debug)]
pub(super) struct LeftOver {
    pub source: PathBuf,
    pub tags: MusicTags,
    held: Option<Elsewhere>,
}

#[derive(Debug)]
pub(super) struct Elsewhere {
    pub track: Track,
    pub verdict: ElsewhereVerdict,
    pub as_written: bool,
    // The track's one file the file was judged against; the album's held
    // files are read on, so the verdict keeps its own copy of it.
    pub held: HeldFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ElsewhereVerdict {
    Copy,
    Replaces,
}

#[derive(Debug, Clone)]
enum Held {
    One(Box<HeldFile>),
    // Nothing settles against a track holding several files.
    Several,
}

impl Held {
    fn one(&self) -> Option<&HeldFile> {
        match self {
            Self::One(file) => Some(file),
            Self::Several => None,
        }
    }
}

struct HeldAlbum {
    album: Album,
    candidates: Vec<CandidateTrack>,
    held: HeldFiles,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HeldTrack {
    album_id: i64,
    track_id: i64,
}

struct FileFacts<'file> {
    path: &'file Path,
    tags: &'file MusicTags,
    size: u64,
}

struct Pair {
    claim: SlotCopy,
    held: SlotCopy,
}

// The tracks of a unit's artists, read once, found by their titles before any
// bracket.
#[derive(Default)]
struct Namesakes {
    tracks: Option<Vec<Track>>,
}

impl Namesakes {
    async fn of(
        &mut self,
        storage: &Storage,
        artists: &[i64],
        file_tags: &MusicTags,
    ) -> Result<Vec<HeldTrack>, ImportError> {
        let Some(title) = file_tags
            .title
            .as_deref()
            .map(base_title)
            .filter(|title| !title.is_empty())
        else {
            return Ok(Vec::new());
        };
        if self.tracks.is_none() {
            let mut tracks = Vec::new();
            for artist_id in artists {
                for album in storage.albums().by_artist(*artist_id).await? {
                    tracks.extend(storage.tracks().by_album(album.id).await?);
                }
            }
            self.tracks = Some(tracks);
        }
        Ok(self
            .tracks
            .iter()
            .flatten()
            .filter(|track| base_title(&track.title) == title)
            .map(|track| HeldTrack {
                album_id: track.album_id,
                track_id: track.id,
            })
            .collect())
    }
}

pub(super) fn title_as_written(
    source: &Path,
    tags: &MusicTags,
    track: &Track,
    candidates: &[CandidateTrack],
) -> bool {
    let placement = FilePlacement::read(source, &landing::file_stem_lossy(source));
    let slot = matching::placed(candidates, &placement, tags);
    slot.disc == track.disc_number
        && slot.track == Some(track.track_number)
        && tags
            .title
            .as_deref()
            .and_then(|title| FileTitle::new(title, slot.track))
            .is_some_and(|title| {
                title.decorations_to_agree(&SlotTitle::new(&track.title)) == Some(AS_WRITTEN)
            })
}

fn base_title(title: &str) -> String {
    cider_core::normalize(title.split(OPENING_BRACKETS).next().unwrap_or_default())
}

// A claim is strict when the file's recording id is the track's, or its own
// number and its title as written name the track.
fn strict_claim(tags: &MusicTags, track: &Track, title_as_written: bool) -> Claim {
    let recording = tags
        .recording_mbid
        .as_ref()
        .is_some_and(|recording| track.mb_id.as_ref() == Some(recording));
    if recording {
        Claim::RecordingId
    } else if title_as_written {
        Claim::NumberAndTitle
    } else {
        Claim::Loose
    }
}

fn is_image(length: Option<Duration>, track: &Track) -> bool {
    length
        .zip(matching::length_of(track))
        .is_some_and(|(held, stored)| {
            stored.saturating_mul(IMAGE_LENGTH_FACTOR) < held
                && stored.saturating_add(IMAGE_MIN_EXCESS) <= held
        })
}

fn claims_at_length(copy: &SlotCopy) -> bool {
    copy.claim.is_strict() && copy.at_slot_length
}

fn slot_copy(
    path: &Path,
    tags: &MusicTags,
    size: u64,
    recorded: Option<QualityTier>,
    track: &Track,
    claim: Claim,
    in_title_folder: bool,
) -> SlotCopy {
    SlotCopy {
        path: path.to_path_buf(),
        tier: settle::effective_tier(recorded.or(tags.quality), path),
        length: tags.duration,
        audio: tags.audio,
        claim,
        recording: tags.recording_mbid.clone(),
        in_title_folder,
        size,
        at_slot_length: matching::length_matches(tags.duration, track) == Some(true),
        image_of_slot: is_image(tags.duration, track),
        heard: BTreeMap::new(),
    }
}

fn in_home(path: &Path, home: Option<&TitleFolder>, roots: &[PathBuf]) -> bool {
    home.is_some_and(|home| TitleFolder::of(MediaType::Music, path, roots).as_ref() == Some(home))
}

pub(super) async fn album_profile(
    storage: &Storage,
    album: &Album,
) -> Result<QualityProfile, ImportError> {
    let artist = reference::album_artist(storage, album).await?;
    reference::quality_profile(storage, artist.quality_profile_id).await
}

/// The title folder holding most of the recorded files of album `album_id`;
/// `None` while it holds no file under a music root.
///
/// # Errors
/// [`ImportError`] when storage fails.
pub async fn album_folder(
    storage: &Storage,
    album_id: i64,
) -> Result<Option<TitleFolder>, ImportError> {
    let tracks = storage.tracks().by_album(album_id).await?;
    let AlbumFiles { rows, roots } = AlbumFiles::read(storage, &tracks).await?;
    Ok(album_home(&rows, &roots))
}

struct AlbumFiles<'tracks> {
    rows: Vec<(&'tracks Track, Vec<TrackFile>)>,
    roots: Vec<PathBuf>,
}

impl<'tracks> AlbumFiles<'tracks> {
    async fn read(storage: &Storage, tracks: &'tracks [Track]) -> Result<Self, ImportError> {
        let roots = storage.root_folders().paths_for(MediaType::Music).await?;
        let mut rows = Vec::with_capacity(tracks.len());
        for track in tracks {
            rows.push((track, storage.track_files().by_track(track.id).await?));
        }
        Ok(Self { rows, roots })
    }
}

fn album_home(rows: &[(&Track, Vec<TrackFile>)], roots: &[PathBuf]) -> Option<TitleFolder> {
    let mut kept: Vec<&TrackFile> = rows.iter().flat_map(|(_, files)| files).collect();
    kept.sort_by_key(|file| (file.imported_at, file.id));
    let paths: Vec<&str> = kept.iter().map(|file| file.path.as_str()).collect();
    place::home_of(MediaType::Music, &paths, roots)
}

#[cfg(test)]
mod test {
    use std::time::Duration;

    use cider_core::Track;

    use super::is_image;

    fn stored(ms: i64) -> Track {
        Track {
            id: 7,
            album_id: 1,
            mb_id: None,
            disc_number: 1,
            track_number: 5,
            title: "Circles".to_owned(),
            duration_ms: Some(ms),
        }
    }

    #[test]
    fn an_image_runs_past_twice_its_tracks_length_and_a_minute_more() {
        let image = |ms: u64| is_image(Some(Duration::from_millis(ms)), &stored(100_000));
        assert!(!image(200_000), "exactly twice the track's length");
        assert!(image(200_001), "past twice the track's length");
        let short = |ms: u64| is_image(Some(Duration::from_millis(ms)), &stored(30_000));
        assert!(!short(89_999), "past twice, but under a minute longer");
        assert!(short(90_000), "past twice and a minute longer");
        assert!(
            !is_image(None, &stored(100_000)),
            "a file of unknown length"
        );
        assert!(
            !is_image(
                Some(Duration::from_mins(10)),
                &Track {
                    duration_ms: None,
                    ..stored(0)
                }
            ),
            "a track of unknown length"
        );
    }
}
