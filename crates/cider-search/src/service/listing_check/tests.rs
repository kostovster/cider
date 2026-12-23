use cider_core::{IndexerAuth, TrackerKind};
use cider_download::{FileSelection, WantedFiles};
use cider_storage::NewIndexer;
use cider_storage::test_util::{self, TestStorage, storage};
use jiff::Timestamp;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::album_match::ExpectedAlbum;
use crate::fixtures::{
    REDIRECT_MAGNET, animals, dialling_cache, mount_counted_nzb, mount_torrent_file, nzb_naming,
    pack_torrent_bytes, verified_at,
};
use crate::service::fixtures::{album_candidate, usenet_candidate};
use crate::service::{GrabFiles, ReleaseView, SearchService};

use super::VerifyFor;

fn whole_album() -> Vec<u8> {
    pack_torrent_bytes(
        "Animals",
        &[(&["01 - Track 1.flac"], 10), (&["02 - Track 2.flac"], 10)],
    )
}

// A `.torrent` holding only one of the album's tracks — too small to be it.
fn one_track() -> Vec<u8> {
    pack_torrent_bytes("Animals", &[(&["01 - Track 1.flac"], 10)])
}

async fn mount_counted_torrent(server: &MockServer, at_path: &str, bytes: Vec<u8>, times: u64) {
    Mock::given(method("GET"))
        .and(path(at_path))
        .respond_with(ResponseTemplate::new(200).set_body_raw(bytes, "application/x-bittorrent"))
        .expect(times)
        .mount(server)
        .await;
}

// The picker is offered every album-scoped candidate verification did not
// prove wrong, in rank order and unplanned: a torrent holding the album (a
// multi-disc rip included), a magnet on its name, and a torrent whose file
// list could not be read — only the torrent too small to be the album goes.
#[tokio::test]
async fn verify_album_candidates_offers_the_picker_every_candidate_not_proven_wrong() {
    use std::time::Duration;
    let TestStorage { storage, dir: _dir } = storage().await;
    let tracker = MockServer::start().await;
    mount_torrent_file(&tracker, "/whole.torrent", whole_album(), Duration::ZERO).await;
    mount_torrent_file(&tracker, "/singles.torrent", one_track(), Duration::ZERO).await;
    mount_torrent_file(
        &tracker,
        "/discs.torrent",
        pack_torrent_bytes(
            "Animals",
            &[
                (&["CD1", "01 - Track 1.flac"], 10),
                (&["CD2", "01 - Track 2.flac"], 10),
            ],
        ),
        Duration::ZERO,
    )
    .await;
    let at = |slug: &str| format!("{}/{slug}.torrent", tracker.uri());
    let whole = album_candidate("whole", &at("whole"));
    let magnet = album_candidate("magnet", "magnet:?xt=urn:btih:animals");
    let discs = album_candidate("discs", &at("discs"));
    let unserved = album_candidate("unserved", &at("unserved"));
    let candidates = vec![
        whole.clone(),
        album_candidate("singles", &at("singles")),
        magnet.clone(),
        discs.clone(),
        unserved.clone(),
    ];

    let kept = SearchService::new(&storage, dialling_cache())
        .verify_album_candidates(
            candidates,
            &animals(),
            verified_at(),
            None,
            VerifyFor::Picker,
        )
        .await;

    assert_eq!(
        vec![whole, magnet, discs, unserved],
        kept,
        "everything but the torrent too small to be the album is offered, in rank order",
    );
    storage.close().await;
}

