/// The similarity floor a title/filename pair must clear to count as a match.
/// 0.85 is the ecosystem-converged Jaro-Winkler threshold prior art settled on
/// for filename↔title matching; below it, wrong-edition false positives creep in.
pub(super) const JARO_THRESHOLD: f64 = 0.85;

/// The indexes into `filenames` of the distinct files `titles` match at
/// similarity of at least [`JARO_THRESHOLD`], each title taking its best file
/// left and, among equals, the one whose name holds the fewest words; `None`
/// when a title matches none left. Independent of either slice's input order.
pub(super) fn matching_files<S>(titles: &[String], filenames: &[S]) -> Option<Vec<usize>>
where
    S: AsRef<str>,
{
    let mut norm_titles: Vec<String> = titles
        .iter()
        .map(|t| cider_core::normalize_file_name(t))
        .collect();
    let norm_files: Vec<String> = filenames
        .iter()
        .map(|f| cider_core::normalize_file_name(f.as_ref()))
        .collect();
    norm_titles.sort();
    // Sorted by normalised name, then by the name as given, so a plain title's
    // file is offered before a decorated one that scores alike.
    let mut order: Vec<usize> = (0..filenames.len()).collect();
    order.sort_by(|a, b| {
        norm_files[*a]
            .cmp(&norm_files[*b])
            .then_with(|| filenames[*a].as_ref().cmp(filenames[*b].as_ref()))
    });

    let token_counts: Vec<usize> = norm_files
        .iter()
        .map(|name| name.split(' ').filter(|t| !t.is_empty()).count())
        .collect();

    let mut used = vec![false; norm_files.len()];
    let mut matched = Vec::with_capacity(norm_titles.len());
    for title in &norm_titles {
        let mut best_score = -1.0_f64;
        let mut best_idx: Option<usize> = None;
        for &idx in &order {
            if used[idx] {
                continue;
            }
            let score = best_window_score(title, &norm_files[idx]);
            // On a tie the name with fewer words besides the title takes it, so
            // `Away From Home` never takes `Home` from `Home`.
            let closer = best_idx.is_none_or(|best| {
                score
                    .total_cmp(&best_score)
                    .then_with(|| token_counts[best].cmp(&token_counts[idx]))
                    .is_gt()
            });
            if closer {
                best_score = score;
                best_idx = Some(idx);
            }
        }
        match best_idx {
            Some(idx) if best_score >= JARO_THRESHOLD => {
                used[idx] = true;
                matched.push(idx);
            }
            _ => return None,
        }
    }
    Some(matched)
}

