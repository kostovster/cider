use super::*;

#[tokio::test]
async fn a_row_judged_over_a_week_ago_is_judged_again_and_a_newer_one_is_not() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
    let stale = twin_review_row(
        &storage,
        &stage_folder_titled(&dir, "Album (2020)", "Track"),
    )
    .await;
    let recent = twin_review_row(
        &storage,
        &stage_folder_titled(&dir, "Album (2021)", "Track"),
    )
    .await;
    let now = Timestamp::now();
    let recently = (now - SignedDuration::from_hours(24)).as_second();
    for (row, judged_at) in [
        (
            stale,
            (now - SignedDuration::from_hours(8 * 24)).as_second(),
        ),
        (recent, recently),
    ] {
        storage
            .scan_review_items()
            .mark_judged(row, judged_at)
            .await
            .expect("stamp the row");
    }

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (1, [ReviewStatus::Adopted, ReviewStatus::Pending], true,),
        (
            tally.adopted,
            [
                review_state_of(&storage, stale).await,
                review_state_of(&storage, recent).await,
            ],
            judged_at(&storage, recent, recently).await,
        ),
        "the row last judged eight days ago is judged again and adopted; the one judged \
         yesterday is left as it was",
    );
}

// A proven row whose candidate's album was deleted before the pass: by the
// operator, or by the scan removing an album its own adoption added.
async fn rejudge_after_an_album_delete(by_operator: bool) -> (Rejudged, ReviewStatus) {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
    let album =
        seed_artist_with_album(&storage, ARTIST_MB, SECOND_RELEASE_GROUP_MB, MUSIC_ALBUM).await;
    let albums = storage.albums();
    let _ = if by_operator {
        albums.delete_by_operator(album.id).await
    } else {
        albums.delete(album.id).await
    }
    .expect("the album is deleted");
    let row = twin_review_row(&storage, &stage_unit_titled(&dir, "Track")).await;
    cider_storage::test_util::forget_scan_judgements(&storage).await;

    let tally = rejudge(pipeline).await;

    (tally, review_state_of(&storage, row).await)
}

#[tokio::test]
async fn only_an_album_the_operator_deleted_keeps_its_release_group_from_the_pass() {
    let adopted = Rejudged {
        settled: 0,
        adopted: 1,
        kept: 0,
        unjudged: 0,
    };
    let kept = Rejudged {
        adopted: 0,
        kept: 1,
        ..adopted
    };
    assert_eq!(
        (
            (kept, ReviewStatus::Pending),
            (adopted, ReviewStatus::Adopted),
        ),
        (
            rejudge_after_an_album_delete(true).await,
            rejudge_after_an_album_delete(false).await,
        ),
        "the release group of an album the operator deleted is never adopted by the pass, \
         while one whose album the scan's own removal took is",
    );
}

// Whether pending row `id` was last judged at `at`: due for a judgement
// stamped before a second later, and not for one stamped before `at`.
async fn judged_at(storage: &Storage, id: i64, at: i64) -> bool {
    let reviews = storage.scan_review_items();
    reviews.due(id, at).await.expect("due").is_none()
        && reviews.due(id, at + 1).await.expect("due").is_some()
}

// A file of a folder on review: its name, tags and length as the folder
// held them, and the title MusicBrainz lists at its slot.
struct ReviewFile {
    name: String,
    artist: String,
    number: u16,
    title: String,
    listed: String,
    length_ms: u64,
    recording: String,
    release: String,
}

// One file per line: name | artist tag | track tag | title tag | the title
// MusicBrainz lists | length in ms | recording id | release id.
fn review_files(table: &str) -> Vec<ReviewFile> {
    table
        .lines()
        .map(|line| {
            let fields: Vec<&str> = line.split('|').collect();
            let [
                name,
                artist,
                number,
                title,
                listed,
                length_ms,
                recording,
                release,
            ] = fields[..]
            else {
                panic!("a fixture line holds eight fields: {line}");
            };
            ReviewFile {
                name: name.to_owned(),
                artist: artist.to_owned(),
                number: number.parse().expect("a track number"),
                title: title.to_owned(),
                listed: listed.to_owned(),
                length_ms: length_ms.parse().expect("a length"),
                recording: recording.to_owned(),
                release: release.to_owned(),
            }
        })
        .collect()
}