// A grab never trusts a torrent it could not check: one whose fetch is
// still running when the budget runs out is dropped, and none is started
// after it. The pass answers at its budget, not when the slow tracker does.
#[tokio::test]
async fn verify_album_candidates_for_a_grab_drops_what_it_could_not_check_in_time() {
    use std::time::Duration;
    const BUDGET: Duration = Duration::from_secs(2);
    const STALL: Duration = Duration::from_secs(10);
    let TestStorage { storage, dir: _dir } = storage().await;
    let slow = MockServer::start().await;
    let prompt = MockServer::start().await;
    mount_torrent_file(&slow, "/stalled.torrent", whole_album(), STALL).await;
    mount_counted_torrent(&prompt, "/prompt.torrent", whole_album(), 0).await;
    let candidates = vec![
        album_candidate("stalled", &format!("{}/stalled.torrent", slow.uri())),
        album_candidate("prompt", &format!("{}/prompt.torrent", prompt.uri())),
    ];

    let started = std::time::Instant::now();
    let kept = SearchService::new(&storage, dialling_cache())
        .verify_album_candidates(
            candidates,
            &animals(),
            verified_at(),
            Some(BUDGET),
            VerifyFor::Grab,
        )
        .await;
    let elapsed = started.elapsed();

    assert!(
        kept.is_empty(),
        "nothing unchecked survives a grab's pass: {kept:?}"
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "the pass answers at its {BUDGET:?} budget, not after the {STALL:?} stall: took {elapsed:?}",
    );
    storage.close().await;
}

// An automatic grab takes the top candidate only, so its pass checks the
// candidates in rank order and stops at the first that holds the album: a
// torrent ranked below it is never fetched.
#[tokio::test]
async fn verify_album_candidates_for_a_grab_stops_at_the_first_torrent_holding_the_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tracker = MockServer::start().await;
    mount_counted_torrent(&tracker, "/singles.torrent", one_track(), 1).await;
    mount_counted_torrent(&tracker, "/whole.torrent", whole_album(), 1).await;
    mount_counted_torrent(&tracker, "/discs.torrent", whole_album(), 0).await;
    let at = |slug: &str| format!("{}/{slug}.torrent", tracker.uri());
    let whole = album_candidate("whole", &at("whole"));
    let candidates = vec![
        album_candidate("singles", &at("singles")),
        whole.clone(),
        album_candidate("discs", &at("discs")),
    ];

    let kept = SearchService::new(&storage, dialling_cache())
        .verify_album_candidates(candidates, &animals(), verified_at(), None, VerifyFor::Grab)
        .await;

    assert_eq!(
        vec![whole],
        kept,
        "the grab gets the first torrent holding the album and nothing below it",
    );
    // Each mock's `expect` verifies on drop: `discs` was never fetched.
    storage.close().await;
}

#[tokio::test]
async fn the_track_search_keeps_no_torrent_whose_track_file_its_retag_cannot_write() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tracker = MockServer::start().await;
    let listing = |track_file: &str| {
        pack_torrent_bytes(
            "Compilation",
            &[(&["01 - Another Song.flac"], 10), (&[track_file], 10)],
        )
    };
    mount_counted_torrent(&tracker, "/ogg.torrent", listing("02 - Track 2.ogg"), 1).await;
    mount_counted_torrent(&tracker, "/flac.torrent", listing("02 - Track 2.flac"), 1).await;
    let service = SearchService::new(&storage, dialling_cache());
    let track = ExpectedAlbum {
        track_titles: vec!["Track 2".to_owned()],
    };
    let track_search = |slug: &str| {
        service.verify(
            vec![album_candidate(
                slug,
                &format!("{}/{slug}.torrent", tracker.uri()),
            )],
            &track,
            verified_at(),
            None,
            super::Fit::Track,
            VerifyFor::Grab,
        )
    };

    let (ogg, flac) = (track_search("ogg").await, track_search("flac").await);

    assert_eq!(
        (Vec::new(), vec![Some("02 - Track 2.flac".to_owned())]),
        (
            ogg.into_iter()
                .map(|kept| kept.track_file)
                .collect::<Vec<_>>(),
            flac.into_iter()
                .map(|kept| kept.track_file)
                .collect::<Vec<_>>(),
        ),
        "the Ogg copy is not kept; the FLAC copy is, with its track file",
    );
    storage.close().await;
}