// An empty normalised title or filename is never a match — two empties score jaro_winkler 1.0, the exact wrong-edition false positive the gate exists to prevent.
fn best_window_score(title: &str, filename: &str) -> f64 {
    if title.is_empty() || filename.is_empty() {
        return 0.0;
    }
    let title_tokens: Vec<&str> = title.split(' ').filter(|t| !t.is_empty()).collect();
    let file_tokens: Vec<&str> = filename.split(' ').filter(|t| !t.is_empty()).collect();
    if title_tokens.is_empty() || file_tokens.is_empty() {
        return 0.0;
    }
    let width = title_tokens.len();
    if width > file_tokens.len() {
        return cider_core::jaro_winkler(title, filename);
    }
    let mut best = 0.0_f64;
    for window in file_tokens.windows(width) {
        let score = cider_core::jaro_winkler(title, &window.join(" "));
        if score > best {
            best = score;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::matching_files;

    fn owned(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn every_title_matches_a_distinct_file_of_a_full_bag() {
        assert!(
            matching_files(
                &owned(&["First Song", "Second Song"]),
                &owned(&["02 Second Song.flac", "01 First Song.flac"]),
            )
            .is_some()
        );
    }

    #[test]
    fn a_single_unmatched_title_rejects_the_whole_bag() {
        assert!(
            matching_files(
                &owned(&["Hello World", "Goodbye Blue Sky"]),
                &owned(&["01 Hello World.flac", "02 Totally Unrelated Name.flac"]),
            )
            .is_none()
        );
    }

    #[test]
    fn numeric_title_matches_its_real_file() {
        assert!(matching_files(&owned(&["1979"]), &owned(&["05 - 1979.flac"])).is_some());
    }

    #[test]
    fn numeric_title_does_not_match_a_track_number_junk_file() {
        assert!(matching_files(&owned(&["1979"]), &owned(&["12.flac"])).is_none());
    }

    #[test]
    fn a_title_leading_with_a_number_matches_its_file_with_or_without_a_track_number() {
        for filenames in [
            ["21 Guns.mp3", "99 Problems.mp3"],
            ["01 - 21 Guns.mp3", "02 - 99 Problems.mp3"],
        ] {
            assert!(
                matching_files(&owned(&["21 Guns", "99 Problems"]), &owned(&filenames)).is_some(),
                "the numbered titles match {filenames:?}",
            );
        }
    }

    #[test]
    fn an_oversized_filename_is_bounded_and_never_spuriously_matches() {
        // A multi-KB name must be length-capped so the
        // O(n*m) jaro_winkler cannot pin a core, and must not match a real title.
        let huge = format!("{}.flac", "a".repeat(20_000));
        assert!(matching_files(&owned(&["Real Title"]), &owned(&[&huge])).is_none());
    }

    #[test]
    fn matches_artist_album_track_title_prefix_layout() {
        // An `Artist - Album - NN - Title.mp3`
        // folder must match on the title alone — the artist/album text prefix
        // used to drag the whole-string score below threshold and reject the
        // whole 15-file folder.
        assert!(
            matching_files(
                &owned(&["Sunrise", "Moonlit Drive"]),
                &owned(&[
                    "Brock Berrigan - Simple Pleasures - 01 - Sunrise.mp3",
                    "Brock Berrigan - Simple Pleasures - 02 - Moonlit Drive.mp3",
                ]),
            )
            .is_some()
        );
    }

    #[test]
    fn matches_artist_track_title_prefix_layout() {
        // The `Artist - NN - Title` layout (no album segment) must also
        // match on the title tail.
        assert!(
            matching_files(
                &owned(&["Sunrise", "Moonlit Drive"]),
                &owned(&[
                    "Brock Berrigan - 01 - Sunrise.mp3",
                    "Brock Berrigan - 02 - Moonlit Drive.mp3",
                ]),
            )
            .is_some()
        );
    }

    #[test]
    fn prefix_layout_still_rejects_a_wrong_title_whole() {
        // Must not weaken the atomicity gate: a folder missing one expected
        // title is still rejected whole, prefix layout notwithstanding.
        assert!(
            matching_files(
                &owned(&["Sunrise", "Moonlit Drive"]),
                &owned(&[
                    "Brock Berrigan - Simple Pleasures - 01 - Sunrise.mp3",
                    "Brock Berrigan - Simple Pleasures - 02 - Totally Unrelated.mp3",
                ]),
            )
            .is_none()
        );
    }

    #[test]
    fn a_title_with_an_apostrophe_matches_its_scene_file_name() {
        // A scene rip writes `dont` for `Don't`; spacing the apostrophe made the
        // title five words against the file's `dont stop me now`, and no window
        // scored past the threshold.
        assert!(
            matching_files(
                &owned(&["Don't Stop Me Now", "Dreamer's Ball"]),
                &owned(&[
                    "12-queen-dont_stop_me_now.flac",
                    "09-queen-dreamers_ball.flac",
                ]),
            )
            .is_some(),
            "the apostrophe titles match their scene file names",
        );
    }

    #[test]
    fn each_filename_is_used_at_most_once() {
        // Two identical titles must consume two distinct filenames; with only
        // one matching filename the second title fails.
        assert!(
            matching_files(
                &owned(&["Song", "Song"]),
                &owned(&["01 Song.flac", "02 Totally Different.flac"]),
            )
            .is_none()
        );
    }

    #[test]
    fn a_title_takes_the_file_that_is_it_over_an_extra_that_holds_it() {
        let files = owned(&["Away From Home.flac", "Home.flac", "Sunrise.flac"]);
        let mut taken = matching_files(&owned(&["Home", "Sunrise"]), &files).unwrap();
        taken.sort_unstable();
        assert_eq!(
            vec![1, 2],
            taken,
            "both files hold Home whole; the one with nothing else in its name takes it",
        );
    }
}