// A release group as MusicBrainz lists it, with its one credited artist.
struct Listing {
    artist_mb: &'static str,
    artist: &'static str,
    release_group: &'static str,
    album: &'static str,
    year: u16,
}

const CLOZINGER_SINKING: Listing = Listing {
    artist_mb: "12e121d2-76b0-49e1-b925-2a50b59c718c",
    artist: "CloZinger",
    release_group: "1cb3d864-df90-4a44-95e1-983e1423e79c",
    album: "Sinking",
    year: 2016,
};

// The folder under CloZee, each file a copy of one the library holds in
// CloZinger's own folder.
const SINKING_COPIES: &str = "\
01-It's Alright.flac|Clozinger|1|It's Alright|It's Alright|244924|d1e2886a-23a9-4fc0-9d8c-3b588e484fb9|44d304ff-e19e-485d-8843-efda2ebccac9
02-Quadricolor.flac|Clozinger|2|Quadricolor|Quadricolor|205817|a86939a9-4191-4c78-bfad-020d42524356|44d304ff-e19e-485d-8843-efda2ebccac9
03-Sinking.flac|Clozinger|3|Sinking|Sinking|210112|d44a4aae-2c76-4313-b6ac-708383a8e656|44d304ff-e19e-485d-8843-efda2ebccac9
04-Kara Sou.flac|Clozinger|4|Kara Sou|Kara Sou|288018|e6d3a9f1-79a2-45c1-9ebb-aae6e4b62445|44d304ff-e19e-485d-8843-efda2ebccac9";

const SINKING_HELD: &str = "\
CloZinger - Sinking EP - 01 It's Alright.flac|Clozinger|1|It's Alright|It's Alright|244924|d1e2886a-23a9-4fc0-9d8c-3b588e484fb9|44d304ff-e19e-485d-8843-efda2ebccac9
CloZinger - Sinking EP - 02 Quadricolor.flac|Clozinger|2|Quadricolor|Quadricolor|205817|a86939a9-4191-4c78-bfad-020d42524356|44d304ff-e19e-485d-8843-efda2ebccac9
CloZinger - Sinking EP - 03 Sinking.flac|Clozinger|3|Sinking|Sinking|210112|d44a4aae-2c76-4313-b6ac-708383a8e656|44d304ff-e19e-485d-8843-efda2ebccac9
CloZinger - Sinking EP - 04 Kara Sou.flac|Clozinger|4|Kara Sou|Kara Sou|288018|e6d3a9f1-79a2-45c1-9ebb-aae6e4b62445|44d304ff-e19e-485d-8843-efda2ebccac9";

const RJD2_DEADRINGER: Listing = Listing {
    artist_mb: "1a120ec5-35b3-4f3e-aa49-7201550d9feb",
    artist: "RJD2",
    release_group: "fcca105e-1677-32db-b7cc-e3840d4f1456",
    album: "Deadringer",
    year: 2002,
};

const DEADRINGER_RELEASE: &str = "3b26420a-52b3-49db-9e3a-fcf27048a58d";

