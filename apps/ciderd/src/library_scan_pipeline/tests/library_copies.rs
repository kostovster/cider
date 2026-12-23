use super::*;

use cider_core::QualityTier;
use cider_storage::{NewTrack, NewTrackFile};
use lofty::id3::v2::Id3v2Tag;

// The real folders' files, one a line: name | track | title | artist | length
// in ms | bit rate in kbps, or flac | recording id, or -. A file the real
// folder held as ALAC is staged as FLAC, the same tier. An MP3 stream carries
// a Xing header stating its rate; `content` fills a stream's frames, so two
// files share an audio payload only where a fixture says so.

const COOKIN_EP_10: &str = "\
01. Cedar - Amanha De Manha.mp3|1|Amanh\u{e3} De Manh\u{e3}|Cedar|380274|192|361f63f2-a7fa-422a-ac7d-fcbeff0aa765
02. Like Minded Souls - Seventy Three.mp3|2|Seventythree|Like Minded Souls; Cara|300224|193|635fb481-84a4-42ab-bf23-45b07d28f28b
03. Mystery School Ensemble - Soullous.mp3|3|Soulluos|Mystery School Ensemble|398350|192|785662b8-5557-4a48-96b2-9e9c0b749c0e
04. L. Black & Archetype - Lunar Landing.mp3|4|Lunar Landing (vocal)|L. Black & Archetype|210133|193|4acc8a35-60fb-4e68-8a34-932039392d96";

const COOKIN_EP_11: &str = "\
01. Mystery School Ensemble - Fruits Of Knowledge.mp3|1|Zero Point|Mystery School Ensemble|410374|192|86fd1491-a4b3-466b-ac5a-691fe3456996
02. J-Laze - Ocean Floorz.mp3|2|Ocean Floorz|J-Laze|392064|192|b2bf5e3c-0a38-46a0-a086-a61a764a0ad3
03. Earth Leakage Trip - Rattlesnake.mp3|3|Rattle Snake|Earth Leakage Trip|253144|192|889d1a78-6ca7-4959-b978-874810723241
04. Squadron Blue - Gridlocked.mp3|4|Gridlocked|Squadron Blue|384213|192|f3444c6e-f2b4-4b2a-abf1-1fe197a1efe7";

const ALWAYS_YOU_EP: &str = "\
01 - Always You (Ewan Pearson Remix).mp3|1|Always You (Ewan Pearson Remix)|Mlle Caro|668891|205|89e0c8e5-1ee1-45ec-b87f-f531a1c81429
02 - Always You (Original Mix).mp3|2|Always You (Original Mix)|Mlle Caro|372088|171|211b9058-0f9f-4ee4-b667-cc8cbf94cfa5
03 - Lost (Original Mix).mp3|3|Lost (Original Mix)|Mlle Caro|328020|202|f74897c9-a421-4ead-a3c1-3eccca44e3de";

const PAIN_DISAPPEARS: &str = "\
01 Always You.mp3|1|Always You|Mlle Caro|372400|321|211b9058-0f9f-4ee4-b667-cc8cbf94cfa5
02 Pain Disappears.flac|2|Pain Disappears|Mlle Caro|301000|flac|-
03 Glow.flac|3|Glow|Mlle Caro|287000|flac|-
07 Lost.mp3|7|Lost|Mlle Caro|328300|323|f74897c9-a421-4ead-a3c1-3eccca44e3de
11 Always You (Ewan Pearson remix).mp3|11|Always You (Ewan Pearson remix)|Mlle Caro|668000|322|89e0c8e5-1ee1-45ec-b87f-f531a1c81429";

const VARIOUS_ARTISTS_MB: &str = "89ad4ac3-39f7-470e-963a-56509c546377";
const INGREDIENTS_STEP_4_RG: &str = "5e0b9d1a-4c1f-4f3e-9a6b-1d2e3f4a5b64";
const INGREDIENTS_STEP_5_RG: &str = "5e0b9d1a-4c1f-4f3e-9a6b-1d2e3f4a5b65";
const COOKIN_EP_6_RG: &str = "0d7f3a52-2c41-4e8a-b0a7-6c1d9e2f3a06";
const PAIN_DISAPPEARS_RG: &str = "9dba7d91-2942-3b7a-9f34-5e0db71c3950";
const TAKE_OFF_EP_RG: &str = "3c4a9b21-6d0e-4f7b-8a1c-2b3d4e5f6a70";
const MLLE_CARO_MB: &str = "d2c015f1-907f-4f3b-967a-ae9c023d9a7d";
const TWENTYSYL_MB: &str = "1f4a6e1b-9f9c-4b55-8c43-6d1e3e9a0c21";
const BEATS_AND_TYPES_RG: &str = "66b28e4f-8e7c-4c3e-9a17-f2a1d4b0c5e3";
const ALLTTA_MB: &str = "b1e7a6c4-2f3d-4e5a-9b8c-7d6e5f4a3b2c";
const AMPERSAND_RG: &str = "c2d3e4f5-a6b7-4c8d-9e0f-a1b2c3d4e5f6";
const STEP_4_NAMED: [&str; 2] = [
    "03 - Cedar - Amanhã De Manhã.mp3",
    "07 - Like Minded Souls; Cara - Seventythree.mp3",
];
const STEP_5_HELD: [&str; 6] = [
    "03. Mystery School Ensemble - Soullous.mp3",
    "04. L. Black & Archetype - Lunar Landing.mp3",
    "01. Mystery School Ensemble - Fruits Of Knowledge.mp3",
    "02. J-Laze - Ocean Floorz.mp3",
    "03. Earth Leakage Trip - Rattlesnake.mp3",
    "04. Squadron Blue - Gridlocked.mp3",
];
const STEP_5_NAMED: [&str; 6] = [
    "01 - Mystery School Ensemble - Soulluos.mp3",
    "02 - L. Black & Archetype - Lunar Landing (vocal).mp3",
    "05 - Mystery School Ensemble - Zero Point.mp3",
    "06 - J-Laze - Ocean Floorz.mp3",
    "09 - Earth Leakage Trip - Rattle Snake.mp3",
    "11 - Squadron Blue - Gridlocked.mp3",
];