// The engine's pick passes over a copy its indexer reports no seeders for
// while a seeded one is left, so a grab's pass must not stop at an
// unseeded copy: it keeps looking and hands both on, in rank order.
#[tokio::test]
async fn verify_album_candidates_for_a_grab_looks_past_an_unseeded_copy() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let unseeded = ReleaseView {
        seeders: Some(0),
        ..album_candidate("unseeded", "magnet:?xt=urn:btih:unseeded")
    };
    let seeded = album_candidate("seeded", "magnet:?xt=urn:btih:seeded");

    let kept = SearchService::new(&storage, dialling_cache())
        .verify_album_candidates(
            vec![unseeded.clone(), seeded.clone()],
            &animals(),
            verified_at(),
            None,
            VerifyFor::Grab,
        )
        .await;

    assert_eq!(
        vec![unseeded, seeded],
        kept,
        "the pass goes on past the unseeded copy to the seeded one",
    );
    storage.close().await;
}

// Prowlarr and Jackett answer the link of a magnet-only tracker's release
// with a redirect to its magnet: a grab's pass takes that link on its name,
// as it would the magnet, and fetches nothing ranked below it.
#[tokio::test]
async fn verify_album_candidates_for_a_grab_keeps_a_torrent_link_redirecting_to_a_magnet() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/1/download"))
        .respond_with(ResponseTemplate::new(301).insert_header("location", REDIRECT_MAGNET))
        .expect(1)
        .mount(&tracker)
        .await;
    mount_counted_torrent(&tracker, "/whole.torrent", whole_album(), 0).await;
    let redirected = album_candidate("redirected", &format!("{}/1/download", tracker.uri()));
    let candidates = vec![
        redirected.clone(),
        album_candidate("whole", &format!("{}/whole.torrent", tracker.uri())),
    ];

    let kept = SearchService::new(&storage, dialling_cache())
        .verify_album_candidates(candidates, &animals(), verified_at(), None, VerifyFor::Grab)
        .await;

    assert_eq!(
        vec![redirected],
        kept,
        "the grab takes the link redirecting to a magnet on its name and checks nothing below it",
    );
    // Each mock's `expect` verifies on drop: `whole` was never fetched.
    storage.close().await;
}

// A pack is proven only by its file list, and a magnet has none: a
// `.torrent` link redirecting to a magnet is never a pack, in either pass.
#[tokio::test]
async fn verify_pack_candidates_drops_a_torrent_link_redirecting_to_a_magnet() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/1/download"))
        .respond_with(ResponseTemplate::new(301).insert_header("location", REDIRECT_MAGNET))
        .expect(2)
        .mount(&tracker)
        .await;
    let redirected = album_candidate("redirected", &format!("{}/1/download", tracker.uri()));
    let service = SearchService::new(&storage, dialling_cache());

    let mut kept = Vec::new();
    for purpose in [VerifyFor::Grab, VerifyFor::Picker] {
        kept.extend(
            service
                .verify_pack_candidates(
                    vec![redirected.clone()],
                    &animals(),
                    verified_at(),
                    None,
                    purpose,
                )
                .await,
        );
    }

    assert!(
        kept.is_empty(),
        "neither pass keeps the magnet as a pack: {kept:?}"
    );
    // The link's `expect(2)` verifies on drop: each pass fetched it once.
    storage.close().await;
}

#[tokio::test]
async fn verify_pack_candidates_keeps_only_packs_containing_the_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    mount_torrent_file(
        &server,
        "/pack.torrent",
        pack_torrent_bytes(
            "Pink Floyd Discography",
            &[
                (&["Wish You Were Here", "01 - Have a Cigar.flac"], 10),
                (&["Animals", "01 - Track 1.flac"], 10),
                (&["Animals", "02 - Track 2.flac"], 10),
            ],
        ),
        std::time::Duration::ZERO,
    )
    .await;
    mount_torrent_file(
        &server,
        "/other.torrent",
        pack_torrent_bytes("Other", &[(&["Meddle", "01 - Echoes.flac"], 10)]),
        std::time::Duration::ZERO,
    )
    .await;
    let pack = album_candidate("pack", &format!("{}/pack.torrent", server.uri()));
    let candidates = vec![
        pack.clone(),
        album_candidate("other", &format!("{}/other.torrent", server.uri())),
    ];

    let kept = SearchService::new(&storage, dialling_cache())
        .verify_pack_candidates(
            candidates,
            &animals(),
            verified_at(),
            None,
            VerifyFor::Picker,
        )
        .await;

    assert_eq!(
        vec![ReleaseView {
            files: GrabFiles::Pack(FileSelection::Only(
                WantedFiles::new(vec![
                    "Animals/01 - Track 1.flac".to_owned(),
                    "Animals/02 - Track 2.flac".to_owned(),
                ])
                .expect("the pack has files"),
            )),
            ..pack
        }],
        kept,
        "only the pack holding the album survives, a pack carrying the album's files",
    );
    storage.close().await;
}

