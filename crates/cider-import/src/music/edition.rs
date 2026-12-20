//! Which edition of an album holds a library-scan unit's files: the unit's
//! tags, read once, and a dry run of the adopt's own matching against an
//! edition's tracklist.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use cider_core::{EditionSummary, MbId, Track, TrackMetadata};

use super::duplicates::{self, FileClaim, HeldFiles, TaggedSource};
use super::parse::{self, FilePlacement, MusicTags};
use super::{AlbumIdentity, CandidateTrack, FileSite, SlotMatch};
use crate::error::ImportError;
use crate::landing;
use crate::settle::fingerprint::{Listener, Program};

/// The audio files of a library-scan unit to place, with their tags, and those
/// whose stream does not read.
#[derive(Debug)]
pub struct UnitFiles {
    files: Vec<UnitFile>,
    unreadable: Vec<PathBuf>,
}

impl UnitFiles {
    /// Read the tags of `files`; a file whose stream does not read is kept
    /// apart, never a file to place.
    ///
    /// # Errors
    /// [`ImportError`] when a blocking tag read did not complete.
    pub async fn read(files: &[PathBuf]) -> Result<Self, ImportError> {
        let mut read = Vec::with_capacity(files.len());
        for source in files {
            let facts = parse::read_tags_and_size(source).await?;
            read.push(UnitFile {
                tags: facts.tags,
                size: facts.size_bytes,
                source: source.clone(),
            });
        }
        Ok(Self::of(read))
    }

    /// How many files there are to place.
    #[must_use]
    pub fn count(&self) -> usize {
        self.files.len()
    }

    /// The files to place.
    #[must_use]
    pub fn readable(&self) -> Vec<PathBuf> {
        self.files.iter().map(|file| file.source.clone()).collect()
    }

    /// The files whose stream does not read.
    #[must_use]
    pub fn unreadable(&self) -> &[PathBuf] {
        &self.unreadable
    }

    /// The release the most files are tagged with, the lowest id on a tie;
    /// `None` when no file names one.
    #[must_use]
    pub fn tagged_release(&self) -> Option<&MbId> {
        let tally = self
            .files
            .iter()
            .filter_map(|file| file.tags.release_mbid.as_ref())
            .fold(
                BTreeMap::<&str, (&MbId, usize)>::new(),
                |mut tally, release| {
                    tally.entry(release.as_str()).or_insert((release, 0)).1 += 1;
                    tally
                },
            );
        tally
            .into_values()
            .rev()
            .max_by_key(|&(_release, count)| count)
            .map(|(release, _count)| release)
    }

    /// Whether `edition` has a slot at every file's disc and track.
    #[must_use]
    pub fn fit_on(&self, edition: &EditionSummary) -> bool {
        self.files.iter().all(|file| {
            let slot = FilePlacement::read(&file.source, &landing::file_stem_lossy(&file.source))
                .slot(&file.tags, |disc, track| edition.has_slot(disc, track));
            slot.track
                .is_none_or(|track| edition.has_slot(slot.disc, track))
        })
    }

    /// How many files the adopt would settle onto `album` were its tracklist
    /// `tracks`, which hold the files of `held` by their listed position (each
    /// listed track's id is its 1-based place in `tracks`' first listing per slot).
    #[must_use]
    pub fn landing_on(
        &self,
        album: AlbumIdentity<'_>,
        tracks: &[TrackMetadata],
        held: &HeldFiles,
    ) -> usize {
        self.landing_among(album, tracklist(tracks), held)
    }

    /// How many files the adopt would settle onto `album`, whose stored tracks
    /// are `tracks`, holding the files of `held`: each file that lands on a track,
    /// replaces its file, takes it from a held image or is a copy of the file
    /// that ends on it.
    #[must_use]
    pub fn landing_among(
        &self,
        album: AlbumIdentity<'_>,
        tracks: Vec<Track>,
        held: &HeldFiles,
    ) -> usize {
        self.taken_among(album, tracks, held).len()
    }