// Two sides, numbered 01 to 09 and 01 to 07 in the names and 1 to 16 in
// the tags.
const DEADRINGER: &str = "\
RJD2 - Deadringer - 01 - The Horror.flac|RJD2|1|The Horror|The Horror|251493|a60e53c6-4a28-42f2-be83-25978107b60c|cf8d7174-9e93-4dd3-b001-b53d65fd5088
RJD2 - Deadringer - 02 - Salud.flac|RJD2|2|Salud|Salud|38306|3432e646-aaca-4a24-ac2d-d5a641b655c4|3b26420a-52b3-49db-9e3a-fcf27048a58d
RJD2 - Deadringer - 03 - Smoke & Mirrors.flac|RJD2|3|Smoke & Mirrors|Smoke & Mirrors|266226|afc73530-5f7a-4067-9400-1c443756df39|f8b97df8-0820-4267-aff6-a42b53a1ff85
RJD2 - Deadringer - 04 - Good Times Roll, Part 2.flac|RJD2|4|Good Times Roll Pt. 2|Good Times Roll, Part 2|297200|b55af028-2190-4a8e-b8ab-4fca74eebbf0|c89a5b2e-b535-4f52-92c2-6ca01c2256ef
RJD2 - Deadringer - 05 - Final Frontier.flac|RJD2|5|Final Frontier (feat. Blueprint)|Final Frontier|265800|e0059438-db66-4655-90c1-e26594123fe2|3b26420a-52b3-49db-9e3a-fcf27048a58d
RJD2 - Deadringer - 06 - Ghostwriter.flac|RJD2|6|Ghostwriter|Ghostwriter|317933|78c9e7af-99fc-4d23-80f2-0cbbead6d245|5633f1f4-7674-4627-a9b5-403f0f48e8f3
RJD2 - Deadringer - 07 - Cut Out to FL.flac|RJD2|7|Cut Out To FL|Cut Out to FL|222533|fc16a51a-b9e1-41bf-8ed0-0c159277275a|b333150b-b3f8-4033-860e-ba431047b52a
RJD2 - Deadringer - 08 - F.H.H.flac|RJD2|8|F.H.H.|F.H.H.|271373|b4c38fcd-f514-4ba8-b900-5cae5fe4b5d3|3b26420a-52b3-49db-9e3a-fcf27048a58d
RJD2 - Deadringer - 09 - Shot in the Dark.flac|RJD2|9|Shot In The Dark|Shot in the Dark|81000|a5e2e6f3-90e8-47ae-af5d-d2c15329b5a1|3b26420a-52b3-49db-9e3a-fcf27048a58d
RJD2 - Deadringer - 01 - Chicken-Bone Circuit.flac|RJD2|10|Chicken-Bone Circuit|Chicken-Bone Circuit|234466|90080e0b-808b-46a2-b390-ba8da8a09167|3b26420a-52b3-49db-9e3a-fcf27048a58d
RJD2 - Deadringer - 02 - The Proxy.flac|RJD2|11|The Proxy|The Proxy|134666|58e98e0b-6e6b-464e-ba96-d64f85334526|3b26420a-52b3-49db-9e3a-fcf27048a58d
RJD2 - Deadringer - 03 - 2 More Dead.flac|RJD2|12|2 More Dead|2 More Dead|317800|206266c8-8c35-45a4-a867-9d53931b0217|3b26420a-52b3-49db-9e3a-fcf27048a58d
RJD2 - Deadringer - 04 - Take the Picture Off.flac|RJD2|13|Take The Picture Off|Take the Picture Off|62426|62cdaabb-ba61-4044-af43-dde87cc9129e|3b26420a-52b3-49db-9e3a-fcf27048a58d
RJD2 - Deadringer - 05 - Silver Fox.flac|RJD2|14|Silver Fox|Silver Fox|211240|dd826558-bade-4b7c-ab9c-6864534b80c4|3b26420a-52b3-49db-9e3a-fcf27048a58d
RJD2 - Deadringer - 06 - June.flac|RJD2|15|June (feat. Copywrite)|June|363693|2373682c-0043-4651-8de8-6f3691899c74|510bb071-f8da-4935-b474-fef52c6e4000
RJD2 - Deadringer - 07 - Work.flac|RJD2|16|Work|Work / Here\u{2019}s What\u{2019}s Left|699573|4f6ef567-1445-4a32-a2bf-90fa2fe6d4c6|3b26420a-52b3-49db-9e3a-fcf27048a58d";

const CAMO_AND_KROOKED_CROSS_THE_LINE: Listing = Listing {
    artist_mb: "83928527-eeb1-4625-98df-0cfbcc5c07ec",
    artist: "Camo & Krooked",
    release_group: "2f100bc2-c7c7-4041-a359-7bf2114edc41",
    album: "Cross the Line",
    year: 2011,
};

