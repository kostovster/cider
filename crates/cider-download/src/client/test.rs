#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::io;

use cider_core::{DownloadClientAuthKind, DownloadClientKind, ReleaseUrlKind};
use proptest::prelude::*;
use url::Url;

use super::{
    CopyFault, DownloadClientExt as _, DownloadClientId, DownloadError, DownloadHandle,
    FileSelection, JobName, ReleaseUrl, WantedFiles, transfer_progress,
};
use crate::factory::{DownloadClientConfig, build};

#[tokio::test]
async fn a_prompt_read_without_a_connection_keeps_why_none_was_made() {
    let nowhere = Url::parse("http://127.0.0.1:1").expect("url");
    let client = build(
        DownloadClientKind::Qbittorrent,
        DownloadClientConfig::for_test("off", nowhere, DownloadClientAuthKind::Subnet),
    )
    .expect("the client builds");

    let err = client.prompt_queue().await.expect_err("nothing listens");

    assert!(
        matches!(
            &err,
            DownloadError::NoAnswer {
                source: Some(cause),
                ..
            } if matches!(
                **cause,
                DownloadError::Unreachable {
                    source: cider_http::Error::Connect(_)
                }
            )
        ),
        "the refused connection is the source of the silence: {err:?}"
    );
}

#[test]
fn each_release_reads_as_its_kind() {
    let url = Url::parse("http://t.local/a").expect("url");
    let releases = [
        ReleaseUrl::Magnet("magnet:?xt=urn:btih:x".to_owned()),
        ReleaseUrl::TorrentFile {
            url: url.clone(),
            content: None,
        },
        ReleaseUrl::NzbFile { url, content: None },
        ReleaseUrl::PeerFolder {
            peer: "peer".to_owned(),
            remote_dir: "Album".to_owned(),
        },
    ];

    assert_eq!(
        vec![
            ReleaseUrlKind::Magnet,
            ReleaseUrlKind::TorrentFile,
            ReleaseUrlKind::NzbFile,
            ReleaseUrlKind::PeerFolder,
        ],
        releases
            .iter()
            .map(ReleaseUrlKind::from)
            .collect::<Vec<_>>(),
    );
}

#[test]
fn a_folder_that_cannot_be_listed_is_told_in_a_sentence() {
    let told = [
        io::ErrorKind::NotFound,
        io::ErrorKind::NotADirectory,
        io::ErrorKind::PermissionDenied,
    ]
    .map(|kind| {
        DownloadError::FolderUnread {
            path: "/downloads".into(),
            source: kind.into(),
        }
        .to_string()
    });

    assert_eq!(
        [
            "cider can't find the folder /downloads.",
            "cider can't find the folder /downloads.",
            "cider can't read /downloads. Run cider as the user who owns that folder.",
        ],
        told.each_ref().map(String::as_str),
    );
}

#[test]
fn wanted_files_are_never_empty() {
    assert_eq!(None, WantedFiles::new(Vec::new()));
}

#[test]
fn wanted_files_hold_the_files_they_are_given() {
    assert_eq!(
        (vec!["a.flac".to_owned()], vec!["b.flac".to_owned()]),
        (
            WantedFiles::new(vec!["a.flac".to_owned()])
                .expect("one file is not empty")
                .as_slice()
                .to_vec(),
            WantedFiles::one("b.flac".to_owned()).as_slice().to_vec(),
        ),
    );
}

#[test]
fn a_refused_selection_answers_its_cause_s_refusal() {
    let refused = DownloadError::SelectionRefused {
        handle: DownloadHandle {
            client_id: DownloadClientId::new(1),
            external_id: "a".repeat(40),
        },
        source: Box::new(DownloadError::CopyRefused {
            reason: "pack file selection matched none of the torrent's files".to_owned(),
            fault: CopyFault::Release,
        }),
    };

    assert_eq!(
        Some(
            "the release's copy was refused: pack file selection matched none of the torrent's files"
                .to_owned()
        ),
        refused.refusal_message(),
    );
}

#[test]
fn the_job_name_keeps_only_safe_characters() {
    let name = JobName::for_release(
        "  Film/2024 {{pw}} password=x \\ Ünïcödé 第一 [x264]+(GRP)-v2_final.mkv\t ",
        &release(),
    );

    assert_eq!(
        "Film_2024 __pw__ password_x _ Ünïcödé 第一 [x264]+(GRP)-v2_final.mkv_",
        name.as_str(),
        "every unsafe character is replaced and the edges trimmed"
    );
}