    /// The files the adopt would leave off `album`, whose stored tracks are
    /// `tracks`, holding the files of `held`: each one no track takes.
    #[must_use]
    pub fn left_out_among(
        &self,
        album: AlbumIdentity<'_>,
        tracks: Vec<Track>,
        held: &HeldFiles,
    ) -> Vec<PathBuf> {
        let taken = self.taken_among(album, tracks, held);
        self.files
            .iter()
            .enumerate()
            .filter(|(index, _)| !taken.contains(index))
            .map(|(_, file)| file.source.clone())
            .collect()
    }

    /// Measure which files of `held` each of the unit's files carries the
    /// audio payload of.
    ///
    /// # Errors
    /// [`ImportError`] when a blocking comparison did not complete.
    pub async fn measure(&self, held: &mut HeldFiles) -> Result<(), ImportError> {
        let files: Vec<TaggedSource<'_>> = self
            .files
            .iter()
            .map(|file| TaggedSource {
                source: &file.source,
                tags: &file.tags,
            })
            .collect();
        held.measure(&files).await
    }

    /// Measure, by fingerprint through `program`, how each file the adopt
    /// would claim onto `album`, whose stored tracks are `tracks`, sounds
    /// against its track's one file in `held` and the other files claiming
    /// that track, for each pair the other facts leave undecided.
    pub async fn listen(
        &self,
        album: AlbumIdentity<'_>,
        tracks: Vec<Track>,
        held: &mut HeldFiles,
        program: &Program,
    ) {
        let candidates = CandidateTrack::prepare(tracks, &held.track_ids());
        let slots = self.slots(album, &candidates);
        let mut claims = Self::claims(&slots, &candidates, held);
        held.listen(&mut claims, &mut Listener::new(program)).await;
    }

    fn of(read: Vec<UnitFile>) -> Self {
        let (unreadable, files): (Vec<UnitFile>, Vec<UnitFile>) = read
            .into_iter()
            .partition(|file| parse::unreadable(&file.source, &file.tags));
        Self {
            files,
            unreadable: unreadable.into_iter().map(|file| file.source).collect(),
        }
    }

    fn taken_among(
        &self,
        album: AlbumIdentity<'_>,
        tracks: Vec<Track>,
        held: &HeldFiles,
    ) -> BTreeSet<usize> {
        let candidates = CandidateTrack::prepare(tracks, &held.track_ids());
        let slots = self.slots(album, &candidates);
        held.settle(Self::claims(&slots, &candidates, held))
            .into_iter()
            .filter(|(_, verdict)| verdict.takes_its_track())
            .map(|(index, _)| index)
            .collect()
    }

    fn slots(&self, album: AlbumIdentity<'_>, candidates: &[CandidateTrack]) -> Vec<Slotted<'_>> {
        self.files
            .iter()
            .enumerate()
            .filter(|(_, file)| file.source.to_str().is_some())
            .filter_map(|(index, file)| {
                super::match_rescan_track(
                    &file.source,
                    &file.tags,
                    album,
                    FileSite::AdoptedUnit,
                    candidates,
                )
                .into_slot()
                .map(|slot| Slotted { index, file, slot })
            })
            .collect()
    }

    fn claims<'slot>(
        slots: &'slot [Slotted<'_>],
        candidates: &[CandidateTrack],
        held: &HeldFiles,
    ) -> Vec<FileClaim<'slot>> {
        slots
            .iter()
            .filter_map(|Slotted { index, file, slot }| {
                file.size.map(|size| FileClaim {
                    file: *index,
                    slot,
                    copy: held.copy_of(
                        &file.source,
                        &file.tags,
                        size,
                        &slot.track,
                        duplicates::title_as_written(
                            &file.source,
                            &file.tags,
                            &slot.track,
                            candidates,
                        ),
                    ),
                })
            })
            .collect()
    }
}