// The 18-track special edition, as the folder holds it.
const CROSS_THE_LINE: &str = "\
01 Camo & Krooked feat. TC - Get Dirty.flac|Camo & Krooked feat. TC|1|Get Dirty|Get Dirty|290795|e80a79e7-b7bc-4f3c-a7e2-6e667ed43ef8|3654e3df-8879-44de-a74d-483ce151327b
02 Camo & Krooked feat. Shaz Sparks - All Fall Down.flac|Camo & Krooked feat. Shaz Sparks|2|All Fall Down|All Fall Down|225567|30edb9f8-33fb-4ee4-b66c-4f0d2a6a16a9|3654e3df-8879-44de-a74d-483ce151327b
03 Camo & Krooked - Breezeblock.flac|Camo & Krooked|3|Breezeblock|Breezeblock|271987|f4b426bd-793f-4a37-abda-f396cef5d317|9dff70d6-3a7e-4a10-974a-a17fb9b20353
04 Camo & Krooked feat. Ayah Marar - Cross the Line.flac|Camo & Krooked feat. Ayah Marar|4|Cross the Line|Cross the Line|274834|ae9428d2-910e-48dd-b958-bb1c94ba5e14|3654e3df-8879-44de-a74d-483ce151327b
05 Camo & Krooked feat. TC - Make the Call.flac|Camo & Krooked feat. TC|5|Make the Call|Make the Call|207517|e5619fa2-f71e-4435-984d-81833a0255f3|3654e3df-8879-44de-a74d-483ce151327b
06 Camo & Krooked - Run Riot.flac|Camo & Krooked|6|Run Riot|Run Riot|276088|d93377a3-6ce3-48bf-94cc-048a0b5d5889|3654e3df-8879-44de-a74d-483ce151327b
07 Camo & Krooked - Anubis.flac|Camo & Krooked|7|Anubis|Anubis|279693|67e6d341-92bc-435b-a50d-d5ae0a818fd8|3654e3df-8879-44de-a74d-483ce151327b
08 Camo & Krooked feat. Jenna G & Futurebound - In the Future.flac|Camo & Krooked feat. Jenna G & Futurebound|8|In the Future|In the Future|314436|0ff2a2be-5436-4b0f-9d90-cad5abd6cd5c|3654e3df-8879-44de-a74d-483ce151327b
09 Camo & Krooked feat. Skittles - The Lesson.flac|Camo & Krooked feat. Skittles|9|The Lesson|The Lesson|208457|d725bc52-5cdd-4997-be38-b7f05aa7a76a|998751dc-b334-4a70-8d58-599da81c04c6
10 Camo & Krooked feat. Ayah Marar - Watch It Burn.flac|Camo & Krooked feat. Ayah Marar|10|Watch It Burn|Watch It Burn|208980|4497a0b1-16bc-451f-8ef9-661b514d95bb|3654e3df-8879-44de-a74d-483ce151327b
11 Camo & Krooked - Hot Pursuit.flac|Camo & Krooked|11|Hot Pursuit|Hot Pursuit|259997|6a27340d-8dd1-4acf-b8c4-8ef57b115424|49ea6cd5-63be-41fd-ab71-23148fee05eb
12 Camo & Krooked - Funk You.flac|Camo & Krooked|12|Funk You|Funk You|297535|3c875419-d0af-433c-9bb4-b2e240257061|3654e3df-8879-44de-a74d-483ce151327b
13 Camo & Krooked - Far Away.flac|Camo & Krooked|13|Far Away|Far Away|249835|89868fa1-c281-47d4-ab78-5b5634f9c17c|3654e3df-8879-44de-a74d-483ce151327b
14 Camo & Krooked - Afterlife.flac|Camo & Krooked|14|Afterlife|Afterlife|184033|84f021b6-348c-4471-a6c7-f05b6269e15c|3654e3df-8879-44de-a74d-483ce151327b
15 Camo & Krooked - Cryptkeeper.flac|Camo & Krooked|15|Cryptkeeper|Cryptkeeper|250410|994f1d8c-89f0-4125-a87c-1caf98c3eda5|49ea6cd5-63be-41fd-ab71-23148fee05eb
16 Camo & Krooked - Change Me.flac|Camo & Krooked|16|Change Me|Change Me|297300|0e8ec289-0d7f-4cbb-8dfb-8080ec70ae04|49ea6cd5-63be-41fd-ab71-23148fee05eb
17 Camo & Krooked - Portal.flac|Camo & Krooked|17|Portal|Portal|274155|c942502b-0099-46ea-9cf3-013299372b3f|49ea6cd5-63be-41fd-ab71-23148fee05eb
18 Camo & Krooked - Menace.flac|Camo & Krooked|18|Menace|Menace|207464|66f42f40-e7fe-4369-b1d1-48ddd83d2d97|49ea6cd5-63be-41fd-ab71-23148fee05eb";

