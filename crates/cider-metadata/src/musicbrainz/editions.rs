//! Which release of a release group is its standard edition, the one an album's
//! tracks are read from.

use std::collections::HashMap;

use super::MusicBrainzProvider;
use super::wire::{MbRelease, RELEASE_STATUS_OFFICIAL};

const FORMAT_DIGITAL_MEDIA: &str = "Digital Media";
// Substring every compact-disc medium format carries (`CD`, `Enhanced CD`, `CD-R`, `SHM-CD`, `Hybrid SACD`).
const FORMAT_CD: &str = "CD";
const FULL_DATE_LEN: usize = "YYYY-MM-DD".len();
// `~` sorts after every digit and `-`.
const DATE_KEY_PAD: char = '~';

impl MusicBrainzProvider {
    // The releases that list a track, the standard edition first: the best tier
    // by Official status, then all-CD or digital media, then no variant marking
    // (`MbRelease::is_variant`); within a tier the most common track count, then
    // the earliest date, then the lowest MBID. A vinyl pressing re-slots a
    // one-disc album onto sides and a deluxe or box edition adds tracks, so
    // neither defines the album's tracklist while an unmarked CD or digital
    // edition exists; a marked CD or digital edition outranks unmarked vinyl.
    pub(super) fn rank_editions(releases: &[MbRelease]) -> Vec<&MbRelease> {
        let mut listed: Vec<&MbRelease> = releases
            .iter()
            .filter(|release| 0 < release.track_count())
            .collect();
        let mut count_frequency: HashMap<(PickTier, u32), usize> = HashMap::new();
        for release in &listed {
            *count_frequency
                .entry((release.tier(), release.track_count()))
                .or_default() += 1;
        }
        let frequency = |release: &MbRelease| {
            count_frequency
                .get(&(release.tier(), release.track_count()))
                .copied()
                .unwrap_or_default()
        };
        listed.sort_by(|a, b| {
            a.tier()
                .cmp(&b.tier())
                .then_with(|| frequency(b).cmp(&frequency(a)))
                .then_with(|| a.date_key().cmp(&b.date_key()))
                .then_with(|| a.id.cmp(&b.id))
        });
        listed
    }
}

impl MbRelease {
    fn track_count(&self) -> u32 {
        self.media
            .iter()
            .fold(0, |sum, medium| sum.saturating_add(medium.track_count))
    }

    fn tier(&self) -> PickTier {
        let cd_or_digital = !self.media.is_empty()
            && self.media.iter().all(|medium| {
                medium.format.as_deref().is_some_and(|format| {
                    format == FORMAT_DIGITAL_MEDIA || format.contains(FORMAT_CD)
                })
            });
        PickTier {
            not_official: self.status.as_deref() != Some(RELEASE_STATUS_OFFICIAL),
            not_cd_or_digital: !cd_or_digital,
            variant: self.is_variant(),
        }
    }

    // The marking itself decides, not a vocabulary of edition words, which would miss the open-ended ones (`Unmixed`, `Streaming version`).
    fn is_variant(&self) -> bool {
        let disambiguated = self
            .disambiguation
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty());
        let retitled = self.release_group.as_ref().is_some_and(|group| {
            cider_core::clean_title(&self.title).to_lowercase()
                != cider_core::clean_title(&group.title).to_lowercase()
        });
        disambiguated || retitled
    }

    // A partial date (`1998`, `1998-10`) pads past every full date it covers, and a missing date sorts last, so a dated standard edition is never outranked by a vaguer entry of the same year.
    fn date_key(&self) -> String {
        let date = self.date.as_deref().unwrap_or_default();
        let mut key = date.to_owned();
        key.extend(std::iter::repeat_n(
            DATE_KEY_PAD,
            FULL_DATE_LEN.saturating_sub(date.len()),
        ));
        key
    }
}

// The least tier is best. Each field is `true` when the release falls short on it, and an earlier field outweighs every later one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct PickTier {
    not_official: bool,
    not_cd_or_digital: bool,
    variant: bool,
}

#[cfg(test)]
mod test {
    use cider_core::{EditionSummary, Editions};
    use wiremock::MockServer;

    use crate::MusicMetadataProviderCore;
    use crate::musicbrainz::test::{
        RELEASE_MBID, RELEASE_MBID_B, RG_MBID, assert_album_tracks_from, browse_fixture,
        browse_page, mbid, mount_browse_page, mount_release_detail, provider_for,
        single_artist_release_body,
    };

    async fn assert_canonical_pick(fixture: &str, page_rows: usize, expected: &str) {
        let server = MockServer::start().await;
        let body = browse_fixture(fixture);
        let releases = body["releases"]
            .as_array()
            .expect("a browse fixture lists its releases");
        for (page, rows) in releases.chunks(page_rows).enumerate() {
            let page_body = serde_json::json!({
                "release-count": body["release-count"],
                "release-offset": page * page_rows,
                "releases": rows
            });
            mount_browse_page(&server, page * page_rows, page_body).await;
        }
        mount_release_detail(&server, expected, single_artist_release_body(), 1).await;
        assert_album_tracks_from(&provider_for(&server), expected).await;
    }

