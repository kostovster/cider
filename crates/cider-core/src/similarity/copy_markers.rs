use std::ops::Range;

// Unambiguous wherever they appear in a title — no feature is called "the making of" — so they disqualify at any position **and past any exemption**.
const PROMO_PHRASE_MARKERS: &[&str] = &[
    "making of",
    "behind the scenes",
    "bonus features",
    "bonus disc",
    "bonus content",
    "deleted scenes",
    "opening logos",
    "digital cinema endings",
    "press junket",
    "red carpet",
    "official trailer",
    "official teaser",
    "official clip",
    "official featurette",
];

// Each is an ordinary word a real title may own at any position ("Trailer Park Boys", "The Interview", "Extras"), so a bare position rule cannot tell a companion reel from a feature.
const PROMO_WORD_MARKERS: &[&str] = &[
    "trailer",
    "trailers",
    "teaser",
    "teasers",
    "featurette",
    "featurettes",
    "bloopers",
    "outtakes",
    "extras",
    "sample",
    "promo",
    "clip",
    "clips",
    "interview",
    "interviews",
];

/// Whether `release_title` advertises promo or companion content
/// — the check for a caller that knows what it is
/// acquiring.
///
/// A word marker *inside an occurrence of* the target's own title never fires.
/// Phrase markers fire wherever they
/// appear — no feature is called "the making of".
///
/// `targets` is every title the release may legitimately be named after: the
/// library/movie/series title, plus the episode or track titles a file name can
/// carry. An empty [`TargetTitles`] makes this the
/// position rule alone.
#[must_use]
pub fn is_promo_content_for_target(release_title: &str, targets: &TargetTitles) -> bool {
    let tokens = super::title_tokens(release_title);
    let owned = targets.owned_positions(&tokens);
    carries_phrase_marker(&tokens)
        || tokens
            .iter()
            .enumerate()
            .skip(1)
            .any(|(position, token)| is_word_marker(token) && !owned[position])
}

/// The titles a release may legitimately be named after, folded to tokens once.
///
/// Two reasons this is a type rather than a `&[&str]`. The fold is the expensive
/// half of the exemption and does not vary per candidate, so a search folds its
/// targets once instead of once per release. And the exemption is **positional**
/// — see `Self::owned_positions` — which needs the target's tokens as a *run*,
/// not as a bag of words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetTitles(Vec<Vec<String>>);

impl TargetTitles {
    /// Fold `titles` into comparable token runs, dropping any that fold to
    /// nothing (an empty or punctuation-only title exempts nothing).
    #[must_use]
    pub fn new<I, T>(titles: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: AsRef<str>,
    {
        Self(
            titles
                .into_iter()
                .map(|title| super::title_tokens(title.as_ref()))
                .filter(|tokens| !tokens.is_empty())
                .collect(),
        )
    }

    /// Whether this names no title at all — a free-text search.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn owned_positions(&self, release: &[String]) -> Vec<bool> {
        owned_by(&self.0, release)
    }

    fn owned_positions_joining_3d(&self, release: &[String]) -> Vec<bool> {
        let joined: Vec<Vec<String>> = self.0.iter().cloned().map(join_3d).collect();
        owned_by(&joined, release)
    }
}

// Positional rather than a set membership test, because a target that owns a marker word would otherwise disarm that word *everywhere* in the name.
fn owned_by(targets: &[Vec<String>], release: &[String]) -> Vec<bool> {
    let mut owned = vec![false; release.len()];
    for tokens in targets {
        if release.len() < tokens.len() {
            continue;
        }
        for start in 0..=(release.len() - tokens.len()) {
            // Matching titles loosely here would hand the exemption to any release that merely resembles the target.
            if release[start..start + tokens.len()] == tokens[..] {
                for slot in &mut owned[start..start + tokens.len()] {
                    *slot = true;
                }
            }
        }
    }
    owned
}