// MusicBrainz knows the artist and lists the release group, its tracklist
// under the group's own id and under each of `releases`.
fn listing_provider(
    listing: &Listing,
    files: &[ReviewFile],
    releases: &[&str],
) -> FakeMusicMetadataProvider {
    let tracks: Vec<TrackMetadata> = files
        .iter()
        .map(|file| TrackMetadata {
            mb_id: Some(mbid(&file.recording)),
            disc_number: 1,
            track_number: file.number,
            title: file.listed.clone(),
            artist_credit: listing.artist.to_owned(),
            duration_ms: i64::try_from(file.length_ms).ok(),
        })
        .collect();
    let provider = FakeMusicMetadataProvider::new()
        .with_artist(ArtistMetadata {
            mb_id: mbid(listing.artist_mb),
            name: listing.artist.to_owned(),
            sort_name: None,
            disambiguation: None,
            country: None,
            genres: Vec::new(),
            wikidata_qid: None,
        })
        .with_release_group_hits(vec![AlbumMetadataSearchResult {
            mb_id: mbid(listing.release_group),
            title: listing.album.to_owned(),
            release_type: ReleaseType::Album,
            year: Some(listing.year),
            credit: AlbumCredit::new(
                listing.artist.to_owned(),
                vec![CreditedArtist {
                    mb_id: mbid(listing.artist_mb),
                    name: listing.artist.to_owned(),
                }],
            ),
        }])
        .with_release_groups(
            &mbid(listing.artist_mb),
            vec![album_record(
                listing.release_group,
                listing.album,
                listing.year,
            )],
        )
        .with_tracks(&mbid(listing.release_group), tracks.clone());
    releases.iter().fold(provider, |provider, release| {
        provider.with_tracks(&mbid(release), tracks.clone())
    })
}

fn stage_review_folder(
    dir: &TempDir,
    artist_folder: &str,
    folder: &str,
    album: (&str, Option<&str>),
    files: &[ReviewFile],
) -> ScanUnit {
    let key = dir.path().join("music").join(artist_folder).join(folder);
    fs::create_dir_all(&key).expect("mkdir the folder");
    let (album_title, album_artist) = album;
    let files = files
        .iter()
        .map(|file| {
            let path = key.join(&file.name);
            media_files::write_tagged_flac(
                &path,
                Some(Duration::from_millis(file.length_ms)),
                &AudioTags {
                    track: Some(u32::from(file.number)),
                    title: Some(&file.title),
                    artist: Some(&file.artist),
                    album: Some(album_title),
                    album_artist,
                    release: Some(&file.release),
                    recording: Some(&file.recording),
                    ..AudioTags::default()
                },
            );
            utf8(&path)
        })
        .collect();
    ScanUnit {
        media_type: MediaType::Music,
        key: utf8(&key),
        files,
    }
}

// A pending row for `unit` listing `candidates` (ids), as an earlier scan
// left it, no judgement stamping it since.
async fn unjudged_review_row(storage: &Storage, unit: &ScanUnit, candidates: &[&str]) -> i64 {
    let row = review_row(
        storage,
        ReviewMedia::Music,
        &unit.key,
        stored_listing(candidates),
        1_000,
    )
    .await
    .id;
    cider_storage::test_util::forget_scan_judgements(storage).await;
    row
}

async fn recorded_on(storage: &Storage, release_group: &str) -> Vec<String> {
    let Some(album) = storage
        .albums()
        .by_mb_id(&mbid(release_group))
        .await
        .expect("by_mb_id")
    else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for track in storage.tracks().by_album(album.id).await.expect("tracks") {
        for file in storage
            .track_files()
            .by_track(track.id)
            .await
            .expect("files")
        {
            paths.push(file.path);
        }
    }
    paths.sort();
    paths
}

fn sorted_paths(unit: &ScanUnit) -> Vec<String> {
    let mut paths: Vec<String> = unit.files.clone();
    paths.sort();
    paths
}