// A Usenet release's http(s) link is its NZB, so neither pass fetches it
// as a `.torrent` for a file-list check (spending an indexer grab call on
// a fetch that can only fail): it is not a torrent candidate at all.
#[tokio::test]
async fn a_usenet_release_is_checked_through_its_nzb_never_as_a_torrent() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let indexer = MockServer::start().await;
    let other_album = nzb_naming(&["01 - Other 1.flac", "02 - Other 2.flac"]);
    mount_counted_nzb(&indexer, "/usenet.nzb", other_album, 2).await;
    mount_counted_torrent(&indexer, "/whole.torrent", whole_album(), 2).await;
    let usenet = usenet_candidate("usenet", &format!("{}/usenet.nzb", indexer.uri()));
    let whole = album_candidate("whole", &format!("{}/whole.torrent", indexer.uri()));
    let service = SearchService::new(&storage, dialling_cache());

    let mut kept = Vec::new();
    for purpose in [VerifyFor::Grab, VerifyFor::Picker] {
        kept.push(
            service
                .verify_album_candidates(
                    vec![usenet.clone(), whole.clone()],
                    &animals(),
                    verified_at(),
                    None,
                    purpose,
                )
                .await,
        );
    }

    assert_eq!(
        vec![vec![whole.clone()], vec![whole]],
        kept,
        "both passes read the NZB, which names another album, and keep the torrent",
    );
    // Each mock's `expect` verifies on drop: the NZB link was fetched once a pass,
    // never through the torrent fetch, which would refuse its bytes.
    storage.close().await;
}

#[tokio::test]
async fn verify_album_candidates_for_a_grab_keeps_an_nzb_whose_files_hold_the_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let indexer = MockServer::start().await;
    let body = nzb_naming(&["01 - Track 1.flac", "02 - Track 2.flac", "Animals.nfo"]);
    mount_counted_nzb(&indexer, "/animals.nzb", body.clone(), 1).await;
    let usenet = usenet_candidate("usenet", &format!("{}/animals.nzb", indexer.uri()));

    let kept = SearchService::new(&storage, dialling_cache())
        .verify_album_candidates(
            vec![usenet.clone()],
            &animals(),
            verified_at(),
            None,
            VerifyFor::Grab,
        )
        .await;

    assert_eq!(
        vec![ReleaseView {
            nzb: Some(bytes::Bytes::from(body)),
            ..usenet
        }],
        kept,
        "the NZB naming the album's files is kept, carrying the bytes its check read",
    );
    storage.close().await;
}

#[tokio::test]
async fn verify_album_candidates_for_a_grab_drops_an_nzb_whose_files_are_another_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let indexer = MockServer::start().await;
    mount_counted_nzb(
        &indexer,
        "/singles.nzb",
        nzb_naming(&["01 - Track 1.flac", "Animals.nfo"]),
        1,
    )
    .await;
    let usenet = usenet_candidate("usenet", &format!("{}/singles.nzb", indexer.uri()));

    let kept = SearchService::new(&storage, dialling_cache())
        .verify_album_candidates(
            vec![usenet],
            &animals(),
            verified_at(),
            None,
            VerifyFor::Grab,
        )
        .await;

    assert_eq!(
        Vec::<ReleaseView>::new(),
        kept,
        "an NZB whose files cannot hold the album is dropped",
    );
    storage.close().await;
}