/// Whether `release_title` advertises promo or companion content, for a caller
/// with no known target.
///
/// A word marker fires only *past* `parsed_title` — the leading run of the
/// release name that reads as its title, which the caller recovers with
/// `cider_parser::title_of`. That run ends at the **year or the first quality
/// tag**, and at nothing else: a `SxxEyy` marker does **not** end it.
/// Phrase markers
/// still fire anywhere.
///
/// **Accepted residual: a name with neither a year nor a quality tag has no
/// boundary, so this rule is a no-op for it.**
#[must_use]
pub fn is_promo_content_past_title(release_title: &str, parsed_title: &str) -> bool {
    let tokens = super::title_tokens(release_title);
    let boundary = past_title_boundary(parsed_title);
    carries_phrase_marker(&tokens)
        || tokens
            .iter()
            .skip(boundary)
            .any(|token| is_word_marker(token))
}

// The first token past the release's own title run; token 0 is never past it.
fn past_title_boundary(parsed_title: &str) -> usize {
    super::title_tokens(parsed_title).len().max(1)
}

fn carries_phrase_marker(tokens: &[String]) -> bool {
    let padded = format!(" {} ", tokens.join(" "));
    PROMO_PHRASE_MARKERS
        .iter()
        .any(|marker| padded.contains(&format!(" {marker} ")))
}

fn is_word_marker(token: &str) -> bool {
    PROMO_WORD_MARKERS.contains(&token)
}

// Each names a disc image (a whole disc's file tree or image, which no import takes) or a 3D copy, the two copy forms cider never picks. A bare `sbs` is left out: it is also the Australian broadcaster's source tag.
const DISC_IMAGE_OR_3D_MARKERS: &[&[&str]] = &[
    &["bd25"],
    &["bd50"],
    &["bd66"],
    &["bd100"],
    &["bdmv"],
    &["iso"],
    &["dvd5"],
    &["dvd9"],
    &["dvdr"],
    &["dvd", "r"],
    &["3d"],
    &["mvc"],
    &["hsbs"],
    &["half", "sbs"],
    &["h", "sbs"],
    &["full", "sbs"],
    &["hou"],
    &["half", "ou"],
    &["h", "ou"],
    &["full", "ou"],
];

// A whole disc set, read only in a name naming no `ENCODE_CODECS`: an encoded season pack is written `S01.Complete.BluRay.1080p.x264` too.
const DISC_SET_MARKERS: &[&[&str]] = &[
    &["complete", "bluray"],
    &["complete", "blu", "ray"],
    &["complete", "uhd", "bluray"],
    &["complete", "uhd", "blu", "ray"],
];

const ENCODE_CODECS: &[&[&str]] = &[
    &["x264"],
    &["x265"],
    &["h264"],
    &["h265"],
    &["h", "264"],
    &["h", "265"],
];

/// Whether `release_title` names a disc image or a 3D copy, for a caller that
/// knows what it is acquiring.
///
/// A marker at the name's first word, inside an occurrence of a target's own
/// title or in the release group never fires, so a title owning the word
/// (*ISO*, *3D Man*, *Jaws 3-D*) is kept.
#[must_use]
pub fn is_disc_image_or_3d_for_target(release_title: &str, targets: &TargetTitles) -> bool {
    let release = FoldedRelease::new(release_title, |text| join_3d(super::title_tokens(text)));
    let owned = targets.owned_positions_joining_3d(&release.tokens);
    release
        .markers()
        .any(|marker| 0 < marker.start && !owned[marker].contains(&true))
}

/// Whether `release_title` names a disc image or a 3D copy, for a caller with
/// no known target.
///
/// A marker fires only past `parsed_title`, the release's own title run, and
/// never in the release group; a name with neither a year nor a quality tag
/// has no such boundary, so this is a no-op for it.
#[must_use]
pub fn is_disc_image_or_3d_past_title(release_title: &str, parsed_title: &str) -> bool {
    let release = FoldedRelease::new(release_title, super::title_tokens);
    let boundary = past_title_boundary(parsed_title);
    release.markers().any(|marker| boundary <= marker.start)
}

// A release name folded for the disc-or-3D markers, with where its release group starts.
struct FoldedRelease {
    tokens: Vec<String>,
    group_start: usize,
}