#[derive(Clone, Copy)]
pub(super) struct Song {
    name: &'static str,
    track: u32,
    title: &'static str,
    artist: &'static str,
    length_ms: u64,
    kbps: Option<u32>,
    recording: Option<&'static str>,
}

impl Song {
    const fn held_as(self, name: &'static str, length_ms: u64, kbps: Option<u32>) -> Self {
        Self {
            name,
            length_ms,
            kbps,
            ..self
        }
    }

    const fn at_track(self, track: u32) -> Self {
        Self { track, ..self }
    }

    pub(super) const fn quality(&self) -> QualityTier {
        match self.kbps {
            None => QualityTier::Flac,
            Some(kbps) if 310 <= kbps => QualityTier::Mp3_320,
            Some(_) => QualityTier::Mp3_V0,
        }
    }
}

pub(super) fn songs(table: &'static str) -> Vec<Song> {
    table
        .lines()
        .map(|line| {
            let fields: Vec<&'static str> = line.split('|').collect();
            let [name, track, title, artist, length_ms, kbps, recording] = fields[..] else {
                panic!("a fixture line holds seven fields: {line}");
            };
            Song {
                name,
                track: track.parse().expect("a track number"),
                title,
                artist,
                length_ms: length_ms.parse().expect("a length"),
                kbps: (kbps != "flac").then(|| kbps.parse().expect("a bit rate")),
                recording: (recording != "-").then_some(recording),
            }
        })
        .collect()
}

#[derive(Clone, Copy)]
pub(super) struct Tagged<'tag> {
    album: &'tag str,
    album_artist: &'tag str,
    release_group: Option<&'tag str>,
    release: Option<&'tag str>,
}

pub(super) const fn tagged<'tag>(album: &'tag str, album_artist: &'tag str) -> Tagged<'tag> {
    Tagged {
        album,
        album_artist,
        release_group: None,
        release: None,
    }
}

pub(super) fn write_song(folder: &Path, song: &Song, tags: Tagged<'_>, content: u8) -> PathBuf {
    fs::create_dir_all(folder).expect("mkdir the folder");
    let path = folder.join(song.name);
    let length = Duration::from_millis(song.length_ms);
    let (stream, tag_type) = song.kbps.map_or_else(
        || {
            let header = media_files::flac(length, 16, 44_100).expect("a FLAC stream");
            let flac = [header, vec![content; 4_096]].concat();
            (flac, TagType::VorbisComments)
        },
        |kbps| {
            let mp3 = media_files::mp3(length, kbps, content).expect("an MP3 stream");
            (mp3, TagType::Id3v2)
        },
    );
    fs::write(&path, stream).expect("write the stream");
    let mut tag = Tag::new(tag_type);
    tag.set_track(song.track);
    tag.set_title(song.title.to_owned());
    tag.set_artist(song.artist.to_owned());
    tag.set_album(tags.album.to_owned());
    tag.insert_text(ItemKey::AlbumArtist, tags.album_artist.to_owned());
    for (key, value) in [
        (ItemKey::MusicBrainzReleaseGroupId, tags.release_group),
        (ItemKey::MusicBrainzReleaseId, tags.release),
    ] {
        if let Some(value) = value {
            tag.insert_text(key, value.to_owned());
        }
    }
    match (tag_type, song.recording) {
        // An MP3 names its recording in a TXXX frame, which the generic tag
        // does not write.
        (TagType::Id3v2, Some(recording)) => {
            let mut id3 = Id3v2Tag::from(tag);
            id3.insert_user_text("MusicBrainz Recording Id".to_owned(), recording.to_owned());
            id3.save_to_path(&path, WriteOptions::default())
                .expect("save the tags");
        }
        (_, recording) => {
            if let Some(recording) = recording {
                tag.insert_text(ItemKey::MusicBrainzRecordingId, recording.to_owned());
            }
            tag.save_to_path(&path, WriteOptions::default())
                .expect("save the tags");
        }
    }
    path
}

pub(super) fn music_root(dir: &TempDir) -> PathBuf {
    dir.path().join("music")
}

struct Holding {
    files: Vec<(i64, PathBuf)>,
}

impl Holding {
    fn paths(&self) -> Vec<PathBuf> {
        self.files.iter().map(|(_, path)| path.clone()).collect()
    }