    #[tokio::test]
    async fn canonical_pick_ignores_a_punctuation_only_title_difference() {
        let server = MockServer::start().await;
        let page = browse_page(
            "Classics Vol. 1",
            &[
                (RELEASE_MBID_B, "Classics Vol. 1", "2001-01-01"),
                (RELEASE_MBID, "Classics Vol.1", "2000-01-01"),
            ],
        );
        mount_browse_page(&server, 0, page).await;
        mount_release_detail(&server, RELEASE_MBID, single_artist_release_body(), 1).await;
        assert_album_tracks_from(&provider_for(&server), RELEASE_MBID).await;
    }

    #[tokio::test]
    async fn canonical_pick_prefers_a_marked_digital_edition_over_unmarked_vinyl() {
        let server = MockServer::start().await;
        let mut page = browse_page(
            "Late Night Blues",
            &[
                (RELEASE_MBID_B, "Late Night Blues", "1999-01-01"),
                (
                    RELEASE_MBID,
                    "Late Night Blues (Original 12\" Version)",
                    "2000-01-05",
                ),
            ],
        );
        page["releases"][0]["media"][0]["format"] = serde_json::json!("12\" Vinyl");
        page["releases"][1]["media"][0]["format"] = serde_json::json!("Digital Media");
        mount_browse_page(&server, 0, page).await;
        mount_release_detail(&server, RELEASE_MBID, single_artist_release_body(), 1).await;
        assert_album_tracks_from(&provider_for(&server), RELEASE_MBID).await;
    }

    // Robert Hood — *Minimal Nation*: the 1994 2×12" vinyl (8 tracks) is listed first.
    #[tokio::test]
    async fn canonical_pick_prefers_cd_or_digital_over_vinyl_listed_first() {
        assert_canonical_pick(
            "release_browse_vinyl_first",
            100,
            "a5d86c3b-3f40-469c-be2a-bfee835c3fb4",
        )
        .await;
    }

    // The standard edition is the most common 11-track one, earliest dated.
    #[tokio::test]
    async fn canonical_pick_skips_a_deluxe_edition_listed_first() {
        assert_canonical_pick(
            "release_browse_deluxe_first",
            100,
            "4013fc21-7221-437c-8a66-f1509f5ac84c",
        )
        .await;
    }

    // The standard edition is the unmarked, mixed 22-track CD.
    #[tokio::test]
    async fn canonical_pick_skips_a_disambiguated_release() {
        assert_canonical_pick(
            "release_browse_disambiguated_first",
            100,
            "94a75bed-0d21-46d1-81b2-e8ffffb581b7",
        )
        .await;
    }

    // The standard edition carries the release group's own title.
    #[tokio::test]
    async fn canonical_pick_skips_a_release_titled_beyond_its_group() {
        assert_canonical_pick(
            "release_browse_retitled_first",
            100,
            "e2349c7f-83cb-4ebc-9d41-e67acbe81aa3",
        )
        .await;
    }

    // The standard edition is the 13 tracks most of the group carries, earliest dated.
    #[tokio::test]
    async fn canonical_pick_prefers_the_most_common_track_count_over_the_earliest() {
        assert_canonical_pick(
            "release_browse_bonus_edition_earliest",
            100,
            "9994f7b6-0ef6-42fa-b813-339fdd2c90b8",
        )
        .await;
    }

    // Fatboy Slim — *You've Come a Long Way, Baby*: 33 releases, past the 25 a release-group lookup lists.
    #[tokio::test]
    async fn canonical_pick_pages_through_every_release() {
        assert_canonical_pick(
            "release_browse_over_lookup_cap",
            20,
            "bea082e9-f79d-31d6-8497-f280defb6775",
        )
        .await;
    }

    #[tokio::test]
    async fn canonical_pick_falls_back_to_a_non_official_release() {
        assert_canonical_pick(
            "release_browse_no_official",
            100,
            "148d4ceb-1ec7-4587-b314-b0115846c604",
        )
        .await;
    }

    #[tokio::test]
    async fn release_group_editions_lists_every_release_and_the_standard_pick() {
        let server = MockServer::start().await;
        mount_browse_page(&server, 0, browse_fixture("release_browse_home")).await;

        let editions = provider_for(&server)
            .release_group_editions(&mbid(RG_MBID))
            .await
            .expect("the browse reads");

        let edition = |id: &str, media: &[u32]| EditionSummary {
            id: mbid(id),
            media_track_counts: media.to_vec(),
        };
        assert_eq!(
            Editions::new(vec![
                edition("0f34c5c5-d445-4988-9ac6-5c4d9a3ca807", &[12]),
                edition("82f07beb-9e17-43b7-95a1-c29c8ffeb92e", &[12]),
                edition("90196b13-a32c-4d7c-b487-af413a668e91", &[12]),
                edition("24036e7c-ef22-40db-a688-d30f2b9f4b44", &[12, 6]),
                edition("a0ac90bb-28ba-40d5-a5c1-cbb7876f1819", &[18]),
                edition("35b74978-7991-45f4-945f-8c94c2114f05", &[7, 6]),
            ]),
            editions,
            "Home's six releases, the canonical pick 0f34c5c5 first, then the other unmarked \
             CD and digital ones, the marked ones and the vinyl",
        );
    }
}