#[test]
fn a_title_without_a_letter_or_digit_falls_back_to_the_release_id() {
    let fallback = JobName::for_release("", &release());

    for title in ["..", ".", "...", " . . ", "._-()[]+", "/\\{}"] {
        assert_eq!(
            fallback,
            JobName::for_release(title, &release()),
            "{title:?} names no job of its own"
        );
    }
}

#[test]
fn the_job_name_drops_leading_and_trailing_dots() {
    for (title, expected) in [
        ("...hidden", "hidden"),
        ("name.", "name"),
        (" ..Film 2024.. ", "Film 2024"),
    ] {
        assert_eq!(
            expected,
            JobName::for_release(title, &release()).as_str(),
            "{title:?} keeps no dot at either edge"
        );
    }
}

#[test]
fn a_long_job_name_is_cut_to_200_bytes_on_a_character_boundary() {
    let title = format!("{}é{}", "a".repeat(199), "b".repeat(100));

    let name = JobName::for_release(&title, &release());

    assert_eq!("a".repeat(199), name.as_str(), "the cut never splits `é`");
}

#[test]
fn a_cut_job_name_drops_the_dots_the_cut_leaves_at_its_end() {
    let title = format!("{}.{}", "a".repeat(199), "b".repeat(100));

    let name = JobName::for_release(&title, &release());

    assert_eq!(
        "a".repeat(199),
        name.as_str(),
        "the dot the cut leaves at the end is dropped"
    );
}

#[test]
fn an_empty_job_name_falls_back_to_the_release_id() {
    let blank = JobName::for_release("   ", &release());
    let empty = JobName::for_release("", &release());
    let other = JobName::for_release("", &Url::parse("https://indexer.test/1.nzb").expect("url"));

    assert!(
        blank.as_str().starts_with("cider-release-"),
        "a title with nothing left names the job after the release: {blank:?}"
    );
    assert_eq!(
        blank, empty,
        "one release always gets the same fallback name"
    );
    assert_ne!(empty, other, "two releases get two fallback names");
    assert!(
        !blank.as_str().contains("secret"),
        "the fallback never carries the release address: {blank:?}"
    );
}

#[test]
fn a_whole_upload_keeps_the_release_title_as_its_job_name() {
    let title = "Show.S03.1080p.WEB-DL.H264-GRP";

    assert_eq!(
        JobName::for_release(title, &release()),
        JobName::for_upload(title, &release(), &FileSelection::Whole),
    );
}

#[test]
fn a_one_file_upload_is_named_by_its_title_and_selection() {
    let title = "Show.S03.1080p.WEB-DL.H264-GRP";
    let name = JobName::for_upload(title, &release(), &only(&["Show.S03E04.mkv"]));

    assert!(
        name.as_str()
            .starts_with("Show.S03.1080p.WEB-DL.H264-GRP [")
            && name.as_str().ends_with(']')
            && name.as_str().len() == title.len() + " [01234567]".len(),
        "the title, then eight hex digits in brackets: {name:?}",
    );
}

#[test]
fn uploads_of_different_files_of_one_post_get_different_job_names() {
    let title = "Show.S03.1080p.WEB-DL.H264-GRP";
    let one = JobName::for_upload(title, &release(), &only(&["Show.S03E04.mkv"]));
    let other = JobName::for_upload(title, &release(), &only(&["Show.S03E05.mkv"]));
    let both = JobName::for_upload(
        title,
        &release(),
        &only(&["Show.S03E05.mkv", "Show.S03E04.mkv"]),
    );
    let both_reordered = JobName::for_upload(
        title,
        &release(),
        &only(&["Show.S03E04.mkv", "Show.S03E05.mkv"]),
    );

    assert_eq!(
        (true, true, true, both.clone()),
        (one != other, one != both, other != both, both_reordered),
        "each selection names its own job, whatever order its files come in",
    );
}

#[test]
fn one_file_uploads_of_two_posts_naming_the_same_file_get_different_job_names() {
    let title = "Show.S03.1080p.WEB-DL.H264-GRP";
    let file = only(&["Show.S03E04.mkv"]);
    let other_post = Url::parse("https://indexer.test/getnzb/456.nzb?apikey=secret").expect("url");

    assert_ne!(
        JobName::for_upload(title, &release(), &file),
        JobName::for_upload(title, &other_post, &file),
        "two posts of one title keep apart in a daemon's name-based duplicate check",
    );
}