impl FoldedRelease {
    fn new(release_title: &str, fold: fn(&str) -> Vec<String>) -> Self {
        let tokens = fold(release_title);
        let group_len = release_group(release_title).map_or(0, |group| fold(group).len());
        Self {
            group_start: tokens.len().saturating_sub(group_len),
            tokens,
        }
    }

    fn markers(&self) -> impl Iterator<Item = Range<usize>> + use<'_> {
        let disc_sets: &[&[&str]] = if occurrences(&self.tokens, ENCODE_CODECS).next().is_some() {
            &[]
        } else {
            DISC_SET_MARKERS
        };
        occurrences(&self.tokens, DISC_IMAGE_OR_3D_MARKERS)
            .chain(occurrences(&self.tokens, disc_sets))
            .filter(|marker| marker.start < self.group_start)
    }
}

// The scene group is glued to the name's last word behind its final hyphen (`x264-ISO`).
fn release_group(release_title: &str) -> Option<&str> {
    let (_, group) = release_title.rsplit_once('-')?;
    (!group.is_empty() && !group.contains(|ch: char| ch.is_whitespace() || matches!(ch, '.' | '_')))
        .then_some(group)
}

// A title spells it `3-D` (*Jaws 3-D*) where its releases write `3D`, and the reverse.
fn join_3d(tokens: Vec<String>) -> Vec<String> {
    let mut joined = Vec::with_capacity(tokens.len());
    let mut tokens = tokens.into_iter().peekable();
    while let Some(token) = tokens.next() {
        if token == "3" && tokens.next_if(|next| next == "d").is_some() {
            joined.push("3d".to_owned());
        } else {
            joined.push(token);
        }
    }
    joined
}

fn occurrences<'run>(
    tokens: &'run [String],
    runs: &'run [&'run [&'run str]],
) -> impl Iterator<Item = Range<usize>> + use<'run> {
    (0..tokens.len()).flat_map(move |start| {
        runs.iter()
            .filter(move |run| {
                tokens.get(start..start + run.len()).is_some_and(|window| {
                    window
                        .iter()
                        .zip(run.iter())
                        .all(|(token, word)| token == word)
                })
            })
            .map(move |run| start..start + run.len())
    })
}

#[cfg(test)]
mod tests {
    use super::{
        TargetTitles, is_disc_image_or_3d_for_target, is_disc_image_or_3d_past_title,
        is_promo_content_for_target, is_promo_content_past_title,
    };

    #[test]
    fn promo_markers_are_recognised_across_their_shapes() {
        for (target, title) in [
            ("The Odyssey", "The Odyssey The Making Of An Epic 2026"),
            ("Moana 2", "Moana 2 Opening Logos 2026 1080p"),
            ("Moana 2", "Moana 2 Digital Cinema Endings 2026"),
            ("Some Movie", "Some Movie 2026 Behind The Scenes"),
            ("Some Movie", "Some Movie 2026 Featurette"),
            ("Some Movie", "Some Movie Official Trailer 2026"),
            ("Some Movie", "Some Movie 2026 Deleted Scenes"),
            // The fold sees through punctuation, so a marker cannot hide behind it.
            ("Some Movie", "Some Movie (2026) - Making-of"),
        ] {
            assert!(
                is_promo_content_for_target(title, &TargetTitles::new([target])),
                "expected promo marker in {title}"
            );
        }
    }

    #[test]
    fn a_marker_the_target_title_owns_never_fires() {
        // The release-identity gate must never drop the feature itself.
        for (target, title) in [
            (
                "The Interview",
                "The Interview 2014 1080p BluRay x264-SPARKS",
            ),
            ("Trailer Park Boys", "Trailer Park Boys S01E03 1080p WEB"),
            ("Interviews", "Various Artists - Interviews 2020 FLAC"),
            ("The Trailer Park", "Show S01E03 The Trailer Park 1080p WEB"),
        ] {
            assert!(
                !is_promo_content_for_target(title, &TargetTitles::new([target])),
                "expected {title} to survive for {target}"
            );
        }
    }