#[tokio::test]
async fn a_row_listing_no_candidate_is_searched_again_and_its_copies_settle_onto_the_held_album() {
    let held_files = review_files(SINKING_HELD);
    let (pipeline, storage, dir) = music_harness_with(Box::new(listing_provider(
        &CLOZINGER_SINKING,
        &held_files,
        &[],
    )))
    .await;
    let tagged = ("Sinking Ep", Some("Clozinger"));
    let held = stage_review_folder(&dir, "CloZinger", "Sinking (2016)", tagged, &held_files);
    let held_verdict = pipeline
        .process(&held, 1_000)
        .await
        .expect("the held folder");
    let copies = stage_review_folder(
        &dir,
        "CloZee",
        "[2016] CloZinger - Sinking EP",
        tagged,
        &review_files(SINKING_COPIES),
    );
    let row = unjudged_review_row(&storage, &copies, &[]).await;

    let tally = rejudge(pipeline).await;

    let named: Vec<String> = [
        "01 - It's Alright.flac",
        "02 - Quadricolor.flac",
        "03 - Sinking.flac",
        "04 - Kara Sou.flac",
    ]
    .iter()
    .map(|name| held.key_path().join(name).display().to_string())
    .collect();
    assert_eq!(
        (
            UnitVerdict::Confident,
            1,
            ReviewStatus::Adopted,
            false,
            named
        ),
        (
            held_verdict,
            tally.adopted,
            review_state_of(&storage, row).await,
            copies.key_path().exists(),
            recorded_on(&storage, CLOZINGER_SINKING.release_group).await,
        ),
        "the pass searches the row again, the fresh candidate's held tracks take every \
         copy, the copies are deleted with their folder, and the album keeps its files, \
         each kept file under the scheme's name",
    );
}

#[tokio::test]
async fn a_row_listing_no_candidate_is_adopted_onto_the_release_its_fresh_search_proves() {
    let files = review_files(DEADRINGER);
    let (pipeline, storage, dir) = music_harness_with(Box::new(listing_provider(
        &RJD2_DEADRINGER,
        &files,
        &[DEADRINGER_RELEASE],
    )))
    .await;
    let artist = seed_artist(&storage, RJD2_DEADRINGER.artist_mb, RJD2_DEADRINGER.artist).await;
    seed_album(
        &storage,
        artist.id,
        RJD2_DEADRINGER.release_group,
        RJD2_DEADRINGER.album,
    )
    .await;
    let unit = stage_review_folder(
        &dir,
        "RJD2",
        "Deadringer (2002)",
        ("Deadringer", None),
        &files,
    );
    let row = unjudged_review_row(&storage, &unit, &[]).await;

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (1, ReviewStatus::Adopted, sorted_paths(&unit)),
        (
            tally.adopted,
            review_state_of(&storage, row).await,
            recorded_on(&storage, RJD2_DEADRINGER.release_group).await,
        ),
        "the pass searches the row again and the fresh pick's tracklist takes all 16 \
         files, so the stored album without tracks records every one",
    );
}

#[tokio::test]
async fn a_proven_row_of_an_artist_the_operator_deleted_waits_for_the_operators_adopt() {
    use cider_api::{ReviewDecisionView, ScanReviewExecutor};

    let files = review_files(CROSS_THE_LINE);
    let (pipeline, storage, dir) = music_harness_with(Box::new(listing_provider(
        &CAMO_AND_KROOKED_CROSS_THE_LINE,
        &files,
        &[],
    )))
    .await;
    let listing = &CAMO_AND_KROOKED_CROSS_THE_LINE;
    let artist = seed_artist(&storage, listing.artist_mb, listing.artist).await;
    seed_album(&storage, artist.id, listing.release_group, listing.album).await;
    let _ = storage
        .artists()
        .delete_by_operator(artist.id)
        .await
        .expect("the operator deletes the artist");
    let unit = stage_review_folder(
        &dir,
        listing.artist,
        "Cross The Line (Special Edition)",
        (listing.album, Some(listing.artist)),
        &files,
    );
    let candidate = format!("mbid:{}:{}", listing.artist_mb, listing.release_group);
    let row = unjudged_review_row(&storage, &unit, &[candidate.as_str()]).await;
    let pipeline = Arc::new(pipeline);

    let tally = pipeline
        .rejudge_pending_reviews()
        .await
        .expect("the pass runs");
    let waited = (
        tally,
        review_state_of(&storage, row).await,
        due_rows(&storage).await,
        recorded_on(&storage, listing.release_group).await.len(),
    );
    let executor: Arc<dyn ScanReviewExecutor> = Arc::<CiderScanPipeline>::clone(&pipeline);
    let adopted = cider_api::config_routes::library_scan::adopt_review_item(
        storage.clone(),
        executor,
        pipeline.decisions.clone(),
        row,
        candidate_ref(&candidate),
    )
    .await
    .expect("the operator's Adopt");

    assert_eq!(
        (
            (
                Rejudged {
                    settled: 0,
                    adopted: 0,
                    kept: 1,
                    unjudged: 0,
                },
                ReviewStatus::Pending,
                Vec::<i64>::new(),
                0,
            ),
            Some(18),
            ReviewStatus::Adopted,
        ),
        (
            waited,
            match adopted {
                ReviewDecisionView::AlbumAdopted(album) => Some(album.recorded),
                ReviewDecisionView::Adopted | ReviewDecisionView::Skipped => None,
            },
            review_state_of(&storage, row).await,
        ),
        "the pass leaves the proven candidate of a deleted artist alone, keeping the row \
         pending and stamped, and the operator's Adopt of it records all 18 files",
    );
}