#[test]
fn a_named_upload_stays_within_two_hundred_bytes() {
    let title = format!("{}é{}", "a".repeat(185), "b".repeat(100));
    let name = JobName::for_upload(&title, &release(), &only(&["a.flac"]));
    let blank = JobName::for_upload("...", &release(), &only(&["a.flac"]));

    assert_eq!(
        (true, true, true, true),
        (
            name.as_str().len() <= 200,
            name.as_str().starts_with(&"a".repeat(185)),
            name.as_str().ends_with(']'),
            blank.as_str().starts_with("cider-release-") && blank.as_str().ends_with(']'),
        ),
        "the title is cut first, on a character boundary, so the mark always fits: \
             {name:?}, {blank:?}",
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn every_upload_of_chosen_files_is_named_safely_and_alike_in_any_order(
        title in "\\PC{0,260}",
        names in prop::collection::vec("\\PC{1,40}", 1..8),
        turn in 0_usize..8,
    ) {
        let mut permuted = names.clone();
        permuted.reverse();
        let turn = turn % permuted.len();
        permuted.rotate_left(turn);
        let name = JobName::for_upload(&title, &release(), &only_owned(names));
        let reordered = JobName::for_upload(&title, &release(), &only_owned(permuted));

        prop_assert!(name.invariant_held(), "{name:?} is a trimmed run of safe characters");
        prop_assert!(name.as_str().len() <= 200, "{name:?} fits 200 bytes");
        prop_assert!(name.as_str().ends_with(']'), "{name:?} ends with its selection mark");
        prop_assert_eq!(name, reordered, "the order of the chosen files never changes the name");
    }
}

#[test]
fn a_one_file_trim_name_reads_the_release_tier() {
    let title = "Show.S03E04.Episode.Title.1080p.WEB-DL.H264-GRP";
    let name = JobName::for_upload(
        title,
        &release(),
        &only(&["Show.S03E04.Episode.Title.1080p.WEB-DL.H264-GRP.mkv"]),
    );

    assert_eq!(
        (
            cider_parser::parse(title).quality_tier(),
            cider_parser::episode_name_of(title),
        ),
        (
            cider_parser::parse(name.as_str()).quality_tier(),
            cider_parser::episode_name_of(name.as_str()),
        ),
        "the TV import reads the same quality and episode from the job's name: {name:?}",
    );
}

#[test]
fn a_multi_file_job_name_reads_as_the_pack_title() {
    let title = "Show.S03.1080p.WEB-DL";
    let name = JobName::for_upload(
        title,
        &release(),
        &only(&[
            "Show.S03E04.1080p.WEB-DL.mkv",
            "Show.S03E05.1080p.WEB-DL.mkv",
        ]),
    );

    assert_eq!(
        (
            cider_parser::parse(title).quality_tier(),
            cider_parser::episode_name_of(title),
        ),
        (
            cider_parser::parse(name.as_str()).quality_tier(),
            cider_parser::episode_name_of(name.as_str()),
        ),
        "the pack's quality and season read alike from the job's name: {name:?}",
    );
}

fn only(files: &[&str]) -> FileSelection {
    only_owned(files.iter().map(|file| (*file).to_owned()).collect())
}

fn only_owned(files: Vec<String>) -> FileSelection {
    FileSelection::Only(WantedFiles::new(files).expect("at least one file"))
}

fn release() -> Url {
    Url::parse("https://indexer.test/getnzb/123.nzb?apikey=secret").expect("url")
}

#[test]
fn transfer_progress_is_the_share_done_cut_to_thousandths() {
    let cases = [
        (0, 0),
        (5, 0),
        (20_972, 31_457),
        (4_294_984_896, 8_590_110_592),
        (10, 10),
        (11, 10),
        (u64::MAX, u64::MAX),
    ];

    assert_eq!(
        vec![0.0, 0.0, 0.666, 0.499, 1.0, 1.0, 1.0],
        cases
            .iter()
            .map(|(done, total)| transfer_progress(*done, *total))
            .collect::<Vec<f32>>(),
        "nothing of an empty total, cut down to a thousandth, never past all of it"
    );
}