    fn every_file_stands(&self) -> bool {
        self.files.iter().all(|(_, path)| path.is_file())
    }

    fn named(&self, names: &[&str]) -> Self {
        Self {
            files: self
                .files
                .iter()
                .zip(names)
                .map(|((track_id, path), name)| (*track_id, path.with_file_name(name)))
                .collect(),
        }
    }

    async fn recorded(&self, storage: &Storage) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        for (track_id, _) in &self.files {
            for file in storage
                .track_files()
                .by_track(*track_id)
                .await
                .expect("the track's files")
            {
                paths.push(PathBuf::from(file.path));
            }
        }
        paths
    }
}

async fn hold(
    storage: &Storage,
    dir: &TempDir,
    artist: &Artist,
    (release_group, title, folder): (&str, &str, &str),
    songs: &[Song],
) -> Holding {
    let album = seed_album(storage, artist.id, release_group, title).await;
    let folder = music_root(dir).join(folder);
    let tags = Tagged {
        release_group: Some(release_group),
        ..tagged(title, &artist.name)
    };
    let mut files = Vec::with_capacity(songs.len());
    for (content, song) in (1_u8..).zip(songs) {
        let track = list(storage, &album, song).await;
        let path = write_song(&folder, song, tags, content);
        record(storage, track.id, &path, song.quality()).await;
        files.push((track.id, path));
    }
    Holding { files }
}

pub(super) async fn list(storage: &Storage, album: &Album, song: &Song) -> Track {
    storage
        .tracks()
        .create(&NewTrack {
            album_id: album.id,
            mb_id: song.recording.map(mbid),
            disc_number: 1,
            track_number: u16::try_from(song.track).expect("a track number"),
            title: song.title.to_owned(),
            duration_ms: i64::try_from(song.length_ms).ok(),
        })
        .await
        .expect("store the track")
}

pub(super) async fn record(storage: &Storage, track_id: i64, path: &Path, quality: QualityTier) {
    storage
        .track_files()
        .insert(&NewTrackFile {
            track_id,
            path: path.display().to_string(),
            size_bytes: fs::metadata(path).map_or(0, |meta| meta.len()),
            quality: Some(quality),
            parsed: None,
            imported_at: Timestamp::now(),
            grab_id: None,
        })
        .await
        .expect("record the held file");
}

fn stage(dir: &TempDir, folder: &str, songs: &[Song], tags: Tagged<'_>, content: u8) -> PathBuf {
    let folder = music_root(dir).join(folder);
    for song in songs {
        write_song(&folder, song, tags, content);
    }
    folder
}

pub(super) async fn review_row(
    storage: &Storage,
    folder: &Path,
    candidates: &[(&str, &str)],
) -> i64 {
    let candidates: Vec<serde_json::Value> = candidates
        .iter()
        .map(|(artist, release_group)| {
            serde_json::json!({
                "id": format!("mbid:{artist}:{release_group}"),
                "title": "",
                "score": 0.8,
            })
        })
        .collect();
    let row = super::review_row(
        storage,
        ReviewMedia::Music,
        folder.to_string_lossy(),
        serde_json::Value::from(candidates).to_string(),
        1_000,
    )
    .await
    .id;
    cider_storage::test_util::forget_scan_judgements(storage).await;
    row
}

fn audio_left_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry
                        .path()
                        .extension()
                        .is_some_and(|ext| ext == "mp3" || ext == "flac")
                })
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

pub(super) fn no_tracklists() -> Box<FakeMusicMetadataProvider> {
    Box::new(FakeMusicMetadataProvider::new())
}

const fn on_compilation(song: Song, track: u32) -> Song {
    song.held_as(song.name, song.length_ms + 400, Some(321))
        .at_track(track)
}

async fn ingredients(storage: &Storage, dir: &TempDir) -> (Holding, Holding) {
    let (ep_10, ep_11) = (songs(COOKIN_EP_10), songs(COOKIN_EP_11));
    let various = seed_artist(storage, VARIOUS_ARTISTS_MB, "Various Artists").await;
    let step_4 = hold(
        storage,
        dir,
        &various,
        (
            INGREDIENTS_STEP_4_RG,
            "Ingredients, Step 4",
            "Various Artists/Ingredients, Step 4",
        ),
        &[on_compilation(ep_10[0], 3), on_compilation(ep_10[1], 7)],
    )
    .await;
    let step_5 = hold(
        storage,
        dir,
        &various,
        (
            INGREDIENTS_STEP_5_RG,
            "Ingredients, Step 5",
            "Various Artists/Ingredients, Step 5",
        ),
        &[
            on_compilation(ep_10[2], 1),
            on_compilation(ep_10[3], 2),
            on_compilation(ep_11[0], 5),
            on_compilation(ep_11[1], 6),
            on_compilation(ep_11[2], 9),
            on_compilation(ep_11[3], 11),
        ],
    )
    .await;
    (step_4, step_5)
}