#[tokio::test]
async fn a_scan_leaves_a_proven_folder_of_an_artist_the_operator_deleted_to_the_operator() {
    use cider_api::{ReviewDecisionView, ScanReviewExecutor};

    let files = review_files(CROSS_THE_LINE);
    let (pipeline, storage, dir) = music_harness_with(Box::new(listing_provider(
        &CAMO_AND_KROOKED_CROSS_THE_LINE,
        &files,
        &[],
    )))
    .await;
    let listing = &CAMO_AND_KROOKED_CROSS_THE_LINE;
    let artist = seed_artist(&storage, listing.artist_mb, listing.artist).await;
    seed_album(&storage, artist.id, listing.release_group, listing.album).await;
    let _ = storage
        .artists()
        .delete_by_operator(artist.id)
        .await
        .expect("the operator deletes the artist");
    let unit = stage_review_folder(
        &dir,
        listing.artist,
        "Cross The Line (Special Edition)",
        (listing.album, Some(listing.artist)),
        &files,
    );
    let candidate = format!("mbid:{}:{}", listing.artist_mb, listing.release_group);

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("the scan's pass");
    let row = storage
        .scan_review_items()
        .by_path(&unit.key)
        .await
        .expect("by_path")
        .expect("the folder waits on Scan review");
    let scanned = (
        verdict,
        row.state,
        review_candidate_ids(&storage, &unit)
            .await
            .is_some_and(|ids| ids.contains(&candidate)),
        storage
            .artists()
            .by_mb_id(&mbid(listing.artist_mb))
            .await
            .expect("by_mb_id")
            .is_some(),
    );
    let pipeline = Arc::new(pipeline);
    let executor: Arc<dyn ScanReviewExecutor> = Arc::<CiderScanPipeline>::clone(&pipeline);
    let adopted = cider_api::config_routes::library_scan::adopt_review_item(
        storage.clone(),
        executor,
        pipeline.decisions.clone(),
        row.id,
        candidate_ref(&candidate),
    )
    .await
    .expect("the operator's Adopt");

    assert_eq!(
        (
            (UnitVerdict::NeedsReview, ReviewStatus::Pending, true, false),
            Some(18),
        ),
        (
            scanned,
            match adopted {
                ReviewDecisionView::AlbumAdopted(album) => Some(album.recorded),
                ReviewDecisionView::Adopted | ReviewDecisionView::Skipped => None,
            },
        ),
        "the scan adopts no proven candidate of an artist the operator deleted and adds \
         nothing, the folder waits on Scan review listing it, and the operator's Adopt of it \
         records all 18 files",
    );
}

