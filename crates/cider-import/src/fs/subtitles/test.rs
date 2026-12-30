use std::fs;

use tempfile::TempDir;

use crate::fs::FileOpError;
use crate::fs::test::{roots, write};

use super::move_subtitles;

#[tokio::test]
async fn a_subtitle_follows_its_video_unless_its_new_name_holds_another_file() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("copy/Heat.1995.mkv");
    let to = root.path().join("Heat (1995)/Heat (1995).mkv");
    write(&to, b"video");
    write(&from.with_extension("en.srt"), b"english");
    write(&from.with_extension("fr.srt"), b"same");
    write(&to.with_extension("fr.srt"), b"same");
    write(&from.with_extension("de.srt"), b"german");
    write(&to.with_extension("de.srt"), b"another");
    fs::create_dir_all(from.with_extension("es.srt")).expect("a folder named like one");

    let settled = move_subtitles(roots(&[&root]), from.clone(), to.clone())
        .await
        .expect("the subtitles settle");

    assert_eq!(
        (false, b"english".to_vec(), false, true, true),
        (
            settled,
            fs::read(to.with_extension("en.srt")).expect("the subtitle moved"),
            from.with_extension("fr.srt").exists(),
            from.with_extension("de.srt").exists(),
            from.with_extension("es.srt").is_dir(),
        ),
        "a free name takes the subtitle, an identical one deletes it, another file keeps \
             it where it is, and a folder is no subtitle",
    );
}

#[tokio::test]
async fn a_subtitle_cider_made_follows_the_video_of_its_stem_alone() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Heat.1995.mkv");
    let to = root.path().join("Heat (1995).mkv");
    write(&to, b"video");
    write(&from.with_extension("cider.bg.srt"), b"its own");
    write(&from.with_extension("Extended.mkv"), b"another video");
    write(
        &from.with_extension("Extended.cider.bg.srt"),
        b"the other's",
    );
    write(&from.with_extension("Extended.de.srt"), b"somebody's");

    let settled = move_subtitles(roots(&[&root]), from.clone(), to.clone())
        .await
        .expect("the subtitles settle");

    assert_eq!(
        (true, true, true, true, false),
        (
            settled,
            to.with_extension("cider.bg.srt").exists(),
            from.with_extension("Extended.cider.bg.srt").exists(),
            to.with_extension("Extended.de.srt").exists(),
            to.with_extension("Extended.cider.bg.srt").exists(),
        ),
        "(settled, its own follows, the other video's stays, somebody's goes by the prefix, \
         nothing of the other's comes along)",
    );
}

#[tokio::test]
async fn a_subtitle_cider_made_stays_with_a_video_of_its_stem_that_stands() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Heat.1995.mkv");
    let to = root.path().join("Heat (1995).mkv");
    write(&to, b"video");
    write(&from.with_extension("mp4"), b"another cut");
    write(&from.with_extension("cider.bg.srt"), b"cider's");
    write(&from.with_extension("de.srt"), b"somebody's");

    let settled = move_subtitles(roots(&[&root]), from.clone(), to.clone())
        .await
        .expect("the subtitles settle");

    assert_eq!(
        (true, true, true),
        (
            settled,
            from.with_extension("cider.bg.srt").exists(),
            to.with_extension("de.srt").exists(),
        ),
        "(settled, cider's stays with the standing video, somebody's follows)",
    );
}

#[tokio::test]
async fn a_subtitle_named_outside_every_root_is_refused() {
    let root = TempDir::new().expect("root");
    let outside = TempDir::new().expect("outside");
    let from = root.path().join("copy/Heat.1995.mkv");
    let to = outside.path().join("Heat (1995)/Heat (1995).mkv");
    write(&to, b"video");
    write(&from.with_extension("en.srt"), b"english");

    let refused = move_subtitles(roots(&[&root]), from.clone(), to)
        .await
        .expect_err("the destination lies outside every root");

    assert_eq!(
        (true, true),
        (
            matches!(refused, FileOpError::OutsideLibrary { .. }),
            from.with_extension("en.srt").exists(),
        ),
        "an OutsideLibrary refusal, with the subtitle still where it lay",
    );
}