#[tokio::test]
async fn verify_album_candidates_for_a_grab_keeps_an_archived_nzb_on_its_name() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let indexer = MockServer::start().await;
    let body = nzb_naming(&["animals.part01.rar", "animals.part02.rar", "animals.par2"]);
    mount_counted_nzb(&indexer, "/archived.nzb", body.clone(), 1).await;
    let usenet = usenet_candidate("usenet", &format!("{}/archived.nzb", indexer.uri()));

    let kept = SearchService::new(&storage, dialling_cache())
        .verify_album_candidates(
            vec![usenet.clone()],
            &animals(),
            verified_at(),
            None,
            VerifyFor::Grab,
        )
        .await;

    assert_eq!(
        vec![ReleaseView {
            nzb: Some(bytes::Bytes::from(body)),
            ..usenet
        }],
        kept,
        "an NZB naming no audio file is judged by its name, as a magnet is, and the grab \
             sends the bytes the check read",
    );
    storage.close().await;
}

#[tokio::test]
async fn verify_album_candidates_offers_the_picker_an_nzb_it_could_not_fetch_without_its_bytes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let indexer = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/failing.nzb"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&indexer)
        .await;
    mount_counted_nzb(
        &indexer,
        "/animals.nzb",
        nzb_naming(&["01 - Track 1.flac", "02 - Track 2.flac"]),
        1,
    )
    .await;
    let failing = usenet_candidate("failing", &format!("{}/failing.nzb", indexer.uri()));
    let held = usenet_candidate("held", &format!("{}/animals.nzb", indexer.uri()));

    let kept = SearchService::new(&storage, dialling_cache())
        .verify_album_candidates(
            vec![failing.clone(), held.clone()],
            &animals(),
            verified_at(),
            None,
            VerifyFor::Picker,
        )
        .await;

    assert_eq!(
        vec![failing, held],
        kept,
        "the picker is offered the NZB it could not read and the one holding the album, \
             neither carrying bytes, since a picker's views cross the wire",
    );
    storage.close().await;
}

#[test]
fn an_nzb_never_requested_counts_as_unchecked_never_as_unread() {
    let verdict = |dialled: bool, checked: super::Checked| super::ListingVerdict {
        rank: 0,
        checked,
        nzb: Some(super::NzbCheck {
            origin: "https://indexer.invalid".to_owned(),
            dialled,
        }),
    };
    let unread = || super::Checked::Unread(album_candidate("a", "https://indexer.invalid/a.nzb"));
    let mut checks = super::NzbChecks::default();

    for checked in [
        verdict(true, unread()),
        verdict(false, unread()),
        verdict(false, super::Checked::Refused),
        verdict(true, super::Checked::Wrong),
    ] {
        checks.count(&checked);
    }

    assert_eq!(
        (0, 1, 1, 2),
        (checks.kept, checks.wrong, checks.unread, checks.unchecked),
        "only a requested NZB counts among the outcomes that spend a download",
    );
}

#[tokio::test]
async fn nzb_and_torrent_fetches_share_the_candidate_budget() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let indexer = MockServer::start().await;
    let half = super::MAX_PACK_CANDIDATES / 2;
    let mut candidates = Vec::new();
    for index in 0..half {
        let slug = format!("nzb-{index}");
        mount_counted_nzb(
            &indexer,
            &format!("/{slug}.nzb"),
            nzb_naming(&["01 - Other 1.flac", "02 - Other 2.flac"]),
            1,
        )
        .await;
        candidates.push(usenet_candidate(
            &slug,
            &format!("{}/{slug}.nzb", indexer.uri()),
        ));
        let slug = format!("torrent-{index}");
        mount_counted_torrent(&indexer, &format!("/{slug}.torrent"), one_track(), 1).await;
        candidates.push(album_candidate(
            &slug,
            &format!("{}/{slug}.torrent", indexer.uri()),
        ));
    }
    mount_counted_nzb(
        &indexer,
        "/beyond.nzb",
        nzb_naming(&["01 - Track 1.flac", "02 - Track 2.flac"]),
        0,
    )
    .await;
    candidates.push(usenet_candidate(
        "beyond",
        &format!("{}/beyond.nzb", indexer.uri()),
    ));

    let kept = SearchService::new(&storage, dialling_cache())
        .verify_album_candidates(candidates, &animals(), verified_at(), None, VerifyFor::Grab)
        .await;

    assert_eq!(
        Vec::<ReleaseView>::new(),
        kept,
        "a grab's pass fetches MAX_PACK_CANDIDATES lists of either kind and none past them",
    );
    // Each mock's `expect` verifies on drop: the candidate past the budget was never fetched.
    storage.close().await;
}