#[tokio::test]
async fn an_ep_folder_every_file_of_which_a_compilation_holds_better_is_deleted_and_its_row_settles()
 {
    let (pipeline, storage, dir) = music_harness_with(no_tracklists()).await;
    let (step_4, step_5) = ingredients(&storage, &dir).await;
    let ep = tagged("Cookin' EP Volume 10", "Various Artists");
    let volume_10 = stage(
        &dir,
        "Various Artists/Cookin' EP Volume 10",
        &songs(COOKIN_EP_10),
        ep,
        90,
    );
    let ep = tagged("Cookin' EP Volume 11", "Various Artists");
    let volume_11 = stage(
        &dir,
        "Various Artists/Cookin' EP Volume 11",
        &songs(COOKIN_EP_11),
        ep,
        91,
    );
    let rows = [
        review_row(
            &storage,
            &volume_10,
            &[(VARIOUS_ARTISTS_MB, COOKIN_EP_6_RG)],
        )
        .await,
        review_row(&storage, &volume_11, &[]).await,
    ];

    let tally = rejudge(pipeline).await;

    let step_4 = step_4.named(&STEP_4_NAMED);
    let step_5 = step_5.named(&STEP_5_NAMED);
    assert_eq!(
        (
            (false, false),
            (ReviewStatus::Skipped, ReviewStatus::Skipped),
            2,
            (true, true),
            (step_4.paths(), step_5.paths()),
        ),
        (
            (volume_10.exists(), volume_11.exists()),
            (
                review_state_of(&storage, rows[0]).await,
                review_state_of(&storage, rows[1]).await,
            ),
            tally.settled,
            (step_4.every_file_stands(), step_5.every_file_stands()),
            (
                step_4.recorded(&storage).await,
                step_5.recorded(&storage).await
            ),
        ),
        "each 192 kbps EP file is a copy of a 320 kbps file the compilations hold, so both \
         folders go and their rows settle, the held files taking the scheme's names",
    );
}

async fn rejudge_always_you_ep(
    album_cover: Option<&[u8]>,
) -> (Vec<String>, bool, ReviewStatus, bool, Option<Vec<u8>>) {
    let (pipeline, storage, dir) = music_harness_with(no_tracklists()).await;
    let artist = seed_artist(&storage, MLLE_CARO_MB, "Mlle Caro & Franck Garcia").await;
    let album_folder = music_root(&dir).join("Mlle Caro & Franck Garcia/Pain Disappears");
    let pain_disappears = hold(
        &storage,
        &dir,
        &artist,
        (
            PAIN_DISAPPEARS_RG,
            "Pain Disappears",
            "Mlle Caro & Franck Garcia/Pain Disappears",
        ),
        &songs(PAIN_DISAPPEARS),
    )
    .await;
    let ep = stage(
        &dir,
        "Mlle Caro & Franck Garcia/Always You EP",
        &songs(ALWAYS_YOU_EP),
        Tagged {
            release: Some("d3be10dd-00ea-42ed-baf7-443fff167dde"),
            ..tagged("Always You EP", "Mlle Caro")
        },
        92,
    );
    fs::write(ep.join("folder.jpg"), b"the EP's cover").expect("write the cover");
    if let Some(cover) = album_cover {
        fs::write(album_folder.join("folder.jpg"), cover).expect("write the album's cover");
    }
    let candidates = [
        (MLLE_CARO_MB, TAKE_OFF_EP_RG),
        (MLLE_CARO_MB, PAIN_DISAPPEARS_RG),
    ];
    let row = review_row(&storage, &ep, &candidates).await;

    rejudge(pipeline).await;

    let pain_disappears = pain_disappears.named(&[
        "01 - Always You.mp3",
        "02 Pain Disappears.flac",
        "03 Glow.flac",
        "07 - Lost.mp3",
        "11 - Always You (Ewan Pearson remix).mp3",
    ]);
    (
        audio_left_in(&ep),
        ep.join("folder.jpg").is_file(),
        review_state_of(&storage, row).await,
        pain_disappears.every_file_stands()
            && pain_disappears.recorded(&storage).await == pain_disappears.paths(),
        fs::read(album_folder.join("folder.jpg")).ok(),
    )
}

#[tokio::test]
async fn an_ep_of_lower_rate_copies_of_tracks_its_album_holds_is_deleted_and_its_row_settles() {
    let album_cover = b"the album's cover";
    assert_eq!(
        (
            (
                Vec::new(),
                true,
                ReviewStatus::Skipped,
                true,
                Some(album_cover.to_vec())
            ),
            (Vec::new(), true, ReviewStatus::Skipped, true, None),
        ),
        (
            rejudge_always_you_ep(Some(album_cover)).await,
            rejudge_always_you_ep(None).await,
        ),
        "the EP's three files are worse copies of the album's tracks, so they go and the row \
         settles; the EP's cover stays in the EP's folder, whether or not the album's folder \
         holds a cover, and never joins the album's folder",
    );
}