// A scan of a folder named exactly as the release, a confident pick, after the
// operator deleted its artist or, the artist kept, its album: the scan's
// verdict, the row's state, whether it lists the pick, whether the artist and
// the album are stored, then the files the operator's Adopt records.
async fn scan_a_removed_confident_pick(
    artist_deleted: bool,
) -> (
    (UnitVerdict, Option<ReviewStatus>, bool, bool, bool),
    Option<usize>,
) {
    use cider_api::{ReviewDecisionView, ScanReviewExecutor};

    let files = review_files(CROSS_THE_LINE);
    let (pipeline, storage, dir) = music_harness_with(Box::new(listing_provider(
        &CAMO_AND_KROOKED_CROSS_THE_LINE,
        &files,
        &[],
    )))
    .await;
    let listing = &CAMO_AND_KROOKED_CROSS_THE_LINE;
    let artist = seed_artist(&storage, listing.artist_mb, listing.artist).await;
    let album = seed_album(&storage, artist.id, listing.release_group, listing.album).await;
    let _ = if artist_deleted {
        storage.artists().delete_by_operator(artist.id).await
    } else {
        storage.albums().delete_by_operator(album.id).await
    }
    .expect("the operator's delete");
    let unit = stage_review_folder(
        &dir,
        listing.artist,
        listing.album,
        (listing.album, Some(listing.artist)),
        &files,
    );
    let candidate = format!("mbid:{}:{}", listing.artist_mb, listing.release_group);

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("the scan's pass");
    let row = storage
        .scan_review_items()
        .by_path(&unit.key)
        .await
        .expect("by_path");
    let scanned = (
        verdict,
        row.as_ref().map(|row| row.state),
        review_candidate_ids(&storage, &unit)
            .await
            .is_some_and(|ids| ids.contains(&candidate)),
        storage
            .artists()
            .by_mb_id(&mbid(listing.artist_mb))
            .await
            .expect("by_mb_id")
            .is_some(),
        storage
            .albums()
            .by_mb_id(&mbid(listing.release_group))
            .await
            .expect("by_mb_id")
            .is_some(),
    );
    let Some(row) = row else {
        return (scanned, None);
    };
    let pipeline = Arc::new(pipeline);
    let executor: Arc<dyn ScanReviewExecutor> = Arc::<CiderScanPipeline>::clone(&pipeline);
    let adopted = cider_api::config_routes::library_scan::adopt_review_item(
        storage.clone(),
        executor,
        pipeline.decisions.clone(),
        row.id,
        candidate_ref(&candidate),
    )
    .await
    .expect("the operator's Adopt");
    let recorded = match adopted {
        ReviewDecisionView::AlbumAdopted(album) => Some(album.recorded),
        ReviewDecisionView::Adopted | ReviewDecisionView::Skipped => None,
    };
    (scanned, recorded)
}

#[tokio::test]
async fn a_scan_leaves_a_confident_pick_of_an_artist_the_operator_deleted_to_the_operator() {
    assert_eq!(
        (
            (
                UnitVerdict::NeedsReview,
                Some(ReviewStatus::Pending),
                true,
                false,
                false
            ),
            Some(18),
        ),
        scan_a_removed_confident_pick(true).await,
        "the scan adopts no confident pick of an artist the operator deleted and adds \
         nothing; the folder waits on Scan review listing it, and the operator's Adopt of \
         it records all 18 files",
    );
}

#[tokio::test]
async fn a_scan_leaves_a_confident_pick_whose_album_the_operator_deleted_to_the_operator() {
    assert_eq!(
        (
            (
                UnitVerdict::NeedsReview,
                Some(ReviewStatus::Pending),
                true,
                true,
                false
            ),
            Some(18),
        ),
        scan_a_removed_confident_pick(false).await,
        "the scan adopts no confident pick whose album the operator deleted and adds it \
         back to no album; the folder waits on Scan review listing it, and the operator's \
         Adopt of it records all 18 files",
    );
}

#[tokio::test]
async fn a_row_whose_search_again_goes_unanswered_stays_unjudged_for_the_next_pass() {
    let (pipeline, storage, dir) = music_harness_with(Box::new(
        listing_provider(&RJD2_DEADRINGER, &review_files(DEADRINGER), &[])
            .failing(MusicCall::SearchReleaseGroup, FakeFailure::RateLimited),
    ))
    .await;
    let unit = stage_review_folder(
        &dir,
        "RJD2",
        "Deadringer (2002)",
        ("Deadringer", None),
        &review_files(DEADRINGER),
    );
    let row = unjudged_review_row(&storage, &unit, &[]).await;

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (
            Rejudged {
                settled: 0,
                adopted: 0,
                kept: 0,
                unjudged: 1,
            },
            ReviewStatus::Pending,
            vec![row],
        ),
        (
            tally,
            review_state_of(&storage, row).await,
            due_rows(&storage).await,
        ),
        "a rate-limited search again leaves the row pending and unjudged, so the next pass \
         asks again",
    );
}