// A blocklisted candidate is never grabbed, so a grab's pass does not fetch
// it; it keeps its place, so a search whose releases are all blocklisted
// still reads as one.
#[tokio::test]
async fn verify_album_candidates_for_a_grab_does_not_fetch_a_blocklisted_torrent() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tracker = MockServer::start().await;
    mount_counted_torrent(&tracker, "/retired.torrent", whole_album(), 0).await;
    mount_counted_torrent(&tracker, "/whole.torrent", whole_album(), 1).await;
    let at = |slug: &str| format!("{}/{slug}.torrent", tracker.uri());
    let retired = ReleaseView {
        blocklisted: true,
        ..album_candidate("retired", &at("retired"))
    };
    let whole = album_candidate("whole", &at("whole"));

    let kept = SearchService::new(&storage, dialling_cache())
        .verify_album_candidates(
            vec![retired.clone(), whole.clone()],
            &animals(),
            verified_at(),
            None,
            VerifyFor::Grab,
        )
        .await;

    assert_eq!(
        vec![retired, whole],
        kept,
        "the blocklisted release keeps its place unfetched ahead of the verified one",
    );
    storage.close().await;
}

// The picker checks every tracker's candidates at once, so one tracker
// stalling past the budget holds up none of the others; the release it
// could not check in time is still offered — the operator chooses — while
// the other tracker's torrent too small to be the album is proven wrong.
#[tokio::test]
async fn verify_album_candidates_offers_the_picker_what_it_could_not_check_in_time() {
    use std::time::Duration;
    const BUDGET: Duration = Duration::from_secs(2);
    const STALL: Duration = Duration::from_secs(10);
    let TestStorage { storage, dir: _dir } = storage().await;
    let slow = MockServer::start().await;
    let prompt = MockServer::start().await;
    mount_torrent_file(&slow, "/stalled.torrent", whole_album(), STALL).await;
    mount_counted_torrent(&prompt, "/whole.torrent", whole_album(), 1).await;
    mount_counted_torrent(&prompt, "/singles.torrent", one_track(), 1).await;
    let stalled = album_candidate("stalled", &format!("{}/stalled.torrent", slow.uri()));
    let whole = album_candidate("whole", &format!("{}/whole.torrent", prompt.uri()));
    let candidates = vec![
        stalled.clone(),
        whole.clone(),
        album_candidate("singles", &format!("{}/singles.torrent", prompt.uri())),
    ];

    let started = std::time::Instant::now();
    let kept = SearchService::new(&storage, dialling_cache())
        .verify_album_candidates(
            candidates,
            &animals(),
            verified_at(),
            Some(BUDGET),
            VerifyFor::Picker,
        )
        .await;
    let elapsed = started.elapsed();

    assert_eq!(
        vec![stalled, whole],
        kept,
        "the unchecked release is offered and the proven-wrong one is not",
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "the picker answers at its {BUDGET:?} budget, not after the {STALL:?} stall: took {elapsed:?}",
    );
    storage.close().await;
}