#[tokio::test]
async fn a_leftover_better_copy_of_another_albums_track_replaces_it_and_moves_into_its_folder() {
    let open_pages = Arc::new(RecordingLibrary::default());
    let (pipeline, storage, dir) = music_harness_telling(no_tracklists(), open_pages.clone()).await;
    let twentysyl = seed_artist(&storage, TWENTYSYL_MB, "20syl").await;
    let folder_name = "20syl/20syl - 36 (Beats & Types) (2020)";
    // Three of the album's 36 recorded tracks stand for the rest.
    let beats_and_types = hold(
        &storage,
        &dir,
        &twentysyl,
        (BEATS_AND_TYPES_RG, "36 (Beats & Types)", folder_name),
        &songs(
            "01 - Kodama.flac|1|Kodama|20syl|151000|flac|-
02 - Ozymandias.flac|2|Ozymandias|20syl|98000|flac|-
03 - Wo.flac|3|Wo|20syl|132000|flac|-",
        ),
    )
    .await;
    let alltta = seed_artist(&storage, ALLTTA_MB, "AllttA").await;
    let ampersand = hold(
        &storage,
        &dir,
        &alltta,
        (AMPERSAND_RG, "Ampersand", "AllttA/Ampersand (2020)"),
        &songs(
            "AllttA - Ampersand - 01 - Ampersand.mp3|1|Ampersand|AllttA|204080|320|2822b98c-f650-4990-b288-e92046128304",
        ),
    )
    .await;
    let leftover = songs(
        "37 - & \u{2022} Ampersand.flac|37|& \u{2022} Ampersand|Mr. J. Medeiros|204080|flac|2822b98c-f650-4990-b288-e92046128304",
    )[0];
    let folder = music_root(&dir).join(folder_name);
    let tags = Tagged {
        release: Some("fc0363df-b687-4d05-bfd6-dc53baf7f9db"),
        ..tagged("36 (Beats & Types)", "20syl")
    };
    let leftover = write_song(&folder, &leftover, tags, 93);
    let row = review_row(&storage, &folder, &[(TWENTYSYL_MB, BEATS_AND_TYPES_RG)]).await;

    rejudge(pipeline).await;

    assert_eq!(
        [alltta.id, twentysyl.id]
            .map(|artist| {
                LibraryChange::new(MediaType::Music, LibraryChangeAction::Changed, artist)
            })
            .to_vec(),
        open_pages.told(),
        "open pages are told of the artist whose file was replaced and of the one adopted onto",
    );
    let (track, held_mp3) = &ampersand.files[0];
    let now_held = ampersand.recorded(&storage).await;
    let single_folder = music_root(&dir).join("AllttA/Ampersand (2020)");
    let in_its_folder = now_held
        .iter()
        .all(|path| path.parent() == Some(single_folder.as_path()) && path.is_file());
    let rows = storage.track_files().by_track(*track).await.expect("files");
    assert_eq!(
        (
            ReviewStatus::Adopted,
            (false, false),
            (1, true),
            (Some(QualityTier::Flac), Some("Ampersand".to_owned())),
            (true, beats_and_types.paths()),
        ),
        (
            review_state_of(&storage, row).await,
            (leftover.exists(), held_mp3.exists()),
            (now_held.len(), in_its_folder),
            (
                rows.first().and_then(|file| file.quality),
                now_held.first().and_then(|path| album_tag(path)),
            ),
            (
                beats_and_types.every_file_stands(),
                beats_and_types.recorded(&storage).await,
            ),
        ),
        "the leftover lossless copy of 'Ampersand' replaces the single's MP3, moving into its \
         folder retagged to it, and the album's recorded files stay as they were",
    );
}

fn album_tag(path: &Path) -> Option<String> {
    use lofty::file::TaggedFileExt as _;

    lofty::read_from_path(path)
        .ok()?
        .primary_tag()?
        .album()
        .map(std::borrow::Cow::into_owned)
}

const NUJABES_MB: &str = "4bd94e1b-6c7a-4f6a-8d0e-1f2a3b4c5d6e";
const METAPHORICAL_MUSIC_RG: &str = "941a3f75-0b1c-4d2e-9f3a-4b5c6d7e8f90";
const PESHAY_MB: &str = "f7be8db8-cf51-4266-b4a6-81f0a1d40575";
const MILES_FROM_HOME_RG: &str = "6a9fe83b-d141-3138-a99b-0bc52bfb558b";

#[tokio::test]
async fn leftover_byte_identical_copies_of_an_albums_files_are_deleted_once_it_proves() {
    let (pipeline, storage, dir) = music_harness_with(no_tracklists()).await;
    let nujabes = seed_artist(&storage, NUJABES_MB, "Nujabes").await;
    let album = seed_album(
        &storage,
        nujabes.id,
        METAPHORICAL_MUSIC_RG,
        "Metaphorical Music",
    )
    .await;
    let folder = music_root(&dir).join("Nujabes/Metaphorical Music (2003)");
    let tags = tagged("Metaphorical Music", "Nujabes");
    // Two held files carry no title agreeing with their tracks, recorded on
    // them by number; their copies' titles land on no track.
    let held = songs(
        "01 - Blessing It (remix).mp3|1|Blessing It (feat. Substantial & Pase Rock)|Nujabes|203628|321|-
12 - F.I.L.O..mp3|12|F.I.L.L (feat. Shing02)|Nujabes|211177|321|-
Nujabes - Metaphorical Music - 02 - Horn in the Middle.mp3|2|Horn In The Middle|Nujabes|248820|321|-",
    );
    let listed = ["Blessing It (remix)", "F.I.L.O.", "Horn in the Middle"];
    let copies = [
        "Nujabes - Metaphorical Music - 01 - Blessing It (remix).mp3",
        "Nujabes - Metaphorical Music - 12 - F.I.L.O.mp3",
    ];
    let mut files = Vec::new();
    for (content, (song, title)) in (1_u8..).zip(held.iter().zip(listed)) {
        let track = list(&storage, &album, &Song { title, ..*song }).await;
        let path = write_song(&folder, song, tags, content);
        record(&storage, track.id, &path, QualityTier::Mp3_320).await;
        files.push((track.id, path));
    }
    let copies: Vec<PathBuf> = copies
        .iter()
        .zip(&files)
        .map(|(copy, (_, held))| {
            fs::copy(held, folder.join(copy)).expect("copy the held file");
            folder.join(copy)
        })
        .collect();
    let holding = Holding { files };
    let row = review_row(&storage, &folder, &[(NUJABES_MB, METAPHORICAL_MUSIC_RG)]).await;

    rejudge(pipeline).await;

    assert_eq!(
        (
            ReviewStatus::Adopted,
            vec![false, false],
            true,
            holding.paths()
        ),
        (
            review_state_of(&storage, row).await,
            copies.iter().map(|copy| copy.exists()).collect::<Vec<_>>(),
            holding.every_file_stands(),
            holding.recorded(&storage).await,
        ),
        "the two leftovers are byte for byte the album's files, so the folder proves its album \
         and they are deleted, the recorded files kept",
    );
}