    #[test]
    fn a_promo_phrase_fires_through_a_targets_own_marker_word() {
        // The exemption is what makes `Trailer Park Boys S01E03` acquirable, and
        // it would otherwise make the series' own promos permanently acquirable
        // too — the word rule can never fire on a word the target owns.
        assert!(is_promo_content_for_target(
            "Trailer Park Boys S02 Official Trailer 1080p",
            &TargetTitles::new(["Trailer Park Boys"])
        ));
        assert!(!is_promo_content_for_target(
            "Trailer Park Boys S01E03 1080p WEB",
            &TargetTitles::new(["Trailer Park Boys"])
        ));
    }

    #[test]
    fn a_marker_outside_every_matched_run_fires_even_when_the_target_owns_it() {
        // The exemption is positional, not a bag of words: a series called
        // *Trailer Park Boys* owns `trailer`, and a global exemption would make
        // its own trailers permanently indistinguishable from its episodes.
        let target = TargetTitles::new(["Trailer Park Boys"]);
        assert!(is_promo_content_for_target(
            "Trailer.Park.Boys.S01E03.1080p.WEB.Trailer",
            &target
        ));
        assert!(!is_promo_content_for_target(
            "Trailer.Park.Boys.S01E03.1080p.WEB",
            &target
        ));
    }

    #[test]
    fn a_disc_image_or_3d_marker_fires_only_outside_the_title() {
        let matrix = TargetTitles::new(["The Matrix"]);
        assert!(
            is_disc_image_or_3d_for_target(
                "The.Matrix.1999.1080p.COMPLETE.UHD.BLU-RAY-GRP",
                &matrix
            ),
            "a complete UHD Blu-ray past the title fires"
        );
        assert!(
            is_disc_image_or_3d_past_title(
                "The.Matrix.1999.1080p.BluRay.H-SBS.x264-GRP",
                "The Matrix"
            ),
            "a half-SBS past the title run fires"
        );
        assert!(
            !is_disc_image_or_3d_for_target(
                "The.ISO.Files.2019.1080p.WEB-DL",
                &TargetTitles::new(["The ISO Files"])
            ),
            "the target's own ISO never fires"
        );
        assert!(
            !is_disc_image_or_3d_past_title("The.ISO.Files.2019.1080p.WEB-DL", "The ISO Files"),
            "an ISO inside the title run never fires"
        );
        assert!(
            !is_disc_image_or_3d_for_target("The.Matrix.1999.1080p.BluRay.x264-SPARKS", &matrix),
            "an encode names no marker"
        );
    }

    #[test]
    fn a_complete_blu_ray_is_a_disc_set_only_when_no_encode_codec_is_named() {
        let show = TargetTitles::new(["Show"]);
        for title in [
            "Show.S01.COMPLETE.BLURAY-GRP",
            "Show.2019.2160p.COMPLETE.UHD.BLURAY.HEVC.TrueHD.7.1-GRP",
            "Show.2019.1080p.COMPLETE.BLURAY.AVC.DTS-HD.MA.5.1-GRP",
        ] {
            assert!(
                is_disc_image_or_3d_for_target(title, &show),
                "{title} is a disc set"
            );
        }
        for title in [
            "Show.S01.Complete.BluRay.1080p.x264-GRP",
            "Show.S01.Complete.BluRay.2160p.x265-GRP",
            "Show.S01.COMPLETE.BLURAY.1080p.H.264-GRP",
            "Show.S01.COMPLETE.BLU-RAY.720p.h265-GRP",
        ] {
            assert!(
                !is_disc_image_or_3d_for_target(title, &show),
                "{title} is an encoded pack"
            );
        }
    }

    #[test]
    fn a_marker_that_is_the_release_group_never_fires() {
        let matrix = TargetTitles::new(["The Matrix"]);
        for title in [
            "The.Matrix.1999.1080p.BluRay.x264-ISO",
            "The.Matrix.1999.1080p.BluRay.x264-3D",
            "The.Matrix.1999.1080p.BluRay.x264-MVC[rarbg]",
        ] {
            assert!(
                !is_disc_image_or_3d_for_target(title, &matrix),
                "{title}: the group is no copy form"
            );
            assert!(
                !is_disc_image_or_3d_past_title(title, "The Matrix"),
                "{title}: the group is no copy form, free-text"
            );
        }
        assert!(
            is_disc_image_or_3d_for_target("The.Matrix.1999.1080p.BluRay.3D-GRP", &matrix),
            "a marker the group is glued to still fires"
        );
    }