// The picker still offers a release it could not check, but not one whose
// `.torrent` URL the egress policy refuses: no grab of it could ever be
// fetched, so offering it would only set the operator up for a refusal.
#[tokio::test]
async fn verify_album_candidates_never_offers_a_torrent_the_egress_policy_refuses() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tracker = MockServer::start().await;
    mount_counted_torrent(&tracker, "/whole.torrent", whole_album(), 0).await;
    let magnet = album_candidate("magnet", "magnet:?xt=urn:btih:animals");
    let candidates = vec![
        album_candidate("whole", &format!("{}/whole.torrent", tracker.uri())),
        magnet.clone(),
    ];

    let kept = SearchService::new(&storage, crate::AdapterCache::default())
        .verify_album_candidates(
            candidates,
            &animals(),
            verified_at(),
            None,
            VerifyFor::Picker,
        )
        .await;

    assert_eq!(
        vec![magnet],
        kept,
        "the loopback .torrent is refused without the private-egress opt-in",
    );
    // The tracker's `expect(0)` verifies on drop: nothing was dialled.
    storage.close().await;
}

// With the budget already spent nothing is fetched; a grab keeps only what
// needs no fetch — the magnet — and the picker still offers the unchecked
// torrent beside it.
#[tokio::test]
async fn verify_album_candidates_fetches_nothing_once_the_budget_is_spent() {
    use std::time::Duration;
    let TestStorage { storage, dir: _dir } = storage().await;
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&tracker)
        .await;
    let whole = album_candidate("whole", &format!("{}/whole.torrent", tracker.uri()));
    let magnet = album_candidate("magnet", "magnet:?xt=urn:btih:animals");
    let service = SearchService::new(&storage, dialling_cache());

    for (purpose, expected) in [
        (VerifyFor::Grab, vec![magnet.clone()]),
        (VerifyFor::Picker, vec![whole.clone(), magnet.clone()]),
    ] {
        let kept = service
            .verify_album_candidates(
                vec![whole.clone(), magnet.clone()],
                &animals(),
                verified_at(),
                Some(Duration::ZERO),
                purpose,
            )
            .await;
        assert_eq!(expected, kept, "what {purpose:?} keeps from a spent budget");
    }
    // The tracker's `expect(0)` verifies on drop: no fetch was started.
    storage.close().await;
}

// A deadline too far off to add to the clock is no deadline, not a panic.
#[tokio::test]
async fn verify_album_candidates_treats_an_unrepresentable_deadline_as_none() {
    use std::time::Duration;
    let TestStorage { storage, dir: _dir } = storage().await;
    let tracker = MockServer::start().await;
    mount_torrent_file(
        &tracker,
        "/whole.torrent",
        pack_torrent_bytes(
            "Animals",
            &[(&["01 - Track 1.flac"], 10), (&["02 - Track 2.flac"], 10)],
        ),
        Duration::ZERO,
    )
    .await;
    let whole = album_candidate("whole", &format!("{}/whole.torrent", tracker.uri()));

    let kept = SearchService::new(&storage, dialling_cache())
        .verify_album_candidates(
            vec![whole.clone()],
            &animals(),
            Timestamp::from_second(10_000).expect("timestamp"),
            Some(Duration::MAX),
            VerifyFor::Grab,
        )
        .await;

    assert_eq!(
        vec![whole],
        kept,
        "the torrent is verified as with no deadline"
    );
    storage.close().await;
}