#[tokio::test]
async fn a_copy_of_identical_audio_under_another_recording_id_is_deleted() {
    let (pipeline, storage, dir) = music_harness_with(no_tracklists()).await;
    let peshay = seed_artist(&storage, PESHAY_MB, "Peshay").await;
    let held_folder = "Peshay/Miles From Home (1999)";
    let live_at_237 = songs(
        "02 - Live at 2:37.flac|2|Live at 2:37|Peshay|375107|flac|0b7d6f83-2a3e-4b1c-9d8e-7f6a5b4c3d21",
    )[0];
    let miles_from_home = hold(
        &storage,
        &dir,
        &peshay,
        (MILES_FROM_HOME_RG, "Miles From Home", held_folder),
        &[live_at_237],
    )
    .await;
    let cover = b"the cover";
    fs::write(music_root(&dir).join(held_folder).join("folder.jpg"), cover).expect("cover");
    let folder = music_root(&dir).join("Peshay/Miles From Home");
    // `hold` filled the held file's frames with 1: the copy's audio is the same.
    let copy = Song {
        name: "02 - Live at 2-37.flac",
        recording: Some("eda2479a-c6d3-4ed0-92a7-e3e0984e6677"),
        ..live_at_237
    };
    let tags = Tagged {
        release_group: Some(MILES_FROM_HOME_RG),
        release: Some("a1ffc377-9703-4587-9a02-00d539d2b3e8"),
        ..tagged("Miles From Home", "Peshay")
    };
    write_song(&folder, &copy, tags, 1);
    fs::write(folder.join("folder.jpg"), cover).expect("cover");
    let row = review_row(&storage, &folder, &[(PESHAY_MB, MILES_FROM_HOME_RG)]).await;

    rejudge(pipeline).await;

    assert_eq!(
        (ReviewStatus::Adopted, false, true, miles_from_home.paths()),
        (
            review_state_of(&storage, row).await,
            folder.exists(),
            miles_from_home.every_file_stands(),
            miles_from_home.recorded(&storage).await,
        ),
        "the folder's FLAC holds the held file's audio under another recording id, so it is \
         deleted and its emptied folder goes",
    );
}