    #[test]
    fn a_3_d_title_owns_its_3d_spelled_release() {
        for (target, title) in [
            (
                "Spy Kids 3-D: Game Over",
                "Spy.Kids.3D.Game.Over.2003.1080p.BluRay.x264-GRP",
            ),
            ("Jaws 3-D", "Jaws.3D.1983.1080p.BluRay.x264-GRP"),
            (
                "Spy Kids 3D: Game Over",
                "Spy.Kids.3-D.Game.Over.2003.1080p.BluRay.x264-GRP",
            ),
        ] {
            assert!(
                !is_disc_image_or_3d_for_target(title, &TargetTitles::new([target])),
                "{title} is {target} itself"
            );
        }
        assert!(
            is_disc_image_or_3d_for_target(
                "Jaws.3D.1983.1080p.BluRay.HSBS.x264-GRP",
                &TargetTitles::new(["Jaws 3-D"])
            ),
            "a half-SBS of the 3-D title still fires"
        );
    }

    #[test]
    fn target_titles_drop_the_ones_that_fold_to_nothing() {
        assert!(TargetTitles::new(["", "   ", "..."]).is_empty());
        assert!(!TargetTitles::new(["", "Breaking Bad"]).is_empty());
    }

    #[test]
    fn a_marker_outside_the_target_title_still_fires() {
        assert!(is_promo_content_for_target(
            "The Interview 2014 1080p Featurette",
            &TargetTitles::new(["The Interview"])
        ));
        // An exemption is per-token, so a second, unowned marker still fires.
        assert!(is_promo_content_for_target(
            "Trailer Park Boys S01E03 Bloopers",
            &TargetTitles::new(["Trailer Park Boys"])
        ));
    }

    #[test]
    fn a_phrase_marker_fires_whatever_the_target_is() {
        assert!(is_promo_content_for_target(
            "The Making Of The Odyssey",
            &TargetTitles::new(["The Making Of The Odyssey"])
        ));
        assert!(is_promo_content_past_title(
            "The Making Of The Odyssey",
            "The Making Of The Odyssey"
        ));
    }

    #[test]
    fn a_target_less_check_judges_only_past_the_title_run() {
        // `parsed_title` is what `cider_parser::title_of` recovers: the run
        // before the year or the first quality tag.
        assert!(!is_promo_content_past_title(
            "The Interview 2014 1080p BluRay x264-SPARKS",
            "The Interview"
        ));
        assert!(!is_promo_content_past_title(
            "Show S01E03 The Trailer Park 1080p WEB",
            "Show S01E03 The Trailer Park"
        ));
        assert!(is_promo_content_past_title(
            "Movie 2014 TRAILER 1080p",
            "Movie"
        ));
        assert!(is_promo_content_past_title(
            "Some Movie 1080p WEB Sample",
            "Some Movie"
        ));
    }

    #[test]
    fn a_target_less_check_is_a_no_op_without_a_year_or_quality_tag() {
        // Accepted, deliberate residual: `title_of` cuts at the year or
        // the first quality tag and at nothing else, so a name carrying neither
        // is entirely inside its own title run and no word marker can fire. The
        // alternative — the bare position rule — is the false-positive class
        // this replaced. The import legs' episode/movie mapping, the
        // largest-file choice, the bytes-per-minute floor and the scan review
        // screen are the nets that catch what gets through here.
        assert!(!is_promo_content_past_title(
            "Show S01E03 Bloopers",
            "Show S01E03 Bloopers"
        ));
        // The same name with a quality tag DOES have a boundary, and fires.
        assert!(is_promo_content_past_title(
            "Show S01E03 1080p WEB Bloopers",
            "Show S01E03"
        ));
    }

    #[test]
    fn a_target_less_check_always_exempts_the_first_token() {
        // An empty or unrecoverable title run must not turn the opening word of
        // a real title into a promo verdict.
        assert!(!is_promo_content_past_title("Trailer Park Boys", ""));
        assert!(!is_promo_content_past_title("Extras", ""));
    }
}