// One pass builds a cookie tracker's adapter once, so every candidate it
// serves shares one session and one rate limit: two of its releases cost a
// single login, not one each — the burst that trips captchas and lockouts.
#[tokio::test]
async fn verify_album_candidates_logs_in_to_a_cookie_tracker_once_per_pass() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tracker = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/forum/login.php"))
        .respond_with(
            ResponseTemplate::new(302)
                .append_header("location", "/forum/index.php")
                .append_header("set-cookie", "bb_session=fresh; Path=/; HttpOnly")
                .append_header("set-cookie", "bb_ssl=1; Path=/"),
        )
        .expect(1)
        .mount(&tracker)
        .await;
    Mock::given(method("GET"))
        .and(path("/forum/dl.php"))
        .and(header("cookie", "bb_session=fresh; bb_ssl=1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(whole_album(), "application/x-bittorrent"),
        )
        .expect(2)
        .mount(&tracker)
        .await;
    let indexer_id = storage
        .indexers()
        .create(&NewIndexer {
            auth: IndexerAuth::FormLogin(cider_core::FormLoginCredential::new(
                "alice".to_owned(),
                "hunter2".to_owned(),
            )),
            ..test_util::new_indexer(
                "rut",
                TrackerKind::Rutracker,
                &format!("{}/", tracker.uri()),
                &[2040],
            )
        })
        .await
        .expect("create the form-login tracker")
        .id;
    let first = album_candidate("first", &format!("{}/forum/dl.php?t=1", tracker.uri()));
    let second = album_candidate("second", &format!("{}/forum/dl.php?t=2", tracker.uri()));

    let kept = SearchService::new(&storage, dialling_cache())
        .verify_album_candidates(
            vec![first.clone(), second.clone()],
            &animals(),
            verified_at(),
            None,
            VerifyFor::Picker,
        )
        .await;

    assert_eq!(
        vec![first, second],
        kept,
        "both releases are verified through the one session",
    );
    assert!(
        storage
            .tracker_sessions()
            .get(indexer_id)
            .await
            .expect("the session read succeeds")
            .is_some(),
        "the session the pass logged in with is kept for the next fetch",
    );
    // The login mock's `expect(1)` verifies on drop: one login for both.
    storage.close().await;
}

// Every candidate's URL is judged before anything else, so the picker never
// offers a `.torrent` no grab could fetch, even one the pass never reaches:
// here the budget is already spent, and the last refused URL is also past
// the candidate cap.
#[tokio::test]
async fn verify_album_candidates_never_offers_a_refused_torrent_it_did_not_reach() {
    use std::time::Duration;
    const REFUSED: &str = "http://169.254.169.254/animals.torrent";
    let TestStorage { storage, dir: _dir } = storage().await;
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&tracker)
        .await;
    let permitted: Vec<ReleaseView> = (0..super::MAX_PACK_CANDIDATES)
        .map(|index| {
            album_candidate(
                &format!("lan-{index}"),
                &format!("{}/{index}.torrent", tracker.uri()),
            )
        })
        .collect();
    let candidates = std::iter::once(album_candidate("metadata", REFUSED))
        .chain(permitted.iter().cloned())
        .chain(std::iter::once(album_candidate("past-the-cap", REFUSED)))
        .collect();

    let kept = SearchService::new(&storage, dialling_cache())
        .verify_album_candidates(
            candidates,
            &animals(),
            verified_at(),
            Some(Duration::ZERO),
            VerifyFor::Picker,
        )
        .await;

    assert_eq!(
        permitted, kept,
        "only the URLs the policy permits are offered unchecked",
    );
    // The tracker's `expect(0)` verifies on drop: the spent budget fetched nothing.
    storage.close().await;
}

// When no single indexer owns a `.torrent`'s host — two enabled indexers
// share it — no session may be applied, so nothing is fetched there: a grab
// drops the candidate it could not read, and the picker offers it unread.
#[tokio::test]
async fn verify_album_candidates_fetches_nothing_from_a_host_two_indexers_share() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tracker = MockServer::start().await;
    mount_counted_torrent(&tracker, "/whole.torrent", whole_album(), 0).await;
    for name in ["first", "second"] {
        storage
            .indexers()
            .create(&test_util::new_indexer(
                name,
                TrackerKind::Torznab,
                &format!("{}/api", tracker.uri()),
                &[3040],
            ))
            .await
            .expect("create an indexer on the shared host");
    }
    let shared = album_candidate("shared", &format!("{}/whole.torrent", tracker.uri()));
    let service = SearchService::new(&storage, dialling_cache());

    for (purpose, expected) in [
        (VerifyFor::Grab, Vec::new()),
        (VerifyFor::Picker, vec![shared.clone()]),
    ] {
        let kept = service
            .verify_album_candidates(
                vec![shared.clone()],
                &animals(),
                verified_at(),
                None,
                purpose,
            )
            .await;
        assert_eq!(
            expected, kept,
            "what {purpose:?} keeps from a host no single indexer owns",
        );
    }
    // The tracker's `expect(0)` verifies on drop: nothing was fetched.
    storage.close().await;
}