// Jalapeno Funk, Vol. 15 as filed under Kraak & Smaak, six of its files
// copies of FLACs the library holds. The real first file carries no recording
// id (a fingerprint found it); it is given the held track's here so six copies
// stand beside the fourteen other files.
const JALAPENO_FUNK_15: &str = "\
01-skeewiff--these_boots_are_made_for_walking-oma.mp3|1|These Boots Are Made for Walking|Skeewiff|196284|336|c61ad8f6-0a3e-4b2d-9c1f-8e7d6c5b4a31
02-sam_redmore--what_would_you_do_feat._lumi_hd-oma.mp3|2|What Would You Do? feat. Lumi HD|Sam Redmore|274521|332|8215bd49-e998-4cb1-a77f-e58d23e5428c
03-the_allergies--my_own_way_feat._dr_syntax_and_skunkadelic-oma.mp3|3|My Own Way feat. Dr Syntax & Skunkadelic|The Allergies|185025|338|f17f4a14-0c83-4904-a005-12860b242949
04-skeewiff--the_cat-oma.mp3|4|The Cat|Skeewiff|189179|338|8bd4cf45-3211-4b0e-829b-4cda45585e14
05-the_allergies--i_feel_it-oma.mp3|5|I Feel It|The Allergies|215876|335|e6b22345-4cb5-4846-825c-8a70508a1959
06-izo_fitzroy--chasing_days_(sam_redmore_remix)-oma.mp3|6|Chasing Days (Sam Redmore Remix)|Izo FitzRoy|322847|330|-
07-kraak_and_smaak--money_in_the_bag_(the_allergies_remix)-oma.mp3|7|Money in the Bag (The Allergies Remix)|Kraak & Smaak|165878|340|df8ba4bb-95ac-48b7-a6b6-c17f6269b2dc
08-the_allergies--let_me_hear_you_say-oma.mp3|8|Let Me Hear You Say|The Allergies|225176|335|c4e2349a-7811-485c-a0fe-20f8ebf95d5b
09-mr_doris_and_d-funk--feel_good_feat._cantaloop_and_nell_shakespeare_(krafty_kuts_remix)-oma.mp3|9|Feel Good feat. Cantaloop & Nell Shakespeare (Krafty Kuts Remix)|Mr Doris & D-Funk|185600|338|-
10-kraak_and_smaak--ready_for_ya_feat._otis_kane-oma.mp3|10|Ready for Ya feat. Otis Kane|Kraak & Smaak|224888|335|-
11-smoove_and_turrell--violet_hour_(max_sedgley_remix)-oma.mp3|11|Violet Hour (Max Sedgley Remix)|Smoove & Turrell|371409|329|-
12-flevans--dreamer-oma.mp3|12|Dreamer|Flevans|232464|334|942c233e-2eb5-4fe5-a3d4-c46e067b66e0
13-kraak_and_smaak--bobby_and_whitney_(ashley_beedle_no_west_vocal_remix)-oma.mp3|13|Bobby & Whitney (Ashley Beedle No' West Vocal Remix)|Kraak & Smaak|426109|328|d1e27749-a654-49b6-9649-ad0cbd3b104e
14-sam_redmore--glow-oma.mp3|14|Glow|Sam Redmore|317048|331|35aaefea-dd29-43aa-a139-9154b5e1df44
15-diogo_strausz_and_nic_hanson--tropical_electrical_(art_of_tones_remix)-oma.mp3|15|Tropical Electrical (Art of Tones Remix)|Diogo Strausz & Nic Hanson|277603|332|-
16-the_allergies--koliko_feat._k.o.g-oma.mp3|16|Koliko feat. K.O.G|The Allergies|216007|335|eefc8231-031b-41af-ad95-db32b98f58cd
17-smoove_and_turrell--genos_discotheque_(aroop_roy_remix)-oma.mp3|17|Geno's Discotheque (Aroop Roy Remix)|Smoove & Turrell|294818|331|e002723c-0dc0-4211-8669-73bc2e5b130b
18-wolfgang_valbrun--sun_dont_shine-oma.mp3|18|Sun Don't Shine|Wolfgang Valbrun|216947|335|37f7cf4b-9592-405d-931a-d3212c74ff43
19-izo_fitzroy--body_of_mine-oma.mp3|19|Body of Mine|Izo FitzRoy|211226|336|7c25cc2e-520d-46ed-8d6a-f60839dcc20b
20-sam_redmore--mother_earth_feat._abdominal-oma.mp3|20|Mother Earth feat. Abdominal|Sam Redmore|236487|334|-";

const KRAAK_AND_SMAAK_MB: &str = "5b2a3f9c-8d1e-4c7a-b6e5-0f9d8c7b6a51";
const SKEEWIFF_MB: &str = "e0a1b2c3-d4e5-4f60-8a1b-2c3d4e5f6a7b";
const THE_ALLERGIES_MB: &str = "7f9c97b9-03d6-4f31-9cfe-59f5b8c5b42d";
const SIXFINGERZ_MB: &str = "0e9f8a7b-6c5d-4e3f-a2b1-c0d9e8f7a6b5";
const LUNAR_LANDING_SINGLE_RG: &str = "3c4d5e6f-7a8b-4c9d-8e0f-1a2b3c4d5e73";
const L_BLACK_MB: &str = "6d7e8f9a-0b1c-4d2e-8f3a-4b5c6d7e8f94";

fn held_flac(compilation: &[Song], index: usize, track: u32, name: &'static str) -> Song {
    let song = compilation[index];
    song.held_as(name, song.length_ms + 250, None)
        .at_track(track)
}

#[tokio::test]
async fn a_folder_holding_files_the_library_lacks_beside_its_copies_keeps_every_file() {
    let (pipeline, storage, dir) = music_harness_with(no_tracklists()).await;
    let compilation = songs(JALAPENO_FUNK_15);
    let skeewiff = seed_artist(&storage, SKEEWIFF_MB, "Skeewiff").await;
    let something_like_that = hold(
        &storage,
        &dir,
        &skeewiff,
        (
            "1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c51",
            "Something Like That?",
            "Skeewiff/Something Like That",
        ),
        &[
            held_flac(
                &compilation,
                0,
                2,
                "02 These Boots Are Made for Walking.flac",
            ),
            held_flac(&compilation, 3, 5, "05 The Cat.flac"),
        ],
    )
    .await;
    let allergies = seed_artist(&storage, THE_ALLERGIES_MB, "The Allergies").await;
    let freak_the_speaker = hold(
        &storage,
        &dir,
        &allergies,
        (
            "1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c52",
            "Freak the Speaker",
            "The Allergies/Freak the Speaker",
        ),
        &[
            held_flac(&compilation, 2, 1, "01 My Own Way.flac"),
            held_flac(&compilation, 4, 3, "03 I Feel It.flac"),
            held_flac(&compilation, 7, 6, "06 Let Me Hear You Say.flac"),
            held_flac(&compilation, 15, 9, "09 Koliko.flac"),
        ],
    )
    .await;
    seed_artist(&storage, KRAAK_AND_SMAAK_MB, "Kraak & Smaak").await;
    let tags = tagged("Jalapeno Funk, Vol. 15", "Various Artists");
    let folder = stage(
        &dir,
        "Kraak & Smaak/Jalapeno Funk Vol. 15",
        &compilation,
        tags,
        94,
    );
    let row = review_row(&storage, &folder, &[]).await;

    rejudge(pipeline).await;

    assert_eq!(
        (20, ReviewStatus::Pending, true, true),
        (
            audio_left_in(&folder).len(),
            review_state_of(&storage, row).await,
            something_like_that.every_file_stands(),
            freak_the_speaker.every_file_stands(),
        ),
        "fourteen files are only here, so none of the folder's files is deleted, its six \
         copies included",
    );
}

#[tokio::test]
async fn a_single_holding_one_copy_and_one_song_the_library_lacks_keeps_both() {
    let (pipeline, storage, dir) = music_harness_with(no_tracklists()).await;
    let sixfingerz = seed_artist(&storage, SIXFINGERZ_MB, "Sixfingerz").await;
    // The real '01.Rhode Island.mp3' carries no recording id (a fingerprint
    // found the copy); it carries the held track's here, a copy by recording.
    let single = songs(
        "01.Rhode Island.mp3|1|Rhode Island|Sixfingerz|193881|324|4d3c2b1a-0f9e-4d8c-b7a6-958473625140
02.I Feel You.mp3|2|I Feel You|Sixfingerz|204042|323|-",
    );
    let music_beyond_belief = hold(
        &storage,
        &dir,
        &sixfingerz,
        (
            "2b3c4d5e-6f7a-4b8c-9d0e-1f2a3b4c5d62",
            "Music Beyond Belief",
            "Sixfingerz/Music Beyond Belief",
        ),
        &[single[0]
            .held_as("04 Rhode Island.flac", 194_000, None)
            .at_track(4)],
    )
    .await;
    let tags = tagged("Rhode Island", "Sixfingerz");
    let folder = stage(&dir, "Sixfingerz/Rhode Island", &single, tags, 95);
    let row = review_row(&storage, &folder, &[]).await;

    rejudge(pipeline).await;

    assert_eq!(
        (
            vec![
                "01.Rhode Island.mp3".to_owned(),
                "02.I Feel You.mp3".to_owned()
            ],
            ReviewStatus::Pending,
            true,
        ),
        (
            audio_left_in(&folder),
            review_state_of(&storage, row).await,
            music_beyond_belief.every_file_stands(),
        ),
        "'I Feel You' is only here, so the copy of the album's 'Rhode Island' stays with it",
    );
}

async fn rejudge_a_copy_of_a_recording_held_twice(
    step_5_kept_as: &[&str],
    copy: Song,
) -> (bool, ReviewStatus, bool) {
    let (pipeline, storage, dir) = music_harness_with(no_tracklists()).await;
    let (_step_4, step_5) = ingredients(&storage, &dir).await;
    let l_black = seed_artist(&storage, L_BLACK_MB, "L. Black & Archetype").await;
    let lunar_landing = songs(COOKIN_EP_10)[3];
    hold(
        &storage,
        &dir,
        &l_black,
        (
            LUNAR_LANDING_SINGLE_RG,
            "Lunar Landing",
            "L. Black & Archetype/Lunar Landing",
        ),
        &[lunar_landing
            .held_as("01 Lunar Landing (vocal).flac", 210_500, None)
            .at_track(1)],
    )
    .await;
    let tags = tagged("Lunar Landing", "L. Black & Archetype");
    let folder = stage(
        &dir,
        "L. Black & Archetype/Lunar Landing (vinyl rip)",
        &[copy],
        tags,
        96,
    );
    let row = review_row(&storage, &folder, &[]).await;

    rejudge(pipeline).await;

    let step_5 = step_5.named(step_5_kept_as);
    (
        folder.join(copy.name).exists(),
        review_state_of(&storage, row).await,
        step_5.recorded(&storage).await == step_5.paths() && step_5.every_file_stands(),
    )
}

#[tokio::test]
async fn a_copy_of_a_recording_two_tracks_hold_goes_only_when_each_keeps_it_as_well_or_better() {
    let lunar_landing = songs(COOKIN_EP_10)[3];
    let lossless = lunar_landing.held_as("A1 Lunar Landing (vocal).flac", 210_133, None);
    let mut lunar_landing_named = STEP_5_HELD;
    lunar_landing_named[1] = STEP_5_NAMED[1];
    assert_eq!(
        (
            (true, ReviewStatus::Pending, true),
            (false, ReviewStatus::Skipped, true),
        ),
        (
            rejudge_a_copy_of_a_recording_held_twice(&STEP_5_HELD, lossless).await,
            rejudge_a_copy_of_a_recording_held_twice(&lunar_landing_named, lunar_landing).await,
        ),
        "a FLAC copy is better than the compilation's MP3, so it stays and replaces nothing \
         though the single holds a FLAC as good; a 192 kbps copy is worse than both and goes, \
         the compilation's file it copied taking the scheme's name",
    );
}