#[derive(Debug)]
struct UnitFile {
    source: PathBuf,
    tags: MusicTags,
    // `None` when it does not stat; such a file is never judged a copy.
    size: Option<u64>,
}

struct Slotted<'file> {
    index: usize,
    file: &'file UnitFile,
    slot: SlotMatch,
}

// The tracks the adopt would match against once `tracks` is stored; never
// stored themselves, so their ids only tell them apart.
fn tracklist(tracks: &[TrackMetadata]) -> Vec<Track> {
    (1..)
        .zip(TrackMetadata::first_per_slot(tracks))
        .map(|(id, track)| Track {
            id,
            album_id: 0,
            mb_id: track.mb_id.clone(),
            disc_number: track.disc_number,
            track_number: track.track_number,
            title: track.title.clone(),
            duration_ms: track.duration_ms,
        })
        .collect()
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use jiff::Timestamp;
    use std::collections::BTreeSet;
    use std::path::PathBuf;
    use std::time::Duration;

    use cider_core::{
        Album, Artist, EditionSummary, MbId, MediaType, ProfileLanguage, QualityProfile,
        QualityTier, ReleaseType, Track, TrackMetadata,
    };

    use super::{HeldFiles, UnitFile, UnitFiles};
    use crate::music::AlbumIdentity;
    use crate::music::parse::MusicTags;

    const MUSHROOM_JAZZ_RG: &str = "9fd99ada-766e-3b8d-8b39-68748ed5acd6";
    const MUSHROOM_JAZZ_REISSUE: &str = "fa87e3c9-fb29-4eeb-a0e9-e680ce9e176f";
    const HOME_COLLECTOR: &str = "24036e7c-ef22-40db-a688-d30f2b9f4b44";
    const OLDER_DELUXE: &str = "9fac9bdc-c2c6-4b69-8268-f3dd3af51408";
    const MUSHROOM_JAZZ_TAGS: [(&str, u64, &str); 12] = [
        (
            "Bosha Nova",
            309_373,
            "110320bf-2590-467a-9f2b-7c069079df3b",
        ),
        (
            "Remember Me",
            253_827,
            "f2602347-7986-4251-9c9d-378e63c4ad1a",
        ),
        ("Get This", 351_733, "629eb46f-082e-4778-bfcb-514d72e5f325"),
        (
            "Pick Me Up",
            271_787,
            "46280d8f-236d-4741-ae3e-41a2be985d22",
        ),
        (
            "Gibby Music",
            486_253,
            "a905fb80-d052-4df5-a467-2918c7eb4f1b",
        ),
        (
            "Midnight Calling",
            315_800,
            "1d4c6025-a75e-43ba-82bc-630724e49d9a",
        ),
        (
            "Midnight Calling (Fly Amanita mix)",
            210_147,
            "37386c8e-5af5-4acb-a738-61e474274dd4",
        ),
        (
            "If We Lose Our Way",
            451_480,
            "344885dc-a58f-449a-9a3d-f184b29ac347",
        ),
        ("In Hale", 577_720, "a23cbbe8-1cff-456c-a605-935f3bc98a5b"),
        (
            "Warm Chill",
            393_827,
            "21f2fc5b-9b99-4c8b-b23d-e1e7e2b69253",
        ),
        (
            "Music Use It",
            346_387,
            "b038fd31-c4f1-4ed2-bcad-57f44e34652c",
        ),
        ("Longevity", 310_253, "f0c01d59-4ee6-4dbb-8b47-654eb15b13b1"),
    ];

    #[test]
    fn a_reissue_unit_lands_only_on_the_reissue() {
        let unit = mushroom_jazz_unit();
        let album = album("Mushroom Jazz", Some(MUSHROOM_JAZZ_RG));
        assert_eq!(
            (0, 12),
            (
                unit.landing_on(
                    AlbumIdentity::of(&album, &artist("Mark Farina")),
                    &edition("mushroom_jazz_2e6203fe"),
                    &none(),
                ),
                unit.landing_on(
                    AlbumIdentity::of(&album, &artist("Mark Farina")),
                    &edition("mushroom_jazz_fa87e3c9"),
                    &none(),
                ),
            ),
            "the 12 files of the 1996 re-release land on none of the original 11 tracks and on \
             every track of the re-release",
        );
    }

    #[test]
    fn a_bonus_disc_file_lands_only_on_the_edition_with_that_disc() {
        let unit = one_file(
            "Electro Deluxe - Devil (20Syl Remix) [Bonus Track].mp3",
            MusicTags {
                disc: Some(2),
                track: Some(2),
                title: Some("Devil (20Syl Remix) [Bonus Track]".to_owned()),
                album_title: Some("Home".to_owned()),
                album_artist: Some("20syl".to_owned()),
                release_mbid: Some(mbid(HOME_COLLECTOR)),
                duration: Some(Duration::from_millis(236_669)),
                ..MusicTags::default()
            },
        );
        let album = album("Home", None);
        assert_eq!(
            (0, 1),
            (
                unit.landing_on(
                    AlbumIdentity::of(&album, &artist("Electro Deluxe")),
                    &edition("home_0f34c5c5"),
                    &none(),
                ),
                unit.landing_on(
                    AlbumIdentity::of(&album, &artist("Electro Deluxe")),
                    &edition("home_24036e7c"),
                    &none(),
                ),
            ),
            "the disc-2 remix has no slot on the 12-track edition and lands at 2-2 of the \
             Edition Collector",
        );
    }

    #[test]
    fn an_untagged_remix_lands_by_its_title_on_the_edition_listing_it() {
        let unit = liquid_spirit_remix(None);
        let album = album("Liquid Spirit", None);
        assert_eq!(
            (0, 1),
            (
                unit.landing_on(
                    AlbumIdentity::of(&album, &artist("Gregory Porter")),
                    &edition("liquid_spirit_149f85bd"),
                    &none(),
                ),
                unit.landing_on(
                    AlbumIdentity::of(&album, &artist("Gregory Porter")),
                    &edition("liquid_spirit_e32c3790"),
                    &none(),
                ),
            ),
            "track 18 of the 19-track edition is another remix; the 23-track edition lists the \
             20syl remix at 23, which its title and length reach",
        );
    }

    #[test]
    fn a_deluxe_second_disc_file_lands_on_the_deluxe_edition() {
        let unit = one_file(
            "Yael Naim - Walk Walk (20syl Remix).mp3",
            MusicTags {
                disc: Some(2),
                track: Some(3),
                title: Some("Walk Walk (20syl Remix)".to_owned()),
                album_title: Some("Older".to_owned()),
                album_artist: Some("Yael Naim".to_owned()),
                release_mbid: Some(mbid(OLDER_DELUXE)),
                duration: Some(Duration::from_millis(176_901)),
                ..MusicTags::default()
            },
        );
        let album = album("Older", None);
        assert_eq!(
            (0, 1),
            (
                unit.landing_on(
                    AlbumIdentity::of(&album, &artist("Yael Naïm")),
                    &edition("older_2132c646"),
                    &none(),
                ),
                unit.landing_on(
                    AlbumIdentity::of(&album, &artist("Yael Naïm")),
                    &edition("older_9fac9bdc"),
                    &none(),
                ),
            ),
            "the remix lands at 2-3 of the Deluxe Edition and nowhere on the 11-track one",
        );
    }

    #[test]
    fn the_tagged_release_is_the_one_most_files_name() {
        let mut mixed = mushroom_jazz_unit();
        mixed.files[0].tags.release_mbid = Some(mbid(HOME_COLLECTOR));
        assert_eq!(
            (
                Some(mbid(MUSHROOM_JAZZ_REISSUE)),
                None,
                Some(mbid(MUSHROOM_JAZZ_REISSUE)),
            ),
            (
                mushroom_jazz_unit().tagged_release().cloned(),
                liquid_spirit_remix(None).tagged_release().cloned(),
                mixed.tagged_release().cloned(),
            ),
            "every file names the re-release; an untagged file names none; eleven files outvote one",
        );
    }

    #[test]
    fn a_unit_fits_an_edition_whose_discs_hold_every_files_slot() {
        let bonus_disc = one_file(
            "02-02 Devil.mp3",
            MusicTags {
                disc: Some(2),
                track: Some(2),
                ..MusicTags::default()
            },
        );
        let summary = |media: &[u32]| EditionSummary {
            id: mbid(HOME_COLLECTOR),
            media_track_counts: media.to_vec(),
        };
        assert_eq!(
            (false, false, true, false, true),
            (
                bonus_disc.fit_on(&summary(&[12])),
                bonus_disc.fit_on(&summary(&[12, 1])),
                bonus_disc.fit_on(&summary(&[12, 6])),
                liquid_spirit_remix(None).fit_on(&summary(&[14])),
                liquid_spirit_remix(None).fit_on(&summary(&[23])),
            ),
            "a disc-2 track-2 file needs a second disc of two tracks or more; track 18 needs a \
             first disc of 18",
        );
    }

    fn mushroom_jazz_unit() -> UnitFiles {
        UnitFiles::of(
            (1..)
                .zip(MUSHROOM_JAZZ_TAGS)
                .map(|(number, (title, length, recording))| UnitFile {
                    source: PathBuf::from(format!(
                        "/music/Mark Farina/Mushroom Jazz (1996)/Mark Farina - Mushroom Jazz - \
                         {number:02} - {title}.m4a"
                    )),
                    tags: MusicTags {
                        disc: Some(1),
                        track: Some(number),
                        title: Some(title.to_owned()),
                        album_title: Some("Mushroom Jazz".to_owned()),
                        album_artist: Some("Mark Farina".to_owned()),
                        album_release_group_mbid: Some(mbid(MUSHROOM_JAZZ_RG)),
                        release_mbid: Some(mbid(MUSHROOM_JAZZ_REISSUE)),
                        recording_mbid: Some(mbid(recording)),
                        duration: Some(Duration::from_millis(length)),
                        quality: Some(QualityTier::Flac),
                        ..MusicTags::default()
                    },
                    size: Some(0),
                })
                .collect(),
        )
    }

    fn liquid_spirit_remix(release: Option<&str>) -> UnitFiles {
        one_file(
            "Gregory Porter - Liquid Spirit (20syl Remix).mp3",
            MusicTags {
                disc: Some(1),
                track: Some(18),
                title: Some("Liquid Spirit (20syl Remix)".to_owned()),
                album_title: Some("Liquid Spirit".to_owned()),
                album_artist: Some("Gregory Porter".to_owned()),
                release_mbid: release.map(mbid),
                duration: Some(Duration::from_millis(207_830)),
                ..MusicTags::default()
            },
        )
    }

    fn one_file(name: &str, tags: MusicTags) -> UnitFiles {
        UnitFiles::of(vec![UnitFile {
            source: PathBuf::from("/music/Artist/Album").join(name),
            tags: MusicTags {
                quality: Some(QualityTier::Flac),
                ..tags
            },
            size: Some(0),
        }])
    }

    // A release lookup fixture's tracks, read the way the MusicBrainz provider
    // reads them.
    fn edition(name: &str) -> Vec<TrackMetadata> {
        let path = format!(
            "{}/../cider-metadata/tests/fixtures/musicbrainz/release_{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(&path).expect("the release fixture reads");
        let release: serde_json::Value =
            serde_json::from_str(&text).expect("the release fixture parses");
        release["media"]
            .as_array()
            .expect("the release lists its media")
            .iter()
            .flat_map(|medium| {
                let disc = u16::try_from(medium["position"].as_u64().expect("a disc position"))
                    .expect("the disc fits");
                medium["tracks"]
                    .as_array()
                    .expect("the medium lists its tracks")
                    .iter()
                    .map(move |track| TrackMetadata {
                        mb_id: track["recording"]["id"].as_str().map(mbid),
                        disc_number: disc,
                        track_number: track["number"]
                            .as_str()
                            .and_then(|number| number.parse().ok())
                            .expect("a numeric track number"),
                        title: track["title"].as_str().expect("a title").to_owned(),
                        artist_credit: String::new(),
                        duration_ms: track["length"].as_i64(),
                    })
            })
            .collect()
    }

    fn album(title: &str, release_group: Option<&str>) -> Album {
        Album {
            id: 1,
            artist_id: 1,
            mb_id: release_group.map(mbid),
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: false,
            cover_art_url: None,
        }
    }

    fn artist(name: &str) -> Artist {
        Artist {
            id: 1,
            mb_id: None,
            name: name.to_owned(),
            sort_name: name.to_owned(),
            country: None,
            genres: Vec::new(),
            monitored: false,
            metadata_profile_id: 1,
            quality_profile_id: 1,
            root_folder_id: 1,
            path: None,
            added_at: Timestamp::from_second(1).expect("a timestamp"),
            last_search_at: None,
            image_url: None,
            bio: None,
            bio_source_url: None,
        }
    }

    fn mbid(raw: &str) -> MbId {
        MbId::try_from(raw).expect("a valid mbid")
    }

    fn numbered(track: u16, title: Option<&str>) -> UnitFile {
        UnitFile {
            source: PathBuf::from(format!("/music/Artist/Album/{track:02}.flac")),
            tags: MusicTags {
                track: Some(track),
                title: title.map(str::to_owned),
                quality: Some(QualityTier::Flac),
                ..MusicTags::default()
            },
            size: Some(0),
        }
    }

    fn profile() -> QualityProfile {
        QualityProfile {
            name: "Lossless".to_owned(),
            media_type: MediaType::Music,
            allowed: BTreeSet::from([QualityTier::Flac]),
            preferred_order: vec![QualityTier::Flac],
            upgrade_allowed: false,
            cutoff: QualityTier::Flac,
            language: ProfileLanguage::Any,
        }
    }

    fn none() -> HeldFiles {
        HeldFiles::none(profile())
    }

    fn stored_track(id: i64, track_number: u16, title: &str) -> Track {
        Track {
            id,
            album_id: 1,
            mb_id: None,
            disc_number: 1,
            track_number,
            title: title.to_owned(),
            duration_ms: None,
        }
    }

    #[test]
    fn a_track_already_holding_a_file_takes_none_of_the_unit() {
        let unit = UnitFiles::of(vec![numbered(1, Some("Intro")), numbered(2, Some("Track"))]);
        let album = album("Album", None);
        let tracks = || vec![stored_track(1, 1, "Intro"), stored_track(2, 2, "Track")];
        let landing = |held: &[i64]| {
            unit.landing_among(
                AlbumIdentity::of(&album, &artist("Artist")),
                tracks(),
                &HeldFiles::holding_unread(profile(), held),
            )
        };
        assert_eq!(
            (2, 1),
            (landing(&[]), landing(&[1])),
            "both files land on empty tracks, and the one whose track holds a file does not",
        );
    }

    #[test]
    fn a_file_whose_audio_does_not_read_is_no_file_to_place() {
        let partial = PathBuf::from("/music/Artist/Album/03 - Three.m4a");
        let unit = UnitFiles::of(vec![
            numbered(1, Some("One")),
            numbered(2, Some("Two")),
            UnitFile {
                source: partial,
                tags: MusicTags::default(),
                size: Some(413_542),
            },
        ]);
        let (album, artist) = (album("Album", None), artist("Artist"));
        let identity = AlbumIdentity::of(&album, &artist);
        let tracks = || {
            vec![
                stored_track(1, 1, "One"),
                stored_track(2, 2, "Two"),
                stored_track(3, 3, "Three"),
            ]
        };
        assert_eq!(
            (2, 2, Vec::<PathBuf>::new()),
            (
                unit.count(),
                unit.landing_among(identity, tracks(), &none()),
                unit.left_out_among(identity, tracks(), &none()),
            ),
            "the file lofty cannot read is neither counted, nor placed by its name, nor left out",
        );
    }

    #[tokio::test]
    async fn only_a_file_of_a_format_the_reader_opens_whose_stream_fails_is_unreadable() {
        let dir = tempfile::TempDir::new().expect("a folder");
        let flac = dir.path().join("01 - One.flac");
        crate::audio_fixtures::write_flac_blocking(&flac, "Album");
        let alac = dir.path().join("02 - Two.alac");
        std::fs::write(&alac, b"no header the reader probes").expect("write the alac");
        let partial = dir.path().join("03 - Three.m4a");
        std::fs::write(&partial, b"\0\0\0\x10ftypM4A \0\0\0\0").expect("write the partial");

        let unit = UnitFiles::read(&[flac, alac, partial.clone()])
            .await
            .expect("the unit reads");

        assert_eq!(
            (2, vec![partial]),
            (unit.count(), unit.unreadable().to_vec()),
            "an '.alac' file the reader cannot probe by its extension stays a file to place; \
             only the cut-off '.m4a' is unreadable",
        );
    }

    const BUMPS_TAPE_RG: &str = "6d660404-a348-4b09-967d-2d3ff65db743";
    // Release d1c6f9ee's tracklist.
    const BUMPS_TAPE: [(&str, i64, &str); 26] = [
        ("Samba", 97_659, "6bc7b9b0-5bd3-445e-86ff-b8e725c11e20"),
        (
            "Doorahrahrah",
            76_170,
            "47c3ec47-f5f3-4a3d-aa3a-7ea11f397aa8",
        ),
        (
            "Norman Bates",
            103_553,
            "579e6ee6-9551-4163-a85d-a2a985a91706",
        ),
        (
            "Save My Soul",
            108_293,
            "8e19f773-7c3e-407c-a8f0-84b0a71b1979",
        ),
        (
            "Ya Don't Stop",
            132_010,
            "1b4ff360-572b-4b5c-b143-aed16bfde628",
        ),
        (
            "Wind Chimes",
            78_048,
            "202f5cec-b6fc-4497-a510-8917e802c26b",
        ),
        (
            "All Things",
            114_397,
            "a630a6a9-0f74-4447-bfb3-712bbc84443a",
        ),
        ("Moonshish", 35_984, "12b3b9ed-81f4-4abb-8be0-9a23ad89d2fc"),
        ("Calimba", 93_957, "781bd5a6-4379-42fc-b177-9efab4602e9d"),
        ("Crystals", 46_289, "b4aa1651-42e2-4fd1-a878-e57f7765da24"),
        ("FshStcks", 99_887, "866dba1d-8f13-421f-86ac-bda3d374df41"),
        (
            "Morning Mist",
            130_854,
            "83919521-1edf-4035-bd38-422225a971b6",
        ),
        ("Dirt", 72_305, "e16bb0f7-1530-40e4-99f6-9239991808b4"),
        ("Pineappls", 109_148, "0de30d71-ece9-433c-9a4a-31060d20bd08"),
        ("Claire", 94_146, "f99a8971-81c6-4fff-ad14-0243029126b8"),
        ("SlankyWun", 120_654, "ac5fb74c-82a9-4d34-a4bd-de40bb343d2d"),
        ("Yeee", 71_755, "0f0613fa-5515-4905-b109-dccf27be5df3"),
        (
            "Guitar chop suey",
            143_980,
            "b6d4c04a-7009-4d5e-9863-dad0a7144039",
        ),
        (
            "KamelBloos",
            185_761,
            "f7f3ac21-94a2-4c09-a340-2bccbd5259ef",
        ),
        (
            "Vibraphone Home",
            171_562,
            "f2951ae6-d7bc-458a-b2a8-133d7fdf96b2",
        ),
        ("SpaceShxt", 89_885, "ed368881-191d-46ba-bd3a-c91eeb64029f"),
        (
            "What's Goin' On",
            141_010,
            "b874f0b2-e10b-4b4e-be76-3db17e72c1a3",
        ),
        ("Virgo", 144_945, "7342abae-10ff-4542-90e0-23a0741ca1e0"),
        ("WrdIsBnd", 97_239, "752dfbb7-aa5e-4050-8232-0398979639be"),
        (
            "Good Witch Brew",
            41_759,
            "97f4816d-87f1-4b08-a4e1-0145ef73fd04",
        ),
        (
            "Evil Witch Brew",
            116_769,
            "485797f2-5f4c-40cd-a65a-9f4a7eb34ba6",
        ),
    ];

    fn bumps_tape_unit(titles: &[(u16, &str)]) -> UnitFiles {
        UnitFiles::of(
            titles
                .iter()
                .map(|(number, title)| UnitFile {
                    source: PathBuf::from(format!(
                        "/music/The Deli/Bumps Tape (2016)/{number:02} - {title}.wav"
                    )),
                    tags: MusicTags {
                        quality: Some(QualityTier::Flac),
                        ..MusicTags::default()
                    },
                    size: Some(25_982_714),
                })
                .collect(),
        )
    }

    #[test]
    fn untagged_files_land_on_a_listed_edition_by_the_titles_their_names_give() {
        let edition: Vec<TrackMetadata> = (1..)
            .zip(BUMPS_TAPE)
            .map(|(number, (title, length, recording))| TrackMetadata {
                mb_id: Some(mbid(recording)),
                disc_number: 1,
                track_number: number,
                title: title.to_owned(),
                artist_credit: "The Deli".to_owned(),
                duration_ms: Some(length),
            })
            .collect();
        let every_file: Vec<(u16, &str)> = (1..)
            .zip(BUMPS_TAPE)
            .map(|(number, (title, _, _))| (number, title))
            .collect();
        let release_group = mbid(BUMPS_TAPE_RG);
        let landing = |unit: UnitFiles| {
            unit.landing_on(
                AlbumIdentity::listed(&release_group, "Bumps Tape", Some("The Deli")),
                &edition,
                &none(),
            )
        };
        assert_eq!(
            (26, 0),
            (
                landing(bumps_tape_unit(&every_file)),
                landing(bumps_tape_unit(&[(2, "Samba")])),
            ),
            "each untagged file lands at the number its name gives, its name's title agreeing \
             with that track; a name giving another track's title lands nothing",
        );
    }

    #[test]
    fn a_listed_album_names_an_untitled_file_by_its_release_group() {
        let tagged = |release_group: &str| {
            UnitFiles::of(vec![UnitFile {
                tags: MusicTags {
                    album_release_group_mbid: Some(mbid(release_group)),
                    ..numbered(1, None).tags
                },
                ..numbered(1, None)
            }])
        };
        let release_group = mbid(MUSHROOM_JAZZ_RG);
        let tracks = [TrackMetadata {
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Bosha Nova".to_owned(),
            artist_credit: "Mark Farina".to_owned(),
            duration_ms: None,
        }];
        let landing = |unit: UnitFiles| {
            unit.landing_on(
                AlbumIdentity::listed(&release_group, "Mushroom Jazz", None),
                &tracks,
                &none(),
            )
        };
        assert_eq!(
            (1, 0),
            (
                landing(tagged(MUSHROOM_JAZZ_RG)),
                landing(tagged(MUSHROOM_JAZZ_REISSUE)),
            ),
            "an untitled file lands at its number when its release group is the listed \
             album's, and not when it names another",
        );
    }
}
